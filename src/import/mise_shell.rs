//! The text in mise's files: its templates (`{{config_root}}`), and a task's commands as the one
//! command a nami task has.

use super::Reader;

/// What a template's value goes into, and so how it names a variable.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum For {
    /// A task's command: the shell knows the variables.
    Command,
    /// A variable's value.
    Variable,
    /// A path in the project, or a version: only what's known now.
    Path,
}

/// A template's value, from an expression.
enum Part {
    Text(String),
    /// An environment variable, and what it is when it isn't set.
    Env(String, Option<String>),
    Root,
}

type Res<T> = std::result::Result<T, String>;

impl Reader<'_> {
    /// `text` with its `{{ }}` replaced. The error: why one can't be.
    pub(super) fn render(&mut self, text: &str, to: For) -> Res<String> {
        // (`${#list[@]}` is the shell's.)
        if text.contains("{%") || text.find("{#").is_some_and(|at| text[at..].contains("#}")) {
            return Err("a template with conditions (`{% %}`): a nami file has none".into());
        }
        let (mut out, mut rest) = (String::new(), text);
        while let Some(at) = rest.find("{{") {
            out += &rest[..at];
            let end = rest[at..].find("}}").ok_or("a template that's never closed")? + at;
            let expr = rest[at + 2..end].trim_matches('-').trim();
            rest = &rest[end + 2..];
            let parts = self.expression(expr, to)?;
            for part in parts {
                let goes_on = rest.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_');
                match (part, to) {
                    (Part::Text(t), _) => out += &t,
                    (Part::Root, For::Path) => out.push('.'),
                    (Part::Root, For::Variable) => out += self.home(),
                    (Part::Root, For::Command) => {
                        if single_quoted(&out) {
                            return Err(format!("`{{{{{expr}}}}}` between single quotes, where the shell replaces no variable"));
                        }
                        let root = self.home().trim_start_matches('$');
                        out += &if goes_on { format!("${{{root}}}") } else { format!("${root}") };
                    }
                    (Part::Env(_, Some(d)), For::Path) => out += &d,
                    (Part::Env(n, None), For::Path) => return Err(format!("the value of ${n}, which isn't known here")),
                    (Part::Env(n, Some(d)), For::Variable) => {
                        if !self.env.contains_key(&n) || matches!(self.done.get(&n), Some(None)) {
                            return Err(format!("${n} or a default ({d}): a nami file has no default for a variable that isn't set"));
                        }
                        out += &format!("${{{n}}}");
                    }
                    (Part::Env(n, None), For::Variable) => out += &format!("${{{n}}}"),
                    (Part::Env(n, d), For::Command) => {
                        if single_quoted(&out) {
                            return Err(format!("`{{{{{expr}}}}}` between single quotes, where the shell replaces no variable"));
                        }
                        out += &match d {
                            Some(d) => format!("${{{n}:-{d}}}"),
                            None if goes_on => format!("${{{n}}}"),
                            None => format!("${n}"),
                        };
                    }
                }
            }
        }
        Ok(out + rest)
    }

    /// `config_root ~ "/bin"`, `env.NAME | default(value="x")`, `vars.name`.
    fn expression(&mut self, expr: &str, to: For) -> Res<Vec<Part>> {
        let pieces = outside_quotes(expr, '~');
        if pieces.len() > 1 {
            let mut out = Vec::new();
            for p in pieces {
                out.extend(self.expression(p.trim(), to)?);
            }
            return Ok(out);
        }
        let unknown = || format!("the template {{{{{expr}}}}}");
        let mut steps = outside_quotes(expr, '|').into_iter().map(str::trim);
        let first = steps.next().unwrap_or_default();
        let mut parts = self.primary(first, to).ok_or_else(|| {
            let what = first.split(['(', '.', '[']).next().unwrap_or_default().trim();
            match what {
                "exec" => format!("the output of a command ({{{{{expr}}}}}): `nami import` runs nothing"),
                "usage" | "arg" | "option" | "flag" => "the task's own arguments: nami gives a task's extra arguments to its last command as they are".to_string(),
                "cwd" => "the folder mise was started in ({{cwd}})".to_string(),
                "tools" => "a tool's version or folder, from mise's own installs".to_string(),
                "secrets" => "one of mise's secrets".to_string(),
                _ => unknown(),
            }
        })??;
        for filter in steps {
            let default = filter.strip_prefix("default(").and_then(|f| f.strip_suffix(')')).map(|f| f.trim().strip_prefix("value").map_or(f.trim(), |f| f.trim_start().trim_start_matches('=').trim()));
            let Some(d) = default else { return Err(unknown()) };
            if let [Part::Env(_, none @ None)] = parts.as_mut_slice() {
                *none = Some(match self.primary(d, to).ok_or_else(unknown)??.as_slice() {
                    [Part::Text(t)] => t.clone(),
                    [Part::Root] => self.home().to_string(),
                    _ => return Err(unknown()),
                });
            }
        }
        Ok(parts)
    }

    /// One value. None: not one that's known here.
    fn primary(&mut self, p: &str, to: For) -> Option<Res<Vec<Part>>> {
        let one = |p: Part| Some(Ok(vec![p]));
        if let Some(t) = literal(p) {
            return one(Part::Text(t));
        }
        if p == "config_root" {
            return one(Part::Root);
        }
        // `env.NAME`, `env["NAME"]`.
        let member = |of: &str| {
            let r = p.strip_prefix(of)?;
            r.strip_prefix('.').map(str::to_string).or_else(|| literal(r.strip_prefix('[')?.strip_suffix(']')?)).filter(|n| !n.is_empty() && n.chars().all(|c| c.is_alphanumeric() || "_-".contains(c)))
        };
        if let Some(n) = member("env") {
            return one(Part::Env(n, None));
        }
        if let Some(n) = member("vars") {
            let v = self.vars.get(&n).and_then(|v| super::scalar(v).or_else(|| v.get("value").and_then(super::scalar)))?;
            // (One that names itself has no value.)
            let had = self.vars.remove(&n)?;
            let out = self.render(&v, to);
            self.vars.insert(n, had);
            return Some(out.map(|t| vec![Part::Text(t)]));
        }
        if let Some(args) = p.strip_prefix("get_env(").and_then(|a| a.strip_suffix(')')) {
            let named = |k: &str| outside_quotes(args, ',').into_iter().find_map(|a| a.trim().strip_prefix(k)?.trim_start().strip_prefix('=').and_then(|v| literal(v.trim())));
            return one(Part::Env(named("name")?, named("default")));
        }
        None
    }
}

