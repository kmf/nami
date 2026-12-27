//! Whether a task of a project is up to date: `nami run build` with nothing changed since it last
//! succeeded has nothing to do. Only a task with `inputs` can be. What it's judged by is one
//! SHA-256 (its key) over its command, the arguments, the project's variables and tools, the
//! content of its inputs and what its dependencies came to; what's kept is the key of the last run
//! that succeeded, in the person's cache, never in the project's folder.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};

use crate::globs;
use crate::project::Task;

/// Part of every key: a nami that judges differently starts anew.
const FORMAT: &str = "nami task 1";

/// What `inputs` or `outputs` can't have, and why.
pub fn wrong(pattern: &str) -> Option<String> {
    let why = if pattern.trim().is_empty() {
        "is empty"
    } else if pattern.starts_with('!') {
        "starts with `!`: leaving files out isn't supported; list what the task reads"
    } else if pattern.starts_with(['/', '~']) || pattern.split('/').any(|p| p == "..") {
        "isn't in the project's folder: a path is from there, like src/**"
    } else {
        return None;
    };
    Some(format!("{pattern:?} {why}"))
}

/// A task about to run, and where.
pub struct Run<'a> {
    /// The project's folder, and the one `nami run` was started in.
    pub dir: &'a Path,
    pub cwd: &'a Path,
    pub name: &'a str,
    pub task: &'a Task,
    pub args: &'a [String],
    /// The variables the project sets, and the store paths of its tools.
    pub env: &'a [(String, String)],
    pub tools: &'a [String],
    /// What each task it depends on came to ([`Looked::result`]); None: nothing says.
    pub depends: &'a [Option<String>],
}

pub struct Looked {
    /// None: the task always runs.
    pub key: Option<String>,
    pub up_to_date: bool,
    /// Patterns of `inputs` that no file matches.
    pub empty: Vec<String>,
}

fn hex(h: Sha256) -> String {
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// Each with its length in front, so no two lists of parts are the same bytes.
fn put(h: &mut Sha256, part: &[u8]) {
    h.update((part.len() as u64).to_le_bytes());
    h.update(part);
}

/// The person's cache of one project's tasks.
fn cache(dir: &Path) -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).or_else(|| std::env::var_os("HOME").filter(|h| !h.is_empty()).map(|h| PathBuf::from(h).join(".cache")))?;
    Some(base.join("nami/tasks").join(crate::project::key(dir)))
}

fn place(dir: &Path, task: &str, what: &str) -> Option<PathBuf> {
    let mut h = Sha256::new();
    h.update(task);
    Some(cache(dir)?.join(format!("{}.{what}", &hex(h)[..20])))
}

pub fn look(run: &Run) -> Looked {
    let mut out = Looked { key: None, up_to_date: false, empty: Vec::new() };
    let Some(command) = run.task.run.as_ref().filter(|_| !run.task.inputs.is_empty()) else { return out };
    // Its own outputs aren't its inputs, where a glob has both.
    let made: BTreeSet<String> = run.task.outputs.iter().flat_map(|p| globs::files(run.dir, p, true)).collect();
    let mut files = BTreeSet::new();
    for p in &run.task.inputs {
        let matched = globs::files(run.dir, p, false);
        if matched.is_empty() {
            out.empty.push(p.clone());
        }
        files.extend(matched.into_iter().filter(|f| f == p || !made.contains(f)));
    }
    // (With no file at all, a mistake in the patterns would leave it up to date for good.)
    if files.is_empty() {
        return out;
    }
    let Some(depends) = run.depends.iter().cloned().collect::<Option<Vec<String>>>() else { return out };
    let Some(contents) = hashes(run.dir, &files, place(run.dir, run.name, "files")) else { return out };
    let mut h = Sha256::new();
    put(&mut h, FORMAT.as_bytes());
    put(&mut h, command.as_bytes());
    // (A command can name a variable of the shell it's started from.)
    let shell: Vec<(String, String)> = named(command).into_iter().filter_map(|n| std::env::var(&n).ok().map(|v| (n, v))).collect();
    let cwd = run.cwd.strip_prefix(run.dir).unwrap_or(run.cwd).to_string_lossy().into_owned();
    let env = |l: &[(String, String)]| l.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>();
    for list in [vec![cwd], run.args.to_vec(), env(run.env), env(&shell), run.tools.to_vec(), run.task.outputs.clone(), run.task.inputs.clone(), depends] {
        h.update((list.len() as u64).to_le_bytes());
        list.iter().for_each(|x| put(&mut h, x.as_bytes()));
    }
    for (f, content) in &contents {
        put(&mut h, f.as_bytes());
        put(&mut h, content.as_bytes());
    }
    let key = hex(h);
    let kept = place(run.dir, run.name, "key").and_then(|p| fs::read_to_string(p).ok());
    out.up_to_date = kept.is_some_and(|k| k.trim() == key) && missing(run.dir, run.task).is_none();
    out.key = Some(key);
    out
}

