//! A file's `on` blocks for other computers (crate::lang::on), wherever it's read: each other kind
//! the file tells apart is read as if there, to check it and to know what it lists.

use std::cell::Cell;
use std::collections::BTreeSet;

use super::*;
use crate::lang::Facts;

thread_local! {
    static OTHER: Cell<bool> = const { Cell::new(false) };
}

/// Whether a file is being read for another computer than this one, beside its own reading:
/// nothing is fetched for it, and what only this computer can tell isn't asked.
pub fn reading_for_another() -> bool {
    OTHER.with(Cell::get)
}

/// Whether files are read for another kind of computer (or another is, by [`reading_for_another`]):
/// this one's catalog and this one's system say nothing of it.
pub fn another_kind() -> bool {
    !Facts::now().same_kind(&Facts::here())
}

/// `f`, as if on `computer`, quietly and with nothing of it left behind: what's loaded is kept by
/// thread, so it has one of its own.
pub fn as_if_on<T: Send>(computer: &Facts, f: impl FnOnce() -> T + Send) -> T {
    let done = std::thread::scope(|s| {
        s.spawn(|| {
            OTHER.with(|o| o.set(true));
            computer.clone().within(|| quietly(f))
        })
        .join()
    });
    done.unwrap_or_else(|p| std::panic::resume_unwind(p))
}

/// One computer of each other kind that `text`, a file at `base`, or a file it lists has an `on` block
/// for: shared/user.nami's too, and a package's, as far as they're here.
pub fn other_computers(text: &str, base: &Path) -> Vec<Facts> {
    fn walk(text: &str, base: &Path, seen: &mut BTreeSet<PathBuf>, out: &mut Vec<String>, depth: usize) {
        if depth > 8 {
            return;
        }
        let packages = packages_dir(base);
        for part in crate::lang::parts(text) {
            for (name, _) in listed_packages(&part) {
                let name = entry_name_or_path(&name);
                let at = if crate::community::is_recipe_address(name) {
                    crate::layers::pinned_folder(&crate::lock::path_for(&base.join("x")), name)
                } else if name.starts_with("./") || name.starts_with("../") || name.starts_with('/') {
                    Some(base.join(name))
                } else {
                    packages.as_ref().filter(|_| is_bare_name(name)).map(|d| d.join(name))
                };
                let Some(at) = at else { continue };
                let file = if at.is_dir() { crate::oldnames::find_in(&at, "package.nami") } else { crate::oldnames::find(&at) };
                let Ok(real) = file.canonicalize() else { continue };
                if !real.is_file() || !seen.insert(real.clone()) {
                    continue;
                }
                let Ok(text) = std::fs::read_to_string(&real) else { continue };
                walk(&text, real.parent().unwrap_or(base), seen, out, depth + 1);
                out.push(text);
            }
        }
    }
    if reading_for_another() {
        return Vec::new();
    }
    let mut all = Vec::new();
    walk(text, base, &mut BTreeSet::new(), &mut all, 0);
    all.retain(|t| crate::lang::has_on(t));
    crate::lang::other_computers_of(&std::iter::once(text).chain(all.iter().map(String::as_str)).collect::<Vec<_>>())
}

/// `nodejs@22` is nodejs; a path or an address is itself.
fn entry_name_or_path(n: &str) -> &str {
    let n = crate::index::strip_nixpkgs(n);
    if n.contains(['/', ':']) { n } else { crate::index::split_version(n).0 }
}

/// What `check` says of `text` for this computer, and its errors for each other one the file has an
/// `on` block for. A catalog has one kind of computer's packages, so only that kind is asked of it.
pub(super) fn everywhere(text: &str, base: &Path, index: Option<&Index>, check: &(dyn Fn(&str, Option<&Index>) -> Vec<Diagnostic> + Sync)) -> Vec<Diagnostic> {
    // (What's wrong with a block itself is in the whole file, and with the rest set aside.)
    if reading_for_another() || crate::yaml_text::from_str(text).is_err() {
        return check(text, index);
    }
    let mut out = check(&crate::lang::seen_here(text), index);
    let now = Facts::now();
    for f in other_computers(text, base) {
        let index = index.filter(|_| f.same_kind(&now));
        let found = as_if_on(&f, || check(&crate::lang::seen_here(text), index));
        for d in found.into_iter().filter(|d| d.severity == Severity::Error) {
            if !out.iter().any(|o| o.line == d.line && o.message == d.message) {
                out.push(d);
            }
        }
    }
    out.sort_by_key(|d| d.line);
    out
}

