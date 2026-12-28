//! Until 0.48 a name imported from nixpkgs or nami was the folder of that name in packages/, where
//! there was one. A setup applied by such a nami keeps the folder: the next `nami apply` (a
//! project: `nami run`) corrects the import to say it, once, and marks nami.lock (`by-import`).
//!
//! This module and the mark can go from the version nothing older than 0.48 is updated to directly
//! (1.0): files without the mark then read as marked ones do.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_yaml::Value;

use crate::config::{self, Diagnostic, Severity};

/// The folders a name imported from elsewhere still is, in this run.
static KEPT: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());
/// Files as they'd be corrected, read instead of what's there.
static AS_IF: Mutex<BTreeMap<PathBuf, String>> = Mutex::new(BTreeMap::new());

fn keep(dir: &Path, on: bool) {
    let mut kept = KEPT.lock().unwrap();
    if on { kept.insert(dir.to_path_buf()) } else { kept.remove(dir) };
}

pub fn kept(dir: &Path) -> bool {
    let all = KEPT.lock().unwrap();
    !all.is_empty() && dir.canonicalize().is_ok_and(|d| all.contains(&d))
}

/// A nami file's text, or what it'd be corrected to.
pub fn text_of(file: &Path) -> std::io::Result<String> {
    let as_if = AS_IF.lock().unwrap();
    match as_if.get(file).or_else(|| as_if.get(&file.canonicalize().ok().filter(|_| !as_if.is_empty())?)) {
        Some(t) => Ok(t.clone()),
        None => std::fs::read_to_string(file),
    }
}

