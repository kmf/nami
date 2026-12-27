//! Programs from a repository's releases: `github:sharkdp/bat`, `gitlab:gitlab-org/cli`,
//! `forgejo:codeberg.org/mergiraf/mergiraf`; in a file, `from github import sharkdp/bat`.
//!
//! - The newest release, never a prerelease, or the newest a version matches (`bat 0.27`).
//! - Its file for this computer, chosen by its name (assets.rs). Two that fit equally well, or
//!   none, stop it with the list and a package file that names one.
//! - Held to a sha256: GitHub's own of the file, else a checksum file's of the same release,
//!   else the first download's; which it was is said, and kept in nami.lock.
//! - nami.lock has the release and its file for each kind of computer (`releases`), so one lock
//!   is one version on all of them, and `--locked` asks no one.
//! - Unpacked and patched in the store (files.rs). Nothing of a download runs.
//!
//! `github:owner/repo` is a repository's releases; anything after it is something in the
//! repository: `github:owner/repo/packages/name` a community package (community.rs),
//! `github:owner/repo#name` one its project.nami or flake.nix provides (ops.rs).

pub mod assets;
pub mod files;
pub mod forge;

use std::collections::BTreeMap;

use anyhow::{anyhow, bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};

use crate::build::Builder;
use crate::index::Index;
use crate::lock::{Lock, Locked};
use crate::prefetch::{Check, File as Fetch, Item};
use crate::profile::Entry;
use crate::store::{base_name, Store};
use assets::{Miss, System};
use forge::{Checksums, Get, Release, Releases};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Forge {
    Github,
    Gitlab,
    Forgejo,
}

impl Forge {
    pub const ALL: [Forge; 3] = [Forge::Github, Forge::Gitlab, Forge::Forgejo];

    /// Its word in an import, and before the `:` of an address.
    pub fn source(self) -> &'static str {
        match self {
            Forge::Github => "github",
            Forge::Gitlab => "gitlab",
            Forge::Forgejo => "forgejo",
        }
    }

    pub fn called(self) -> &'static str {
        match self {
            Forge::Github => "GitHub",
            Forge::Gitlab => "GitLab",
            Forge::Forgejo => "Forgejo",
        }
    }

    pub fn by_source(s: &str) -> Option<Forge> {
        Forge::ALL.into_iter().find(|f| f.source() == s)
    }

    /// How one is written, for messages.
    pub fn form(self) -> &'static str {
        match self {
            Forge::Github => "github:owner/repo",
            Forge::Gitlab => "gitlab:group/project",
            Forge::Forgejo => "forgejo:codeberg.org/owner/repo",
        }
    }
}

/// A repository whose releases have a program, and the version asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Address {
    pub forge: Forge,
    /// `github.com`, `codeberg.org`.
    pub host: String,
    /// `sharkdp/bat`; on GitLab a group can have groups.
    pub repo: String,
    pub version: Option<String>,
}

impl Address {
    /// The repository's own name.
    pub fn name(&self) -> &str {
        self.repo.rsplit('/').next().unwrap_or(&self.repo)
    }

    /// `github.com/sharkdp/bat`.
    pub fn web(&self) -> String {
        format!("{}/{}", self.host, self.repo)
    }

    /// The entry without its version.
    pub fn plain(&self) -> String {
        match self.forge {
            Forge::Forgejo => format!("forgejo:{}/{}", self.host, self.repo),
            f => format!("{}:{}", f.source(), self.repo),
        }
    }
}

