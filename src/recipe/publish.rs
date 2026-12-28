//! What `nami package publish` reads before it asks: the packages' files, what may not become
//! public, and whether your checkout and GitHub agree. Nothing here changes a file, a commit
//! or GitHub.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;

use anyhow::{bail, ensure, Context, Result};
use serde_yaml::Value;

use super::fork_github::Checkout;
use crate::build::RECIPE_FILE;
use crate::errors::{coded, coded_hint, Code};
use crate::machine::Git;
use crate::{community, image, oldnames};

/// A repo with one of these is in the list (packaging/community-discover.py's TOPICS); the
/// first is the one added.
pub const TOPICS: &[&str] = &["nami-packages", "nami-recipes"];
/// The biggest repo the daily run reads, in KB (community-discover.py's MAX_KB).
pub const MAX_KB: u64 = 50_000;
/// The most it takes of a repo's packages/ and examples: bytes, and files and folders (MAX_KEPT
/// and MAX_FILES).
const MAX_KEPT: u64 = 20 << 20;
const MAX_FILES: usize = 5000;

/// A package to publish.
#[derive(Debug, Clone, PartialEq)]
pub struct Package {
    pub name: String,
    /// Its folder here.
    pub dir: PathBuf,
    /// Its folder in the repo: packages/<name>.
    pub path: String,
    /// Its files, by their paths in it: those git doesn't ignore.
    pub files: Vec<String>,
}

fn is_package(dir: &Path) -> bool {
    oldnames::find_in(dir, RECIPE_FILE).is_file()
}

/// The folders `what` names: a package's folder, one with packages/ in it, or a name in packages/
/// here, at the top of this repo or in `yours`; nothing named, this folder's.
pub fn find(what: Option<&str>, here: &Path, top: Option<&Path>, yours: Option<&Path>) -> Result<Vec<PathBuf>> {
    let every = |dir: &Path| -> Vec<PathBuf> { community::folders(dir).iter().map(|f| dir.join(f)).collect() };
    let found = match what {
        None if is_package(here) => vec![here.to_path_buf()],
        None => [Some(here), top].into_iter().flatten().map(every).find(|f| !f.is_empty()).unwrap_or_default(),
        Some(w) => {
            let at = here.join(w);
            if at.is_dir() {
                if is_package(&at) { vec![at] } else { every(&at) }
            } else if at.is_file() && at.parent().is_some_and(is_package) {
                at.parent().map(Path::to_path_buf).into_iter().collect()
            } else if crate::gitref::name_ok(w) {
                let in_packages = [Some(here), top].into_iter().flatten().map(|d| d.join(crate::config::PACKAGES_DIR)).chain(yours.map(Path::to_path_buf));
                in_packages.map(|d| d.join(w)).find(|d| is_package(d)).into_iter().collect()
            } else {
                Vec::new()
            }
        }
    };
    if found.is_empty() {
        return Err(match what {
            Some(w) => coded_hint(Code::NotFound, format!("{w}: no package file there, and no package of that name in packages/"), "Name the package's folder: nami package publish ./packages/<name>"),
            None => coded_hint(Code::NotFound, format!("no {RECIPE_FILE} in {}, and no packages/ with one", here.display()), "Name the package's folder: nami package publish ./packages/<name>"),
        });
    }
    found.iter().map(|d| d.canonicalize().with_context(|| format!("reading {}", d.display()))).collect()
}

fn git_out(git: &Git, dir: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let o = git.cmd(Some(dir)).args(args).env("LC_ALL", "C").stdin(Stdio::null()).output().context("running git")?;
    ensure!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr).trim().trim_start_matches("fatal: "));
    Ok(o.stdout)
}

fn paths(out: &[u8]) -> Vec<String> {
    out.split(|b| *b == 0).filter(|l| !l.is_empty()).map(|l| String::from_utf8_lossy(l).trim_start_matches('\n').to_string()).filter(|l| !l.is_empty()).collect()
}

/// The top of the repo `dir` is in; None: it's in none.
pub fn top(git: &Git, dir: &Path) -> Result<Option<PathBuf>> {
    match git_out(git, dir, &["rev-parse", "--show-toplevel"]) {
        Ok(o) => Ok(Some(PathBuf::from(String::from_utf8_lossy(&o).trim_end_matches('\n')).canonicalize()?)),
        Err(e) if e.to_string().contains("not a git repository") => Ok(None),
        Err(e) => Err(e.context(format!("git, in {}", dir.display()))),
    }
}

