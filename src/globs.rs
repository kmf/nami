//! Which files of a folder a pattern covers: `src/**/*.rs`, a task's `inputs` and `outputs`. A
//! file git ignores is left out, unless the pattern names it, or the folder it's in, itself.

use std::fs;
use std::path::Path;

/// One part of a pattern, between two `/`.
#[derive(Debug, Clone, PartialEq)]
enum Part {
    /// `**`: any number of folders.
    Any,
    Name(Vec<char>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Glob(Vec<Part>);

/// Whether a pattern has more in it than a path.
pub fn is_pattern(s: &str) -> bool {
    s.contains(['*', '?', '[', '{'])
}

/// `a/{b,c}/d` as `a/b/d` and `a/c/d`. A `{` that's never closed is itself.
pub fn braces(s: &str) -> Vec<String> {
    /// However many a pattern makes, so few are ever meant.
    const MOST: usize = 256;
    let Some(open) = s.find('{') else { return vec![s.to_string()] };
    let (mut depth, mut cuts, mut close) = (0, vec![open], None);
    for (i, c) in s[open..].char_indices().map(|(i, c)| (i + open, c)) {
        match c {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    close = Some(i);
                    break;
                }
            }
            ',' if depth == 1 => cuts.push(i),
            _ => {}
        }
    }
    let Some(close) = close else { return vec![s.to_string()] };
    cuts.push(close);
    let mut out = Vec::new();
    for w in cuts.windows(2) {
        for inner in braces(&s[w[0] + 1..w[1]]) {
            for rest in braces(&s[close + 1..]) {
                out.push(format!("{}{inner}{rest}", &s[..open]));
                if out.len() == MOST {
                    return out;
                }
            }
        }
    }
    out
}

impl Glob {
    /// One without `{a,b}` (see [`braces`]).
    pub fn new(pattern: &str) -> Glob {
        Glob(pattern.split('/').filter(|p| !p.is_empty() && *p != ".").map(|p| if p == "**" { Part::Any } else { Part::Name(p.chars().collect()) }).collect())
    }

    pub fn matches(&self, path: &[Vec<char>]) -> bool {
        matches(&self.0, path)
    }

    /// Whether something below the folder `path` can match.
    fn reaches(&self, path: &[Vec<char>]) -> bool {
        for (i, p) in self.0.iter().enumerate() {
            match (p, path.get(i)) {
                (Part::Any, _) => return true,
                (_, None) => return true,
                (Part::Name(p), Some(s)) => {
                    if !name_matches(p, s) {
                        return false;
                    }
                }
            }
        }
        false
    }
}

fn matches(parts: &[Part], path: &[Vec<char>]) -> bool {
    match parts.split_first() {
        None => path.is_empty(),
        // (At its end, all below the folder but not the folder itself.)
        Some((Part::Any, [])) => !path.is_empty(),
        Some((Part::Any, rest)) => (0..=path.len()).any(|i| matches(rest, &path[i..])),
        Some((Part::Name(p), rest)) => path.split_first().is_some_and(|(s, below)| name_matches(p, s) && matches(rest, below)),
    }
}

/// `*`, `?`, `[a-z]`, `[!a-z]` and `\` before one of them, in one name.
fn name_matches(p: &[char], s: &[char]) -> bool {
    let (mut pi, mut si) = (0, 0);
    // Where to go on from when what's after the last `*` doesn't fit.
    let mut star: Option<(usize, usize)> = None;
    loop {
        if pi < p.len() && p[pi] == '*' {
            star = Some((pi, si));
            pi += 1;
            continue;
        }
        if si == s.len() && pi == p.len() {
            return true;
        }
        if si < s.len()
            && let Some(next) = one(p, pi, s[si]) {
                (pi, si) = (next, si + 1);
                continue;
            }
        match star {
            Some((at, from)) if from < s.len() => {
                star = Some((at, from + 1));
                (pi, si) = (at + 1, from + 1);
            }
            _ => return false,
        }
    }
}

