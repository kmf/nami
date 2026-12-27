//! `--for` and `--for-host`: a nami file read for another computer than this one. `nami check` does
//! its checks as that one would; `nami apply --plan` says what the file lists there and the versions
//! nami.lock or that kind's catalog has. Nothing is built, looked up in another source or written to
//! nami.lock: that's done on a computer of that kind.

use std::path::Path;

use anyhow::{anyhow, Context, Result};
use serde::Serialize;

use crate::index::Index;
use crate::lang::Facts;
use crate::store::Store;
use crate::{config, errors, layout, lock, style};

/// The computer `--for` and `--for-host` name. None: neither was given.
pub(crate) fn computer(kind: Option<&str>, host: Option<String>) -> Result<Option<Facts>> {
    if kind.is_none() && host.is_none() {
        return Ok(None);
    }
    let f = match kind {
        Some(k) => Facts::of(k).ok_or_else(|| errors::coded(errors::Code::InvalidArgs, format!("--for {k}: one of {}", crate::lang::kinds_of_computer().join(", "))))?,
        None => Facts::here(),
    };
    // (Another kind of computer isn't this one, so it hasn't its name.)
    let host = host.or_else(|| (!f.same_kind(&Facts::here())).then(String::new));
    Ok(Some(Facts { host, ..f }))
}

/// As catalogs and nami.lock name the kind: `aarch64-darwin`.
fn system_of(f: &Facts) -> String {
    format!("{}-{}", if f.processor == "arm" { "aarch64" } else { "x86_64" }, if f.system == "macos" { "darwin" } else { "linux" })
}

/// The catalog of `f`'s kind of computer: this one's, or the newest of that kind on the channel this
/// computer's is from, downloaded once and checked against its signature.
pub(crate) fn catalog(store: &Store, f: &Facts) -> Result<Index> {
    if f.same_kind(&Facts::here()) {
        return Index::load(store);
    }
    let system = system_of(f);
    // (Tests' own, not signed.)
    if let Some(own) = std::env::var_os("NAMI_FOR_INDEX") {
        return Index::from_json(store, &std::fs::read(Path::new(&own)).with_context(|| format!("reading {}", own.to_string_lossy()))?);
    }
    let from = std::fs::read_to_string(layout::catalog(&store.var_dir()).join("index-source")).map_err(|_| anyhow!("no package catalog here yet"))?;
    let from = from.trim();
    let (parent, channel) = from.rsplit_once('/').filter(|(p, c)| p.contains("://") && !c.contains(".json")).ok_or_else(|| anyhow!("this computer's catalog ({from}) isn't a channel's, so there's none beside it for {system}"))?;
    let file = if system == "x86_64-linux" { channel.to_string() } else { format!("{channel}.{system}") };
    let release = store.http().get(&format!("{parent}/{file}")).call().with_context(|| format!("fetching {parent}/{file}"))?.into_string()?;
    let release = release.trim();
    anyhow::ensure!(!release.is_empty() && release.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c)), "{parent}/{file} doesn't name a release");
    // (A person's own cache: nami's is root's. Only the newest is kept there.)
    let dir = match crate::new::cache_home() {
        Some(d) if !crate::profile::is_root() => d.join("nami/catalogs"),
        _ => store.cache_dir(),
    };
    let (index, kept, _) = crate::bundle::other_catalog(store, &system, &format!("{parent}/{release}/index-{system}.json.xz"), false, &dir)?;
    for old in std::fs::read_dir(&dir).into_iter().flatten().flatten().map(|e| e.path()) {
        if !crate::profile::is_root() && old != kept && old.file_name().is_some_and(|n| n.to_string_lossy().starts_with(&format!("bundle-index-{system}-"))) {
            let _ = std::fs::remove_file(old);
        }
    }
    Ok(index)
}

#[derive(Debug, Serialize)]
struct Listed {
    entry: String,
    source: String,
    /// Its version there, when nami.lock or the catalog has it.
    #[serde(skip_serializing_if = "Option::is_none")]
    version: Option<String>,
    /// Pinned in nami.lock for that kind of computer.
    pinned: bool,
    /// Why it isn't installed there.
    #[serde(skip_serializing_if = "Option::is_none")]
    left_out: Option<String>,
}

#[derive(Debug, Serialize)]
struct Plan {
    file: String,
    system: &'static str,
    processor: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    host: Option<String>,
    packages: Vec<Listed>,
    services: Vec<String>,
    files: Vec<String>,
    /// What wasn't looked up, in words.
    notes: Vec<String>,
}