/// `owner/repo` of the checkout's origin, when it's GitHub's.
pub fn github_of(git: &Git, top: &Path) -> Option<(String, String)> {
    // (As written: `remote get-url` gives what url.<base>.insteadOf makes of it.)
    let origin = git_out(git, top, &["config", "--get", "remote.origin.url"]).ok()?;
    let web = image::web_address(String::from_utf8_lossy(&origin).trim())?;
    let (owner, repo) = web.strip_prefix("https://github.com/")?.split_once('/')?;
    (crate::gitref::name_ok(owner) && crate::gitref::name_ok(repo)).then(|| (owner.to_string(), repo.to_string()))
}

/// The package in `dir`, with its files; `path`: where it is, or goes, in the repo.
pub fn package(git: &Git, dir: &Path, in_repo: bool, path: String) -> Result<Package> {
    let files = if in_repo {
        paths(&git_out(git, dir, &["ls-files", "-z", "--cached", "--others", "--exclude-standard", "--", "."])?)
    } else {
        crate::globs::files(dir, "**", false)
    };
    let mut files: Vec<String> = files.into_iter().filter(|f| dir.join(f).symlink_metadata().is_ok_and(|m| !m.is_dir())).collect();
    files.sort();
    files.dedup();
    let name = path.rsplit('/').next().unwrap_or_default().to_string();
    // (The names the list takes: community-update.sh, before it signs.)
    ensure!(crate::gitref::name_ok(&name), "{name:?} can't be a package's name: letters, digits, `-`, `_` and `.`");
    ensure!(files.iter().any(|f| !f.contains('/') && oldnames::find_in(dir, RECIPE_FILE).ends_with(f)), "{}: git ignores its {RECIPE_FILE}, so it wouldn't be published", dir.display());
    Ok(Package { name, dir: dir.to_path_buf(), path, files })
}

// ---- What may not become public ----

/// Refuses a package with a secret in it, or one that takes a file from outside its folder.
pub fn refuse(p: &Package) -> Result<()> {
    let mut secrets: Vec<String> = p.files.iter().filter_map(|f| image::secret(f, &p.dir.join(f)).map(|why| format!("{}/{f}: {why}", p.path))).collect();
    let file = oldnames::find_in(&p.dir, RECIPE_FILE);
    let shown = format!("{}/{}", p.path, file.file_name().unwrap_or_default().to_string_lossy());
    let text = std::fs::read_to_string(&file).with_context(|| format!("reading {}", file.display()))?;
    if crate::secrets::mentioned(&text) {
        secrets.push(format!("{shown}: it has a secret, which only the computers it's sealed for can open"));
    }
    // (One that doesn't read is said so by the test.)
    let value: Value = crate::yaml_text::from_str(&text).unwrap_or(Value::Null);
    let mut named = BTreeSet::new();
    secret_variables(&value, &mut named);
    secrets.extend(named.iter().map(|k| format!("{shown}: {k} looks like a secret")));
    if !secrets.is_empty() {
        return Err(coded_hint(Code::Denied, format!("{} has a secret in it, and everyone could read it. Nothing was published:\n  {}", p.name, secrets.join("\n  ")), "Take it out of the package's folder, or name its file in .gitignore. One that was ever public needs replacing."));
    }
    let outside = outside(p, &value);
    if !outside.is_empty() {
        return Err(coded_hint(Code::Denied, format!("{} takes files from outside its folder, which its repo wouldn't have. Nothing was published:\n  {}", p.name, outside.join("\n  ")), format!("Copy them into {}.", p.dir.display())));
    }
    Ok(())
}