fn literal(p: &str) -> Option<String> {
    for q in ['"', '\'', '`'] {
        if let Some(t) = p.strip_prefix(q).and_then(|r| r.strip_suffix(q)).filter(|t| !t.contains(q)) {
            return Some(t.to_string());
        }
    }
    Some(p).filter(|p| p.parse::<f64>().is_ok()).map(str::to_string)
}

/// `text` at each `at` that isn't in quotes or `( )`.
fn outside_quotes(text: &str, at: char) -> Vec<&str> {
    let (mut out, mut from, mut quote, mut depth) = (Vec::new(), 0, None, 0);
    for (i, c) in text.char_indices() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'' | '`') => quote = Some(c),
            (None, '(' | '[') => depth += 1,
            (None, ')' | ']') => depth -= 1,
            (None, c) if c == at && depth == 0 => {
                out.push(&text[from..i]);
                from = i + c.len_utf8();
            }
            _ => {}
        }
    }
    out.push(&text[from..]);
    out
}

/// Whether what comes after this shell text is between single quotes.
fn single_quoted(before: &str) -> bool {
    let (mut quote, mut chars) = (None, before.chars());
    while let Some(c) = chars.next() {
        match (quote, c) {
            (None | Some('"'), '\\') => {
                chars.next();
            }
            (None, '\'' | '"') => quote = Some(c),
            (Some(q), c) if c == q => quote = None,
            _ => {}
        }
    }
    quote == Some('\'')
}

/// In double quotes, its variables still replaced.
pub fn double_quoted(s: &str) -> String {
    let mut out = String::from("\"");
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if matches!(c, '"' | '`' | '\\') || c == '$' && chars.peek() == Some(&'(') {
            out.push('\\');
        }
        out.push(c);
    }
    out + "\""
}