/// The variables a command names, but for those that differ from shell to shell.
fn named(command: &str) -> BTreeSet<String> {
    const EACH: [&str; 8] = ["PATH", "PWD", "OLDPWD", "SHLVL", "XDG_DATA_DIRS", "MANPATH", "NAMI_PROJECT", "TERM"];
    command
        .split('$')
        .skip(1)
        .map(|s| s.strip_prefix('{').unwrap_or(s))
        .map(|s| s[..s.find(|c: char| !c.is_ascii_alphanumeric() && c != '_').unwrap_or(s.len())].to_string())
        .filter(|n| crate::up::valid_var(n) && !EACH.contains(&n.as_str()))
        .collect()
}

/// The first of a task's outputs that isn't there.
pub fn missing<'a>(dir: &Path, task: &'a Task) -> Option<&'a String> {
    // (An empty folder it made is there too.)
    task.outputs.iter().find(|p| !dir.join(p.as_str()).exists() && globs::files(dir, p, true).is_empty())
}

/// Before a task runs: until it succeeds, what it did before says nothing about its outputs.
pub fn forget(dir: &Path, task: &str) {
    if let Some(p) = place(dir, task, "key") {
        let _ = fs::remove_file(p);
    }
}

/// It succeeded with what `key` stands for.
pub fn keep(dir: &Path, task: &str, key: &str) -> anyhow::Result<()> {
    let Some(p) = place(dir, task, "key") else { return Ok(()) };
    fs::create_dir_all(p.parent().unwrap_or(dir))?;
    crate::store::write_atomic(&p, key.as_bytes())
}

/// What a task came to, for the ones that depend on it: its key; without one, the content of its
/// outputs; of one that only depends on others, theirs. None: it runs each time, and what it did
/// isn't said, so what depends on it runs too.
pub fn result(dir: &Path, name: &str, task: &Task, key: Option<&String>, depends: &[Option<String>]) -> Option<String> {
    if let Some(k) = key {
        return Some(k.clone());
    }
    let mut h = Sha256::new();
    if task.run.is_none() {
        depends.iter().cloned().collect::<Option<Vec<String>>>()?.iter().for_each(|d| put(&mut h, d.as_bytes()));
        return Some(hex(h));
    }
    if task.outputs.is_empty() || missing(dir, task).is_some() {
        return None;
    }
    let files = task.outputs.iter().flat_map(|p| globs::files(dir, p, true)).collect();
    for (f, content) in hashes(dir, &files, place(dir, name, "outputs"))? {
        put(&mut h, f.as_bytes());
        put(&mut h, content.as_bytes());
    }
    Some(hex(h))
}

/// Whether a task's result can say that nothing changed (see [`result`]), for `nami check`.
pub fn says(tasks: &BTreeMap<String, Task>, name: &str) -> bool {
    tasks.get(name).is_none_or(|t| match t.run {
        Some(_) => !t.outputs.is_empty() || !t.inputs.is_empty() && t.depends.iter().all(|d| says(tasks, d)),
        None => t.depends.iter().all(|d| says(tasks, d)),
    })
}

/// A file as it was when it was read: unchanged, it isn't read again.
#[derive(Clone, PartialEq, Debug)]
struct Stamp {
    modified: i128,
    changed: i128,
    size: u64,
    inode: u64,
}

fn stamp(m: &fs::Metadata) -> Stamp {
    let ns = |s: i64, n: i64| i128::from(s) * 1_000_000_000 + i128::from(n);
    Stamp { modified: ns(m.mtime(), m.mtime_nsec()), changed: ns(m.ctime(), m.ctime_nsec()), size: m.size(), inode: m.ino() }
}

