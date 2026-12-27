//! One Nix session that goes on after an error (`nix repl`): a configuration is asked for a piece at
//! a time, what one piece worked out is there for the next, and one that doesn't evaluate costs only
//! itself. (`nix eval` starts anew each time, and an error it can't catch loses all it had.)

use std::io::{BufRead, Read, Write};
use std::process::{Child, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value as J;

/// How deep a part that fails is taken apart (`programs.git.settings.user`).
const DEPTH: usize = 4;
/// An error said this often is the configuration's, not a part's: no more is taken apart for it.
const SAME: usize = 6;

pub struct Session {
    child: Child,
    ask: crate::pipe::Stdin,
    lines: Receiver<String>,
    said: Arc<Mutex<String>>,
    asked: usize,
    /// Nix itself is gone (out of memory, say): nothing more to ask it.
    pub ended: bool,
}

impl Drop for Session {
    fn drop(&mut self) {
        end(&mut self.child);
    }
}

/// Ends a Nix and what it started (git, ssh, a build): it ends those itself when asked to stop.
pub fn end(child: &mut Child) {
    unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
    let until = Instant::now() + Duration::from_secs(3);
    while Instant::now() < until {
        if !matches!(child.try_wait(), Ok(None)) {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// `nix` that ends when nami does, however nami ends, and never waits for someone to type.
pub fn unattended(nix: &mut std::process::Command) -> &mut std::process::Command {
    nix.env("GIT_TERMINAL_PROMPT", "0");
    if std::env::var_os("GIT_SSH_COMMAND").is_none() && std::env::var_os("GIT_SSH").is_none() {
        nix.env("GIT_SSH_COMMAND", "ssh -oBatchMode=yes -oConnectTimeout=15");
    }
    #[cfg(target_os = "linux")]
    unsafe {
        use std::os::unix::process::CommandExt;
        nix.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            Ok(())
        });
    }
    nix
}

/// `expr` on one line, as a session reads it: eval.nix's comments are lines of their own.
pub fn one_line(expr: &str) -> String {
    expr.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).collect::<Vec<_>>().join(" ")
}

/// Without the colours a terminal would have.
fn plain(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            chars.by_ref().find(char::is_ascii_alphabetic);
        } else {
            out.push(c);
        }
    }
    out
}

/// What `:p builtins.toJSON x` printed: the JSON, or (an older Nix) that as a Nix string.
fn json(line: &str) -> Option<J> {
    let line = line.trim();
    if line.starts_with('"') {
        let s: String = serde_json::from_str(&line.replace("\\$", "$")).ok()?;
        return serde_json::from_str(&s).ok();
    }
    serde_json::from_str(line).ok()
}

/// The last `error:` of what Nix said.
pub fn reason(said: &str) -> String {
    said.lines().map(|l| plain(l)).filter_map(|l| l.trim().strip_prefix("error:").map(|w| w.trim().to_string())).filter(|w| !w.is_empty()).next_back().unwrap_or_else(|| "it failed".into())
}

