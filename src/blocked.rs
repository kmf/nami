//! Community packages taken off the list (packaging/community-blocked): the signed list says
//! which and why (`blocked`), so nami doesn't install one or upgrade to it, and says when a nami
//! file already has one, with the command that removes it. Nothing is removed by itself.

use crate::community::{List, without_ref};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::path::Path;
use std::sync::Mutex;

/// `what`: `eve` (all of an owner's), `eve/nami-packages` or `eve/nami-packages/packages/x`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Blocked {
    pub what: String,
    /// Only at these commits (none: at every one).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub commits: Vec<String>,
    /// Why, in a sentence.
    pub reason: String,
}

impl Blocked {
    /// Whether it's of the package or file at `path` in `repo` (`owner/name`) at `commit`.
    /// GitHub's names are the same in either case.
    pub fn is(&self, repo: &str, path: &str, commit: &str) -> bool {
        let what = self.what.trim_matches('/').to_lowercase();
        let it = format!("{repo}/{}", path.trim_matches('/')).to_lowercase();
        let named = !what.is_empty() && it.strip_prefix(&what).is_some_and(|r| r.is_empty() || r.starts_with('/'));
        named && (self.commits.is_empty() || self.commits.iter().any(|c| c.eq_ignore_ascii_case(commit)))
    }
}

/// `owner/name` of a GitHub repo's address, however it's written; none for another host.
pub fn github_repo(url: &str) -> Option<String> {
    let u = url.strip_prefix("git+").unwrap_or(url);
    let rest = match u.split_once("://") {
        Some((_, r)) => r.rsplit_once('@').map_or(r, |(_, r)| r).to_string(),
        None => u.rsplit_once('@').map_or(u, |(_, r)| r).replacen(':', "/", 1),
    };
    let (host, path) = rest.split_once('/')?;
    let host = host.split(':').next()?.to_lowercase();
    let path = path.trim_matches('/').trim_end_matches(".git");
    (["github.com", "www.github.com", "ssh.github.com"].contains(&host.as_str()) && path.split('/').count() == 2).then(|| path.to_string())
}

#[cfg(test)]
thread_local! {
    pub static FOR_TEST: RefCell<Vec<Blocked>> = const { RefCell::new(Vec::new()) };
}

/// The list's `blocked`, read once a run: none when there's no list here. `quiet`: only what was
/// read already, never the network.
fn all(quiet: bool) -> Vec<Blocked> {
    #[cfg(test)]
    {
        let _ = quiet;
        FOR_TEST.with(|b| b.borrow().clone())
    }
    #[cfg(not(test))]
    {
        let mut read = READ.lock().unwrap();
        if read.is_none() && !quiet {
            let root = std::path::PathBuf::from(std::env::var_os("NAMI_ROOT").unwrap_or_else(|| "/".into()));
            let list = crate::store::Store::open_to_look(&root).ok().and_then(|s| crate::community::load(&s));
            *read = Some(list.map(|l| l.blocked).unwrap_or_default());
        }
        read.clone().unwrap_or_default()
    }
}

#[cfg_attr(test, allow(dead_code))]
static READ: Mutex<Option<Vec<Blocked>>> = Mutex::new(None);

/// Reads the list again now, not the one kept a day (`nami update`).
pub fn refresh(store: &crate::store::Store) {
    let list = crate::community::load_new(store);
    *READ.lock().unwrap() = Some(list.map(|l| l.blocked).unwrap_or_default());
}

/// Why the package or file at `path` of the repo at `url` is blocked at `commit`, if it is.
pub fn why(url: &str, path: &str, commit: &str, quiet: bool) -> Option<String> {
    let repo = github_repo(url)?;
    all(quiet).into_iter().find(|b| b.is(&repo, path, commit)).map(|b| b.reason)
}

/// Whether anything of the repo at `url` is blocked by itself: its packages are looked at one by one.
pub fn any_in(url: &str, quiet: bool) -> bool {
    let Some(repo) = github_repo(url).map(|r| format!("{}/", r.to_lowercase())) else { return false };
    all(quiet).iter().any(|b| b.what.to_lowercase().starts_with(&repo))
}

/// The reason, as a sentence after a colon: `it steals keys`, without its stop.
fn because(reason: &str) -> String {
    let r = reason.trim().trim_end_matches('.');
    if r.is_empty() { String::new() } else { format!(": {r}") }
}

/// `<address> is blocked at commit 1234567 by the community list: <reason>`.
pub fn message(address: &str, commit: &str, reason: &str) -> String {
    format!("{address} is blocked at commit {} by the community list{}", &commit[..commit.len().min(7)], because(reason))
}

/// Not installed or upgraded to.
pub fn refusal(message: &str) -> anyhow::Error {
    crate::errors::coded_hint(
        crate::errors::Code::Denied,
        format!("{message}; nothing was changed"),
        "nami doesn't install it or upgrade to it. If a nami file lists it, take it out: `nami remove <package>`, with --system for system.nami.",
    )
}

/// One a nami file already has.
#[derive(Debug, Clone, PartialEq)]
pub struct Has {
    pub address: String,
    pub commit: String,
    pub reason: String,
    /// What brings it: the entry in a nami file (itself, or one that lists it).
    pub by: String,
}