/// The content of each file, as a hash: from the last time where the file is the same by its times,
/// size and inode. None: one of them can't be read.
fn hashes(dir: &Path, files: &BTreeSet<String>, kept_at: Option<PathBuf>) -> Option<BTreeMap<String, String>> {
    /// A file written this shortly before it was read can be written again without its times
    /// changing (clocks tick in steps): it's read again next time.
    const SETTLED: i128 = 2_000_000_000;
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos() as i128);
    let had = kept_at.as_ref().and_then(|p| fs::read_to_string(p).ok()).unwrap_or_default();
    let kept = read_kept(&had);
    let root = dir.canonicalize().ok()?;
    let list: Vec<&String> = files.iter().collect();
    let threads = std::thread::available_parallelism().map_or(1, usize::from).min(16).min(list.len() / 64 + 1);
    let chunk = list.len().div_ceil(threads).max(1);
    let done: Vec<Option<Vec<(String, String, Option<Stamp>)>>> = std::thread::scope(|s| {
        let work: Vec<_> = list
            .chunks(chunk)
            .map(|part| {
                let (kept, root) = (&kept, &root);
                s.spawn(move || {
                    part.iter()
                        .map(|f| {
                            let path = dir.join(f.as_str());
                            let m = fs::symlink_metadata(&path).ok()?;
                            if m.is_symlink() {
                                return Some((f.to_string(), link(&path, root)?, None));
                            }
                            let is = stamp(&m);
                            let run = if m.mode() & 0o111 != 0 { "x" } else { "-" };
                            let old = kept.get(f.as_str()).filter(|(s, h)| *s == is && h.starts_with(run));
                            let hash = match old {
                                Some((_, h)) => h.to_string(),
                                None => format!("{run}{}", content(&path, &m)?),
                            };
                            Some((f.to_string(), hash, Some(is).filter(|s| s.modified.max(s.changed) + SETTLED < now)))
                        })
                        .collect()
                })
            })
            .collect();
        work.into_iter().map(|w| w.join().ok().flatten()).collect()
    });
    let done: Vec<(String, String, Option<Stamp>)> = done.into_iter().collect::<Option<Vec<_>>>()?.into_iter().flatten().collect();
    if let Some(p) = kept_at {
        let same = done.len() == kept.len() && done.iter().all(|(f, h, s)| kept.get(f.as_str()).is_some_and(|(k, had)| Some(k) == s.as_ref() && had == h));
        if !same {
            // (Without it the next look reads them all again: only slower.)
            let _ = fs::create_dir_all(p.parent().unwrap_or(dir)).map_err(anyhow::Error::from).and_then(|()| crate::store::write_atomic(&p, write_kept(&done).as_bytes()));
        }
    }
    Some(done.into_iter().map(|(f, h, _)| (f, h)).collect())
}

fn content(path: &Path, m: &fs::Metadata) -> Option<String> {
    // (A socket or a pipe has none, and reading one could wait for good.)
    if !m.is_file() {
        return Some("special".into());
    }
    let mut h = Sha256::new();
    let mut f = fs::File::open(path).ok()?;
    std::io::copy(&mut f, &mut Into(&mut h)).ok()?;
    Some(hex(h))
}

struct Into<'a>(&'a mut Sha256);

impl std::io::Write for Into<'_> {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.update(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// A link is where it points, and the content of a file of the project there.
fn link(path: &Path, root: &Path) -> Option<String> {
    let to = fs::read_link(path).ok()?;
    let mut h = Sha256::new();
    put(&mut h, to.as_os_str().as_encoded_bytes());
    if let Ok(real) = path.canonicalize()
        && real.starts_with(root)
        && let Ok(m) = fs::metadata(&real)
        && m.is_file() {
            put(&mut h, content(&real, &m)?.as_bytes());
        }
    Some(format!("l{}", hex(h)))
}

fn read_kept(text: &str) -> BTreeMap<&str, (Stamp, &str)> {
    text.lines()
        .filter_map(|l| {
            let mut p = l.splitn(6, ' ');
            let (hash, modified, changed, size, inode) = (p.next()?, p.next()?, p.next()?, p.next()?, p.next()?);
            Some((p.next()?, (Stamp { modified: modified.parse().ok()?, changed: changed.parse().ok()?, size: size.parse().ok()?, inode: inode.parse().ok()? }, hash)))
        })
        .collect()
}

