//! What a container starts: a command as project.nami or `--run` has it, made into a program and its
//! arguments. No shell is between: the program is process 1, and gets the signals.

use anyhow::{bail, Result};

use super::contents::{Data, Item, Node};
use crate::bundle::project::APP;

/// A command's words. None: it takes a shell to read it (`$PORT`, `a && b`, `X=1 a`).
pub fn words(command: &str) -> Option<Vec<String>> {
    let command = command.trim();
    let (mut out, mut word, mut some) = (Vec::new(), String::new(), false);
    let mut chars = command.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            ' ' | '\t' => {
                if std::mem::take(&mut some) {
                    out.push(std::mem::take(&mut word));
                }
                continue;
            }
            '\'' => loop {
                match chars.next()? {
                    '\'' => break,
                    c => word.push(c),
                }
            },
            '"' => loop {
                match chars.next()? {
                    '"' => break,
                    '$' | '`' => return None,
                    '\\' if chars.peek().is_some_and(|c| "\"\\$`".contains(*c)) => word.extend(chars.next()),
                    c => word.push(c),
                }
            },
            '\\' => match chars.next()? {
                '\n' => return None,
                c => word.push(c),
            },
            '$' | '`' | '|' | '&' | ';' | '<' | '>' | '(' | ')' | '*' | '?' | '[' | '\n' => return None,
            '~' | '#' if !some => return None,
            c => word.push(c),
        }
        some = true;
    }
    if some {
        out.push(word);
    }
    let sets = |w: &String| w.split_once('=').is_some_and(|(n, _)| crate::up::valid_var(n));
    (!out.is_empty() && !sets(&out[0])).then_some(out)
}

/// The same for a shell, which steps aside for a command that's only one: the program is process 1.
pub fn in_shell(command: &str) -> Vec<String> {
    let command = command.trim();
    let one = !command.contains([';', '|', '&', '\n', '(', '{', '`']);
    let mut script = command.to_string();
    if one {
        // `PORT=80 exec server`: what's set before it is the program's.
        let mut at = 0;
        for w in command.split_inclusive(' ') {
            if w.trim().is_empty() || w.split_once('=').is_some_and(|(n, v)| crate::up::valid_var(n) && !v.contains(['"', '\''])) {
                at += w.len();
            } else {
                break;
            }
        }
        script.insert_str(at, "exec ");
    }
    vec!["/bin/sh".into(), "-c".into(), script]
}

/// Whether the shell is process 1 all along.
pub fn shell_stays(entry: &[String]) -> bool {
    entry.first().is_some_and(|s| s == "/bin/sh") && !entry.last().is_some_and(|s| s.contains("exec "))
}

/// Where the first of `dirs` that has a program of this name has it: how a container's programs are
/// found, by `app` for the project's own and `package` for a store path's.
pub struct Programs<'a> {
    pub app: &'a [Item],
    /// PATH's folders, in order.
    pub path: &'a [String],
    /// Whether a path in the store is a program, and what it starts with.
    pub package: &'a dyn Fn(&str) -> Option<Vec<u8>>,
}

impl Programs<'_> {
    /// Its first bytes, at `path` in the image.
    fn head(&self, path: &str) -> Option<Vec<u8>> {
        if path.starts_with("/nix/store/") {
            return (self.package)(path);
        }
        let mut path = normal(path);
        for _ in 0..8 {
            let i = self.app.iter().find(|i| i.path == path)?;
            match &i.node {
                Node::File(d) if i.mode & 0o111 != 0 => {
                    return Some(match d {
                        Data::Bytes(b) => b[..b.len().min(256)].to_vec(),
                        Data::Here(at, _) => head_of(at)?,
                    });
                }
                // (npm's programs are links.)
                Node::Link(to) => path = if to.starts_with('/') { normal(to) } else { normal(&format!("{}/{to}", path.rsplit_once('/').map_or("", |(d, _)| d))) },
                _ => return None,
            }
        }
        None
    }

    fn find(&self, name: &str) -> Option<String> {
        if name.starts_with('/') {
            return self.head(name).map(|_| name.to_string());
        }
        if name.contains('/') {
            let at = format!("/{}", normal(&format!("{APP}/{name}")));
            return self.head(&at).map(|_| at);
        }
        self.path.iter().map(|d| format!("{d}/{name}")).find(|p| self.head(p).is_some())
    }

    /// The command with its program's whole path, and a script's interpreter in front where the
    /// image has none at the script's own path for it (`#!/usr/bin/env node`).
    pub fn entry(&self, mut words: Vec<String>, shell: bool) -> Result<Vec<String>> {
        let asked = words[0].clone();
        for _ in 0..4 {
            let name = words[0].clone();
            let Some(at) = self.find(&name) else {
                if name == asked {
                    bail!("{name} isn't in the image: list its package under `packages` in project.nami{}", if name.contains('/') { ", or its file in `outputs` of the task that makes it" } else { "" });
                }
                bail!("{asked} is a script for {name}, which isn't in the image: list its package under `packages` in project.nami");
            };
            words[0] = at.clone();
            let head = self.head(&at).unwrap_or_default();
            let Some(line) = head.strip_prefix(b"#!") else { return Ok(words) };
            let line = String::from_utf8_lossy(line.split(|b| *b == b'\n').next().unwrap_or_default()).trim().to_string();
            let mut parts: Vec<String> = line.split_whitespace().map(String::from).collect();
            match parts.first().map(String::as_str) {
                Some(p) if p.starts_with("/nix/store/") => return Ok(words),
                Some("/bin/sh") if shell => return Ok(words),
                Some("/usr/bin/env") if shell => return Ok(words),
                Some("/usr/bin/env") => {
                    parts.remove(0);
                    if parts.first().is_some_and(|p| p == "-S") {
                        parts.remove(0);
                    }
                    if parts.is_empty() || parts[0].starts_with('-') || parts[0].contains('=') {
                        bail!("{asked} is a script nami can't tell the program of (#!{line})");
                    }
                }
                Some("/bin/sh" | "/bin/bash" | "/usr/bin/bash" | "/usr/bin/sh") => bail!("{asked} is a shell script, and the image has no shell: `--shell` puts one in"),
                Some(p) => {
                    let name = p.rsplit('/').next().unwrap_or(p).to_string();
                    parts[0] = name;
                }
                None => return Ok(words),
            }
            parts.extend(words);
            words = parts;
        }
        bail!("{asked} is a script for a script for a script")
    }
}