/// Refuses a package that installs a program from its repo and not from its folder, where it was
/// tried; says the lines to add.
pub fn same_from_its_folder(p: &Package, in_catalog: impl Fn(&str) -> Result<bool>) -> Result<()> {
    let file = oldnames::find_in(&p.dir, RECIPE_FILE);
    let text = std::fs::read_to_string(&file).with_context(|| format!("reading {}", file.display()))?;
    let Some(program) = super::fork::program_left_out(&text, &p.name, in_catalog)? else { return Ok(()) };
    let (lines, place) = if crate::lang::is(&text) {
        let lines = vec![format!("from nixpkgs import {program}"), program.clone()];
        let place = format!("`{}` at the top, and `{program}` in `packages`", lines[0]);
        (lines, place)
    } else {
        (vec![format!("- {program}")], format!("`- {program}` under `packages:`"))
    };
    Err(crate::errors::reasoned(
        Code::Failed,
        "program_not_listed",
        format!("{} lists packages and not {program}. From GitHub it installs {program} from the catalog too; from its folder in your own file, only what it lists. Nothing was published", p.name),
        format!("Add in {}: {place}. If {program} isn't meant, give the folder another name", file.display()),
        serde_json::json!({ "package": p.name, "program": program, "lines": lines }),
    ))
}

/// Environment variables whose name or value says they're secret, with a value written out.
fn secret_variables(v: &Value, out: &mut BTreeSet<String>) {
    match v {
        Value::Mapping(m) => {
            for (k, v) in m {
                if let (Some(k), Value::String(v)) = (k.as_str(), v)
                    && k.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
                    && !v.starts_with(['$', '/'])
                    && image::secret_variable(k, v)
                {
                    out.insert(k.to_string());
                }
                secret_variables(v, out);
            }
        }
        Value::Sequence(s) => s.iter().for_each(|v| secret_variables(v, out)),
        _ => {}
    }
}

/// What a package file names, and links in the folder, that lead outside it.
fn outside(p: &Package, value: &Value) -> Vec<String> {
    let mut named = Vec::new();
    for k in ["source", "patches", "bundle"] {
        local_files(value.get(k), &mut named);
    }
    for f in value.get("files").and_then(Value::as_mapping).into_iter().flat_map(|m| m.values()) {
        named.extend(f.get("source").and_then(Value::as_str).filter(|s| is_local(s)).map(String::from));
    }
    let mut out: Vec<String> = named.into_iter().filter(|n| !inside(&p.dir, &p.dir, n)).map(|n| format!("{RECIPE_FILE} names {n}")).collect();
    for f in &p.files {
        let at = p.dir.join(f);
        if let Ok(to) = std::fs::read_link(&at)
            && !inside(&p.dir, at.parent().unwrap_or(&p.dir), &to.to_string_lossy())
        {
            out.push(format!("{f} is a link to {}", to.display()));
        }
    }
    out
}

fn is_local(s: &str) -> bool {
    !s.contains("://") && !s.starts_with("github:") && !s.starts_with("git+")
}

fn local_files(v: Option<&Value>, out: &mut Vec<String>) {
    match v {
        Some(Value::String(s)) if is_local(s) => out.push(s.clone()),
        Some(Value::Sequence(s)) => s.iter().for_each(|v| local_files(Some(v), out)),
        Some(Value::Mapping(m)) => match m.get("path") {
            Some(p) => local_files(Some(p), out),
            None if m.contains_key("url") || m.contains_key("github") => {}
            None => m.values().for_each(|v| local_files(Some(v), out)),
        },
        _ => {}
    }
}

/// Whether `named`, from `from`, is in `dir`, as written and with links followed.
fn inside(dir: &Path, from: &Path, named: &str) -> bool {
    if named.starts_with(['/', '~']) {
        return false;
    }
    let mut at = from.to_path_buf();
    for c in Path::new(named).components() {
        match c {
            std::path::Component::ParentDir => {
                at.pop();
            }
            std::path::Component::CurDir => {}
            c => at.push(c),
        }
    }
    at.starts_with(dir) && from.join(named).canonicalize().map_or(true, |p| p.starts_with(dir))
}