/// What a file lists for computers other than this one.
#[derive(Debug, Default, PartialEq)]
pub struct Elsewhere {
    /// Packages, as nami.lock names them: for one of this kind (`on host tower`), and for any.
    pub near: BTreeSet<String>,
    pub all: BTreeSet<String>,
    /// The repositories they're from, as nami.lock pins them.
    pub layers: BTreeSet<String>,
}

/// What `text`, a file at `base`, lists for each other computer: with what its packages and sets
/// list, as far as that's here; else by its own names.
pub fn elsewhere(text: &str, name: &str, base: &Path, project: bool) -> Elsewhere {
    let mut out = Elsewhere::default();
    if reading_for_another() {
        return out;
    }
    let now = Facts::now();
    for f in other_computers(text, base) {
        let (names, layers) = as_if_on(&f, || {
            let services = |m: &serde_yaml::Mapping| crate::services::parse_all(m).map(|l| crate::services::packages(&l)).unwrap_or_default();
            let whole = if project {
                load_project(text, name, base).ok().map(|(v, used)| {
                    let mut names: Vec<String> = names_of(v.get("packages"));
                    for s in v.get("services").and_then(Value::as_mapping).into_iter().flatten().map(|(_, s)| s) {
                        names.extend(names_of(s.get("packages")));
                    }
                    (names, used)
                })
            } else {
                load_with_layers(text, name, base).ok().map(|(c, used)| {
                    let mut names = c.packages.clone();
                    names.extend(services(&c.services));
                    names.extend(c.os.into_iter().flat_map(|o| o.packages));
                    (names, used)
                })
            };
            let own = listed_packages(text).into_iter().map(|(n, _)| n);
            match whole {
                Some((names, used)) => (names.into_iter().chain(own).collect::<Vec<_>>(), used.into_iter().map(|u| u.key).collect::<Vec<_>>()),
                None => (own.collect(), Vec::new()),
            }
        });
        out.layers.extend(layers);
        out.layers.extend(names.iter().filter(|n| crate::layers::is_remote(n)).filter_map(|n| crate::layers::parse(n).ok()).map(|s| s.key));
        if f.same_kind(&now) {
            out.near.extend(names.iter().cloned());
        }
        out.all.extend(names);
    }
    out
}

fn names_of(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_sequence).into_iter().flatten().filter_map(Value::as_str).map(String::from).collect()
}