impl Session {
    /// With `name` bound to what `expr` is.
    pub fn new(mut nix: std::process::Command, name: &str, expr: &str, ifd: bool) -> Result<Session, String> {
        let mut child = unattended(&mut nix)
            .args(["repl", "--option", "pure-eval", "true", "--option", "allow-import-from-derivation", if ifd { "true" } else { "false" }])
            .env("NO_COLOR", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("can't run nix: {e}"))?;
        let (ask, stdout, mut stderr) = (crate::pipe::Stdin::of(&mut child), child.stdout.take().unwrap(), child.stderr.take().unwrap());
        let (tell, lines) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for l in std::io::BufReader::new(stdout).split(b'\n').map_while(Result::ok) {
                if tell.send(plain(&String::from_utf8_lossy(&l))).is_err() {
                    break;
                }
            }
        });
        let said = Arc::new(Mutex::new(String::new()));
        let heard = said.clone();
        std::thread::spawn(move || {
            let mut b = [0; 8192];
            while let Ok(n @ 1..) = stderr.read(&mut b) {
                heard.lock().unwrap().push_str(&String::from_utf8_lossy(&b[..n]));
            }
        });
        let mut s = Session { child, ask, lines, said, asked: 0, ended: false };
        writeln!(s.ask, "{name} = {}", one_line(expr)).map_err(|e| format!("nix repl: {e}"))?;
        Ok(s)
    }

    /// All that was said on stderr since the last question.
    pub fn said(&self) -> String {
        self.said.lock().unwrap().clone()
    }

    /// `expr`'s value, which has to be data. After TOO_LONG the session is of no more use.
    pub fn ask(&mut self, expr: &str, until: Instant) -> Result<J, String> {
        self.asked += 1;
        let mark = format!("@@nami-{}", self.asked);
        self.said.lock().unwrap().clear();
        writeln!(self.ask, ":p builtins.toJSON [ ({expr}) ]\nbuiltins.trace \"{mark}\" \"{mark}\"").and_then(|()| self.ask.flush()).map_err(|_| self.end())?;
        let mut found = None;
        loop {
            match self.lines.recv_timeout(until.saturating_duration_since(Instant::now())) {
                Ok(l) if l.contains(&mark) => break,
                // (In a list, so a string isn't taken for an older Nix's way to print one.)
                Ok(l) => found = json(&l).and_then(|v| v.get(0).cloned()).or(found),
                Err(RecvTimeoutError::Timeout) => return Err(super::evaluated::TOO_LONG.into()),
                Err(RecvTimeoutError::Disconnected) => return Err(self.end()),
            }
        }
        found.ok_or_else(|| {
            // (Its error may come a moment after the mark, which is on stderr too.)
            let until = Instant::now() + Duration::from_secs(2);
            while !self.said.lock().unwrap().contains(&mark) && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(5));
            }
            reason(&self.said.lock().unwrap())
        })
    }

    fn end(&mut self) -> String {
        self.ended = true;
        let said = reason(&self.said.lock().unwrap());
        if said == "it failed" { "Nix ended before it was done".into() } else { said }
    }
}

/// `path` as a Nix list.
pub fn list(path: &[String]) -> String {
    format!("[ {} ]", path.iter().map(|p| super::evaluated::nix_string(p)).collect::<Vec<_>>().join(" "))
}

/// Puts `v` in `tree` at `path`.
fn put(tree: &mut serde_json::Map<String, J>, path: &[String], v: J) {
    let Some((first, rest)) = path.split_first() else { return };
    if rest.is_empty() {
        tree.insert(first.clone(), v);
        return;
    }
    let e = tree.entry(first.clone()).or_insert_with(|| J::Object(Default::default()));
    if let J::Object(m) = e {
        put(m, rest, v);
    }
}

/// All that `which` ("config", "home") sets (in `some` of its roots), each part that doesn't evaluate taken apart until only
/// what's wrong is left out: that, and why, goes in `failed`. Asked through `ask`.
pub fn tree(which: &str, some: Option<&[&str]>, ask: &mut dyn FnMut(&str) -> Result<J, String>, failed: &mut Vec<(String, String)>) -> Result<J, String> {
    let roots = ask(&format!("s.hasRoots \"{which}\""))?;
    let mut out = serde_json::Map::new();
    let mut often = std::collections::HashMap::<String, usize>::new();
    let mut todo: Vec<Vec<String>> = names(&roots).into_iter().filter(|r| some.is_none_or(|s| s.contains(&r.as_str()))).map(|r| vec![r]).rev().collect();
    while let Some(path) = todo.pop() {
        let why = match ask(&format!("s.get \"{which}\" {}", list(&path))) {
            Ok(J::Null) => continue,
            Ok(v) => {
                put(&mut out, &path, v);
                continue;
            }
            Err(why) if why == super::evaluated::NO_TIME => {
                failed.push((path.join("."), why.clone()));
                failed.extend(todo.iter().map(|p| (p.join("."), why.clone())));
                break;
            }
            Err(why) => why,
        };
        let below = if path.len() < DEPTH && often.get(&why).copied().unwrap_or(0) < SAME { ask(&format!("s.under \"{which}\" {}", list(&path))).map(|n| names(&n)).unwrap_or_default() } else { Vec::new() };
        if below.is_empty() {
            *often.entry(why.clone()).or_default() += 1;
            failed.push((path.join("."), why));
        }
        todo.extend(below.into_iter().rev().map(|k| path.iter().cloned().chain([k]).collect()));
    }
    Ok(J::Object(out))
}

