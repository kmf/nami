//! `nami package fork`: a package of your own to change, copied from a community package (its
//! folder in someone's repo) or started from a catalog package (`extends:` it), in your
//! packages/ folder, with a `forked-from:` line saying where it came from; your file lists the
//! copy instead. `nami package diff` says what changed there since.

use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, ensure, Context, Result};
use serde::Serialize;

use crate::build::FORKED_FROM;
use crate::store::Store;

#[derive(Debug, Serialize, PartialEq)]
pub struct Forked {
    /// The copy's folder.
    pub folder: PathBuf,
    /// What the file lists now (`./packages/fzf`).
    pub listed: String,
    pub file: PathBuf,
    pub forked_from: String,
    /// The program added to the copy's packages, so it installs what the original does.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub added: Option<String>,
}

/// Where your recipes go: the packages/ folder nearest your file (your config repo's), else
/// one next to it (~/.config/nami/packages).
pub fn packages_dir(file: &Path) -> PathBuf {
    let base = file.parent().unwrap_or(Path::new("."));
    crate::config::packages_dir(base).unwrap_or_else(|| base.join(crate::config::PACKAGES_DIR))
}

/// The text with a forked-from line saying `from`: in the language, one of the package's lines; in
/// YAML, after the comments at its top, which say what it is. A file with a merge's conflicts
/// in it doesn't parse: there the line goes right under `package <name> {`, by text.
pub fn with_forked_from(text: &str, from: &str) -> Result<String> {
    let at = package_line(text);
    if crate::lang::is(text) || at.is_some() || (crate::recipe::merge::has_markers(text) && text.lines().any(|l| l.starts_with("package ") && l.trim_end().ends_with('{'))) {
        let op = crate::config_edit::Op::Set { path: vec![FORKED_FROM.into()], value: from.into() };
        if !crate::recipe::merge::has_markers(text)
            && let Ok(t) = crate::config_edit::apply(text, &op)
        {
            return Ok(t);
        }
        let line = forked_from_line(from)?;
        let at = at.ok_or_else(|| anyhow!("no `package <name> {{` line outside the conflict's markers to write its {FORKED_FROM} line under"))?;
        let had = without_forked_from(&text.split_inclusive('\n').skip(at + 1).collect::<String>());
        let head: String = text.split_inclusive('\n').take(at + 1).collect();
        return Ok(format!("{head}{line}\n{had}"));
    }
    let mut out = String::new();
    let mut put = false;
    for line in text.lines() {
        if line.starts_with(&format!("{FORKED_FROM}:")) {
            continue;
        }
        if !put && !line.trim_start().starts_with('#') {
            out += &format!("{FORKED_FROM}: {from}\n");
            put = true;
        }
        out += line;
        out.push('\n');
    }
    if !put {
        out += &format!("{FORKED_FROM}: {from}\n");
    }
    Ok(out)
}

/// The forked-from line as an edit writes it in a package.
fn forked_from_line(from: &str) -> Result<String> {
    let op = crate::config_edit::Op::Set { path: vec![FORKED_FROM.into()], value: from.into() };
    let one = crate::config_edit::apply("package x {\n\tsummary \"x\"\n}\n", &op)?;
    one.lines().find(|l| l.starts_with(&format!("\t{FORKED_FROM} "))).map(String::from).context("writing its forked-from line")
}

/// Which line is `package <name> {`, outside a conflict's markers.
fn package_line(text: &str) -> Option<usize> {
    use crate::recipe::merge::{OURS, THEIRS};
    let mut inside = false;
    for (i, l) in text.lines().enumerate() {
        if l == OURS {
            inside = true;
        } else if l.starts_with(THEIRS) {
            inside = false;
        } else if !inside && l.starts_with("package ") && l.split("//").next().unwrap_or(l).trim_end().ends_with('{') {
            return Some(i);
        }
    }
    None
}

/// The program a package installs from its repo and not from a folder a person's file lists: the
/// catalog's of the folder's name, where the package file lists packages and names no program
/// (config/merge.rs: such a folder is only what it lists). None: both install the same.
pub fn program_left_out(text: &str, folder: &str, in_catalog: impl Fn(&str) -> Result<bool>) -> Result<Option<String>> {
    let v: serde_yaml::Value = crate::yaml_text::from_str(text).unwrap_or_default();
    let named = v.get("name").is_some_and(|n| n.is_string()) || v.get("extends").is_some_and(|n| n.is_string());
    let builds = crate::build::split_package(text).is_ok_and(|(b, _)| b.is_some());
    let listed = crate::config::listed_packages(text);
    let has = lists_program(text, folder);
    Ok((!named && !builds && !listed.is_empty() && !has && in_catalog(folder)?).then(|| folder.to_string()))
}

/// Whether a package file lists the catalog's `program`, at any version.
fn lists_program(text: &str, program: &str) -> bool {
    crate::config::listed_packages(text).iter().any(|(n, _)| crate::index::split_version(crate::index::strip_nixpkgs(n)).0 == program)
}