/// Whether this run may correct the file: not in a plan or a check, nor for the reason given.
pub enum Write {
    Yes,
    Later,
    No(&'static str),
}

impl Write {
    pub fn when(later: bool, locked: bool) -> Write {
        match () {
            _ if later => Write::Later,
            _ if locked => Write::No("--locked changes no file"),
            _ if crate::agents::agent().is_some() => Write::No("an agent runs this, and the file is a person's to correct"),
            _ => Write::Yes,
        }
    }
}

#[derive(Default)]
pub struct Settled {
    pub said: Vec<Diagnostic>,
    pub corrected: bool,
}

impl Settled {
    /// A folder stays for now, its import as it was: the files aren't to be marked.
    pub fn waits(&self) -> bool {
        !self.said.is_empty() && !self.corrected
    }
}

/// All `file` says, read by itself: what reading leaves behind is for the thread that applies.
fn whole(file: &Path, project: bool) -> Option<Value> {
    let read = || {
        let (text, name, base) = (text_of(file).ok()?, file.display().to_string(), crate::cmd::files::base_of(file));
        config::quietly(|| if project { config::load_project(&text, &name, &base).map(|v| v.0) } else { config::merged(&text, &name, &base) }).ok()
    };
    std::thread::scope(|s| s.spawn(read).join().ok().flatten())
}

/// Keeps the folders that `file`, applied by the old rule, and what it lists by a path have for a
/// name imported from elsewhere, and corrects those imports where it may.
fn settle(file: &Path, project: bool, write: Write, root: &Path) -> Settled {
    let mut out = Settled::default();
    let top = file.canonicalize().unwrap_or_else(|_| file.to_path_buf());
    let mut found = Vec::new();
    for (listed, real) in crate::migrate::listed(&[file.to_path_buf()]) {
        let (Ok(text), Some(base)) = (std::fs::read_to_string(&real), real.parent()) else { continue };
        for (name, from) in config::folders_not_meant(&text, base) {
            let Ok(dir) = base.join(&from).join(&name).canonicalize() else { continue };
            keep(&dir, false);
            // (Where it makes no difference, on this computer or one of its `on` blocks', there's
            // nothing to keep.)
            // (A package's own list had only nami's from a folder beside it: its effect here says.)
            let elsewhere = crate::lang::kind(&text) != Some("package")
                && crate::lang::places_elsewhere(&text).iter().any(|(_, at, _)| matches!(at.as_slice(), [k, n, ..] if k == "packages" && config::imported_name(n.trim_start_matches("- ")) == name));
            let without = whole(file, project);
            keep(&dir, dir != base);
            if !elsewhere && whole(file, project) == without {
                keep(&dir, false);
            } else {
                found.push((listed.clone(), real.clone(), name, from, dir));
            }
        }
    }
    if found.is_empty() {
        return out;
    }
    let mut texts: BTreeMap<PathBuf, (PathBuf, String)> = BTreeMap::new();
    let corrected = found.iter().try_for_each(|(listed, real, name, from, _)| {
        let t = texts.entry(real.clone()).or_insert((listed.clone(), std::fs::read_to_string(real)?));
        t.1 = config::folders_meant(&t.1, &[(name.clone(), from.clone())])?;
        anyhow::Ok(())
    });
    // Whether it means the same is known before anything's written.
    let same = corrected.and_then(|()| {
        let was = whole(file, project);
        found.iter().for_each(|f| keep(&f.4, false));
        AS_IF.lock().unwrap().extend(texts.iter().map(|(real, t)| (real.clone(), t.1.clone())));
        let is = whole(file, project);
        AS_IF.lock().unwrap().retain(|real, _| !texts.contains_key(real));
        found.iter().for_each(|f| keep(&f.4, true));
        anyhow::ensure!(was.is_some() && was == is, "the corrected file would mean something else");
        Ok(())
    });
    let done = same.and_then(|()| match write {
        Write::Later => Ok(()),
        Write::No(why) => Err(anyhow::anyhow!("{why}")),
        Write::Yes => {
            crate::bring::rewrite(texts.into_iter().map(|(real, (listed, new))| (listed, real, new)).collect(), root)?;
            found.iter().for_each(|f| keep(&f.4, false));
            out.corrected = true;
            let path = lock_of(file, project);
            crate::lock::load(&path).and_then(|l| crate::lock::save(&path, &crate::lock::Lock { by_import: true, ..l }))
        }
    });
    for (_, real, name, from, _) in found {
        let line = config::find_line(&std::fs::read_to_string(&real).unwrap_or_default(), Some("packages"), &name);
        let (line, at) = if real == top { (line, String::new()) } else { (0, format!("{}: ", real.display())) };
        let (severity, said, hint) = match &done {
            _ if out.corrected => (Severity::Note, format!("{name} is imported from {from} now, the folder this setup has had for it"), format!("For the {name} it was imported as, change the import back: it's then taken as written")),
            Ok(()) => (Severity::Note, format!("{name} is the folder {from}/{name} in this setup: applying it corrects the import"), format!("from {from} import {name}")),
            Err(e) => (Severity::Warning, format!("{name} stays the folder {from}/{name}, as this setup has had, though its import says otherwise ({e:#})"), format!("To say so: from {from} import {name}")),
        };
        out.said.push(Diagnostic { line, column: 0, severity, message: format!("{at}packages: {said}"), hint: Some(hint) });
    }
    if let (true, Err(e)) = (out.corrected, done) {
        eprintln!("warning: nami.lock: {e:#}");
    }
    out
}

fn lock_of(file: &Path, project: bool) -> PathBuf {
    if project { crate::project::lock_for(file) } else { crate::lock::path_for(file) }
}

/// A person's or the computer's `file`, and the config repo's copy of it.
pub fn settle_setup(profiles: &crate::profile::Profiles, file: &Path, write: Write, root: &Path) -> Settled {
    let path = lock_of(file, false);
    let applied = if profiles.is_system() && crate::nami_os::here() {
        // (A namiOS system says which nami made it.)
        std::fs::read_to_string(root.join("run/current-system/nami-version")).is_ok_and(|v| crate::selfupdate::newer("0.48.0", v.trim()))
    } else {
        // (Another file in use says nothing of this one.)
        let from = |c: crate::profile::ConfigSnapshot| Path::new(&c.file).canonicalize().is_ok_and(|f| file.canonicalize().is_ok_and(|now| f == now));
        path.is_file() || profiles.current().is_ok_and(|m| m.and_then(|m| m.config).is_some_and(from))
    };
    if !applied || crate::lock::load(&path).map_or(true, |l| l.by_import) {
        return Settled::default();
    }
    let was = std::fs::read_to_string(file).unwrap_or_default();
    let out = settle(file, false, write, root);
    if out.corrected && crate::cmd::files::is_system_config(file) {
        let now = std::fs::read_to_string(file).unwrap_or_default();
        if let Some(os) = crate::nami_os::plugin() {
            os.system_file_corrected(root, &was, &now);
        }
        if let Some(repo) = crate::cmd::setup::repo_system_file().filter(|r| std::fs::read_to_string(r).is_ok_and(|t| t == was)) {
            settle(&repo, false, Write::Yes, root);
            let _ = crate::cmd::setup::repo_note_set_seen(&now);
        }
    }
    out
}

/// A project's `file`, by the nami.lock beside it.
pub fn settle_project(file: &Path, write: Write) -> Settled {
    let path = lock_of(file, true);
    if !path.is_file() || crate::lock::load(&path).map_or(true, |l| l.by_import) {
        return Settled::default();
    }
    settle(file, true, write, Path::new("/"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOCK: &str = "{\"version\": 1, \"packages\": {}}";

    /// A setup from before, in a folder of its own: packages/git and packages/web with a file each,
    /// a set and a package that import git too.
    fn setup(name: &str, top: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("nami-folder-rule-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        for p in ["git", "web"] {
            std::fs::create_dir_all(d.join("packages").join(p)).unwrap();
            std::fs::write(d.join("packages").join(p).join("package.nami"), format!("package {p} {{\n\tenvironment {{\n\t\tFOLDER_{p} \"1\"\n\t}}\n}}\n")).unwrap();
        }
        std::fs::write(d.join("work.nami"), "// Work.\nfrom nixpkgs import web\n\nsetup work {\n\tpackages {\n\t\tweb\n\t}\n}\n").unwrap();
        std::fs::write(d.join("nami.lock"), LOCK).unwrap();
        std::fs::write(d.join(top), text(top)).unwrap();
        d
    }

    fn text(top: &str) -> String {
        let kind = top.split('.').next().unwrap();
        format!("// Mine.\nfrom nixpkgs import {{\n\tgit\n\tjq\n}}\n\n{kind} x {{\n\tpackages {{\n\t\tgit  // the folder\n\t\tjq\n\t\t./work.nami\n\t}}\n}}\n")
    }

    fn says(f: &Path, project: bool) -> String {
        format!("{:?}", whole(f, project))
    }

    #[test]
    fn a_folder_in_use_is_named_by_its_import_once() {
        for top in ["system.nami", "user.nami", "project.nami"] {
            let project = top == "project.nami";
            let d = setup(&format!("once-{top}"), top);
            let f = d.join(top);
            assert!(!says(&f, project).contains("FOLDER_"), "{top}: by its import");
            let out = settle(&f, project, Write::Yes, Path::new("/"));
            assert!(out.corrected && out.said.len() == 2, "{top}: {:?}", out.said);
            assert!(out.said[0].message.starts_with("packages: git is imported from ./packages now") && out.said[0].line > 0, "{:?}", out.said);
            let now = std::fs::read_to_string(&f).unwrap();
            assert!(now.starts_with("// Mine.\n") && now.contains("from ./packages import git\n") && now.contains("git  // the folder"), "{now}");
            assert!(std::fs::read_to_string(d.join("work.nami")).unwrap().contains("from ./packages import web"), "{top}: a set it lists");
            assert_eq!(std::fs::read_to_string(d.join(format!("{top}.old"))).unwrap(), text(top));
            assert!(says(&f, project).contains("FOLDER_git") && says(&f, project).contains("FOLDER_web"), "{top}");
            assert!(crate::lock::load(&lock_of(&f, project)).unwrap().by_import);
            // Changed back, it's as written.
            std::fs::write(&f, text(top)).unwrap();
            if project {
                assert!(settle_project(&f, Write::Yes).said.is_empty());
            }
            assert!(!says(&f, project).contains("FOLDER_git"), "{top}");
            std::fs::remove_dir_all(&d).unwrap();
        }
    }

    #[test]
    fn what_may_not_be_written_keeps_the_folder() {
        let d = setup("kept", "project.nami");
        let f = d.join("project.nami");
        for (write, severity) in [(Write::Later, Severity::Note), (Write::No("--locked changes no file"), Severity::Warning)] {
            let out = settle_project(&f, write);
            assert!(!out.corrected && out.waits() && out.said.iter().all(|s| s.severity == severity), "{:?}", out.said);
            assert!(says(&f, true).contains("FOLDER_git") && says(&f, true).contains("FOLDER_web"));
            assert!(config::folder_notes(&text("project.nami"), &d).is_empty(), "said once");
        }
        // Nor one that can't be written.
        if unsafe { libc::geteuid() } != 0 {
            use std::os::unix::fs::PermissionsExt;
            let mode = |m| std::fs::set_permissions(&d, std::fs::Permissions::from_mode(m)).unwrap();
            mode(0o555);
            let out = settle_project(&f, Write::Yes);
            mode(0o755);
            assert!(!out.corrected && out.waits() && says(&f, true).contains("FOLDER_git"), "{:?}", out.said);
            assert_eq!((std::fs::read_to_string(&f).unwrap(), std::fs::read_to_string(d.join("nami.lock")).unwrap()), (text("project.nami"), LOCK.to_string()));
        }
        // Without a lock nothing was applied: the import, at once.
        settle_project(&f, Write::Later);
        for l in ["git", "web"] {
            keep(&d.join("packages").join(l).canonicalize().unwrap(), false);
        }
        std::fs::remove_file(d.join("nami.lock")).unwrap();
        assert!(settle_project(&f, Write::Yes).said.is_empty() && !says(&f, true).contains("FOLDER_"));
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// Another computer's `on` block has the folder too: corrected here for it, as nami.lock is marked
    /// for all of them.
    #[test]
    fn an_on_block_for_another_computer_keeps_it_too() {
        let d = setup("on", "project.nami");
        let f = d.join("project.nami");
        let other = if crate::index::MAC { "linux" } else { "macos" };
        std::fs::write(&f, format!("from nixpkgs import {{\n\tgit\n\tjq\n}}\n\nproject x {{\n\tpackages {{\n\t\tjq\n\t}}\n\ton {other} {{\n\t\tpackages {{\n\t\t\tgit\n\t\t}}\n\t}}\n}}\n")).unwrap();
        assert!(settle_project(&f, Write::Yes).corrected);
        let now = std::fs::read_to_string(&f).unwrap();
        assert_eq!(now, format!("from nixpkgs import {{\n\tjq\n}}\nfrom ./packages import git\n\nproject x {{\n\tpackages {{\n\t\tjq\n\t}}\n\ton {other} {{\n\t\tpackages {{\n\t\t\tgit\n\t\t}}\n\t}}\n}}\n"));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_setup_with_no_such_folder_isnt_touched() {
        let d = setup("none", "project.nami");
        std::fs::remove_dir_all(d.join("packages")).unwrap();
        let out = settle_project(&d.join("project.nami"), Write::Yes);
        assert!(out.said.is_empty() && !out.corrected && !out.waits());
        assert_eq!(std::fs::read_to_string(d.join("nami.lock")).unwrap(), LOCK);
        std::fs::remove_dir_all(&d).unwrap();
    }
}
