//! Programs from conda-forge: `conda:ffmpeg`; in a file, `from conda import ffmpeg`.
//!
//! - What there is comes from conda-forge's sharded repodata (repodata.rs): a small index, then
//!   only the shards of the packages in question.
//! - The builds it is with all it needs are found by resolvo (solve.rs), against what the
//!   programs will run with: nixpkgs' glibc, this Mac's macOS.
//! - nami.lock has every archive's address and sha256 (`conda`), for each kind of computer
//!   whose builds fit together at the same version, so one lock is one version on all of them,
//!   and `--locked` asks no one.
//! - Unpacked and relocated in the build sandbox, all of it one store path (package.rs); only
//!   the programs, manual pages and completions of the package itself reach the profile. No
//!   script of a package's install runs.
//!
//! Verified: each archive by the sha256 in the repodata, which has no signature: it's trusted as
//! TLS gives it.

pub mod package;
pub mod repodata;
pub mod solve;
pub mod version;

use std::collections::BTreeMap;
use std::rc::Rc;

use anyhow::{anyhow, ensure, Context, Result};
use serde::{Deserialize, Serialize};

use crate::build::Builder;
use crate::index::Index;
use crate::lock::{Download, Lock, Locked};
use crate::prefetch::{Check, File as Fetch, Item};
use crate::profile::Entry;
pub use crate::releases::assets::System;
use crate::store::{base_name, Store};
use repodata::{Builds, Channel, Record};
use solve::Virtual;
use version::{Spec, Version};

/// The one channel packages come from, and its address.
pub const CHANNEL: &str = "conda-forge";
pub const CHANNEL_URL: &str = "https://conda.anaconda.org/conda-forge";
pub const SOURCE: &str = "conda";
const PREFIX: &str = "conda:";

impl System {
    /// conda's name for it, and its folder in a channel.
    fn subdir(self) -> &'static str {
        match (self.mac, self.arm) {
            (false, false) => "linux-64",
            (false, true) => "linux-aarch64",
            (true, true) => "osx-arm64",
            (true, false) => "osx-64",
        }
    }
}

/// A package, and the version asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Address {
    pub name: String,
    pub version: Option<String>,
}

pub fn is_conda(entry: &str) -> bool {
    entry.starts_with(PREFIX)
}

fn version_ok(v: &str) -> bool {
    !v.is_empty() && v.len() <= 100 && v.starts_with(|c: char| c.is_ascii_alphanumeric()) && !v.ends_with('.') && Version::parse(v).is_some()
}

/// An archive's name as conda has it: `x264-1!164.3095-h166bdaf_2.tar.bz2`.
fn file_ok(f: &str) -> bool {
    (f.ends_with(".conda") || f.ends_with(".tar.bz2")) && f.len() <= 255 && !f.starts_with(['.', '-']) && f.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.+!=~".contains(&b))
}

/// `conda:ffmpeg`, `conda:ffmpeg@7`. conda's names are of small letters.
pub fn parse(entry: &str) -> Option<Address> {
    let rest = entry.strip_prefix(PREFIX)?;
    let (name, version) = match rest.split_once('@') {
        Some((n, v)) => (n, Some(v)),
        None => (rest, None),
    };
    let ok = !name.is_empty() && name.len() <= 128 && !name.starts_with(['-', '.']) && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_.".contains(&b));
    (ok && version.is_none_or(version_ok)).then(|| Address { name: name.to_string(), version: version.map(String::from) })
}

/// What's wrong with an entry that isn't a package's, for `nami check`.
pub fn problem(entry: &str) -> Option<(String, String)> {
    if !is_conda(entry) || parse(entry).is_some() {
        return None;
    }
    Some((format!("{entry}: not a package name conda-forge can have; write it as conda:ffmpeg (a version after @, small letters)"), "`nami search <word> --source conda` finds them".into()))
}

fn address(entry: &str) -> Result<Address> {
    parse(entry).ok_or_else(|| {
        let (message, hint) = problem(entry).unwrap_or_else(|| (format!("{entry}: not a conda package"), String::new()));
        crate::errors::coded_hint(crate::errors::Code::InvalidFile, message, hint)
    })
}