fn name_ok(n: &str) -> bool {
    !n.is_empty() && n.len() <= 255 && n != "." && n != ".." && !n.starts_with('-') && !n.ends_with(".git") && n.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

fn host_ok(h: &str) -> bool {
    h.contains('.') && h.split('.').all(|p| !p.is_empty() && !p.starts_with('-') && p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
}

fn version_ok(v: &str) -> bool {
    !v.is_empty() && v.len() <= 100 && v.starts_with(|c: char| c.is_ascii_alphanumeric()) && v.bytes().all(|b| b.is_ascii_alphanumeric() || b"._+-~".contains(&b))
}

/// `github:sharkdp/bat`, `github:sharkdp/bat@0.27`, `gitlab:group/sub/project`,
/// `forgejo:codeberg.org/owner/repo`. None for anything else, what's in a repository included.
pub fn parse(entry: &str) -> Option<Address> {
    let (source, rest) = entry.split_once(':')?;
    let forge = Forge::by_source(source)?;
    let (path, version) = match rest.split_once('@') {
        Some((p, v)) => (p, Some(v)),
        None => (rest, None),
    };
    if version.is_some_and(|v| !version_ok(v)) {
        return None;
    }
    let (host, repo) = match forge {
        Forge::Github => ("github.com", path),
        Forge::Gitlab => ("gitlab.com", path),
        Forge::Forgejo => path.split_once('/').filter(|(h, _)| host_ok(h))?,
    };
    let parts = repo.split('/').count();
    if !repo.split('/').all(name_ok) || if forge == Forge::Gitlab { !(2..=20).contains(&parts) } else { parts != 2 } {
        return None;
    }
    // (`github:ada/work.nami` is written like a set of a repository's.)
    if forge == Forge::Github && crate::oldnames::extension_end(repo).is_some() {
        return None;
    }
    Some(Address { forge, host: host.to_string(), repo: repo.to_string(), version: version.map(String::from) })
}

/// Whether `entry` names a repository's releases, well or badly written.
pub fn is_release(entry: &str) -> bool {
    entry.starts_with("gitlab:") || entry.starts_with("forgejo:") || (entry.starts_with("github:") && parse(entry).is_some())
}

/// What's wrong with an entry of one of these sources that isn't an address, for `nami check`.
pub fn problem(entry: &str) -> Option<(String, String)> {
    let forge = Forge::by_source(entry.split_once(':')?.0)?;
    if parse(entry).is_some() {
        return None;
    }
    let rest = &entry[forge.source().len() + 1..];
    let why = match forge {
        Forge::Forgejo if !rest.split('/').next().is_some_and(host_ok) => "a Forgejo repository is written with its server first".to_string(),
        Forge::Github => "a repository's releases are owner/repo, with nothing after it".into(),
        _ => format!("not a repository {} can have", forge.called()),
    };
    Some((format!("{entry}: {why}: {}", forge.form()), format!("`nami info {}` shows its newest release", forge.form())))
}

fn address(entry: &str) -> Result<Address> {
    parse(entry).ok_or_else(|| {
        let (message, hint) = problem(entry).unwrap_or_else(|| (format!("{entry}: not a repository's address"), String::new()));
        crate::errors::coded_hint(crate::errors::Code::InvalidFile, message, hint)
    })
}

// ---------- in nami.lock ----------

/// A release in nami.lock, with its file for each kind of computer that has one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pin {
    pub tag: String,
    pub version: String,
    pub files: BTreeMap<String, PinnedFile>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinnedFile {
    pub url: String,
    pub sha256: String,
    /// Whose word the sha256 is: `github`, a checksum file of the release (`SHA256SUMS`), or
    /// `first download`.
    pub by: String,
}

const BY_GITHUB: &str = "github";
const BY_US: &str = "first download";

/// Where a sha256 is from, in words.
fn by_words(by: &str) -> String {
    match by {
        BY_GITHUB => "its sha256 is GitHub's, made as the file was uploaded".into(),
        BY_US => "the release publishes no sha256: nami.lock has this first download's".into(),
        file => format!("its sha256 is from {file}, a file of the same release"),
    }
}

impl Pin {
    /// A pin is used only for the repository it's of: a file downloaded from there, by a tag
    /// and a version nami can use.
    fn fits(&self, of: &Address) -> bool {
        let from = format!("https://{}/", of.host);
        version_ok(&self.version) && forge::valid_tag(&self.tag) && self.files.values().all(|f| f.url.starts_with(&from) && !f.url.contains("..") && crate::keep::is_sha256(&f.sha256))
    }

    fn here(&self) -> Option<&PinnedFile> {
        self.files.get(System::here().name())
    }
}

/// Whether what nami.lock has for `github:owner/repo` is from before that meant its releases:
/// built from a commit of the repository, by its own package. It goes on as it was.
pub fn was_a_package(locked: Option<&Locked>) -> bool {
    locked.and_then(|l| l.rev.as_deref()).is_some_and(|r| r.len() == 40 && r.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Said when it does.
pub fn say_package(entry: &str) {
    crate::say!("{entry} is built from the repository's own package, as nami.lock has it. Write it {entry}#<name>: {entry} alone is the repository's releases");
}

// ---------- installing ----------

/// One installed: its entry, and what nami.lock has of it.
pub struct Installed {
    pub entry: Entry,
    pub locked: Locked,
    pub pin: Option<Pin>,
}

/// `entry` as nami.lock (`old`) has it, or its newest release that fits when it has none, or
/// with `upgrade`. `locked`: only what nami.lock has.
pub fn install<'i>(builder: &dyn Fn(&'i Index) -> Builder<'i>, index: &dyn Fn() -> Result<&'i Index>, store: &Store, entry: &str, old: &Lock, locked: bool, upgrade: bool) -> Result<Installed> {
    let of = address(entry)?;
    let had = old.packages.get(entry);
    let pin = old.releases.get(entry).filter(|p| p.fits(&of));
    let as_it_is = |l: &Locked| Installed { entry: Entry { attr: entry.to_string(), name: l.name.clone(), paths: l.paths.clone() }, locked: l.clone(), pin: pin.cloned() };
    let is_here = had.filter(|l| !l.paths.is_empty() && l.paths.iter().all(|p| store.is_valid(base_name(p))));
    if let Some(l) = is_here.filter(|_| !upgrade) {
        return Ok(as_it_is(l));
    }
    if locked || crate::layers::mode() == crate::layers::Mode::Offline {
        let p = pin.with_context(|| format!("{entry} isn't in nami.lock; run without --locked to add it"))?;
        p.here().with_context(|| format!("{entry}: nami.lock has release {} for {}, not for this computer ({}); run without --locked to add it", p.tag, p.files.keys().cloned().collect::<Vec<_>>().join(", "), System::here().name()))?;
    }
    let get: Get = &forge::fetch;
    let releases = Releases { get, of: &of };
    // An upgrade: whether there's a newer one, before anything is fetched.
    let mut newer: Option<Release> = None;
    if let (true, Some(p)) = (upgrade && !locked, pin) {
        let look = || -> Result<Option<Release>> {
            match &of.version {
                None => {
                    let tag = releases.newest_tag()?;
                    if tag == p.tag { Ok(None) } else { releases.at(&tag) }
                }
                Some(v) => Ok(Some(releases.matching(v)?).filter(|r| r.tag != p.tag)),
            }
        };
        match look() {
            Ok(r) => newer = r,
            // (A repository that's gone holds back no other upgrade: what's pinned is still had.)
            Err(e) => crate::say!("{entry}: couldn't look for a newer release ({}); it stays at {}", forge::not_reached(&e).unwrap_or_else(|| format!("{e:#}")), p.version),
        }
    }
    let index = index()?;
    let b = builder(index);
    let cx = crate::langs::Cx::new(&b, index);
    if let (Some(r), Some(p)) = (&newer, pin) {
        match fresh(&cx, &of, r, get, Some(p)) {
            Ok((path, new)) => {
                crate::say!("{entry}: {} → {} (release {} of {})", p.version, new.version, new.tag, of.web());
                return Ok(done(entry, &of, path, new));
            }
            // A release whose files are still being added, or that has none for this computer.
            Err(e) if e.is::<NoFile>() => crate::say!("{entry}: release {} has no file for {}; it stays at {}", r.tag, System::here().said(), p.version),
            Err(e) => return Err(e),
        }
    }
    match pin {
        Some(p) => {
            if let Some(l) = is_here {
                return Ok(as_it_is(l));
            }
            let Some(f) = p.here() else {
                // Pinned on another kind of computer, whose release has none of its files known
                // for this one: the same release's.
                let r = releases.at(&p.tag).map_err(|e| looked_up(&of, e))?.with_context(|| format!("{} has no release {} any more, which nami.lock has; `nami upgrade` takes the newest", of.web(), p.tag))?;
                let (path, mut new) = fresh(&cx, &of, &r, get, None)?;
                new.files.extend(p.files.clone());
                return Ok(done(entry, &of, path, new));
            };
            let name = file_name(&f.url);
            let (path, _) = make(&cx, &of, &p.version, &name, &f.url, Some(&f.sha256))?;
            // Built again from the very file nami.lock has: patched against other libraries its
            // path differs, and the lock stays as it is.
            let made = done(entry, &of, path, p.clone());
            Ok(match had.filter(|_| locked) {
                Some(l) => Installed { locked: l.clone(), ..made },
                None => made,
            })
        }
        None => {
            let r = match &of.version {
                None => releases.newest(),
                Some(v) => releases.matching(v),
            }
            .map_err(|e| looked_up(&of, e))?;
            let (path, new) = fresh(&cx, &of, &r, get, None)?;
            Ok(done(entry, &of, path, new))
        }
    }
}

/// `entry` alone, with no nami.lock: a profile that no file manages.
pub fn resolve(builder: &Builder, index: &Index, entry: &str) -> Result<Entry> {
    let of = address(entry)?;
    let get: Get = &forge::fetch;
    let releases = Releases { get, of: &of };
    let r = match &of.version {
        None => releases.newest(),
        Some(v) => releases.matching(v),
    }
    .map_err(|e| looked_up(&of, e))?;
    let (path, pin) = fresh(&crate::langs::Cx::new(builder, index), &of, &r, get, None)?;
    Ok(done(entry, &of, path, pin).entry)
}

fn looked_up(of: &Address, e: anyhow::Error) -> anyhow::Error {
    if let Some(why) = forge::not_reached(&e) {
        return anyhow!("{}: couldn't look up {}'s releases ({why})", of.plain(), of.web());
    }
    let text = format!("{}: {e:#}", of.plain());
    if of.forge != Forge::Github {
        return anyhow!(text);
    }
    crate::errors::coded_hint(
        crate::errors::Code::NotFound,
        text,
        format!("{0} is a repository's releases. A package in the repository is {0}#<name> (from its project.nami or flake.nix) or {0}/packages/<name>.", of.plain()),
    )
}

fn done(entry: &str, of: &Address, path: String, pin: Pin) -> Installed {
    let name = format!("{}-{}", crate::build::sanitize(of.name()), crate::build::sanitize(&pin.version));
    Installed {
        entry: Entry { attr: entry.to_string(), name: name.clone(), paths: vec![path.clone()] },
        locked: Locked { name, paths: vec![path], rev: Some(pin.version.clone()), inputs: Vec::new() },
        pin: Some(pin),
    }
}

fn file_name(url: &str) -> String {
    crate::recipe::upstream::url_decode(&crate::langs::file_name(url))
}

/// A release with no file for this computer, or several: what's said of it.
#[derive(Debug)]
struct NoFile(String);

impl std::fmt::Display for NoFile {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for NoFile {}

/// Release `r`'s file for this computer, installed: its store path, and the release for
/// nami.lock with its file for each kind of computer. `was`: the release it's at now.
fn fresh(cx: &crate::langs::Cx, of: &Address, r: &Release, get: Get, was: Option<&Pin>) -> Result<(String, Pin)> {
    ensure!(forge::valid_tag(&r.tag) && version_ok(r.version()), "{}: release {:?} has a version nami can't use", of.web(), r.tag);
    let (what, version) = (of.plain(), r.version().to_string());
    let sums = Checksums::new(get, r);
    let named: Vec<assets::Asset> = r.files.iter().map(|f| (f.name.as_str(), f.sha256.as_deref())).collect();
    let choose = |s: System, musl: bool| assets::choose(&named, of.name(), &version, s, musl).map(|i| &r.files[i]);
    let here = System::here();
    let sha_of = |f: &forge::File| -> Result<Option<(String, String)>> {
        Ok(match &f.sha256 {
            Some(s) => Some((s.clone(), BY_GITHUB.to_string())),
            None => sums.of(&f.name).with_context(|| format!("reading {}'s checksums", of.web()))?,
        })
    };
    // (One that took the glibc file last time takes it again, with nothing fetched to find out.)
    let mut musl = was.and_then(Pin::here).is_none_or(|f| f.url.contains("musl")) || choose(here, false).is_err();
    let (path, chosen) = loop {
        let f = choose(here, musl).map_err(|m| NoFile(which(of, r, here, &m)))?;
        crate::say!("{what}: release {} of {}: {}", r.tag, of.web(), f.name);
        let said = sha_of(f)?;
        match make(cx, of, &version, &f.name, &f.url, said.as_ref().map(|(s, _)| s.as_str())) {
            Ok((path, sha256)) => {
                let by = said.map_or(BY_US.to_string(), |(_, by)| by);
                crate::say!("{what}: {}", by_words(&by));
                break (path, PinnedFile { url: f.url.clone(), sha256, by });
            }
            Err(e) if musl && e.is::<files::NeedsMusl>() && choose(here, false).is_ok() => {
                crate::say!("{e}: taking the file for glibc");
                // (Not this one's file: nami.lock has only what's used.)
                crate::keep::take_fetched();
                musl = false;
            }
            Err(e) if e.is::<files::NeedsMusl>() => bail!("{what}: {e}, and release {} has no other file for {}", r.tag, here.said()),
            Err(e) => return Err(e.context(format!("{what} {version} wasn't installed"))),
        }
    };
    let mut pin = Pin { tag: r.tag.clone(), version: version.clone(), files: BTreeMap::from([(here.name().to_string(), chosen)]) };
    // The other kinds of computers', when their sha256 is known without fetching them.
    for s in System::ALL.into_iter().filter(|s| *s != here) {
        if let Ok(f) = choose(s, musl)
            && let Ok(Some((sha256, by))) = sha_of(f)
        {
            pin.files.insert(s.name().to_string(), PinnedFile { url: f.url.clone(), sha256, by });
        }
    }
    Ok((path, pin))
}

/// The download at `url`, held to its sha256 when that's known, made a package: its store path
/// and the download's sha256.
fn make(cx: &crate::langs::Cx, of: &Address, version: &str, name: &str, url: &str, sha256: Option<&str>) -> Result<(String, String)> {
    ensure!(url.starts_with("https://"), "{}: {url} isn't an HTTPS address", of.plain());
    let own = crate::build::sanitize(of.name());
    let rel = crate::build::sanitize(name);
    let item = Item { rel: rel.clone(), file: Fetch { url: url.to_string(), name: name.to_string(), sha256: sha256.map(String::from), check: Check::None }, local: None };
    let (set, shas) = crate::prefetch::fetch_tree(cx.store, &format!("{own}-{}-download", crate::build::sanitize(version)), &[item], &|_| Vec::new())?;
    let path = files::build(cx, &of.plain(), of.name(), version, name, &cx.store.phys(&set).join(rel))?;
    Ok((path, shas.into_iter().next().unwrap_or_default()))
}

/// What's said when no file of a release is the one: its files, and a package file that names
/// one.
fn which(of: &Address, r: &Release, here: System, miss: &Miss) -> String {
    let named: Vec<assets::Asset> = r.files.iter().map(|f| (f.name.as_str(), f.sha256.as_deref())).collect();
    let (why, list): (String, Vec<&str>) = match miss {
        Miss::Several(l) => (format!("release {} of {} has {} files for {}, and nami can't tell which is the program", r.tag, of.web(), l.len(), here.said()), l.iter().map(String::as_str).collect()),
        Miss::None => (format!("release {} of {} has no file nami knows to be for {}", r.tag, of.web(), here.said()), assets::programs(&named)),
    };
    let mut out = format!("{}: {why}", of.plain());
    if list.is_empty() {
        return if r.files.is_empty() { out + ": it has no files" } else { format!("{out}: none of its {} files is a program's download", r.files.len()) };
    }
    out.push(':');
    for f in list.iter().take(40) {
        out += &format!("\n  {f}");
    }
    if list.len() > 40 {
        out += &format!("\n  and {} more", list.len() - 40);
    }
    // (A Mac builds no package file from source.)
    if here.mac {
        return out;
    }
    let of_it = r.files.iter().find(|f| f.name == list[0]);
    out += &format!(
        "\nA package file names the one to take. Put this in ./packages/{0}/package.nami, with the file and the program that are right, and list it with `from ./packages import {0}`:\n\n{1}",
        of.name(),
        package_file(of, r, list[0], of_it.and_then(|f| f.sha256.as_deref()), of_it.map(|f| f.url.as_str()).unwrap_or_default())
    );
    out
}

/// A package file for one file of a release: GitHub's newest from then on, else that one.
fn package_file(of: &Address, r: &Release, file: &str, sha256: Option<&str>, url: &str) -> String {
    let (name, version) = (of.name(), r.version());
    let q = |s: &str| crate::lang::quote(s);
    let source = match of.forge {
        Forge::Github => format!("\tversion latest\n\tsource {{\n\t\tgithub {}\n\t\tasset {}\n\t}}\n", q(&of.repo), q(&file.replacen(version, "*", 1))),
        _ => format!("\tversion {version}\n\tsource {{\n\t\turl {}\n\t\tsha256 {}\n\t}}\n", q(url), q(sha256.unwrap_or("the file's sha256"))),
    };
    let program = assets::plain_name(assets::unpacked_name(file), name, version);
    // (stdenv unpacks no program alone, and no archive without one top folder.)
    let end = file.to_ascii_lowercase();
    let unpack = match assets::format(file) {
        assets::Format::Tar => "tar -xf $src".to_string(),
        assets::Format::Zip => "unzip -q $src".to_string(),
        assets::Format::Bare => format!("cp $src {program}"),
        assets::Format::Single => format!("{} -dc $src > {program}", if end.ends_with(".xz") { "xz" } else if end.ends_with(".zst") { "zstd" } else if end.ends_with(".bz2") { "bzip2" } else { "gzip" }),
    };
    let tool = if unpack.starts_with("unzip") { Some("unzip") } else if unpack.starts_with("zstd") || end.ends_with("zst") { Some("zstd") } else { None };
    let needs: Vec<&str> = ["autoPatchelfHook", "libgcc.lib"].into_iter().chain(tool).collect();
    let list = |pad: &str| needs.iter().map(|n| format!("{pad}{n}\n")).collect::<String>();
    format!("from nixpkgs import {{\n{}}}\n\npackage {name} {{\n{source}\trequires {{\n{}\t}}\n\tunpack `{unpack}`\n\tinstall `\n\t\tinstall -Dm755 $(find . -type f -name {program} | head -1) $out/bin/{program}\n\t\t`\n}}", list("\t"), list("\t\t"))
}

// ---------- looking ----------

/// Those of `entries` with a newer release: (the entry, its version, the newer one's).
pub fn updates(entries: &[Entry]) -> Vec<(String, String, String)> {
    let mut out = Vec::new();
    for e in entries.iter().filter(|e| is_release(&e.attr)) {
        let Some(of) = parse(&e.attr) else { continue };
        let releases = Releases { get: &forge::fetch, of: &of };
        let newest = match &of.version {
            None => releases.newest_tag().map(|t| crate::foreign::update::tag_version(&t).to_string()),
            Some(v) => releases.matching(v).map(|r| r.version().to_string()),
        };
        let have = crate::query::version_of(&e.name);
        match newest {
            Ok(v) if crate::build::sanitize(&v) != have => out.push((e.attr.clone(), have, v)),
            Ok(_) => {}
            Err(e2) => eprintln!("{}: {:#}", e.attr, looked_up(&of, e2)),
        }
    }
    out
}

fn item(of: &Address, version: &str, v: &serde_json::Value) -> crate::query::Item {
    let s = |k: &str| v[k].as_str().map(str::trim).filter(|s| !s.is_empty()).map(String::from);
    let license = v["license"]["spdx_id"].as_str().filter(|l| *l != "NOASSERTION").map(String::from);
    let homepage = s("homepage").or_else(|| s("website")).unwrap_or_else(|| format!("https://{}", of.web()));
    let mut i = crate::langs::item(crate::langs::Lang::Pypi, of.name(), version, s("description"), Some(homepage), license, false);
    i.attr = of.plain();
    i.source = Some(of.forge.source().to_string());
    i.builds_here = false;
    i
}

/// Repositories that match `q`: GitHub's and GitLab's own search, and codeberg.org's for Forgejo.
pub fn search(forge: Forge, q: &str, limit: usize) -> Result<Vec<crate::query::Item>> {
    let found = forge::search(&forge::fetch, forge, q, limit)?;
    Ok(found
        .iter()
        .filter_map(|v| {
            let repo = v["full_name"].as_str().or(v["path_with_namespace"].as_str())?;
            let at = if forge == Forge::Forgejo { "codeberg.org/" } else { "" };
            let of = parse(&format!("{}:{at}{repo}", forge.source()))?;
            let mut i = item(&of, "", v);
            i.name = of.name().to_string();
            Some(i)
        })
        .collect())
}

/// One repository's newest release (or the one its version matches), for `nami info`: as
/// data, and the text.
pub fn info(entry: &str, p: crate::style::Paint) -> Result<(crate::query::Item, String)> {
    let of = address(entry)?;
    let get: Get = &forge::fetch;
    let releases = Releases { get, of: &of };
    let r = match &of.version {
        None => releases.newest(),
        Some(v) => releases.matching(v),
    }
    .map_err(|e| looked_up(&of, e))?;
    // (Its description is a lookup of its own: gone without on a limit.)
    let about = releases.repository().ok().flatten().unwrap_or_default();
    let version = r.version().to_string();
    let i = item(&of, &version, &about);
    let here = System::here();
    let named: Vec<assets::Asset> = r.files.iter().map(|f| (f.name.as_str(), f.sha256.as_deref())).collect();
    let mut out = format!("{} {}\n", p.bold(of.name()), p.dim(&format!("{version} · release {} of {}{}", r.tag, of.web(), if r.date.is_empty() { String::new() } else { format!(" · {}", r.date) })));
    if let Some(d) = &i.description {
        out += &format!("{d}\n");
    }
    if let Some(l) = &i.license {
        out += &format!("{}\n", p.dim(&format!("License: {l}")));
    }
    match assets::choose(&named, of.name(), &version, here, true) {
        Ok(n) => {
            let f = &r.files[n];
            let by = match &f.sha256 {
                Some(_) => BY_GITHUB.to_string(),
                None => Checksums::new(get, &r).of(&f.name)?.map_or(BY_US.to_string(), |(_, by)| by),
            };
            out += &format!("{}\n", p.dim(&format!("File for {}: {}", here.said(), f.name)));
            let said = if by == BY_US { "the release publishes no sha256: nami.lock pins the first download's".to_string() } else { by_words(&by) };
            out += &format!("{}\n", p.dim(&format!("Verification: {said}")));
        }
        Err(m) => out += &format!("{}\n", which(&of, &r, here, &m)),
    }
    out += &format!("Install: nami install {}\n", entry);
    Ok((i, out))
}

/// Every release of a repository's, for `nami versions`: version, day, whether it's a prerelease.
pub fn versions(entry: &str) -> Result<Vec<(String, String, bool)>> {
    let of = address(entry)?;
    let all = Releases { get: &forge::fetch, of: &of }.all().map_err(|e| looked_up(&of, e))?;
    Ok(all.into_iter().map(|r| (r.version().to_string(), r.date.clone(), r.prerelease)).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        let a = parse("github:sharkdp/bat").unwrap();
        assert_eq!((a.forge, a.web().as_str(), a.name(), a.version.as_deref()), (Forge::Github, "github.com/sharkdp/bat", "bat", None));
        let a = parse("github:sharkdp/bat@0.27").unwrap();
        assert_eq!((a.plain().as_str(), a.version.as_deref()), ("github:sharkdp/bat", Some("0.27")));
        let a = parse("gitlab:group/sub/tool@1.50.0").unwrap();
        assert_eq!((a.web().as_str(), a.name()), ("gitlab.com/group/sub/tool", "tool"));
        let a = parse("forgejo:codeberg.org/mergiraf/mergiraf").unwrap();
        assert_eq!((a.host.as_str(), a.repo.as_str(), a.plain().as_str()), ("codeberg.org", "mergiraf/mergiraf", "forgejo:codeberg.org/mergiraf/mergiraf"));
        // What's in a repository isn't its releases.
        for other in ["github:ada/nami-packages/packages/fzf", "github:acme/tools#greet", "github:acme/tools@v1#greet", "github:alice/os/gaming.nami@v2", "github:ada/work.nami", "github:ada", "github:../x", "github:ada/x@", "github:ada/x.git", "pypi:ruff", "github.com/sharkdp/bat"] {
            assert!(parse(other).is_none() && !is_release(other), "{other}");
        }
        for bad in ["forgejo:owner/tool", "forgejo:codeberg.org/tool", "forgejo:codeberg.org/a/b/c", "gitlab:tool", "gitlab:a/../b"] {
            assert!(parse(bad).is_none() && is_release(bad), "{bad}");
            assert!(problem(bad).is_some(), "{bad}");
        }
        assert!(problem("forgejo:owner/tool").unwrap().0.contains("with its server first: forgejo:codeberg.org/owner/repo"));
        assert!(problem("github:sharkdp/bat").is_none());
    }

    #[test]
    fn a_lock_from_before_goes_on() {
        let l = |rev: &str| Locked { name: "x".into(), paths: vec![], rev: Some(rev.into()), inputs: vec![] };
        assert!(was_a_package(Some(&l(&"ab12".repeat(10)))) && !was_a_package(Some(&l("0.27.0"))) && !was_a_package(None));
    }

    #[test]
    fn a_pin_is_of_its_repository_alone() {
        let of = parse("github:sharkdp/bat").unwrap();
        let file = |url: &str, sha: String| PinnedFile { url: url.into(), sha256: sha, by: BY_GITHUB.into() };
        let pin = |f: PinnedFile| Pin { tag: "v1".into(), version: "1".into(), files: BTreeMap::from([("x86_64-linux".to_string(), f)]) };
        assert!(pin(file("https://github.com/sharkdp/bat/releases/download/v1/x", "a".repeat(64))).fits(&of));
        assert!(!pin(file("https://example.org/x", "a".repeat(64))).fits(&of));
        assert!(!pin(file("http://github.com/x", "a".repeat(64))).fits(&of));
        assert!(!pin(file("https://github.com/x", "a".repeat(63))).fits(&of));
    }

    #[test]
    fn no_file_for_here_lists_them_with_a_package_file() {
        let of = parse("github:ada/tool").unwrap();
        let f = |n: &str| forge::File { name: n.into(), url: format!("https://github.com/ada/tool/releases/download/v1.2.0/{n}"), sha256: Some("a".repeat(64)) };
        let r = Release { tag: "v1.2.0".into(), files: vec![f("tool-red-1.2.0-linux-amd64.tar.gz"), f("tool-blue-1.2.0-linux-amd64.tar.gz"), f("SHA256SUMS")], ..Default::default() };
        let linux = System { mac: false, arm: false };
        let said = which(&of, &r, linux, &Miss::Several(vec![r.files[0].name.clone(), r.files[1].name.clone()]));
        assert!(said.starts_with("github:ada/tool: release v1.2.0 of github.com/ada/tool has 2 files for Linux on x86_64, and nami can't tell which is the program:\n  tool-red-1.2.0-linux-amd64.tar.gz\n  tool-blue-1.2.0-linux-amd64.tar.gz\n"), "{said}");
        let file = said.split_once("\n\n").unwrap().1;
        assert!(file.contains("asset \"tool-red-*-linux-amd64.tar.gz\""), "{file}");
        // The package file it prints is one nami reads.
        let recipe: crate::build::Recipe = crate::lang::read(file).unwrap();
        assert_eq!(crate::follow::problem(&recipe), None, "{file}");
        for (n, unpack) in [("tool-1.2.0.zip", "unzip -q $src"), ("tool-linux-amd64", "cp $src tool"), ("tool-linux-amd64.gz", "gzip -dc $src > tool"), ("tool.tar.zst", "tar -xf $src")] {
            let file = package_file(&of, &r, n, None, "https://x/y");
            let recipe: crate::build::Recipe = crate::lang::read(&file).unwrap();
            assert_eq!(recipe.unpack.as_deref(), Some(unpack), "{file}");
        }
        let said = which(&of, &r, System { mac: true, arm: true }, &Miss::None);
        assert!(said.contains("no file nami knows to be for macOS on Apple silicon") && !said.contains("package.nami") && !said.contains("SHA256SUMS"), "{said}");
        let r = Release { files: vec![f("tool.sig")], ..r };
        assert!(which(&of, &r, linux, &Miss::None).ends_with("none of its 1 files is a program's download"));
    }
}