/// `/app/./bin/../x` as `app/x`.
fn normal(path: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    for p in path.split('/') {
        match p {
            "" | "." => {}
            ".." => {
                out.pop();
            }
            p => out.push(p),
        }
    }
    out.join("/")
}

pub fn head_of(at: &std::path::Path) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut out = Vec::new();
    std::fs::File::open(at).ok()?.take(256).read_to_end(&mut out).ok()?;
    Some(out)
}

/// A file the command gives its interpreter that isn't in the image: `node dist/server.js`.
pub fn missing_script<'a>(words: &'a [String], app: &[Item]) -> Option<&'a str> {
    let program = words[0].rsplit('/').next()?;
    let kinds: &[&str] = match program.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.') {
        "node" | "bun" | "tsx" => &[".js", ".mjs", ".cjs", ".ts"],
        "python" => &[".py"],
        "ruby" => &[".rb"],
        "perl" => &[".pl"],
        "php" => &[".php"],
        "bash" | "sh" => &[".sh"],
        _ => return None,
    };
    let script = words[1..].iter().find(|w| !w.starts_with('-'))?;
    let here = normal(&if script.starts_with('/') { script.clone() } else { format!("{APP}/{script}") });
    (kinds.iter().any(|k| script.ends_with(k)) && here.starts_with(APP.trim_start_matches('/')) && !app.iter().any(|i| i.path == here)).then_some(script)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn is(c: &str) -> Vec<String> {
        words(c).unwrap_or_default()
    }

    #[test]
    fn a_command_is_words_or_a_shells() {
        assert_eq!(is("node server.js"), ["node", "server.js"]);
        assert_eq!(is(r#"  app --name "Ada's shop" 'a b' x\ y "" "#), ["app", "--name", "Ada's shop", "a b", "x y", ""]);
        assert_eq!(is("app --url=http://localhost/#x"), ["app", "--url=http://localhost/#x"]);
        for shell in ["node server.js --port $PORT", "a && b", "a | b", "PORT=1 node x", "a\nb", "ls *.js", "echo `x`", "a 'b", "(a)", "cat ~/x", "", "a > b", "\"$X\""] {
            assert_eq!(words(shell), None, "{shell}");
        }
    }

    #[test]
    fn a_shell_steps_aside() {
        assert_eq!(in_shell("node server.js --port $PORT")[2], "exec node server.js --port $PORT");
        assert_eq!(in_shell("A=1 B=$C node x=y.js")[2], "A=1 B=$C exec node x=y.js");
        let two = in_shell("migrate && serve");
        assert_eq!(two[2], "migrate && serve");
        assert!(shell_stays(&two) && !shell_stays(&in_shell("node $X")));
    }

    #[test]
    fn programs_are_found_in_the_image() {
        let file = |p: &str, t: &str| Item { mode: 0o755, ..Item::text(p, t.into()) };
        let app = [file("app/bin/shop", "\x7fELF"), file("app/node_modules/next/dist/next", "#!/usr/bin/env node\n"), Item::link("app/node_modules/.bin/next", "../next/dist/next"), file("app/run.sh", "#!/bin/sh\n"), Item::text("app/server.js", "x".into())];
        let node = |p: &str| (p == "/nix/store/x-node/bin/node").then(|| b"\x7fELF".to_vec());
        let path = ["/app/bin".to_string(), "/nix/store/x-node/bin".to_string()];
        let p = Programs { app: &app, path: &path, package: &node };
        let entry = |c: &str| p.entry(is(c), false).map_err(|e| e.to_string());
        assert_eq!(entry("shop --port 80").unwrap(), ["/app/bin/shop", "--port", "80"]);
        assert_eq!(entry("./bin/shop").unwrap(), ["/app/bin/shop"]);
        assert_eq!(entry("node server.js").unwrap(), ["/nix/store/x-node/bin/node", "server.js"]);
        assert_eq!(entry("node_modules/.bin/next start").unwrap(), ["/nix/store/x-node/bin/node", "/app/node_modules/.bin/next", "start"]);
        assert!(entry("./run.sh").unwrap_err().contains("--shell"));
        assert!(entry("python x.py").unwrap_err().contains("python isn't in the image"));
        assert!(entry("./server.js").is_err(), "not a program");
        assert_eq!(missing_script(&is("node dist/server.js"), &app), Some("dist/server.js"));
        assert_eq!(missing_script(&is("node --enable-source-maps ./server.js"), &app), None);
        assert_eq!(missing_script(&is("node -e 1"), &app), None);
    }
}