/// What a computer has that no package brings. `here`: this one as it is; else the least nami
/// runs on, so what's pinned for another computer runs there.
fn virtuals(index: Option<&Index>, system: System, here: bool) -> Vec<Virtual> {
    let v = |name, version: String, build: &str| Virtual { name, version, build: build.to_string() };
    let cpu = match (system.mac, system.arm) {
        (true, true) => "m1",
        (false, true) => "aarch64",
        // (Not this one's newer level: nami.lock is for others too.)
        _ => "x86_64",
    };
    let mut out = vec![v("__unix", "0".into(), "0"), v("__archspec", "1".into(), cpu)];
    if system.mac {
        let osx = crate::casks::macos_version().filter(|_| here).map_or("14.0".to_string(), |(a, b)| format!("{a}.{b}"));
        out.push(v("__osx", osx, "0"));
    } else {
        let number = |s: &str| s.split(|c: char| !(c.is_ascii_digit() || c == '.')).next().unwrap_or_default().trim_end_matches('.').to_string();
        let kernel = std::fs::read_to_string("/proc/sys/kernel/osrelease").ok().filter(|_| here).map(|r| number(r.trim())).filter(|r| !r.is_empty());
        out.push(v("__linux", kernel.unwrap_or_else(|| "5.10".into()), "0"));
        // (The programs run with nixpkgs' glibc, whatever the distribution's is.)
        let glibc = index.and_then(|i| i.get("glibc").ok()).and_then(|p| p.name.strip_prefix("glibc-").map(number)).filter(|g| !g.is_empty());
        out.push(v("__glibc", glibc.unwrap_or_else(|| "2.40".into()), "0"));
    }
    // (No __cuda: the driver's library isn't one nixpkgs' loader finds, and a build that needs
    // it would be pinned for computers with none.)
    out
}

// ---------- in nami.lock ----------

/// A program's packages for one kind of computer, each after what it needs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Env {
    pub version: String,
    pub packages: Vec<Download>,
}

/// By the kind of computer: `x86_64-linux`.
pub type Pin = BTreeMap<String, Env>;

impl Env {
    /// It's used only when it's of the channel, by addresses nami makes itself.
    fn fits(&self, of: &Address) -> bool {
        let name = |d: &Download| -> Option<String> {
            let (subdir, file) = d.url.strip_prefix(CHANNEL_URL)?.strip_prefix('/')?.split_once('/')?;
            let known = subdir == "noarch" || System::ALL.iter().any(|s| s.subdir() == subdir);
            (known && file_ok(file) && crate::keep::is_sha256(&d.sha256)).then(|| file.rsplitn(3, '-').nth(2).unwrap_or_default().to_string())
        };
        let names: Option<Vec<String>> = self.packages.iter().map(name).collect();
        version_ok(&self.version) && names.is_some_and(|l| l.contains(&of.name))
    }

    fn of(name: &str, records: &[Rc<Record>]) -> Option<Env> {
        let version = records.iter().find(|r| r.name == name)?.version.as_str().to_string();
        Some(Env { version, packages: records.iter().map(|r| Download { url: r.url(), sha256: r.sha256.clone() }).collect() })
    }
}

/// `N packages, M MB`.
fn size_said(records: &[Rc<Record>]) -> String {
    format!("{} package{}, {}", records.len(), if records.len() == 1 { "" } else { "s" }, crate::agents::size_text(records.iter().map(|r| r.size).sum()))
}

// ---------- installing ----------

/// One installed: its entry, and what nami.lock has of it.
pub struct Installed {
    pub entry: Entry,
    pub locked: Locked,
    pub pin: Option<Pin>,
}