/// The package file with the catalog's `program` in its packages, and its import.
pub fn with_program(text: &str, program: &str) -> Result<String> {
    let mut out = text.to_string();
    for op in crate::config::add_package(text, program)? {
        out = crate::config_edit::apply(&out, &op)?;
    }
    Ok(out)
}

/// [`with_program`], in the folder `dir`.
fn add_program(dir: &Path, program: &str) -> Result<()> {
    let file = crate::oldnames::find_in(dir, crate::build::RECIPE_FILE);
    let text = std::fs::read_to_string(&file).with_context(|| format!("no package file in {}", dir.display()))?;
    std::fs::write(&file, with_program(&text, program)?)?;
    Ok(())
}

fn copy_dir(from: &Path, to: &Path) -> Result<()> {
    std::fs::create_dir_all(to)?;
    for e in std::fs::read_dir(from)? {
        let e = e?;
        let t = to.join(e.file_name());
        let ty = e.file_type()?;
        if ty.is_dir() {
            copy_dir(&e.path(), &t)?;
        } else if ty.is_file() {
            std::fs::copy(e.path(), &t)?;
        }
    }
    Ok(())
}

/// A catalog package as a recipe to change: what you add goes on top of its own build.
pub fn starter(name: &str, version: &str) -> String {
    format!(
        "# {name} from nami's catalog, as a package of your own: setup steps you add here\n\
         # (services, files, shell lines) go with the catalog's program; patches, deps or flags\n\
         # rebuild it with them. `nami package diff {name}` says when the catalog has a newer version.\n\
         {FORKED_FROM}: {name}@{version}\n\
         extends: {name}\n"
    )
}

/// The copy's folder name: an address's last folder, or a catalog package's name.
pub fn copy_name(what: &str, fetched: bool) -> Result<String> {
    let name = if fetched { crate::community::folder_name(what).ok_or_else(|| anyhow!("{what}: which package?"))? } else { crate::index::split_version(what).0.to_string() };
    ensure!(crate::gitref::name_ok(&name), "{name:?} isn't a folder's name");
    Ok(name)
}

/// The copy's files in `folder`: an address's folder (`fetched`: where it was fetched to, at
/// which commit) with a forked-from line, or a package file that extends a catalog package at
/// `version`. Returns what its forked-from line says.
pub fn write_copy(folder: &Path, what: &str, fetched: Option<(&Path, &str)>, version: Option<&str>) -> Result<String> {
    let name = copy_name(what, fetched.is_some())?;
    match fetched {
        Some((dir, commit)) => {
            let from = at_commit(what, commit)?;
            copy_dir(dir, folder).with_context(|| format!("copying {what}"))?;
            crate::convert::folder(folder);
            set_forked_from(folder, &from)?;
            Ok(from)
        }
        None => {
            let version = version.unwrap_or_default();
            std::fs::create_dir_all(folder)?;
            let file = folder.join(crate::build::RECIPE_FILE);
            let text = starter(&name, version);
            std::fs::write(&file, crate::convert::text_of(&file, &text).unwrap_or(text))?;
            Ok(format!("{name}@{version}"))
        }
    }
}

/// A package's address at a commit: `github:bob/x/packages/fzf@<commit>`.
pub fn at_commit(address: &str, commit: &str) -> Result<String> {
    let mut r = crate::gitref::parse(address, crate::gitref::Use::Repo)?;
    r.git_ref = Some(commit.to_string());
    Ok(r.to_string())
}

/// Where a copy in your own GitHub repo is listed from.
pub fn copy_address(owner: &str, repo: &str, name: &str) -> String {
    format!("github:{owner}/{repo}/{}/{name}", crate::config::PACKAGES_DIR)
}

/// `file` lists `listed` in place of `what` (or of the catalog package `name`), else adds it.
pub fn list_instead(file: &Path, what: &str, name: &str, catalog: bool, listed: &str) -> Result<()> {
    let base = file.parent().unwrap_or(Path::new("."));
    let text = std::fs::read_to_string(file).unwrap_or_default();
    // An address said yes to at a commit is listed without it.
    let plain = crate::community::without_ref(what);
    let what = if crate::community::is_recipe_address(plain) { plain } else { what };
    let mut ops = crate::config::remove_package_in(&text, what, base);
    if ops.is_empty() && catalog {
        ops = crate::config::remove_package_in(&text, name, base);
    }
    let mut after = text.clone();
    for op in &ops {
        after = crate::config_edit::apply(&after, op)?;
    }
    for op in crate::config::add_package(&after, listed)? {
        after = crate::config_edit::apply(&after, &op)?;
    }
    if after != text {
        if let Some(d) = file.parent() {
            std::fs::create_dir_all(d)?;
        }
        crate::store::write_atomic(&std::fs::canonicalize(file).unwrap_or_else(|_| file.to_path_buf()), after.as_bytes())?;
    }
    Ok(())
}

