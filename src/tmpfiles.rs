//! The folders a managed `/etc/tmpfiles.d` file declares (`d` and `D` lines). systemd-tmpfiles
//! makes them when the file changes and at boot; an apply also puts back one that was removed, or
//! whose owner, group or permissions were changed.
//!
//! Only what's sure is compared. A line with a specifier, a quote or an escape is left to
//! systemd-tmpfiles, as is a folder another line of the file also sets.

use std::collections::BTreeSet;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use crate::etc::EtcState;

#[derive(Debug, PartialEq)]
struct Folder {
    path: String,
    mode: Option<u32>,
    uid: Option<u32>,
    gid: Option<u32>,
}

/// A folder that isn't as its line says, and the file with the line.
#[derive(Debug, PartialEq)]
pub struct Off {
    pub folder: String,
    pub conf: String,
    pub missing: bool,
}

impl Off {
    pub fn describe(&self) -> String {
        format!("{} {} (a folder in {})", if self.missing { "create" } else { "update" }, self.folder, self.conf)
    }
}

/// The folders to put back, on the real system only: systemd-tmpfiles runs nowhere else.
pub fn off(root: &Path, state: Option<&EtcState>) -> Vec<Off> {
    if root != Path::new("/") || crate::index::MAC || !Path::new("/run/systemd/system").is_dir() {
        return Vec::new();
    }
    off_in(root, state)
}

fn off_in(root: &Path, state: Option<&EtcState>) -> Vec<Off> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for f in state.into_iter().flat_map(|s| &s.files).filter(|f| f.path.starts_with("/etc/tmpfiles.d/") && f.path.ends_with(".conf")) {
        let at = root.join(f.path.trim_start_matches('/'));
        // One that isn't as declared is written, and then applied whole.
        if crate::etc::hash(&at).as_ref() != Some(&f.hash) {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&at) else { continue };
        for folder in folders(&text) {
            // As systemd-tmpfiles does: the first file with a path has the say.
            if !seen.insert(folder.path.clone()) {
                continue;
            }
            let missing = match root.join(folder.path.trim_start_matches('/')).symlink_metadata() {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
                Ok(m) if m.is_dir() && !folder.matches(&m) => false,
                // As it should be, not ours to see, or something that isn't a folder:
                // systemd-tmpfiles leaves that alone too.
                _ => continue,
            };
            out.push(Off { folder: folder.path, conf: f.path.clone(), missing });
        }
    }
    out
}

/// Puts them back, but for those whose file is in `changed`: that file's applied whole.
pub fn put_back(off: &[Off], changed: &[String]) -> Vec<String> {
    off.iter()
        .filter(|o| !changed.contains(&o.conf))
        .map(|o| match std::process::Command::new("systemd-tmpfiles").arg("--create").arg(format!("--prefix={}", o.folder)).arg(&o.conf).output() {
            Ok(r) if r.status.success() => format!("{} {}", if o.missing { "created" } else { "restored" }, o.folder),
            Ok(r) => format!("{}: `systemd-tmpfiles --create` failed ({})", o.folder, String::from_utf8_lossy(&r.stderr).trim()),
            Err(e) => format!("{}: couldn't run systemd-tmpfiles ({e})", o.folder),
        })
        .collect()
}

impl Folder {
    fn matches(&self, m: &std::fs::Metadata) -> bool {
        self.mode.is_none_or(|mode| m.mode() & 0o7777 == mode) && self.uid.is_none_or(|u| m.uid() == u) && self.gid.is_none_or(|g| m.gid() == g)
    }
}