/// Where the pattern goes on once its part at `pi` took `c`.
fn one(p: &[char], pi: usize, c: char) -> Option<usize> {
    match *p.get(pi)? {
        '?' => Some(pi + 1),
        '\\' if pi + 1 < p.len() => (p[pi + 1] == c).then_some(pi + 2),
        '[' => {
            // (A `]` right after the `[` is one of its characters.)
            let not = matches!(p.get(pi + 1), Some('!' | '^'));
            let from = pi + 1 + usize::from(not);
            let Some(end) = (from + 1..p.len()).find(|&i| p[i] == ']') else { return (c == '[').then_some(pi + 1) };
            let (mut i, mut had) = (from, false);
            while i < end {
                if i + 2 < end && p[i + 1] == '-' {
                    had |= (p[i]..=p[i + 2]).contains(&c);
                    i += 3;
                } else {
                    had |= p[i] == c;
                    i += 1;
                }
            }
            (had != not).then_some(end + 1)
        }
        x => (x == c).then_some(pi + 1),
    }
}

pub fn parts(path: &str) -> Vec<Vec<char>> {
    path.split('/').filter(|p| !p.is_empty()).map(|p| p.chars().collect()).collect()
}

/// One line of a .gitignore.
struct Rule {
    not: bool,
    folders: bool,
    /// Without a `/` in it: a name at any depth.
    anywhere: bool,
    glob: Glob,
}

/// What git ignores in a folder and below: the .gitignore files from the top of its repository on.
pub struct Ignored {
    /// Each .gitignore's: how many folders below the top it is, and its rules.
    files: Vec<(usize, Vec<Rule>)>,
    /// The folder looked in, from the top.
    base: Vec<Vec<char>>,
}

impl Ignored {
    /// For the folder `below` of `dir`. Outside a repository, the .gitignore files from `dir` on count.
    pub fn of(dir: &Path, below: &str) -> Ignored {
        let looked = dir.join(below);
        let top = dir.ancestors().find(|d| d.join(".git").exists()).unwrap_or(dir);
        let dir = looked.as_path();
        let mut out = Ignored { files: Vec::new(), base: parts(&dir.strip_prefix(top).unwrap_or(Path::new("")).to_string_lossy()) };
        out.read(&top.join(".git/info/exclude"), 0);
        let mut at = top.to_path_buf();
        out.read(&at.join(".gitignore"), 0);
        for (i, name) in out.base.clone().iter().enumerate() {
            at.push(name.iter().collect::<String>());
            out.read(&at.join(".gitignore"), i + 1);
        }
        out
    }

    fn read(&mut self, file: &Path, depth: usize) -> bool {
        let Ok(bytes) = fs::read(file) else { return false };
        let text = String::from_utf8_lossy(&bytes);
        let rules: Vec<Rule> = text.lines().filter_map(rule).collect();
        let some = !rules.is_empty();
        if some {
            self.files.push((depth, rules));
        }
        some
    }

    /// `path`, from the folder this is for; the last line about it decides.
    fn ignores(&self, path: &[Vec<char>], folder: bool) -> bool {
        let whole: Vec<Vec<char>> = self.base.iter().chain(path).cloned().collect();
        let Some(name) = whole.last() else { return false };
        for (depth, rules) in self.files.iter().rev() {
            for r in rules.iter().rev().filter(|r| folder || !r.folders) {
                let hit = if r.anywhere { r.glob.matches(std::slice::from_ref(name)) } else { whole.len() > *depth && r.glob.matches(&whole[*depth..]) };
                if hit {
                    return !r.not;
                }
            }
        }
        false
    }

    /// Whether git ignores the file (or the folder) at `path`, or a folder it's in.
    pub fn has(&self, path: &str, folder: bool) -> bool {
        let p = parts(path);
        (1..=p.len()).any(|n| self.ignores(&p[..n], folder || n < p.len()))
    }
}

fn rule(line: &str) -> Option<Rule> {
    let line = if line.ends_with("\\ ") { line } else { line.trim_end() };
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let (not, line) = line.strip_prefix('!').map_or((false, line), |l| (true, l));
    let (folders, line) = line.strip_suffix('/').map_or((false, line), |l| (true, l));
    Some(Rule { not, folders, anywhere: !line.contains('/'), glob: Glob::new(line) }).filter(|r| !r.glob.0.is_empty())
}

/// The folders no pattern looks in unless it names them.
const NEVER: [&str; 2] = [".git", ".nami"];

