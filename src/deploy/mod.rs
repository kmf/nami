//! `nami deploy`: a config repo's servers, each applied over SSH from this computer.
//!
//! A server is a folder at the top of the repo with a system.nami; its address is the folder's
//! name, as the person's ~/.ssh/config resolves it. Nothing runs on a server but nami, which has
//! a hidden command for this, `nami deploy-server <op>` ([`server`]).
//!
//! 1. [`repo`] reads a commit, never the working tree: which folders are servers, and for each the
//!    files its system.nami needs (its folder, the sets and package folders it lists, and pinned
//!    remote sets at their commits). They're sent as one NAR, named by its hash.
//! 2. [`ssh`] runs the computer's own ssh, one connection a server, and never asks anything.
//! 3. Each server plans what it was sent against its own state, with the packages its nami.lock
//!    names ([`server::plan`]). What a nami.lock lacks is resolved on a server and written here,
//!    in the person's checkout, to be committed ([`locks`]).
//! 4. [`rollout`] applies each plan by its hash, one server first, then a few at a time. A server
//!    makes the change in a process of its own, and goes back unless this computer reaches it
//!    again over a new connection in time ([`server::run`]).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

pub mod locks;
pub mod repo;
pub mod rollout;
pub mod server;
pub mod ssh;
pub mod wire;

/// What was deployed: kept with the change (crate::agents::By) and in the server's record.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Origin {
    /// The repo's address (its `origin`, without a password), or its folder's name.
    pub repo: String,
    pub commit: String,
    /// The repo had uncommitted changes, and they were deployed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dirty: bool,
    /// The server's folder in the repo.
    pub server: String,
    /// The files sent, by their NAR's hash.
    pub tree: String,
}

impl Origin {
    /// `nami-config at 1a2b3c4d5e6f`.
    pub fn words(&self) -> String {
        let name = self.repo.trim_end_matches('/').rsplit(['/', ':']).next().unwrap_or(&self.repo);
        format!("{} at {}", clean(name.trim_end_matches(".git")), commit_words(&self.commit, self.dirty))
    }
}

pub fn commit_words(commit: &str, dirty: bool) -> String {
    let short: String = clean(commit).chars().take(12).collect();
    if dirty { format!("{short} with uncommitted changes") } else { short }
}

/// Text from a server or a repo, made safe to print: no control characters (an escape sequence
/// could rewrite the terminal) nor those that reorder a line.
pub fn clean(s: &str) -> String {
    s.chars()
        .filter_map(|c| match c {
            '\t' => Some(' '),
            '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => None,
            c if c.is_control() => None,
            c => Some(c),
        })
        .collect()
}

/// [`clean`], for every text in a JSON value a server sent; its lines are kept.
pub fn clean_value(v: &mut serde_json::Value) {
    match v {
        serde_json::Value::String(s) => {
            if s.chars().any(|c| c.is_control() || !c.is_ascii()) {
                *s = s.split('\n').map(clean).collect::<Vec<_>>().join("\n");
            }
        }
        serde_json::Value::Array(l) => l.iter_mut().for_each(clean_value),
        serde_json::Value::Object(m) => m.values_mut().for_each(clean_value),
        _ => {}
    }
}