/// `entry` as nami.lock (`old`) has it, or its newest version that fits when it has none, or
/// with `upgrade`. `locked`: only what nami.lock has.
pub fn install<'i>(builder: &dyn Fn(&'i Index) -> Builder<'i>, index: &dyn Fn() -> Result<&'i Index>, store: &Store, entry: &str, old: &Lock, locked: bool, upgrade: bool) -> Result<Installed> {
    let of = address(entry)?;
    let here = System::here().name();
    let had = old.packages.get(entry);
    let pin = old.conda.get(entry);
    let env = pin.and_then(|p| p.get(here)).filter(|e| e.fits(&of));
    let is_here = had.filter(|l| !l.paths.is_empty() && l.paths.iter().all(|p| store.is_valid(base_name(p))));
    let as_it_is = |l: &Locked| Installed { entry: Entry { attr: entry.to_string(), name: l.name.clone(), paths: l.paths.clone() }, locked: l.clone(), pin: pin.cloned() };
    if let Some(l) = is_here.filter(|_| !upgrade) {
        return Ok(as_it_is(l));
    }
    if locked || crate::layers::mode() == crate::layers::Mode::Offline {
        let p = pin.with_context(|| format!("{entry} isn't in nami.lock; run without --locked to add it"))?;
        env.with_context(|| format!("{entry}: nami.lock has its packages for {}, not for this computer ({here}); run without --locked to add them", p.keys().cloned().collect::<Vec<_>>().join(", ")))?;
    }
    let index = index()?;
    let b = builder(index);
    let new = match env {
        Some(_) if locked || !upgrade => None,
        _ => match (look(store, index, &of), env) {
            (Ok((e, records)), had) if had != Some(&e) => {
                say_new(entry, had, &e, &records);
                Some(e)
            }
            (Ok(_), _) => None,
            // (What can't be looked up holds back no other upgrade: what's pinned is still had.)
            (Err(e), Some(at)) => {
                crate::say!("{entry}: couldn't look for a newer version ({e:#}); it stays at {}", at.version);
                None
            }
            (Err(e), None) => return Err(e.context(entry.to_string())),
        },
    };
    if let (None, Some(l)) = (&new, is_here) {
        return Ok(as_it_is(l));
    }
    let e = new.as_ref().or(env).context("no packages")?;
    let path = make(&b, index, &of, e)?;
    // (Pinned anew: with every other kind of computer's too, at the same version.)
    let pin = match &new {
        Some(e) => {
            let mut p = elsewhere(store, &of, &e.version);
            // A computer the rest can't be looked up for keeps what it had, at that version.
            for (s, old) in pin.into_iter().flatten().filter(|(_, o)| o.version == e.version && o.fits(&of)) {
                p.entry(s.clone()).or_insert_with(|| old.clone());
            }
            p.insert(here.to_string(), e.clone());
            p
        }
        None => pin.cloned().unwrap_or_default(),
    };
    let made = done(entry, &of, path, &e.version, Some(pin));
    Ok(match had.filter(|_| locked) {
        // Made again from the very files nami.lock has, with another nixpkgs its path differs:
        // the lock stays as it is.
        Some(l) if !l.paths.is_empty() => Installed { locked: l.clone(), ..made },
        _ => made,
    })
}

/// `entry` alone, with no nami.lock: a profile that no file manages.
pub fn resolve(builder: &Builder, index: &Index, entry: &str) -> Result<Entry> {
    let of = address(entry)?;
    let (e, records) = look(builder.store(), index, &of).with_context(|| entry.to_string())?;
    say_new(entry, None, &e, &records);
    let path = make(builder, index, &of, &e)?;
    Ok(done(entry, &of, path, &e.version, None).entry)
}

fn say_new(entry: &str, had: Option<&Env>, e: &Env, records: &[Rc<Record>]) {
    match had {
        Some(h) if h.version != e.version => crate::say!("{entry}: {} → {}, {}", h.version, e.version, size_said(records)),
        Some(h) => {
            let n = e.packages.iter().filter(|p| !h.packages.contains(p)).count();
            crate::say!("{entry} {}: {n} of its {} packages {} newer", e.version, e.packages.len(), if n == 1 { "is" } else { "are" });
        }
        None => crate::say!("{entry}: {} from {CHANNEL}, {}", e.version, size_said(records)),
    }
}