/// Copy `what` (a recipe's address, or a catalog package's name) into `file`'s packages/ folder
/// and list the copy in `file` instead. `fetched` is the folder an address was fetched to, at
/// its commit (None for a catalog package, which takes `version`). The copy installs what the
/// original does: in a person's own file (`own`), it also lists the program of its name when it
/// would be left out.
pub fn fork_into(file: &Path, what: &str, fetched: Option<(&Path, &str)>, version: Option<&str>, own: bool, in_catalog: impl Fn(&str) -> Result<bool>) -> Result<Forked> {
    let name = copy_name(what, fetched.is_some())?;
    let folder = packages_dir(file).join(&name);
    if folder.exists() {
        bail!("{} is there already: change that one, or move it away first", folder.display());
    }
    let added = match fetched.filter(|_| own) {
        Some((dir, _)) => program_left_out(&std::fs::read_to_string(crate::oldnames::find_in(dir, crate::build::RECIPE_FILE)).unwrap_or_default(), &name, in_catalog)?,
        None => None,
    };
    let written = write_copy(&folder, what, fetched, version).and_then(|from| added.iter().try_for_each(|p| add_program(&folder, p)).map(|()| from));
    if written.is_err() {
        let _ = std::fs::remove_dir_all(&folder);
    }
    let forked_from = written?;
    // The file lists the copy: in place of the address (or the catalog's name), else added.
    let base = file.parent().unwrap_or(Path::new("."));
    // (Both as the file system has them: on a Mac /var is /private/var, and a path reached
    // through the link and one not would share nothing, and the copy be listed by its full path.)
    let real = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let listed = format!("./{}", crate::recipe::relative_to(&real(&folder), &real(&crate::config::absolute(base))).display());
    list_instead(file, what, &name, fetched.is_none(), &listed)?;
    Ok(Forked { folder, listed, file: file.to_path_buf(), forked_from, added })
}

/// A copy in a GitHub repo that `file` lists, by its name or address: its address, without a ref.
pub fn listed_copy(file: &Path, name: &str) -> Option<String> {
    let text = std::fs::read_to_string(file).ok()?;
    let name = crate::community::without_ref(name);
    crate::config::listed_packages(&text)
        .into_iter()
        .map(|(have, _)| crate::community::without_ref(&have).to_string())
        .find(|a| crate::community::is_recipe_address(a) && (a == name || crate::community::folder_name(a).as_deref() == Some(name)))
}

/// A package file's text without its forked-from line: what a merge compares.
pub fn without_forked_from(text: &str) -> String {
    text.split_inclusive('\n').filter(|l| !l.starts_with(&format!("{FORKED_FROM}:")) && !l.starts_with(&format!("\t{FORKED_FROM} "))).collect()
}

/// Sets a copy's forked-from line.
pub fn set_forked_from(dir: &Path, from: &str) -> Result<()> {
    let recipe = crate::oldnames::find_in(dir, crate::build::RECIPE_FILE);
    let text = std::fs::read_to_string(&recipe).with_context(|| format!("no package file in {}", dir.display()))?;
    let with = with_forked_from(&text, from).with_context(|| format!("{}: its {FORKED_FROM} line is not written. Fix the file, then add the line in its `package` block: `{}`", recipe.display(), forked_from_line(from).unwrap_or_default().trim()))?;
    std::fs::write(&recipe, with)?;
    Ok(())
}

/// A folder as it'd be copied here: in the language, whichever its own repo has.
struct AsCopied(PathBuf);

impl AsCopied {
    fn of(dir: &Path) -> Result<AsCopied> {
        // (Its own name kept: a package with none is called by its folder.)
        let at = AsCopied(crate::new::private_scratch("nami-diff")?);
        let to = at.0.join(dir.file_name().unwrap_or_default());
        copy_dir(dir, &to)?;
        crate::convert::folder(&to);
        Ok(at)
    }

    /// The original as a copy of it has it: with the program `nami package fork` added to `copy`,
    /// which is then neither yours nor a change there.
    fn beside(dir: &Path, copy: &Path, in_catalog: impl Fn(&str) -> bool) -> Result<AsCopied> {
        let at = AsCopied::of(dir)?;
        let read = |d: &Path| std::fs::read_to_string(crate::oldnames::find_in(d, crate::build::RECIPE_FILE)).unwrap_or_default();
        let name = dir.file_name().unwrap_or_default().to_string_lossy().into_owned();
        if lists_program(&read(copy), &name)
            && let Some(p) = program_left_out(&read(&at.dir()), &name, |n| Ok(in_catalog(n)))?
        {
            add_program(&at.dir(), &p)?;
        }
        Ok(at)
    }

    fn dir(&self) -> PathBuf {
        std::fs::read_dir(&self.0).ok().and_then(|mut d| d.next()?.ok()).map_or_else(|| self.0.clone(), |e| e.path())
    }
}