fn names(v: &J) -> Vec<String> {
    v.as_array().into_iter().flatten().filter_map(J::as_str).map(String::from).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_part_that_fails_costs_only_itself() {
        // programs.git.signing doesn't evaluate; programs.fish does.
        let mut ask = |q: &str| -> Result<J, String> {
            Ok(match q {
                "s.hasRoots \"config\"" => serde_json::json!(["time", "programs"]),
                "s.get \"config\" [ \"time\" ]" => serde_json::json!({ "timeZone": "UTC" }),
                "s.get \"config\" [ \"programs\" ]" | "s.get \"config\" [ \"programs\" \"git\" ]" | "s.get \"config\" [ \"programs\" \"git\" \"signing\" ]" => return Err("no key".into()),
                "s.under \"config\" [ \"programs\" ]" => serde_json::json!(["fish", "git"]),
                "s.under \"config\" [ \"programs\" \"git\" ]" => serde_json::json!(["enable", "signing"]),
                "s.under \"config\" [ \"programs\" \"git\" \"signing\" ]" => serde_json::json!([]),
                "s.get \"config\" [ \"programs\" \"fish\" ]" => serde_json::json!({ "enable": true }),
                "s.get \"config\" [ \"programs\" \"git\" \"enable\" ]" => J::Bool(true),
                q => panic!("{q}"),
            })
        };
        let mut failed = Vec::new();
        let t = tree("config", None, &mut ask, &mut failed).unwrap();
        assert_eq!(t, serde_json::json!({ "time": { "timeZone": "UTC" }, "programs": { "fish": { "enable": true }, "git": { "enable": true } } }));
        assert_eq!(failed, [("programs.git.signing".to_string(), "no key".to_string())]);
    }

    #[test]
    fn one_error_everywhere_is_not_taken_apart_for_ever() {
        let mut asked = 0;
        let mut ask = |q: &str| -> Result<J, String> {
            asked += 1;
            if q.starts_with("s.hasRoots") || q.starts_with("s.under") { Ok(serde_json::json!((0..50).map(|i| format!("k{i}")).collect::<Vec<_>>())) } else { Err("no network".into()) }
        };
        let mut failed = Vec::new();
        tree("home", None, &mut ask, &mut failed).unwrap();
        assert!(asked < 300, "{asked}");
    }

    #[test]
    fn what_a_session_prints() {
        assert_eq!(json("{\"a\":\"b\"}"), Some(serde_json::json!({ "a": "b" })));
        assert_eq!(json(r#""{\"a\":\"\${x}\"}""#), Some(serde_json::json!({ "a": "${x}" })), "an older Nix's");
        assert_eq!(json("Nix 2.35.6"), None);
        assert_eq!(plain("\u{1b}[35;1m\"x\"\u{1b}[0m"), "\"x\"");
        assert_eq!(reason("error:\n  \u{2026} while\n\n  error: attribute 'x' missing\n"), "attribute 'x' missing");
        // eval.nix has no comment after code: it's put on one line.
        assert!(!one_line(&format!("(\n{}\n)", super::super::evaluated::EXPR)).contains('#'));
        assert!(super::super::evaluated::EXPR.lines().all(|l| l.trim_start().starts_with('#') || !l.contains(" # ")));
    }
}