fn done(entry: &str, of: &Address, path: String, version: &str, pin: Option<Pin>) -> Installed {
    let name = format!("{}-{}", crate::build::sanitize(&of.name), crate::build::sanitize(version));
    Installed {
        entry: Entry { attr: entry.to_string(), name: name.clone(), paths: vec![path.clone()] },
        locked: Locked { name, paths: vec![path], rev: Some(version.to_string()), inputs: Vec::new() },
        pin,
    }
}

/// Its newest version whose builds fit together on this computer.
fn look(store: &Store, index: &Index, of: &Address) -> Result<(Env, Vec<Rc<Record>>)> {
    let system = System::here();
    let channel = Channel::open(store, system)?;
    let records = solve::solve(&channel, &of.name, of.version.as_deref(), &virtuals(Some(index), system, true)).map_err(|e| no_such(of, &channel, e))?;
    // (Said before all it needs is fetched, when its own word can be read by itself.)
    if let Some(i) = records.iter().find(|r| r.name == of.name).and_then(|r| about(store, r).ok()) {
        ensure!(i.files.is_empty() || !i.programs().is_empty(), "{}", package::no_programs(&of.name));
    }
    Ok((Env::of(&of.name, &records).context("it isn't among its packages")?, records))
}

/// No package by that name: those with a name like it.
fn no_such(of: &Address, channel: &Channel, e: anyhow::Error) -> anyhow::Error {
    if !e.is::<solve::NotThere>() {
        return e;
    }
    let names = channel.names();
    let hint = if names.contains(of.name.as_str()) {
        format!("`nami versions conda:{}` lists its versions.", of.name)
    } else {
        let near: Vec<&&str> = names.iter().filter(|n| n.contains(of.name.as_str()) || of.name.replace('_', "-") == **n).take(5).collect();
        if near.is_empty() { format!("`nami search {} --source conda` looks for it.", of.name) } else { format!("It has {}.", near.iter().map(|n| n.to_string()).collect::<Vec<_>>().join(", ")) }
    };
    crate::errors::coded_hint(crate::errors::Code::NotFound, format!("{e}"), hint)
}

/// The same version's packages on the other kinds of computers. One it can't be had for there,
/// or looked up now, is left out: that computer adds its own.
fn elsewhere(store: &Store, of: &Address, version: &str) -> Pin {
    let mut out = Pin::new();
    for s in System::ALL.into_iter().filter(|s| *s != System::here()) {
        let found = Channel::open(store, s).and_then(|c| solve::solve(&c, &of.name, Some(version), &virtuals(None, s, false)));
        if let Some(e) = found.ok().and_then(|r| Env::of(&of.name, &r)).filter(|e| e.version == version) {
            out.insert(s.name().to_string(), e);
        }
    }
    out
}

/// The archives fetched, and made one environment: its store path.
fn make(builder: &Builder, index: &Index, of: &Address, e: &Env) -> Result<String> {
    let cx = crate::langs::Cx::new(builder, index);
    let items: Vec<Item> = e
        .packages
        .iter()
        .map(|d| {
            let file = d.url.rsplit('/').next().unwrap_or_default();
            Item { rel: crate::build::sanitize(file), file: Fetch { url: d.url.clone(), name: file.to_string(), sha256: Some(d.sha256.clone()), check: Check::None }, local: None }
        })
        .collect();
    let archives = crate::prefetch::fetch_each(cx.store, &of.name, &items)?;
    package::build(&cx, &of.name, &e.version, &archives)
}

// ---------- looking ----------

/// The newest build of the version asked for.
fn newest(records: &[Rc<Record>], of: &Address) -> Option<Rc<Record>> {
    let asked = Spec::asked(&of.name, of.version.as_deref())?;
    records.iter().filter(|r| asked.fits(&r.version, &r.build)).max_by(|a, b| (!a.features, &a.version, a.build_number, a.timestamp).cmp(&(!b.features, &b.version, b.build_number, b.timestamp))).cloned()
}