pub fn single(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// A script for another interpreter as a command for the shell: `bash -c '...' build`. The error:
/// which interpreter it is, where a script can't be given to it like that.
pub fn script(with: &str, body: &str, name: &str) -> Res<String> {
    let mut words: Vec<&str> = with.split_whitespace().collect();
    if words.first().is_some_and(|w| w.ends_with("/env")) {
        words.remove(0);
        if words.first() == Some(&"-S") {
            words.remove(0);
        }
    }
    let program = words.first().map(|w| w.rsplit('/').next().unwrap_or(w)).unwrap_or_default().to_string();
    let args: Vec<&str> = words.iter().skip(1).copied().filter(|a| !matches!(*a, "-c" | "-e") || *a == "-e" && is_shell(&program)).collect();
    let flag = match program.as_str() {
        p if is_shell(p) => "-c",
        "python" | "python3" => "-c",
        "node" | "bun" | "ruby" | "perl" => "-e",
        _ => return Err(format!("a script for `{with}`: put it in a file of its own, and run that")),
    };
    if args.iter().any(|a| !a.starts_with('-')) {
        return Err(format!("a script for `{with}`: put it in a file of its own, and run that"));
    }
    let args = args.iter().map(|a| format!("{a} ")).collect::<String>();
    let end = if is_shell(&program) { format!(" {}", if name.chars().all(|c| c.is_alphanumeric() || "_-:.".contains(c)) { name.to_string() } else { single(name) }) } else { String::new() };
    let body = body.trim_matches('\n');
    let body = if body.contains('\n') { format!("\n{body}\n") } else { body.to_string() };
    Ok(format!("{program} {args}{flag} {}{end}", single(&body)))
}

fn is_shell(p: &str) -> bool {
    matches!(p, "sh" | "bash" | "zsh" | "dash" | "ksh" | "fish")
}

/// Lines moved left by what they all have in front.
pub fn dedent(s: &str) -> String {
    let s = s.trim_end();
    let s = s.trim_start_matches('\n');
    let pad = s.lines().filter(|l| !l.trim().is_empty()).map(|l| l.len() - l.trim_start().len()).min().unwrap_or(0);
    s.lines().map(|l| l.get(pad..).unwrap_or("")).collect::<Vec<_>>().join("\n")
}

/// Whether a step leaves the shell as it was for the next one: mise runs each in its own.
fn leaves_shell(step: &str) -> bool {
    !step.lines().any(|l| {
        let l = l.trim_start();
        let first = l.split_whitespace().next().unwrap_or_default();
        ["cd", "export", "set", "unset", "source", ".", "exec", "exit", "trap", "umask", "alias", "pushd", "shopt", "ulimit"].contains(&first) || first.split_once('=').is_some_and(|(n, _)| crate::up::valid_var(n) && l.split_whitespace().count() == 1)
    })
}

/// The steps of a task as one command, stopping at the first that fails as mise does. `before`:
/// lines that have to come first in the same shell.
/// `scripts`: each is one command, a script in quotes.
pub fn command(before: &[String], steps: &[String], scripts: bool) -> String {
    let last = steps.len().saturating_sub(1);
    let steps: Vec<String> = steps
        .iter()
        .enumerate()
        .map(|(i, s)| if i == last || leaves_shell(s) { s.clone() } else if s.contains('\n') { format!("(\n{s}\n)") } else { format!("({s})") })
        .collect();
    let all: Vec<&String> = before.iter().chain(&steps).collect();
    // (`a || b && c` and `a; b && c` would run otherwise joined.)
    let joins = |s: &str| !s.contains(['\n', ';', '#']) && !s.contains("||") && !s.replace("&&", "").replace(">&", "").replace("&>", "").contains('&');
    let whole = |s: &str| !s.contains(['\n', ';']);
    match all.as_slice() {
        [one] if scripts || whole(one) || one.starts_with("set -e") => one.to_string(),
        list if list.iter().all(|s| joins(s)) && list.iter().map(|s| s.len()).sum::<usize>() < 90 => list.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(" && "),
        list => format!("set -e\n{}", list.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("\n")),
    }
}