/// The files in `dir` that `pattern` covers, from `dir`: a path as it's written, all in a folder,
/// or what a glob matches. A link met on the way is itself, never what's behind it, and nothing is
/// outside `dir`. `everything`: git's ignored files too.
pub fn files(dir: &Path, pattern: &str, everything: bool) -> Vec<String> {
    let pattern = pattern.trim_start_matches("./").trim_end_matches('/');
    let mut out = Vec::new();
    // (`app/[id]/page.tsx` is a file, where it's there.)
    let here = |p: &str| match (dir.canonicalize(), dir.join(p).canonicalize()) {
        (Ok(d), Ok(p)) => p.starts_with(d),
        _ => false,
    };
    let whole = match fs::symlink_metadata(dir.join(pattern)) {
        Ok(_) if pattern.rsplit_once('/').is_some_and(|(folder, _)| !here(folder)) => return out,
        Ok(m) if !m.is_dir() && !(here(pattern) && dir.join(pattern).is_dir()) => return vec![pattern.to_string()],
        Ok(_) => true,
        Err(_) if !is_pattern(pattern) => return out,
        Err(_) => false,
    };
    let ignored = (!everything).then(|| Ignored::of(dir, ""));
    for p in if whole { vec![pattern.to_string()] } else { braces(pattern) } {
        if !whole && !is_pattern(&p) {
            out.extend(files(dir, &p, everything));
            continue;
        }
        // The folder it starts in, by name: one that git ignores is meant.
        let start: Vec<&str> = if whole { p.split('/').collect() } else { p.split('/').take_while(|s| !is_pattern(s)).collect() };
        let start = start.join("/");
        let glob = if whole { Glob(parts(&p).into_iter().map(Part::Name).chain([Part::Any]).collect()) } else { Glob::new(&p) };
        let inside = !start.is_empty();
        if inside && !here(&start) {
            continue;
        }
        let mut rules = ignored.as_ref().filter(|i| !inside || !i.has(&start, true)).map(|_| Ignored::of(dir, &start));
        let mut at = parts(&start);
        let below = at.len();
        walk(&dir.join(&start), &glob, &mut rules, &mut at, below, &mut out);
    }
    out.sort();
    out.dedup();
    out
}