/// `nami apply --plan --for`: what `file` lists on the computer files are read for now.
pub(crate) fn plan(store: &Store, file: &Path) -> Result<()> {
    let f = Facts::now();
    let shown = file.display().to_string();
    let text = std::fs::read_to_string(file).with_context(|| format!("reading {shown}"))?;
    let mut notes = Vec::new();
    let index = match catalog(store, &f) {
        Ok(i) => Some(i),
        Err(e) => {
            notes.push(format!("No catalog for {f} ({e:#}): names in nixpkgs aren't checked, and only versions in nami.lock are said"));
            None
        }
    };
    let problems: Vec<config::Diagnostic> = super::apply::check_text(file, &text, None, index.as_ref()).into_iter().filter(|d| d.severity == config::Severity::Error).collect();
    if !problems.is_empty() {
        for d in &problems {
            eprintln!("{}", d.shown(&shown, style::err()));
        }
        return Err(errors::coded_hint(errors::Code::InvalidFile, format!("{shown} has {} problem(s) on {f}", problems.len()), format!("`nami check {shown}` lists them, by line.")));
    }
    let base = super::files::base_of(file);
    let (packages, services, files) = if crate::project::is_project(file) {
        let p = crate::project::read(file)?;
        (p.packages, names(&p.services), Vec::new())
    } else {
        // (A repository it lists that isn't here is fetched on a computer it's for.)
        crate::layers::set_mode(crate::layers::Mode::Offline);
        match config::load_text(&text, &shown, &base) {
            Ok(c) => {
                let mut packages = c.packages;
                let mut files = names(&c.files);
                if let Some(os) = c.os {
                    packages.extend(os.packages.into_iter().filter(|p| !packages.contains(p)).collect::<Vec<_>>());
                }
                files.extend(c.home.map(|h| names(&h.files).into_iter().map(|p| format!("~/{p}")).collect::<Vec<_>>()).unwrap_or_default());
                (packages, names(&c.services), files)
            }
            Err(e) if crate::layers::isnt_here(&format!("{e:#}")) => {
                notes.push(format!("{e:#}. The packages below are the file's own"));
                (config::listed_packages(&text).into_iter().map(|(n, _)| n).collect(), Vec::new(), Vec::new())
            }
            Err(e) => return Err(e),
        }
    };
    let old = lock::load(&lock::path_for(file))?;
    let system = system_of(&f);
    let pins = if system == lock::this_system() { &old.packages } else { old.elsewhere.get(&system).map(|p| &p.packages).unwrap_or(&NONE) };
    let packages: Vec<Listed> = packages
        .into_iter()
        .map(|entry| {
            let source = crate::plan::source_of(&entry);
            let left_out = crate::lang::not_there(&source, &f).map(String::from);
            let pin = pins.get(&entry).filter(|l| !l.name.is_empty());
            let version = match pin {
                Some(l) => Some(crate::query::version_of(&l.name)),
                None if source == "nixpkgs" => index.as_ref().and_then(|i| i.get(&entry).ok()).map(|p| crate::query::version_of(&p.name)),
                None => old.releases.get(&entry).map(|p| p.version.clone()),
            };
            Listed { source, version: version.filter(|v| !v.is_empty()), pinned: pin.is_some() || old.releases.contains_key(&entry), left_out, entry }
        })
        .collect();
    let unknown: Vec<String> = packages.iter().filter(|p| p.version.is_none() && p.left_out.is_none()).map(|p| p.entry.clone()).collect();
    if !unknown.is_empty() {
        notes.push(format!("Versions not looked up: {}", crate::tell::and_list(&unknown)));
    }
    let plan = Plan { file: shown, system: f.system, processor: f.processor, host: f.host.clone().filter(|h| !h.is_empty()), packages, services, files, notes };
    if errors::json() {
        println!("{}", serde_json::to_string(&plan)?);
        return Ok(());
    }
    let paint = style::out();
    println!("{}", paint.bold(&format!("{} on {f}", plan.file)));
    let apps: Vec<String> = plan
        .packages
        .iter()
        .map(|p| {
            let version = p.version.as_ref().map(|v| format!(" {v}")).unwrap_or_default();
            let entry = if p.version.is_some() { crate::index::split_version(&p.entry).0 } else { &p.entry };
            match &p.left_out {
                Some(why) => format!("− {} (left out: {why})", p.entry),
                None => format!("+ {entry}{version}{}", if p.pinned { " (nami.lock)" } else { "" }),
            }
        })
        .collect();
    for l in crate::tell::grouped(&[("Apps", apps), ("Services", plan.services), ("Files", plan.files)]) {
        println!("{}", paint.line(&l));
    }
    for n in &plan.notes {
        println!("{}", paint.line(n));
    }
    println!("{}", paint.line("Nothing was changed. Effects, downloads and builds are planned on a computer of that kind."));
    Ok(())
}

static NONE: std::collections::BTreeMap<String, lock::Locked> = std::collections::BTreeMap::new();

fn names(m: &serde_yaml::Mapping) -> Vec<String> {
    m.keys().filter_map(|k| k.as_str().map(String::from)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_computer_named() {
        assert_eq!(computer(None, None).unwrap(), None);
        let here = Facts::here();
        let mine = format!("{}-{}", here.system, here.processor);
        let other = crate::lang::kinds_of_computer().into_iter().find(|k| *k != mine).unwrap();
        // This kind is this computer; another isn't, whatever this one is called.
        assert_eq!(computer(Some(&mine), None).unwrap().unwrap().host, None);
        assert_eq!(computer(Some(&other), None).unwrap().unwrap().host.as_deref(), Some(""));
        assert_eq!(computer(Some(&other), Some("tower".into())).unwrap().unwrap().host.as_deref(), Some("tower"));
        assert_eq!(system_of(&Facts::of("macos-arm").unwrap()), "aarch64-darwin");
        assert_eq!(system_of(&Facts::of("linux-x86").unwrap()), "x86_64-linux");
        assert!(computer(Some("mac"), None).unwrap_err().to_string().contains("macos-arm"));
    }
}