/// What's secret in the commits `range` names (`git rev-list`'s arguments), files gone since too.
pub fn secrets_in(co: &Checkout, range: &[&str]) -> Result<Vec<String>> {
    let mut args = vec!["rev-list", "--objects"];
    args.extend_from_slice(range);
    let objects = co.git(&args)?;
    let mut cat = co.command().args(["cat-file", "--batch"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().context("running git")?;
    let (mut ask, mut answer) = (cat.stdin.take().context("git's input")?, BufReader::new(cat.stdout.take().context("git's output")?));
    let mut out = BTreeSet::new();
    for (id, path) in objects.lines().filter_map(|l| l.split_once(' ')).filter(|(_, p)| !p.is_empty()) {
        writeln!(ask, "{id}")?;
        ask.flush()?;
        // `<id> <type> <size>`, that many bytes, and a line's end.
        let mut head = String::new();
        answer.read_line(&mut head)?;
        let mut said = head.split_whitespace().skip(1);
        let (Some(kind), Some(size)) = (said.next(), said.next().and_then(|s| s.parse::<u64>().ok())) else { bail!("git has no object {id}") };
        let mut data = Vec::new();
        (&mut answer).take(size.min(4 << 20)).read_to_end(&mut data)?;
        std::io::copy(&mut (&mut answer).take(size - data.len() as u64 + 1), &mut std::io::sink())?;
        if kind == "blob"
            && let Some(why) = image::secret_in(path, if size > 4 << 20 { &[] } else { &data })
        {
            out.insert(format!("{path}: {why}"));
        }
    }
    drop(ask);
    let _ = cat.wait();
    Ok(out.into_iter().collect())
}

// ---- Your checkout and GitHub ----

/// Where your checkout stands beside GitHub.
pub struct Standing {
    /// The commit GitHub's branch is at; None: it has no commits.
    pub theirs: Option<String>,
    /// Commits here that aren't there, by their first lines.
    pub ahead: Vec<String>,
}

const PULL: &str = "git pull --rebase --autostash";

/// Refuses a checkout with other changes than the packages', or with commits GitHub's branch
/// doesn't go on to; says which command helps.
pub fn standing(co: &Checkout, branch: Option<&str>, packages: &[Package]) -> Result<Standing> {
    let ours = |f: &String| packages.iter().any(|p| f.strip_prefix(&p.path).is_some_and(|r| r.starts_with('/')));
    let list = |f: &[String]| { let more = f.len().saturating_sub(5); format!("{}{}", f.iter().take(5).cloned().collect::<Vec<_>>().join(", "), if more > 0 { format!(" and {more} more") } else { String::new() }) };
    let full = format!("github.com/{}/{}", co.owner, co.repo);
    let conflict = |m: String, h: String| coded_hint(Code::Conflict, format!("{m}. Nothing was published"), h);
    let Ok(on) = co.git(&["symbolic-ref", "--short", "-q", "HEAD"]).map(|b| b.trim().to_string()) else {
        return Err(conflict(format!("{} is on no branch", co.dir.display()), format!("git switch {}", branch.unwrap_or("main"))));
    };
    if let Some(b) = branch.filter(|b| *b != on) {
        return Err(conflict(format!("{} is on the branch {on}, and nami's list reads {full}'s default branch, {b}", co.dir.display()), format!("git switch {b}")));
    }
    if co.git(&["rev-parse", "-q", "--verify", "MERGE_HEAD"]).is_ok() {
        return Err(conflict(format!("{} is in the middle of a merge", co.dir.display()), "Finish it (git commit), or undo it (git merge --abort)".into()));
    }
    let born = !co.empty();
    let changed = if born { co.git(&["diff", "--name-only", "--no-renames", "-z", "HEAD"])? } else { co.git(&["ls-files", "-z"])? };
    let other: Vec<String> = paths(changed.as_bytes()).into_iter().filter(|f| !ours(f)).collect();
    if !other.is_empty() {
        return Err(conflict(format!("{} has changes outside the package that aren't committed: {}", co.dir.display(), list(&other)), "Commit them (git commit), or put them aside (git stash)".into()));
    }
    let heads = co.git(&["ls-remote", "origin", &format!("refs/heads/{on}")]).with_context(|| format!("looking at {full}"))?;
    let theirs = heads.split_whitespace().next().map(String::from);
    if let Some(t) = &theirs {
        let has = |c: &str| co.git(&["cat-file", "-e", &format!("{c}^{{commit}}")]).is_ok();
        if !born || !has(t) || co.git(&["merge-base", "--is-ancestor", t, "HEAD"]).is_err() {
            return Err(conflict(format!("{full} has commits that {} doesn't have", co.dir.display()), PULL.into()));
        }
    }
    let mut ahead = Vec::new();
    if born {
        let range = theirs.as_ref().map_or("HEAD".to_string(), |t| format!("{t}..HEAD"));
        ahead = co.git(&["log", "--format=%h %s", &range])?.lines().map(String::from).collect();
        if !ahead.is_empty() {
            let files: BTreeSet<String> = paths(co.git(&["log", "-m", "-z", "--name-only", "--no-renames", "--format=", &range])?.as_bytes()).into_iter().collect();
            let other: Vec<String> = files.into_iter().filter(|f| !ours(f)).collect();
            if !other.is_empty() {
                return Err(conflict(format!("{} commits here aren't on {full} and change files outside the package: {}", ahead.len(), list(&other)), "Push them first: git push -u origin HEAD".into()));
            }
            let secrets = secrets_in(co, &[&range])?;
            if !secrets.is_empty() {
                return Err(coded_hint(Code::Denied, format!("commits here that aren't on {full} have a secret in them. Nothing was published:\n  {}", secrets.join("\n  ")), format!("Take the file out of those commits: git reset --soft {}, then publish again", theirs.as_deref().map_or("<the first one>", |t| &t[..12]))));
            }
        }
    }
    Ok(Standing { theirs, ahead })
}

/// Refuses to make a repo public whose history has a secret in it, or isn't all here to look at.
pub fn history(co: &Checkout) -> Result<usize> {
    let full = format!("github.com/{}/{}", co.owner, co.repo);
    let not_here = |hint: &str| coded_hint(Code::Conflict, format!("{full}'s whole history would become public, and {} doesn't have all of it to look through. Nothing was published", co.dir.display()), hint);
    if co.git(&["rev-parse", "--is-shallow-repository"])?.trim() == "true" {
        return Err(not_here("git fetch --unshallow"));
    }
    for l in co.git(&["ls-remote", "origin", "refs/heads/*", "refs/tags/*"])?.lines() {
        if co.git(&["cat-file", "-e", l.split_whitespace().next().unwrap_or_default()]).is_err() {
            return Err(not_here("git fetch --tags origin '+refs/heads/*:refs/remotes/origin/*'"));
        }
    }
    let secrets = secrets_in(co, &["--all"])?;
    if !secrets.is_empty() {
        return Err(coded_hint(Code::Denied, format!("{full}'s history has a secret in it, and all of it would become public. Nothing was published:\n  {}", secrets.join("\n  ")), "Publish a copy in another repo instead: nami package publish --github=<repo>"));
    }
    Ok(co.git(&["rev-list", "--count", "--all"])?.trim().parse().unwrap_or_default())
}

// ---- What changes on GitHub ----

#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    New,
    Changed,
    Removed,
    Unchanged,
}

/// Each file of the package beside the commit `theirs` of its repo.
pub fn states(co: &Checkout, theirs: Option<&str>, p: &Package) -> Result<BTreeMap<String, State>> {
    let mut out: BTreeMap<String, State> = p.files.iter().map(|f| (format!("{}/{f}", p.path), State::New)).collect();
    let Some(t) = theirs else { return Ok(out) };
    for f in paths(co.git(&["ls-tree", "-r", "-z", "--name-only", t, "--", &p.path])?.as_bytes()) {
        let here = out.contains_key(&f);
        out.insert(f, if here { State::Unchanged } else { State::Removed });
    }
    for f in paths(co.git(&["diff", "--name-only", "--no-renames", "-z", t, "--", &p.path])?.as_bytes()) {
        if out.get(&f) == Some(&State::Unchanged) {
            out.insert(f, State::Changed);
        }
    }
    Ok(out)
}

/// The same of a copy: beside nami's checkout of your repo, which is as GitHub has it.
pub fn copy_states(co: Option<&Path>, p: &Package) -> BTreeMap<String, State> {
    let there = co.map(|c| c.join(&p.path)).filter(|d| d.is_dir());
    let mut out: BTreeMap<String, State> = p
        .files
        .iter()
        .map(|f| {
            let state = match there.as_ref().map(|d| d.join(f)).filter(|t| t.symlink_metadata().is_ok()) {
                None => State::New,
                Some(t) if mark(&t) == mark(&p.dir.join(f)) => State::Unchanged,
                Some(_) => State::Changed,
            };
            (format!("{}/{f}", p.path), state)
        })
        .collect();
    for f in there.iter().flat_map(|d| crate::globs::files(d, "**", true)) {
        out.entry(format!("{}/{f}", p.path)).or_insert(State::Removed);
    }
    out
}

/// A file as git keeps it: a link's target, or its bytes and whether it runs.
fn mark(at: &Path) -> Option<(bool, Vec<u8>)> {
    use std::os::unix::fs::PermissionsExt;
    match std::fs::read_link(at) {
        Ok(to) => Some((false, to.to_string_lossy().into_owned().into_bytes())),
        Err(_) => Some((at.metadata().ok()?.permissions().mode() & 0o100 != 0, std::fs::read(at).ok()?)),
    }
}

/// The packages' files as they are now: another digest when one changes between the test and the yes.
pub fn digest(packages: &[Package]) -> String {
    let mut all = String::new();
    for (p, f) in packages.iter().flat_map(|p| p.files.iter().map(move |f| (p, f))) {
        let m = mark(&p.dir.join(f));
        all += &format!("{:?} {:?}\n", format!("{}/{f}", p.path), m.map(|(x, data)| (x, crate::catalog::sha256_hex(&data))));
    }
    crate::catalog::sha256_hex(all.as_bytes())
}

/// Whether the last commit on GitHub that touched a copy is one nami made: else someone changed it
/// there, and a new copy would undo that.
pub fn changed_there(co: &Checkout, p: &Package) -> Result<Option<String>> {
    let last = co.git(&["log", "-1", "--format=%h %s", "--", &p.path])?;
    let last = last.trim();
    let subject = last.split_once(' ').map_or("", |(_, s)| s);
    let ours = subject.is_empty() || subject.starts_with("Publish ") || subject.starts_with(&format!("{}: a copy of ", p.name)) || subject.starts_with(&format!("{}: changes from ", p.name));
    Ok((!ours).then(|| last.to_string()))
}

/// The package's folder in nami's checkout of your repo, exactly its files.
pub fn copy_into(co: &Path, p: &Package) -> Result<()> {
    let to = co.join(&p.path);
    if to.exists() {
        std::fs::remove_dir_all(&to)?;
    }
    for f in &p.files {
        let (from, at) = (p.dir.join(f), to.join(f));
        std::fs::create_dir_all(at.parent().unwrap_or(&to))?;
        match std::fs::read_link(&from) {
            Ok(l) => std::os::unix::fs::symlink(l, &at)?,
            Err(_) => {
                std::fs::copy(&from, &at).with_context(|| format!("copying {f}"))?;
            }
        }
    }
    Ok(())
}

// ---- The files as the daily run has them ----

/// The repo's packages as the daily run unpacks them (community-discover.py's `unpack`): packages/
/// and examples, files alone, no links, none marked to run. `repo`: a checkout, whose other
/// packages one may list. Refused when the daily run leaves the repo out for their size. Gone when
/// it's dropped.
pub struct Unpacked(pub PathBuf);

impl Drop for Unpacked {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub fn unpack(to: PathBuf, repo: Option<&Checkout>, packages: &[Package]) -> Result<Unpacked> {
    if to.exists() {
        std::fs::remove_dir_all(&to)?;
    }
    std::fs::create_dir_all(&to)?;
    let u = Unpacked(to.canonicalize()?);
    let ours = |f: &str| packages.iter().any(|p| f.strip_prefix(&p.path).is_some_and(|r| r.starts_with('/')));
    let mut all: Vec<(String, PathBuf)> = Vec::new();
    if let Some(co) = repo {
        let tracked = paths(co.git(&["ls-files", "-z"])?.as_bytes());
        all.extend(tracked.into_iter().filter(|f| (f.starts_with("packages/") || f.starts_with("examples")) && !ours(f)).map(|f| { let at = co.dir.join(&f); (f, at) }));
    }
    all.extend(packages.iter().flat_map(|p| p.files.iter().map(|f| (format!("{}/{f}", p.path), p.dir.join(f)))));
    let (mut bytes, mut made) = (0, BTreeSet::new());
    for (f, at) in all {
        let Ok(m) = at.symlink_metadata() else { continue };
        if !m.is_file() {
            continue;
        }
        bytes += m.len();
        made.extend(Path::new(&f).ancestors().filter(|a| !a.as_os_str().is_empty()).map(Path::to_path_buf));
        ensure!(
            bytes <= MAX_KEPT && made.len() <= MAX_FILES,
            coded(Code::Denied, format!("the repo's packages/ and examples would have more than {} MB or {MAX_FILES} files and folders, and nami's list leaves such a repo out. Nothing was published", MAX_KEPT >> 20))
        );
        let to = u.0.join(&f);
        std::fs::create_dir_all(to.parent().unwrap_or(&u.0))?;
        std::fs::write(&to, std::fs::read(&at).with_context(|| format!("reading {f}"))?)?;
    }
    Ok(u)
}

/// Refuses packages too big for the daily run.
pub fn size(repo_kb: u64, packages: &[Package]) -> Result<()> {
    let bytes: u64 = packages.iter().flat_map(|p| p.files.iter().filter_map(|f| p.dir.join(f).symlink_metadata().ok().map(|m| m.len()))).sum();
    if repo_kb.max(bytes / 1024) > MAX_KB {
        return Err(coded(Code::Denied, format!("the repo has {} MB, and nami's list takes repos up to {} MB. Nothing was published", repo_kb.max(bytes / 1024) / 1000, MAX_KB / 1000)));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str, files: &[(&str, &str)]) -> PathBuf {
        let d = std::env::temp_dir().join(format!("nami-publish-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        for (f, t) in files {
            std::fs::create_dir_all(d.join(f).parent().unwrap()).unwrap();
            std::fs::write(d.join(f), t).unwrap();
        }
        d.canonicalize().unwrap()
    }

    fn of(dir: &Path) -> Package {
        Package { name: "x".into(), dir: dir.into(), path: "packages/x".into(), files: crate::globs::files(dir, "**", false) }
    }

    #[test]
    fn as_the_daily_runs_script_has_it() {
        let script = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("packaging/community-discover.py")).unwrap();
        assert!(script.contains("TOPICS = [\"nami-packages\", \"nami-recipes\"]") && TOPICS == ["nami-packages", "nami-recipes"]);
        assert!(script.contains("MAX_KB = 50_000") && MAX_KB == 50_000);
        assert!(script.contains("MAX_KEPT = 20 << 20") && MAX_KEPT == 20 << 20);
        assert!(script.contains("MAX_FILES = 5000") && MAX_FILES == 5000);
        assert!(script.contains("rel.startswith(\"packages/\") or rel.startswith(\"examples\")"));
    }

    #[test]
    fn packages_are_found_by_folder_and_by_name() {
        let d = folder("find", &[("packages/a/package.nami", ""), ("packages/b/package.nami", ""), ("packages/none/x", ""), ("yours/c/package.nami", ""), ("sub/x", "")]);
        let names = |what: Option<&str>, here: &Path| find(what, here, Some(&d), Some(&d.join("yours"))).map(|f| f.iter().map(|p| p.strip_prefix(&d).unwrap().display().to_string()).collect::<Vec<_>>());
        assert_eq!(names(None, &d).unwrap(), ["packages/a", "packages/b"]);
        assert_eq!(names(None, &d.join("sub")).unwrap(), ["packages/a", "packages/b"], "from the repo's top");
        assert_eq!(names(None, &d.join("packages/a")).unwrap(), ["packages/a"]);
        assert_eq!(names(Some("b"), &d).unwrap(), ["packages/b"]);
        assert_eq!(names(Some("./packages/b"), &d).unwrap(), ["packages/b"]);
        assert_eq!(names(Some("packages/b/package.nami"), &d).unwrap(), ["packages/b"]);
        assert_eq!(names(Some("c"), &d).unwrap(), ["yours/c"]);
        for w in ["none", "../x", "./packages/none"] {
            assert_eq!(crate::errors::classify(&names(Some(w), &d).unwrap_err()).0, Code::NotFound, "{w}");
        }
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn secrets_and_files_outside_are_refused() {
        let ok = "package x {\n\tversion 1\n\tsource ./src\n\tpatches [\n\t\t./a.patch\n\t]\n}\n";
        let d = folder("refuse", &[("package.nami", ok), ("src/main.c", "int main;"), ("a.patch", "")]);
        refuse(&of(&d)).unwrap();
        let refused = |f: &str, text: &str| {
            let was = std::fs::read(d.join(f)).ok();
            std::fs::write(d.join(f), text).unwrap();
            let e = refuse(&of(&d)).map_err(|e| (crate::errors::classify(&e).0, format!("{e:#}")));
            match was { Some(w) => std::fs::write(d.join(f), w).unwrap(), None => std::fs::remove_file(d.join(f)).unwrap() }
            let (code, said) = e.expect_err(text);
            assert_eq!(code, Code::Denied);
            assert!(said.contains("Nothing was published"), "{said}");
            said
        };
        assert!(refused(".env", "A=1").contains("packages/x/.env"));
        assert!(refused("src/id_ed25519", "x").contains("a private key"));
        assert!(refused("package.nami", "package x {\n\tversion 1\n\tsource ./src\n\tenvironment {\n\t\tAPI_TOKEN \"abc\"\n\t}\n}\n").contains("API_TOKEN"));
        assert!(refused("package.nami", "package x {\n\tversion 1\n\tsource ../shared\n}\n").contains("names ../shared"));
        assert!(refused("package.nami", "package x {\n\tfiles {\n\t\t/etc/x {\n\t\t\tsource /home/ada/x\n\t\t}\n\t}\n}\n").contains("/home/ada/x"));
        std::os::unix::fs::symlink("../../etc/hostname", d.join("src/link")).unwrap();
        assert!(format!("{:#}", refuse(&of(&d)).unwrap_err()).contains("src/link is a link to"));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_program_only_people_who_install_it_get() {
        let known = |n: &str| Ok(n == "x");
        for (text, fixed) in [
            ("from nixpkgs import {\n\tbat\n\tfd\n}\n\npackage x {\n\tpackages {\n\t\tbat\n\t\tfd\n\t}\n}\n", "from nixpkgs import {\n\tbat\n\tfd\n}\nfrom nixpkgs import x\n\npackage x {\n\tpackages {\n\t\tbat\n\t\tfd\n\t\tx\n\t}\n}\n"),
            ("packages:\n  - fd\n", "packages:\n  - fd\n  - x\n"),
        ] {
            let d = folder(&format!("left-out-{}", text.len()), &[("package.nami", text)]);
            let e = crate::errors::json_of(&same_from_its_folder(&of(&d), known).unwrap_err())["error"].clone();
            // The lines it names are the ones that make it right.
            for l in e["lines"].as_array().unwrap() {
                assert!(fixed.lines().any(|f| f.trim() == l.as_str().unwrap()), "{e}");
                assert!(e["hint"].as_str().unwrap().contains(&format!("`{}`", l.as_str().unwrap())), "{e}");
            }
            same_from_its_folder(&of(&d), |_| Ok(false)).unwrap();
            crate::yaml_text::from_str(fixed).unwrap();
            std::fs::write(d.join("package.nami"), fixed).unwrap();
            same_from_its_folder(&of(&d), known).unwrap();
            std::fs::remove_dir_all(&d).unwrap();
        }
    }

    #[test]
    fn unpacked_as_the_daily_run_does() {
        use std::os::unix::fs::PermissionsExt;
        let d = folder("unpack", &[("package.nami", "x"), ("run.sh", "x")]);
        std::fs::set_permissions(d.join("run.sh"), std::fs::Permissions::from_mode(0o755)).unwrap();
        std::os::unix::fs::symlink("run.sh", d.join("link")).unwrap();
        let p = of(&d);
        assert_eq!(p.files, ["link", "package.nami", "run.sh"]);
        let u = unpack(d.with_extension("out"), None, std::slice::from_ref(&p)).unwrap();
        let at = u.0.clone();
        assert!(at.join("packages/x/package.nami").is_file() && !at.join("packages/x/link").exists());
        assert_eq!(at.join("packages/x/run.sh").metadata().unwrap().permissions().mode() & 0o111, 0, "a file marked to run isn't there");
        drop(u);
        assert!(!at.exists());
        let before = digest(std::slice::from_ref(&p));
        std::fs::write(d.join("run.sh"), "y").unwrap();
        assert_ne!(before, digest(&[p]));
        std::fs::remove_dir_all(&d).unwrap();
    }
}