thread_local! {
    static HAS: RefCell<Vec<Has>> = const { RefCell::new(Vec::new()) };
    static READING: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// The top file's package from a repo that's being read: what it lists, it brings.
pub fn reading(entry: Option<&str>) {
    READING.with(|r| *r.borrow_mut() = entry.map(String::from));
}

pub fn note(mut h: Has) {
    if let Some(top) = READING.with(|r| r.borrow().clone()) {
        h.by = top;
    }
    HAS.with(|has| {
        let mut has = has.borrow_mut();
        if !has.contains(&h) {
            has.push(h);
        }
    });
}

/// Those found as files were read since the last time this was asked.
pub fn found() -> Vec<Has> {
    HAS.with(|h| std::mem::take(&mut *h.borrow_mut()))
}

impl Has {
    /// What's wrong, and the command that removes it (none: its entry is in another file than
    /// `text`, the one looked at).
    pub fn said(&self, text: &str, file: &str, system: bool) -> (String, Option<String>) {
        let brought = if without_ref(&self.by) == self.address { String::new() } else { format!(" ({} brings it)", self.by) };
        let what = format!("{}{brought}", message(&self.address, &self.commit, &self.reason));
        let listed = crate::config::listed_packages(text).iter().any(|(n, _)| *n == self.by);
        let fix = listed.then(|| format!("nami remove {}{}", if system { "--system " } else { "" }, self.by));
        let then = match &fix {
            Some(c) => format!("It stays installed until you remove it: {c}"),
            None => format!("It stays installed until you take it out of the file {file} includes that lists it, and apply"),
        };
        (format!("{what}. {then}"), fix)
    }
}

/// The list read, if it isn't yet, for [`in_file`].
pub fn ready() {
    all(false);
}

/// What `file` has that's blocked, read from what's here: its pins and files, no network.
pub fn in_file(file: &Path, system: bool) -> Result<Vec<(String, Option<String>)>> {
    let text = std::fs::read_to_string(file)?;
    let base = file.canonicalize().unwrap_or_else(|_| file.to_path_buf()).parent().map(Path::to_path_buf).unwrap_or_default();
    let name = file.display().to_string();
    let mode = crate::layers::mode();
    found();
    crate::layers::set_mode(crate::layers::Mode::Offline);
    let read = crate::config::load_text(&text, &name, &base);
    crate::layers::set_mode(mode);
    // (One that doesn't read has said so to its own commands; what was found before that counts.)
    drop(read);
    Ok(found().iter().map(|h| h.said(&text, &name, system)).collect())
}

/// The list without what it blocks, however it came to have both.
pub fn leave_out(list: &mut List) {
    let blocked = std::mem::take(&mut list.blocked);
    list.recipes.retain(|r| !blocked.iter().any(|b| b.is(&r.repo, &r.path, &r.commit)));
    list.blocked = blocked;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_block_is_of() {
        let b = |what: &str, commits: &[&str]| Blocked { what: what.into(), commits: commits.iter().map(|c| c.to_string()).collect(), reason: String::new() };
        for (w, yes) in [("eve", true), ("Eve/P", true), ("eve/p/packages/x", true), ("ev", false), ("eve/p/packages/xy", false), ("eve/pp", false), ("", false), ("/", false)] {
            assert_eq!(b(w, &[]).is("eve/p", "packages/x", "abc"), yes, "{w}");
        }
        assert!(b("eve/p", &["ABC"]).is("eve/p", "packages/x", "abc") && !b("eve/p", &["abc"]).is("eve/p", "packages/x", "abd"));
        for u in ["https://github.com/eve/p.git", "git+https://GitHub.com/eve/p", "ssh://git@github.com/eve/p.git", "git@github.com:eve/p.git", "https://t:x@github.com/eve/p/"] {
            assert_eq!(github_repo(u).as_deref(), Some("eve/p"), "{u}");
        }
        assert_eq!(github_repo("https://gitlab.com/eve/p"), None);
        let mut l = List { blocked: vec![b("eve/p/packages/x", &[])], ..Default::default() };
        for p in ["packages/x", "packages/y"] {
            l.recipes.push(crate::community::Recipe { repo: "eve/p".into(), path: p.into(), ..Default::default() });
        }
        leave_out(&mut l);
        assert_eq!((l.recipes.len(), l.blocked.len()), (1, 1));
    }

    #[test]
    fn one_a_file_has_is_said_with_the_command_that_removes_it() {
        let h = Has { address: "github:eve/p/packages/x".into(), commit: "a".repeat(40), reason: "It sends your keys to its author.".into(), by: "github:eve/p/packages/x".into() };
        let (said, fix) = h.said("packages: [\"github:eve/p/packages/x\"]\n", "system.nami", true);
        assert_eq!(fix.as_deref(), Some("nami remove --system github:eve/p/packages/x"));
        assert_eq!(said, "github:eve/p/packages/x is blocked at commit aaaaaaa by the community list: It sends your keys to its author. It stays installed until you remove it: nami remove --system github:eve/p/packages/x");
        let h = Has { by: "github:bob/p/packages/y".into(), ..h };
        let (said, fix) = h.said("packages: [\"github:bob/p/packages/y\"]\n", "user.nami", false);
        assert!(said.contains("(github:bob/p/packages/y brings it)"), "{said}");
        assert_eq!(fix.as_deref(), Some("nami remove github:bob/p/packages/y"));
        assert_eq!(h.said("packages: [./mine.nami]\n", "user.nami", false).1, None);
    }
}