/// Whether a folder's name can be an ssh host: letters, digits, `.`, `_` and `-`, and never first a
/// `-`, which ssh would read as an option.
pub fn host_ok(name: &str) -> bool {
    name.len() <= 253 && name.starts_with(|c: char| c.is_ascii_alphanumeric()) && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// A path in a repo or a NAR, relative and plain: no part that leads elsewhere, no `.git`, and no
/// character that would change a terminal.
pub fn path_ok(rel: &str) -> bool {
    !rel.is_empty() && rel.len() <= 4096 && !rel.contains(|c: char| c.is_control()) && rel.split('/').all(|p| !p.is_empty() && p != "." && p != ".." && !p.eq_ignore_ascii_case(".git"))
}

/// Whether the link at `rel` pointing to `target` stays in the folder `rel` is relative to.
pub fn link_ok(rel: &str, target: &str) -> bool {
    if target.is_empty() || target.starts_with('/') || target.contains(|c: char| c.is_control()) {
        return false;
    }
    let mut depth = rel.split('/').count() as i64 - 1;
    for part in target.split('/') {
        match part {
            "" | "." => {}
            ".." => depth -= 1,
            p if p.eq_ignore_ascii_case(".git") => return false,
            _ => depth += 1,
        }
        if depth < 0 {
            return false;
        }
    }
    true
}

// ---------- On a server, while a deploy is planned or applied ----------

/// Sent files being planned where they were unpacked: `from`, and the place they'd have as the
/// computer's, `to`.
struct Staged {
    from: PathBuf,
    to: PathBuf,
}

static ACTIVE: AtomicBool = AtomicBool::new(false);
static STAGED: Mutex<Option<Staged>> = Mutex::new(None);
static ORIGIN: Mutex<Option<Origin>> = Mutex::new(None);
static NAME: Mutex<Option<String>> = Mutex::new(None);

/// Whether this nami is planning or applying a deploy: packages are then nami.lock's alone.
pub fn active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

pub fn origin() -> Option<Origin> {
    ORIGIN.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// The server's name in the repo, while it's being deployed to.
pub fn known_as() -> Option<String> {
    NAME.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// A path among sent files, as it is once they're the computer's: a plan and its units are the
/// same wherever the files were unpacked.
pub fn seen_as(p: &Path) -> PathBuf {
    match STAGED.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        Some(s) => p.strip_prefix(&s.from).map(|rel| s.to.join(rel)).unwrap_or_else(|_| p.to_path_buf()),
        None => p.to_path_buf(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_that_ssh_would_read_as_an_option_is_no_server() {
        for ok in ["web1", "db1.example.org", "web_1", "10.0.0.5", "a-b"] {
            assert!(host_ok(ok), "{ok}");
        }
        for bad in ["", "-oProxyCommand=touch x", "-v", ".git", "_x", "web1 -oProxyCommand=x", "web1;id", "$(id)", "a/b", "ada@web1", "web\u{1b}[2J", "wéb", "[::1]", "web1\n"] {
            assert!(!host_ok(bad), "{bad:?}");
        }
        assert!(!host_ok(&"a".repeat(254)));
    }

    #[test]
    fn paths_stay_where_they_are_put() {
        for ok in ["web1/system.nami", "shared/a b/ü.conf", "x/..y/.gitignore"] {
            assert!(path_ok(ok), "{ok}");
        }
        for bad in ["", "/etc/passwd", "a/../b", "..", "a//b", "a/", "./a", ".git/config", "x/.GIT/hooks/post-checkout", "a\nb", "a\u{1b}[31m"] {
            assert!(!path_ok(bad), "{bad:?}");
        }
        assert!(link_ok("web1/x", "../shared/x") && link_ok("a", "b/../c") && link_ok("a/b/c", "../../x"));
        for (at, to) in [("a", "/etc/shadow"), ("a", "../x"), ("web1/x", "../../x"), ("a/b", "../c/../../x"), ("a", ""), ("a", ".git/config")] {
            assert!(!link_ok(at, to), "{at} -> {to}");
        }
    }

    #[test]
    fn a_servers_words_cannot_move_the_cursor() {
        assert_eq!(clean("ok\u{1b}[2J\u{1b}]0;x\u{7} \u{202e}evil\u{9b}31m\r\n"), "ok[2J]0;x evil31m");
        let mut v = serde_json::json!({ "a": ["x\u{1b}[1m\ny"], "n": 1 });
        clean_value(&mut v);
        assert_eq!(v, serde_json::json!({ "a": ["x[1m\ny"], "n": 1 }));
    }

    #[test]
    fn a_deploy_says_its_repo_and_commit() {
        let o = Origin { repo: "git@github.com:ada/nami-config.git".into(), commit: "1a2b3c4d5e6f708192a3b4c5d6e7f8091a2b3c4d".into(), dirty: false, server: "web1".into(), tree: String::new() };
        assert_eq!(o.words(), "nami-config at 1a2b3c4d5e6f");
        assert_eq!(Origin { repo: "/srv/conf".into(), dirty: true, ..o }.words(), "conf at 1a2b3c4d5e6f with uncommitted changes");
    }
}