impl Drop for AsCopied {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// What `nami package diff --apply` took into a copy.
#[derive(Debug, Serialize, PartialEq)]
pub struct Applied {
    /// Its forked-from line before, and now.
    pub was: String,
    pub forked_from: String,
    /// Each file it changed, and how.
    pub files: Vec<(PathBuf, crate::recipe::merge::Took)>,
    /// The files with lines both sides changed, between markers.
    pub conflicts: Vec<PathBuf>,
}

/// Takes what changed where the copy in `dir` came from into it: each file merged three ways
/// (the original at the forked-from commit, the original now, the copy), and forked-from moved
/// to now. None: nothing changed there.
pub fn apply_upstream(dir: &Path, store: &Store, catalog_version: impl Fn(&str) -> Option<String>) -> Result<Option<Applied>> {
    let was = forked_from(dir)?;
    if was.starts_with("github:") {
        let r = crate::gitref::parse(&was, crate::gitref::Use::Repo)?;
        let crate::gitref::Repo::GitHub { owner, repo } = &r.repo else { bail!("{was}: not a GitHub repo") };
        let then = r.git_ref.clone().ok_or_else(|| anyhow!("{was}: which commit? ({FORKED_FROM}: says one, after @)"))?;
        let spec = format!("{owner}/{repo}/{}", r.path);
        let (old, _, _) = crate::project::fetch_github(store, &format!("{spec}@{then}"))?;
        let (new, sha, _) = crate::project::fetch_github(store, &spec)?;
        if sha == then {
            return Ok(None);
        }
        ensure!(new.is_dir(), "{} has no {} any more: your copy was left unchanged", r.repo_text(), r.path);
        let forked_from = at_commit(&was, &sha)?;
        crate::convert::folder(dir);
        let known = |n: &str| catalog_version(n).is_some();
        let (old, new) = (AsCopied::beside(&old, dir, known)?, AsCopied::beside(&new, dir, known)?);
        let label = format!("{}@{}", crate::community::without_ref(&was), &sha[..12]);
        let files = crate::recipe::merge::merge_folder(&old.dir(), dir, &new.dir(), &label, |_, t| without_forked_from(t))?;
        let conflicts = files.iter().filter(|(_, t)| *t == crate::recipe::merge::Took::Conflict).map(|(p, _)| p.clone()).collect();
        set_forked_from(dir, &forked_from)?;
        return Ok(Some(Applied { was, forked_from, files, conflicts }));
    }
    let (name, then) = crate::index::split_version(&was);
    let now = catalog_version(name).ok_or_else(|| anyhow!("the catalog has no {name} any more"))?;
    if Some(now.as_str()) == then {
        return Ok(None);
    }
    // It extends the catalog's package, so the new version comes with it: the line says so.
    let forked_from = format!("{name}@{now}");
    set_forked_from(dir, &forked_from)?;
    Ok(Some(Applied { was, forked_from, files: Vec::new(), conflicts: Vec::new() }))
}

/// What changed where a copy came from since it was made.
#[derive(Debug, Serialize, PartialEq)]
pub struct Upstream {
    pub forked_from: String,
    /// The commit (or version) it's at there now.
    pub now: String,
    /// Unified diffs, a file each; empty: nothing changed.
    pub changes: Vec<String>,
}

/// A copy's folder: a folder, or a name in your packages/.
pub fn find_copy(what: &str, file: &Path) -> Result<PathBuf> {
    let p = Path::new(what);
    if p.is_dir() {
        return Ok(p.to_path_buf());
    }
    let d = packages_dir(file).join(what);
    ensure!(d.is_dir(), "no package called {what} in {}", packages_dir(file).display());
    Ok(d)
}

pub fn forked_from(dir: &Path) -> Result<String> {
    let text = std::fs::read_to_string(crate::oldnames::find_in(dir, crate::build::RECIPE_FILE)).with_context(|| format!("no package file in {}", dir.display()))?;
    let v: serde_yaml::Value = crate::yaml_text::from_str(&text)?;
    v.get(FORKED_FROM).and_then(|f| f.as_str()).map(String::from).ok_or_else(|| {
        let file = crate::oldnames::find_in(dir, crate::build::RECIPE_FILE);
        let name = dir.file_name().unwrap_or_default().to_string_lossy();
        let (place, colon) = if crate::lang::is(&text) { ("in its `package` block", "") } else { ("at its top", ":") };
        crate::errors::coded_hint(
            crate::errors::Code::InvalidFile,
            format!("{} has no {FORKED_FROM} line, so where it was copied from isn't known", file.display()),
            format!("Add it {place}, with the repo it's from and the commit whose changes your copy has: `{FORKED_FROM}{colon} github:ada/nami-packages/packages/{name}@0123456789abcdef0123456789abcdef01234567`; for a copy of a catalog package, `{FORKED_FROM}{colon} {name}@1.0`"),
        )
    })
}

/// Each file's changes between two copies of a recipe folder.
pub fn folder_changes(old: &Path, new: &Path, label: &str) -> Vec<String> {
    let mut names = std::collections::BTreeSet::new();
    for d in [old, new] {
        for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
            if e.file_type().is_ok_and(|t| t.is_file()) {
                names.insert(e.file_name().to_string_lossy().into_owned());
            }
        }
    }
    names
        .into_iter()
        .filter_map(|n| {
            let a = std::fs::read_to_string(old.join(&n)).unwrap_or_default();
            let b = std::fs::read_to_string(new.join(&n)).unwrap_or_default();
            let d = crate::file_diff::unified(&a, &b, &format!("{label}/{n} (your copy's start)"), &format!("{label}/{n} (now)"));
            (!d.is_empty()).then_some(d)
        })
        .collect()
}