fn walk(folder: &Path, glob: &Glob, rules: &mut Option<Ignored>, at: &mut Vec<Vec<char>>, start: usize, out: &mut Vec<String>) {
    let Ok(entries) = fs::read_dir(folder) else { return };
    let had = rules.as_ref().map(|r| r.files.len());
    if at.len() > start
        && let Some(r) = rules {
            let depth = r.base.len() + at.len() - start;
            r.read(&folder.join(".gitignore"), depth);
        }
    for e in entries.flatten() {
        // (A name that isn't UTF-8 can't be written in a nami file, nor matched by one.)
        let Ok(name) = e.file_name().into_string() else { continue };
        let Ok(kind) = e.file_type() else { continue };
        at.push(name.chars().collect());
        let ignored = rules.as_ref().is_some_and(|r| r.ignores(&at[start..], kind.is_dir()));
        if kind.is_dir() {
            if !ignored && !NEVER.contains(&name.as_str()) && glob.reaches(at) {
                walk(&e.path(), glob, rules, at, start, out);
            }
        } else if !ignored && glob.matches(at) {
            out.push(at.iter().map(|p| p.iter().collect::<String>()).collect::<Vec<_>>().join("/"));
        }
        at.pop();
    }
    if let (Some(r), Some(had)) = (rules, had) {
        r.files.truncate(had);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(glob: &str, path: &str) -> bool {
        braces(glob).iter().any(|g| Glob::new(g).matches(&parts(path)))
    }

    #[test]
    fn patterns() {
        for (g, yes, no) in [
            ("src/**", &["src/a", "src/a/b.rs", "src/.x"][..], &["src", "srcs/a", "a/src/b"][..]),
            ("src/**/*.rs", &["src/a.rs", "src/a/b/c.rs"], &["src/a.rsx", "a.rs"]),
            ("**/*.{ts,tsx}", &["a.ts", "x/y.tsx"], &["a.js"]),
            ("*.toml", &["Cargo.toml", ".toml"], &["a/Cargo.toml"]),
            ("a?[0-9]*", &["ab1", "ab1xyz"], &["a1", "abc"]),
            ("[!a]b", &["bb"], &["ab"]),
            ("[id]/\\*", &["i/*"], &["id/*", "i/x"]),
            ("{a,b/{c,d}}/x", &["a/x", "b/c/x", "b/d/x"], &["b/x"]),
            ("a*b*c", &["abc", "a-b-b-c"], &["a-b"]),
            ("x[", &["x["], &["x"]),
        ] {
            yes.iter().for_each(|p| assert!(hit(g, p), "{g} {p}"));
            no.iter().for_each(|p| assert!(!hit(g, p), "{g} {p}"));
        }
        assert_eq!(braces("{a"), ["{a"]);
        assert!(braces(&"{a,b}".repeat(20)).len() <= 256);
    }

    fn folder(name: &str, files: &[(&str, &str)]) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("nami-globs-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        for (f, text) in files {
            let f = d.join(f);
            fs::create_dir_all(f.parent().unwrap()).unwrap();
            fs::write(f, text).unwrap();
        }
        d
    }

    #[test]
    fn what_git_ignores_is_left_out() {
        let d = folder(
            "git",
            &[
                (".git/HEAD", ""),
                (".git/info/exclude", "secret\n"),
                (".gitignore", "# built\ntarget/\n*.log\n!keep.log\n/web/gen\nweb/*.tmp\n"),
                ("web/.gitignore", "local\n!x.tmp\n"),
                ("web/src/a.ts", ""),
                ("web/src/b.log", ""),
                ("web/src/keep.log", ""),
                ("web/src/target/out", ""),
                ("web/gen/g.ts", ""),
                ("web/src/gen/g.ts", ""),
                ("web/local", ""),
                ("web/secret", ""),
                ("web/x.tmp", ""),
                ("web/y.tmp", ""),
                ("web/.nami/state", ""),
                ("other/local", ""),
            ],
        );
        let web = d.join("web");
        assert_eq!(files(&web, "**", false), [".gitignore", "src/a.ts", "src/gen/g.ts", "src/keep.log", "x.tmp"]);
        assert_eq!(files(&d, "other/**", false), ["other/local"]);
        assert_eq!(files(&d, "**/local", false), ["other/local"]);
        // Named, it's meant.
        assert_eq!(files(&web, "gen/**", false), ["gen/g.ts"]);
        assert_eq!(files(&web, "gen", false), ["gen/g.ts"]);
        assert_eq!(files(&web, "src/b.log", false), ["src/b.log"]);
        assert_eq!(files(&web, "src/*.log", false), ["src/keep.log"]);
        assert_eq!(files(&web, "src/*.log", true), ["src/b.log", "src/keep.log"]);
        assert_eq!(files(&web, "{src/a.ts,x.tmp,none}", false), ["src/a.ts", "x.tmp"]);
        assert!(files(&web, "none", false).is_empty() && files(&web, "none/**", false).is_empty());
        let i = Ignored::of(&web, "");
        assert!(i.has("gen/g.ts", false) && i.has("src/b.log", false) && i.has("src/target/out", false) && !i.has("src/a.ts", false));
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn links_are_not_followed() {
        let d = folder("links", &[("in/a", ""), ("out/b", ""), ("app/[id]/page", "")]);
        std::os::unix::fs::symlink("../out", d.join("in/link")).unwrap();
        assert_eq!(files(&d, "in/**", false), ["in/a", "in/link"]);
        std::os::unix::fs::symlink("/etc", d.join("in/etc")).unwrap();
        // One that's named is, as long as it stays in the folder.
        assert_eq!(files(&d, "in/link/*", false), ["in/link/b"]);
        assert_eq!(files(&d, "in/link", false), ["in/link/b"]);
        assert_eq!(files(&d, "in/etc", false), ["in/etc"]);
        assert!(files(&d, "in/etc/*", false).is_empty() && files(&d, "in/etc/passwd", false).is_empty());
        assert_eq!(files(&d, "app/[id]/page", false), ["app/[id]/page"]);
        fs::remove_dir_all(&d).unwrap();
    }
}