/// Those of `entries` with a newer version: (the entry, its version, the newer one's).
pub fn updates(store: &Store, entries: &[Entry]) -> Vec<(String, String, String)> {
    let mut out = Vec::new();
    let ours: Vec<(&Entry, Address)> = entries.iter().filter_map(|e| Some((e, parse(&e.attr)?))).collect();
    if ours.is_empty() {
        return out;
    }
    let channel = match Channel::open(store, System::here()) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("conda: {e:#}");
            return out;
        }
    };
    for (e, of) in ours {
        let have = crate::query::version_of(&e.name);
        match channel.of(&of.name) {
            Ok(l) => {
                if let Some(v) = newest(&l, &of).map(|r| r.version.as_str().to_string()).filter(|v| crate::build::sanitize(v) != have) {
                    out.push((e.attr.clone(), have, v));
                }
            }
            Err(e2) => eprintln!("{}: {e2:#}", e.attr),
        }
    }
    out
}

/// Every version for this computer, newest first, with the day of its newest build.
pub fn versions(store: &Store, entry: &str) -> Result<Vec<(String, String)>> {
    let of = address(entry)?;
    let channel = Channel::open(store, System::here())?;
    let mut l: Vec<Rc<Record>> = channel.of(&of.name)?.to_vec();
    if l.is_empty() {
        return Err(no_such(&of, &channel, solve::solve(&channel, &of.name, None, &[]).err().unwrap_or_else(|| anyhow!("no builds"))));
    }
    l.sort_by(|a, b| (&b.version, b.timestamp).cmp(&(&a.version, a.timestamp)));
    l.dedup_by(|a, b| a.version == b.version);
    Ok(l.iter().map(|r| (r.version.as_str().to_string(), if r.timestamp == 0 { String::new() } else { crate::openpgp::date(r.timestamp / 1000) })).collect())
}

fn item(r: &Record, about: &package::Info) -> crate::query::Item {
    let homepage = about.home.clone().or_else(|| Some(format!("https://anaconda.org/{CHANNEL}/{}", r.name)));
    let mut i = crate::langs::item(crate::langs::Lang::Pypi, &r.name, r.version.as_str(), about.summary.clone(), homepage, r.license.clone(), false);
    i.attr = format!("{PREFIX}{}", r.name);
    i.source = Some(SOURCE.into());
    i.builds_here = false;
    i
}

/// Packages whose names have `q` in them, the same name first. conda-forge's repodata has no
/// descriptions.
pub fn search(store: &Store, q: &str, limit: usize) -> Result<Vec<crate::query::Item>> {
    let q = q.trim().to_lowercase().replace(' ', "-");
    let channel = Channel::open(store, System::here())?;
    let mut names: Vec<String> = channel.names().into_iter().filter(|n| n.contains(&q)).map(String::from).collect();
    names.sort_by_key(|n| (*n != q, !n.starts_with(&q), n.len(), n.clone()));
    names.truncate(limit);
    channel.warm(&names)?;
    let mut out = Vec::new();
    for n in names {
        let of = Address { name: n, version: None };
        if let Some(r) = newest(&channel.of(&of.name)?, &of) {
            out.push(item(&r, &package::Info::default()));
        }
    }
    Ok(out)
}

/// What a build's archive says of itself, from its last 256 kB: a .conda has that at its end.
fn about(store: &Store, r: &Record) -> Result<package::Info> {
    ensure!(r.file.ends_with(".conda"), "an archive in the older format");
    let end = repodata::fetch(store, &r.url(), Some("bytes=-262144"))?.context("it isn't there")?;
    package::read_end(&r.file, &end, r.size)
}