fn folders(text: &str) -> Vec<Folder> {
    let lines: Vec<Vec<&str>> = text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).map(|l| l.split_whitespace().collect()).collect();
    let path = |l: &[&str]| l.get(1).map(|p| p.trim_end_matches('/').to_string()).unwrap_or_default();
    lines
        .iter()
        .enumerate()
        .filter_map(|(i, l)| {
            let (kind, folder) = (l[0], path(l));
            // `!` is for the boot alone.
            let plain = matches!(kind.chars().next(), Some('d' | 'D')) && kind[1..].chars().all(|c| "-=$".contains(c));
            if !plain || !folder.starts_with('/') || l.iter().take(5).any(|w| w.contains(['%', '"', '\'', '\\'])) {
                return None;
            }
            let also_set = lines.iter().enumerate().any(|(j, o)| {
                let p = path(o);
                // z, Z and m take patterns, and set the permissions of what's there.
                i != j && (p == folder || (o[0].starts_with(['z', 'Z', 'm']) && folder.starts_with(p.split(['*', '?', '[', '%']).next().unwrap_or_default())))
            });
            if also_set {
                return None;
            }
            // `-` or nothing: not set. `:` is for a new folder only, `~` is masked by what's there.
            let field = |n: usize| l.get(n).copied().filter(|v| *v != "-" && !v.starts_with([':', '~']));
            Some(Folder {
                path: folder,
                mode: field(2).and_then(|m| u32::from_str_radix(m, 8).ok()),
                uid: field(3).and_then(|u| u.parse().ok().or_else(|| crate::sys::account_by_name(u).map(|a| a.uid))),
                gid: field(4).and_then(|g| g.parse().ok().or_else(|| crate::sys::group_id(g))),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn reads_only_the_folders_it_can_be_sure_of() {
        let one = |l: &str| folders(l).pop();
        assert_eq!(one("d /srv/app 2770 0 12 -"), Some(Folder { path: "/srv/app".into(), mode: Some(0o2770), uid: Some(0), gid: Some(12) }));
        // (A Mac has no group root.)
        assert_eq!(one("D- /srv/app/ 0755 root root 10d"), Some(Folder { path: "/srv/app".into(), mode: Some(0o755), uid: Some(0), gid: if cfg!(target_os = "macos") { None } else { Some(0) } }));
        // Not set, or for a new folder only: any will do.
        for l in ["d /srv/app", "d /srv/app - - -", "d /srv/app :0755 :0 :0", "d /srv/app ~0755"] {
            assert_eq!(one(l), Some(Folder { path: "/srv/app".into(), mode: None, uid: None, gid: None }), "{l}");
        }
        for l in ["# d /srv/app", "d! /srv/app 0755", "f /srv/app 0644", "d /srv/%H 0755", "d \"/srv/my app\" 0755", "d srv 0755", "d"] {
            assert_eq!(one(l), None, "{l}");
        }
        assert!(folders("d /srv/app 0755\nz /srv/app 0700").is_empty());
        assert!(folders("d /srv/app 0755\nZ /srv/* 0700").is_empty());
        assert_eq!(folders("d /srv/app 0755\nd /srv/app/log 0700").len(), 2);
    }

    #[test]
    fn finds_folders_removed_or_changed() {
        let root = std::env::temp_dir().join(format!("nami-tmpfiles-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("etc/tmpfiles.d")).unwrap();
        let at = root.join("srv/app");
        let me = fs::metadata(&root).unwrap();
        let write = |name: &str, line: &str| fs::write(root.join("etc/tmpfiles.d").join(name), line).unwrap();
        let file = |name: &str| serde_json::json!({ "path": format!("/etc/tmpfiles.d/{name}"), "hash": crate::etc::hash(&root.join("etc/tmpfiles.d").join(name)) });
        let state = || -> EtcState { serde_json::from_value(serde_json::json!({ "path": "", "files": [file("a.conf"), file("b.conf")] })).unwrap() };
        write("a.conf", &format!("d /srv/app 2750 {} {} -\n", me.uid(), me.gid()));
        write("b.conf", "d /srv/app 0700\n");
        let off = || off_in(&root, Some(&state())).iter().map(Off::describe).collect::<Vec<_>>();
        assert_eq!(off(), ["create /srv/app (a folder in /etc/tmpfiles.d/a.conf)"]);
        fs::create_dir_all(&at).unwrap();
        fs::set_permissions(&at, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(off(), ["update /srv/app (a folder in /etc/tmpfiles.d/a.conf)"]);
        fs::set_permissions(&at, fs::Permissions::from_mode(0o2750)).unwrap();
        assert!(off().is_empty());
        write("a.conf", &format!("d /srv/app 2750 {} {} -\n", me.uid() + 1, me.gid()));
        assert_eq!(off().len(), 1);
        // The file itself was edited: it's put back first.
        let declared = state();
        write("a.conf", "d /srv/app 0700\n");
        assert!(off_in(&root, Some(&declared)).iter().all(|o| o.conf != "/etc/tmpfiles.d/a.conf"));
        // A link or a file there: systemd-tmpfiles doesn't replace it.
        fs::remove_dir(&at).unwrap();
        fs::write(&at, "").unwrap();
        assert!(off().is_empty());
        fs::remove_dir_all(&root).unwrap();
    }
}