/// What changed upstream: for a repo's recipe, its folder then and now (`fetch` gets an
/// address's folder and commit); for a catalog package, its version then and now.
pub fn upstream(dir: &Path, store: &Store, catalog_version: impl Fn(&str) -> Option<String>) -> Result<Upstream> {
    let from = forked_from(dir)?;
    if from.starts_with("github:") {
        let r = crate::gitref::parse(&from, crate::gitref::Use::Repo)?;
        let crate::gitref::Repo::GitHub { owner, repo } = &r.repo else { bail!("{from}: not a GitHub repo") };
        let then = r.git_ref.clone().ok_or_else(|| anyhow!("{from}: which commit? ({FORKED_FROM}: says one, after @)"))?;
        let spec = format!("{owner}/{repo}/{}", r.path);
        let (old, _, _) = crate::project::fetch_github(store, &format!("{spec}@{then}"))?;
        let (new, sha, _) = crate::project::fetch_github(store, &spec)?;
        let known = |n: &str| catalog_version(n).is_some();
        let changes = if sha == then { Vec::new() } else { folder_changes(&AsCopied::beside(&old, dir, known)?.dir(), &AsCopied::beside(&new, dir, known)?.dir(), &r.path) };
        return Ok(Upstream { forked_from: from, now: sha, changes });
    }
    let (name, then) = crate::index::split_version(&from);
    let now = catalog_version(name).ok_or_else(|| anyhow!("the catalog has no {name} any more"))?;
    let changes = if Some(now.as_str()) == then { Vec::new() } else { vec![format!("{name}: {} in the catalog now (your copy started from {})", now, then.unwrap_or("?"))] };
    Ok(Upstream { forked_from: from, now, changes })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("nami-fork-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn forked_from_goes_after_the_comments() {
        let t = with_forked_from("// fzf\npackage fzf {\n\tversion 1\n}\n", "github:ada/r/packages/fzf@abc").unwrap();
        assert_eq!(crate::lang::from_str(&t).unwrap()[FORKED_FROM], "github:ada/r/packages/fzf@abc", "{t}");
        assert_eq!(without_forked_from(&t), "// fzf\npackage fzf {\n\tversion 1\n}\n");
        let t = with_forked_from("# fzf\n# more\nname: fzf\n", "github:ada/r/packages/fzf@abc").unwrap();
        assert_eq!(t, "# fzf\n# more\nforked-from: github:ada/r/packages/fzf@abc\nname: fzf\n");
        // A copy of a copy says where it came from last.
        let t = with_forked_from("forked-from: github:bob/x/packages/fzf@1\nname: fzf\n", "github:ada/r/packages/fzf@2").unwrap();
        assert_eq!(t, "forked-from: github:ada/r/packages/fzf@2\nname: fzf\n");
        // One with a merge's markers doesn't read, and keeps the line for when they're fixed.
        let markers = format!("// fzf\npackage fzf {{\n\tforked-from github:bob/x/packages/fzf@1\n{}\n\tversion 1\n{}\n\tversion 2\n{} github:bob/x/packages/fzf@2\n}}\n// More.\n", crate::recipe::merge::OURS, crate::recipe::merge::SEP, crate::recipe::merge::THEIRS);
        let m = with_forked_from(&markers, "github:bob/x/packages/fzf@2").unwrap();
        assert!(m.starts_with("// fzf\npackage fzf {\n\tforked-from github:bob/x/packages/fzf@2\n") && m.ends_with("\n}\n// More.\n") && m.matches("forked-from").count() == 1 && crate::recipe::merge::has_markers(&m), "{m}");
        let fixed: String = m.split_inclusive('\n').filter(|l| !l.starts_with(['<', '=', '>']) && *l != "\tversion 2\n").collect();
        assert_eq!(crate::lang::from_str(&fixed).unwrap()[FORKED_FROM], "github:bob/x/packages/fzf@2", "{fixed}");
        // And it reads: forked-from: is no part of the build or the setup.
        let (build, setup) = crate::build::split_package(&t).unwrap();
        assert!(build.is_none() && !setup.contains_key("forked-from"));
    }

    #[test]
    fn a_community_recipe_copied_and_listed() {
        let home = scratch("community");
        let file = home.join("user.nami");
        std::fs::write(&file, "packages:\n  - firefox\n  - github:ada/nami-packages/packages/fzf\n").unwrap();
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/community/ada-nami-packages/packages/fzf");
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let f = fork_into(&file, "github:ada/nami-packages/packages/fzf", Some((&src, sha)), None, true, |_| Ok(false)).unwrap();
        assert_eq!(f.folder, home.join("packages/fzf"));
        assert_eq!(f.listed, "./packages/fzf");
        assert_eq!(f.forked_from, format!("github:ada/nami-packages/packages/fzf@{sha}"));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "packages:\n  - firefox\n  - ./packages/fzf\n");
        assert!(home.join("packages/fzf/checks.nami").is_file() && home.join("packages/fzf/nami.lock").is_file());
        assert_eq!(forked_from(&f.folder).unwrap(), f.forked_from);
        let real = |p: &Path| std::fs::canonicalize(p).unwrap();
        assert_eq!(real(&find_copy("fzf", &file).unwrap()), real(&f.folder));
        // Once only.
        assert!(fork_into(&file, "github:ada/nami-packages/packages/fzf", Some((&src, sha)), None, true, |_| Ok(false)).unwrap_err().to_string().contains("there already"));
        // The copy changed upstream: what changed is said, file by file.
        let newer = scratch("newer");
        copy_dir(&src, &newer).unwrap();
        std::fs::write(newer.join("package.nami.yaml"), std::fs::read_to_string(src.join("package.nami.yaml")).unwrap().replace("0.75.0", "0.76.0")).unwrap();
        let changes = folder_changes(&src, &newer, "packages/fzf");
        assert_eq!(changes.len(), 1);
        assert!(changes[0].contains("-version: 0.75.0") && changes[0].contains("+version: 0.76.0"), "{}", changes[0]);
        std::fs::remove_dir_all(&home).unwrap();
        std::fs::remove_dir_all(&newer).unwrap();
    }

    #[test]
    fn a_catalog_package_as_a_starting_recipe() {
        let home = scratch("catalog");
        let file = home.join("user.nami");
        std::fs::write(&file, "packages:\n  - jq\n").unwrap();
        let f = fork_into(&file, "jq", None, Some("1.7.1"), true, |_| Ok(true)).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "packages:\n  - ./packages/jq\n");
        let text = std::fs::read_to_string(f.folder.join("package.nami")).unwrap();
        assert!(text.contains("\tforked-from jq@1.7.1\n\textends jq\n") && text.contains("from nixpkgs import jq\n"), "{text}");
        assert_eq!(crate::build::program_of(&text).as_deref(), Some("jq"), "the catalog's jq, until it changes the build");
        let root = home.join("root");
        let store = Store::open_direct(&root, false).unwrap();
        let up = upstream(&f.folder, &store, |_| Some("1.8.1".into())).unwrap();
        assert_eq!(up.changes, vec!["jq: 1.8.1 in the catalog now (your copy started from 1.7.1)".to_string()]);
        assert!(upstream(&f.folder, &store, |_| Some("1.7.1".into())).unwrap().changes.is_empty());
        // --apply: the catalog's new version comes through extends:; forked-from says it.
        assert_eq!(apply_upstream(&f.folder, &store, |_| Some("1.7.1".into())).unwrap(), None);
        let a = apply_upstream(&f.folder, &store, |_| Some("1.8.1".into())).unwrap().unwrap();
        assert_eq!((a.was.as_str(), a.forked_from.as_str()), ("jq@1.7.1", "jq@1.8.1"));
        assert!(a.files.is_empty() && a.conflicts.is_empty());
        assert_eq!(forked_from(&f.folder).unwrap(), "jq@1.8.1");
        assert!(std::fs::read_to_string(f.folder.join("package.nami")).unwrap().contains("\tforked-from jq@1.8.1\n\textends jq\n"));
        std::fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn addresses_at_a_commit_and_in_your_repo() {
        let sha = "0123456789abcdef0123456789abcdef01234567";
        assert_eq!(at_commit("github:bob/tools/packages/fzf", sha).unwrap(), format!("github:bob/tools/packages/fzf@{sha}"));
        // One said yes to at a commit, copied at another: the copy's.
        assert_eq!(at_commit("github:bob/tools/packages/fzf@main", sha).unwrap(), format!("github:bob/tools/packages/fzf@{sha}"));
        assert_eq!(copy_address("ada", "nami-packages", "fzf"), "github:ada/nami-packages/packages/fzf");
        assert!(crate::community::is_recipe_address(&copy_address("ada", "nami-packages", "fzf")));
        assert_eq!(copy_name("github:bob/tools/packages/fzf@main", true).unwrap(), "fzf");
        assert_eq!(copy_name("jq@1.7", false).unwrap(), "jq");
        assert_eq!(without_forked_from("# fzf\nforked-from: github:bob/x/packages/fzf@1\nname: fzf\n"), "# fzf\nname: fzf\n");
    }

    /// A copy installs what its original does from its repo, in either format, in a person's file
    /// and the computer's; the line added for it is no change of yours.
    #[test]
    fn a_copy_installs_what_the_original_does() {
        let known = |n: &str| Ok(["neovim", "fd", "fzf"].contains(&n));
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let yaml = "# Neovim.\npackages:\n  - wl-clipboard     # the clipboard\nenv:\n  EDITOR: nvim\n";
        let nami = "// Neovim.\nfrom nixpkgs import wl-clipboard\n\npackage neovim {\n\tpackages {\n\t\twl-clipboard\n\t}\n\tenvironment {\n\t\tEDITOR \"nvim\"\n\t}\n}\n";
        for (i, (text, as_yaml)) in [(yaml, true), (nami, false)].into_iter().enumerate() {
            for (own, user) in [(true, "user.nami"), (true, "user.nami.yaml"), (false, "system.nami")] {
                let home = scratch(&format!("same-{i}-{user}"));
                let src = home.join("repo/packages/neovim");
                std::fs::create_dir_all(&src).unwrap();
                std::fs::write(src.join(if as_yaml { "package.nami.yaml" } else { "package.nami" }), text).unwrap();
                let file = home.join(user);
                std::fs::write(&file, if user.ends_with("yaml") { "packages:\n  - github:bob/tools/packages/neovim\n" } else { "" }).unwrap();
                let f = fork_into(&file, "github:bob/tools/packages/neovim", Some((&src, sha)), None, own, known).unwrap();
                assert_eq!(f.added.as_deref(), own.then_some("neovim"), "{user}");
                let copy = std::fs::read_to_string(f.folder.join("package.nami")).unwrap();
                assert_eq!(lists_program(&copy, "neovim"), own, "{copy}");
                if user != "system.nami" {
                    let read = crate::config::load_text(&std::fs::read_to_string(&file).unwrap(), &file.display().to_string(), &home).unwrap();
                    assert!(["neovim", "wl-clipboard"].iter().all(|p| read.packages.iter().any(|x| crate::index::strip_nixpkgs(x) == *p)), "{:?}\n{copy}", read.packages);
                    // Beside the original, the line isn't yours; one you take out isn't put back.
                    let was = AsCopied::beside(&src, &f.folder, |n| known(n).unwrap()).unwrap();
                    assert_eq!(std::fs::read_to_string(was.dir().join("package.nami")).unwrap(), without_forked_from(&copy));
                    let out = copy.replace("import neovim, wl-clipboard", "import wl-clipboard").replace("import wl-clipboard, neovim", "import wl-clipboard").replace("\t\tneovim\n", "");
                    std::fs::write(f.folder.join("package.nami"), out).unwrap();
                    let was = AsCopied::beside(&src, &f.folder, |n| known(n).unwrap()).unwrap();
                    assert!(!lists_program(&std::fs::read_to_string(was.dir().join("package.nami")).unwrap(), "neovim"));
                }
                std::fs::remove_dir_all(&home).unwrap();
            }
        }
        // A stack has no program of its name; one that lists it, names it or lists nothing has it.
        for (text, folder) in [(yaml, "media-stack"), ("packages:\n  - fd\n  - nixpkgs:fzf\n", "fzf"), ("packages:\n  - fzf: 0.60\n", "fzf"), ("extends: fzf\npackages:\n  - fd\n", "fzf"), ("name: fzf\npackages:\n  - fd\n", "fzf"), ("env:\n  A: b\n", "fzf")] {
            assert_eq!(program_left_out(text, folder, known).unwrap(), None, "{text}");
        }
    }

    /// A conflict keeps the forked-from line, at the new commit, and the file reads once it's
    /// resolved with either side.
    #[test]
    fn a_conflict_keeps_where_it_came_from() {
        use crate::recipe::merge::{merge3, OURS, SEP, THEIRS};
        let (one, two) = (format!("github:bob/tools/packages/fzf@{}", "1".repeat(40)), format!("github:bob/tools/packages/fzf@{}", "2".repeat(40)));
        let file = |v: &str| format!("// fzf\npackage fzf {{\n\tversion {v}\n\tsummary \"a finder\"\n}}\n");
        let yours = with_forked_from(&file("0.76.1"), &one).unwrap();
        let merged = merge3(&file("0.75.0"), &without_forked_from(&yours), &file("0.76.0"), "bob");
        assert_eq!(merged.conflicts, 1);
        let text = with_forked_from(&merged.text, &two).unwrap();
        assert!(text.contains(&format!("package fzf {{\n\tforked-from {two}\n{OURS}\n")), "{text}");
        assert_eq!(with_forked_from(&text, &two).unwrap(), text, "written once");
        let resolved = |mine: bool| -> String {
            let mut side = None;
            text.lines().filter(|l| {
                match *l {
                    OURS => side = Some(true),
                    SEP => side = Some(false),
                    l if l.starts_with(THEIRS) => side = None,
                    _ => return side.is_none_or(|s| s == mine),
                }
                false
            }).map(|l| format!("{l}\n")).collect()
        };
        for (mine, version) in [(true, "0.76.1"), (false, "0.76.0")] {
            let d = scratch(&format!("conflict-{mine}"));
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("package.nami"), resolved(mine)).unwrap();
            assert_eq!(forked_from(&d).unwrap(), two);
            let v: serde_yaml::Value = crate::yaml_text::from_str(&resolved(mine)).unwrap();
            assert_eq!(v["version"].as_str(), Some(version));
            assert_eq!(without_forked_from(&resolved(mine)), file(version));
            std::fs::remove_dir_all(&d).unwrap();
        }
        // The conflict in the imports, above it: the same.
        let above = format!("{OURS}\nfrom nixpkgs import fd\n{SEP}\nfrom nixpkgs import bat\n{THEIRS} bob\n\npackage fzf {{ // mine\n\tversion 1\n}}\n");
        assert!(with_forked_from(&above, &two).unwrap().contains(&format!("package fzf {{ // mine\n\tforked-from {two}\n\tversion 1\n")));
        // The conflict in that line: an error with the line to add, the file as the merge left it.
        let d = scratch("conflict-over");
        std::fs::create_dir_all(&d).unwrap();
        let over = format!("{OURS}\npackage fzf {{\n{SEP}\npackage fzf-bin {{\n{THEIRS} bob\n\tversion 1\n}}\n");
        std::fs::write(d.join("package.nami"), &over).unwrap();
        let e = format!("{:#}", set_forked_from(&d, &two).unwrap_err());
        assert!(e.contains(&format!("`forked-from {two}`")) && e.contains("is not written"), "{e}");
        assert_eq!(std::fs::read_to_string(d.join("package.nami")).unwrap(), over);
        // One that lost it: the line to add.
        std::fs::write(d.join("package.nami"), file("1")).unwrap();
        let e = crate::errors::json_of(&forked_from(&d).unwrap_err())["error"].to_string();
        assert!(e.contains("has no forked-from line") && e.contains("`forked-from github:ada/nami-packages/packages/"), "{e}");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_copy_in_your_repo_listed_in_place_of_the_original() {
        let home = scratch("listed");
        let file = home.join("user.nami");
        std::fs::write(&file, "packages:\n  - firefox\n  - github:bob/tools/packages/fzf\n").unwrap();
        list_instead(&file, "github:bob/tools/packages/fzf@0123456789abcdef0123456789abcdef01234567", "fzf", false, "github:ada/nami-packages/packages/fzf").unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "packages:\n  - firefox\n  - github:ada/nami-packages/packages/fzf\n");
        // Found by its name, or its address with or without a commit; a local name isn't it.
        for n in ["fzf", "github:ada/nami-packages/packages/fzf", "github:ada/nami-packages/packages/fzf@abc"] {
            assert_eq!(listed_copy(&file, n).as_deref(), Some("github:ada/nami-packages/packages/fzf"), "{n}");
        }
        assert_eq!(listed_copy(&file, "firefox"), None);
        // A catalog package's copy: in place of its name.
        std::fs::write(&file, "packages:\n  - jq\n").unwrap();
        list_instead(&file, "jq", "jq", true, "github:ada/nami-packages/packages/jq").unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "packages:\n  - github:ada/nami-packages/packages/jq\n");
        // Into a repo: the copy's files and forked-from, written where it's said.
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/community/ada-nami-packages/packages/fzf");
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let into = home.join("repo/packages/fzf");
        assert_eq!(write_copy(&into, "github:bob/tools/packages/fzf", Some((&src, sha)), None).unwrap(), format!("github:bob/tools/packages/fzf@{sha}"));
        assert!(into.join("checks.nami").is_file());
        assert_eq!(forked_from(&into).unwrap(), format!("github:bob/tools/packages/fzf@{sha}"));
        std::fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn taking_in_a_community_original_s_changes() {
        // The original at two commits, in a mirror as GitHub's tarballs would have it.
        let home = scratch("apply");
        let (one, two) = ("1".repeat(40), "2".repeat(40));
        let mirror = home.join("mirror/bob/tools");
        std::fs::create_dir_all(mirror.join("refs")).unwrap();
        for (sha, version) in [(&one, "0.75.0"), (&two, "0.76.0")] {
            let tree = home.join(format!("t/tools-{sha}/packages/fzf"));
            std::fs::create_dir_all(&tree).unwrap();
            std::fs::write(tree.join("package.nami"), format!("# fzf\nname: fzf\nversion: {version}\nsummary: a finder\n")).unwrap();
            assert!(std::process::Command::new("tar").args(["-czf", &mirror.join(format!("{sha}.tar.gz")).display().to_string(), "-C", &home.join("t").display().to_string(), &format!("tools-{sha}")]).status().unwrap().success());
        }
        std::fs::write(mirror.join("refs/HEAD"), &two).unwrap();
        // SAFETY: this test alone reads NAMI_GITHUB_MIRROR (fetch_github), and sets it only here.
        unsafe { std::env::set_var("NAMI_GITHUB_MIRROR", home.join("mirror")) };
        let store = Store::open_direct(&home.join("root"), false).unwrap();
        let copy = home.join("packages/fzf");
        std::fs::create_dir_all(&copy).unwrap();
        std::fs::write(copy.join("package.nami"), format!("# fzf\nforked-from: github:bob/tools/packages/fzf@{one}\nname: fzf\nversion: 0.75.0\nsummary: my finder\n")).unwrap();
        let a = apply_upstream(&copy, &store, |_| None).unwrap().unwrap();
        unsafe { std::env::remove_var("NAMI_GITHUB_MIRROR") };
        assert_eq!(a.forked_from, format!("github:bob/tools/packages/fzf@{two}"));
        assert_eq!(a.files, vec![(PathBuf::from("package.nami"), crate::recipe::merge::Took::Changed)]);
        assert_eq!(std::fs::read_to_string(copy.join("package.nami")).unwrap(), format!("// fzf\npackage fzf {{\n\tversion 0.76.0\n\tsummary \"my finder\"\n\tforked-from github:bob/tools/packages/fzf@{two}\n}}\n"));
        std::fs::remove_dir_all(&home).unwrap();
    }
}