/// Where a package is that the file lists only for other computers: the condition, and its line.
pub fn only_elsewhere(text: &str, name: &str) -> Vec<(String, usize)> {
    let plain = |n: &str| crate::index::split_version(entry_name(crate::index::strip_nixpkgs(n))).0.to_string();
    let bare = |n: &str| plain(n).rsplit(':').next().unwrap_or_default().to_string();
    let is = |n: &str| plain(n) == plain(name) || !name.contains(':') && bare(n) == plain(name);
    crate::lang::places_elsewhere(text)
        .into_iter()
        .filter(|(_, p, _)| matches!(p.as_slice(), [k, n] if k == "packages" && is(n.trim_start_matches("- "))))
        .map(|(on, _, line)| (on, line))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = "from nixpkgs import {\n\tgit\n\thtop\n}\nfrom github import sharkdp/bat\nfrom cask import rectangle\n\nuser ada {\n\tpackages {\n\t\tgit\n\t}\n\ton macos {\n\t\tpackages {\n\t\t\tbat\n\t\t\trectangle\n\t\t}\n\t}\n\ton host nami-test-other {\n\t\tpackages {\n\t\t\thtop\n\t\t}\n\t}\n}\n";

    fn on_linux<T>(f: impl FnOnce() -> T) -> T {
        Facts { host: Some("here".into()), ..Facts::of("linux-x86").unwrap() }.within(f)
    }

    #[test]
    fn what_other_computers_have() {
        let e = on_linux(|| elsewhere(FILE, "user.nami", Path::new("."), false));
        // (Each other computer has the block's own too.)
        assert_eq!(e.near.iter().collect::<Vec<_>>(), ["git", "htop"]);
        assert_eq!(e.all.iter().collect::<Vec<_>>(), ["cask:rectangle", "git", "github:sharkdp/bat", "htop"]);
        on_linux(|| {
            assert_eq!(only_elsewhere(FILE, "rectangle"), [("on macos".to_string(), 15)]);
            assert_eq!(only_elsewhere(FILE, "cask:rectangle").len(), 1);
            assert!(only_elsewhere(FILE, "git").is_empty());
        });
    }

    #[test]
    fn a_mistake_in_a_block_is_said_on_every_computer() {
        let said = |body: &str, f: &str| -> Vec<(usize, String)> {
            let text = FILE.replace("\ton macos {\n", &format!("\ton macos {{\n{body}"));
            Facts { host: Some("here".into()), ..Facts::of(f).unwrap() }.within(|| check(&text, "user.nami", Path::new("."), None)).into_iter().filter(|d| d.severity == Severity::Error).map(|d| (d.line, d.message)).collect()
        };
        for f in crate::lang::kinds_of_computer() {
            assert_eq!(said("", &f), []);
            assert_eq!(said("\t\thistry 3\n", &f), [(13, "unknown key `histry`".to_string())], "{f}");
            let typed = said("\t\thistory ten\n", &f);
            assert!(typed.len() == 1 && typed[0].0 == 13 && typed[0].1.contains("a whole number"), "{f}: {typed:?}");
            assert_eq!(said("\t\ttimezone UTC\n", &f), [(13, "timezone: is the computer's, in system.nami".to_string())], "{f}");
        }
    }

    #[test]
    fn a_projects_too() {
        let text = "from nixpkgs import git\n\nproject x {\n\tpackages {\n\t\tgit\n\t}\n\ton macos {\n\t\ttask {\n\t\t\ta \"b\"\n\t\t}\n\t}\n}\n";
        for f in crate::lang::kinds_of_computer() {
            let said = Facts::of(&f).unwrap().within(|| check_project(text, Path::new("."), None));
            assert!(said.iter().any(|d| d.line == 8 && d.message.contains("`task`")), "{f}: {said:?}");
        }
    }

    fn dir(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("nami-on-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn a_listed_packages_blocks_are_for_the_same_computer() {
        let d = dir("nested");
        std::fs::create_dir_all(d.join("packages/tools")).unwrap();
        std::fs::write(d.join("packages/tools/package.nami"), "from nixpkgs import {\n\tjq\n\tfd\n}\n\npackage tools {\n\tpackages {\n\t\tjq\n\t}\n\ton host laptop {\n\t\tpackages {\n\t\t\tfd\n\t\t}\n\t}\n}\n").unwrap();
        // The computer's own file says its name, for what it lists too.
        let of = |n: &str| Facts::of("linux-x86").unwrap().within(|| load_text(&format!("from ./packages import tools\n\nsystem {n} {{\n\tpackages {{\n\t\ttools\n\t}}\n}}\n"), "system.nami", &d)).unwrap().os.unwrap().packages;
        assert!(of("laptop").contains(&"fd".to_string()) && !of("tower").contains(&"fd".to_string()), "{:?}", of("tower"));
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// shared/user.nami's blocks count for the file that lists it: its mistakes, its pins.
    #[test]
    fn a_shared_files_blocks_too() {
        let d = dir("shared");
        std::fs::create_dir_all(d.join("shared")).unwrap();
        std::fs::create_dir_all(d.join("laptop/ada")).unwrap();
        let shared = "from github import sharkdp/bat\n\nuser ada {\n\ton macos {\n\t\tpackages {\n\t\t\tbat\n\t\t}\n\t}\n}\n";
        let own = "from nixpkgs import git\n\nuser ada {\n\tpackages {\n\t\t../../shared/user.nami\n\t\tgit\n\t}\n}\n";
        std::fs::write(d.join("shared/user.nami"), shared).unwrap();
        let base = d.join("laptop/ada");
        on_linux(|| {
            assert!(elsewhere(own, "user.nami", &base, false).all.contains("github:sharkdp/bat"));
            let errors = || check(own, "user.nami", &base, None).into_iter().filter(|d| d.severity == Severity::Error).map(|d| d.message).collect::<Vec<_>>();
            assert_eq!(errors(), [""; 0]);
            std::fs::write(d.join("shared/user.nami"), shared.replace("on macos {\n", "on macos {\n\t\thistry 3\n")).unwrap();
            let e = errors();
            assert!(e.len() == 1 && e[0].contains("histry"), "{e:?}");
        });
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn nami_lock_keeps_what_others_have() {
        use crate::lock::{Locked, Lock};
        let d = dir("lock");
        let file = d.join("nami.lock");
        let here = crate::lock::this_system();
        let there = if here == "aarch64-darwin" { "x86_64-linux" } else { "aarch64-darwin" };
        let pin = |s: &str| format!("\"{s}\": {{\"url\": \"https://x/{s}\", \"sha256\": \"{}\", \"by\": \"github\"}}", "a".repeat(64));
        std::fs::write(&file, format!("{{\"version\": 1, \"system\": \"{there}\", \"packages\": {{\"cask:rectangle\": {{\"name\": \"cask:rectangle-0.9\", \"paths\": []}}}}, \"layers\": {{\"github:ada/pkgs\": {{\"url\": \"u\", \"rev\": \"r\"}}}}, \"releases\": {{\"github:sharkdp/bat\": {{\"tag\": \"v1\", \"version\": \"1\", \"files\": {{{}, {}}}}}}}, \"systems\": {{\"{here}\": {{\"packages\": {{\"htop\": {{\"name\": \"htop-3\", \"paths\": [\"/nix/store/x-htop-3\"]}}, \"gone\": {{\"name\": \"gone-1\", \"paths\": [\"/nix/store/x-gone-1\"]}}}}}}}}}}", pin(there), pin(&here))).unwrap();
        let before: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        let e = Facts { host: Some("here".into()), ..Facts::here() }.within(|| elsewhere(&FILE.replace("on macos", if here.ends_with("darwin") { "on linux" } else { "on macos" }), "user.nami", &d, false));
        // As an apply here writes it: git alone, which is new.
        let mut old = crate::lock::load(&file).unwrap();
        assert!(old.packages.contains_key("github:sharkdp/bat"), "as every release with a file for this kind");
        let git = Locked { name: "git-2".into(), paths: vec!["/nix/store/x-git-2".into()], rev: None, inputs: vec![] };
        old.without_others(&e, &["git".to_string()].into_iter().collect());
        let mut new = Lock { version: 1, packages: [("git".to_string(), git)].into_iter().collect(), layers: old.layers.clone(), elsewhere: old.elsewhere.clone(), first: old.first.clone(), ..Default::default() };
        new.keep_others(&old, &e);
        crate::lock::save(&file, &new).unwrap();
        let after: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        for k in ["system", "packages", "layers", "releases"] {
            assert_eq!(after[k], before[k], "{k}: the other kind's");
        }
        // Of this kind: the other host's stays, what no block has goes.
        assert_eq!(after["systems"][&here]["packages"].as_object().unwrap().keys().collect::<Vec<_>>(), ["git", "htop"]);
        // And again, nothing changes: `--locked` finds the same.
        let mut again = crate::lock::load(&file).unwrap();
        again.without_others(&e, &["git".to_string()].into_iter().collect());
        assert_eq!(again.packages, new.packages);
        std::fs::remove_dir_all(&d).unwrap();
    }
}