fn write_kept(files: &[(String, String, Option<Stamp>)]) -> String {
    let mut out = String::new();
    for (f, hash, s) in files.iter().filter(|(f, _, _)| !f.contains(['\n', '\r'])) {
        if let Some(s) = s {
            out += &format!("{hash} {} {} {} {} {f}\n", s.modified, s.changed, s.size, s.inode);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Project {
        dir: PathBuf,
        cache: PathBuf,
    }

    impl Project {
        fn new(name: &str) -> Project {
            let d = std::env::temp_dir().join(format!("nami-uptodate-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&d);
            fs::create_dir_all(d.join("p/src")).unwrap();
            fs::write(d.join("p/src/a"), "1").unwrap();
            fs::write(d.join("p/src/b"), "1").unwrap();
            Project { dir: d.join("p").canonicalize().unwrap(), cache: d }
        }
        fn hash(&self, f: &[&str]) -> Option<BTreeMap<String, String>> {
            hashes(&self.dir, &f.iter().map(|s| s.to_string()).collect(), Some(self.cache.join("files")))
        }
    }

    impl Drop for Project {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.cache);
        }
    }

    #[test]
    fn what_a_path_can_be() {
        for ok in ["src/**", "Cargo.lock", "a..b", "*.{ts,tsx}"] {
            assert!(wrong(ok).is_none(), "{ok}");
        }
        for no in ["", "/etc/passwd", "~/x", "../x", "a/../../b", "!x"] {
            assert!(wrong(no).is_some(), "{no}");
        }
    }

    #[test]
    fn the_content_is_what_counts() {
        let p = Project::new("content");
        let first = p.hash(&["src/a", "src/b"]).unwrap();
        assert_eq!(first["src/a"], first["src/b"]);
        // Touched, and written again the same: the same.
        fs::write(p.dir.join("src/a"), "1").unwrap();
        assert_eq!(p.hash(&["src/a", "src/b"]).unwrap(), first);
        // As long, in the same moment: another.
        fs::write(p.dir.join("src/a"), "2").unwrap();
        assert_ne!(p.hash(&["src/a", "src/b"]).unwrap()["src/a"], first["src/a"]);
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(p.dir.join("src/b"), fs::Permissions::from_mode(0o755)).unwrap();
        assert_ne!(p.hash(&["src/b"]).unwrap()["src/b"], first["src/b"]);
        assert!(p.hash(&["src/gone"]).is_none());
    }

    #[test]
    fn an_old_file_is_not_read_again() {
        let p = Project::new("stamp");
        let is = |f: &str| stamp(&fs::symlink_metadata(p.dir.join(f)).unwrap());
        // (What's kept says another hash than the content: it's used, so the file wasn't read.)
        let kept = |s: Stamp| fs::write(p.cache.join("files"), write_kept(&[("src/a".into(), "-kept".into(), Some(s))])).unwrap();
        kept(is("src/a"));
        assert_eq!(p.hash(&["src/a"]).unwrap()["src/a"], "-kept");
        // One written just now isn't kept: it could be again, within the same tick of the clock.
        assert_eq!(read_kept(&fs::read_to_string(p.cache.join("files")).unwrap()).len(), 0);
        for s in [Stamp { inode: 0, ..is("src/a") }, Stamp { changed: 0, ..is("src/a") }, Stamp { size: 7, ..is("src/a") }] {
            kept(s);
            assert_ne!(p.hash(&["src/a"]).unwrap()["src/a"], "-kept");
        }
    }

    #[test]
    fn a_link_is_where_it_points() {
        let p = Project::new("links");
        let to = |t: &str| {
            let _ = fs::remove_file(p.dir.join("l"));
            std::os::unix::fs::symlink(t, p.dir.join("l")).unwrap();
            p.hash(&["l"]).unwrap()["l"].clone()
        };
        let (a, b) = (to("src/a"), to("src/b"));
        assert_ne!(a, b);
        fs::write(p.dir.join("src/b"), "new").unwrap();
        assert_ne!(p.hash(&["l"]).unwrap()["l"], b);
        // Outside the project, and to nothing: only where it points.
        fs::write(p.cache.join("out"), "1").unwrap();
        let out = to("../out");
        fs::write(p.cache.join("out"), "2").unwrap();
        assert_eq!(p.hash(&["l"]).unwrap()["l"], out);
        to("nowhere");
    }

    #[test]
    fn variables_a_command_names() {
        assert_eq!(named("a $FOO ${BAR}x $1 $$ $(date) ${X:-1} $PATH").into_iter().collect::<Vec<_>>(), ["BAR", "FOO", "X"]);
    }

    #[test]
    fn whose_result_says_something() {
        let t = |run: bool, depends: &[&str], inputs: bool, outputs: bool| Task {
            run: run.then(|| "x".to_string()),
            depends: depends.iter().map(|d| d.to_string()).collect(),
            inputs: inputs.then(|| "a".to_string()).into_iter().collect(),
            outputs: outputs.then(|| "b".to_string()).into_iter().collect(),
            ..Task::default()
        };
        let tasks = BTreeMap::from([("always", t(true, &[], false, false)), ("made", t(true, &["always"], false, true)), ("in", t(true, &[], true, false)), ("after", t(true, &["always"], true, false)), ("group", t(false, &["in", "made"], false, false)), ("bad", t(false, &["in", "always"], false, false))].map(|(k, v)| (k.to_string(), v)));
        for (n, says_so) in [("always", false), ("made", true), ("in", true), ("after", false), ("group", true), ("bad", false)] {
            assert_eq!(says(&tasks, n), says_so, "{n}");
        }
    }
}