/// One package's newest version (or the one its version matches), for `nami info`: as data, and
/// the text.
pub fn info(store: &Store, index: &Index, entry: &str, p: crate::style::Paint) -> Result<(crate::query::Item, String)> {
    let of = address(entry)?;
    let channel = Channel::open(store, System::here())?;
    let solved = solve::solve(&channel, &of.name, of.version.as_deref(), &virtuals(Some(index), System::here(), true));
    let r = match &solved {
        Ok(l) => l.iter().find(|r| r.name == of.name).cloned(),
        Err(e) if e.is::<solve::NotThere>() => None,
        Err(_) => newest(&channel.of(&of.name)?, &of),
    };
    let Some(r) = r else { return Err(no_such(&of, &channel, solved.err().unwrap_or_else(|| anyhow!("no builds")))) };
    let about = about(store, &r).unwrap_or_default();
    let i = item(&r, &about);
    let mut out = format!("{} {}\n", p.bold(&of.name), p.dim(&format!("{} · from {CHANNEL} · build {}{}", r.version.as_str(), r.build, if r.timestamp == 0 { String::new() } else { format!(" · {}", crate::openpgp::date(r.timestamp / 1000)) })));
    if let Some(d) = &i.description {
        out += &format!("{d}\n");
    }
    if let Some(l) = &i.license {
        out += &format!("{}\n", p.dim(&format!("License: {l}")));
    }
    let programs = about.programs();
    if !programs.is_empty() {
        let more = programs.len().saturating_sub(12);
        out += &format!("{}\n", p.dim(&format!("Programs: {}{}", programs[..programs.len().min(12)].join(", "), if more > 0 { format!(" and {more} more") } else { String::new() })));
    }
    match &solved {
        Ok(l) => {
            out += &format!("{}\n", p.dim(&format!("Download: {}", size_said(l))));
            out += &format!("{}\n", p.dim("Verification: each package's sha256 is from conda-forge's repodata, which isn't signed"));
        }
        Err(e) => out += &format!("{}: {e:#}\n", p.dim("Not installable here")),
    }
    out += &format!("Install: nami install {entry}\n");
    Ok((i, out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        assert_eq!(parse("conda:ffmpeg"), Some(Address { name: "ffmpeg".into(), version: None }));
        assert_eq!(parse("conda:python_abi@3.13").unwrap().version.as_deref(), Some("3.13"));
        for bad in ["conda:", "conda:FFmpeg", "conda:a/b", "conda:ffmpeg@", "conda:ffmpeg@>=7", "conda:ffmpeg@7.", "conda:-x", "conda:a b"] {
            assert!(parse(bad).is_none() && is_conda(bad) && problem(bad).is_some(), "{bad}");
        }
        assert!(problem("conda:ffmpeg").is_none() && problem("pypi:ruff").is_none() && !is_conda("ffmpeg"));
    }

    #[test]
    fn a_pin_is_of_the_channel_alone() {
        let of = parse("conda:tool").unwrap();
        let env = |url: &str, sha: &str| Env { version: "1.0".into(), packages: vec![Download { url: url.into(), sha256: sha.into() }] };
        let sha = "a".repeat(64);
        assert!(env("https://conda.anaconda.org/conda-forge/linux-64/tool-1.0-h1_0.conda", &sha).fits(&of));
        assert!(env("https://conda.anaconda.org/conda-forge/noarch/tool-1!1.0-h1_0.tar.bz2", &sha).fits(&of));
        for (url, s) in [
            ("https://conda.anaconda.org/conda-forge/linux-64/other-1.0-h1_0.conda", sha.as_str()),
            ("https://conda.anaconda.org/other/linux-64/tool-1.0-h1_0.conda", &sha),
            ("https://conda.anaconda.org/conda-forge/../other/linux-64/tool-1.0-h1_0.conda", &sha),
            ("https://conda.anaconda.org/conda-forge/win-64/tool-1.0-h1_0.conda", &sha),
            ("https://example.org/conda-forge/linux-64/tool-1.0-h1_0.conda", &sha),
            ("https://conda.anaconda.org/conda-forge/linux-64/tool-1.0-h1_0.conda", "ab"),
        ] {
            assert!(!env(url, s).fits(&of), "{url}");
        }
    }

    #[test]
    fn what_a_computer_has() {
        let has = |s: System| virtuals(None, s, false).iter().map(|v| format!("{} {} {}", v.name, v.version, v.build)).collect::<Vec<_>>().join(", ");
        assert_eq!(has(System { mac: false, arm: false }), "__unix 0 0, __archspec 1 x86_64, __linux 5.10 0, __glibc 2.40 0");
        assert_eq!(has(System { mac: true, arm: true }), "__unix 0 0, __archspec 1 m1, __osx 14.0 0");
    }
}
