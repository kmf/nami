//! nami.lock files that lack something. The repo's decide every package's build, and no server's
//! apply writes one: this computer does, before anything is deployed, and the person commits them.
//!
//! What's missing is resolved on a server, which has the catalog for its kind of computer and can
//! build its packages, one server after another: each one's lock is first given what the others of
//! its kind have, the catalog too, so the same name is the same build on all of them.

use std::collections::BTreeMap;

use anyhow::Result;

use crate::lock::{self, Lock};

/// `mine` with what it lacks from the locks of other servers of the same kind (`system`): their
/// catalog, the one most have, when it names none; then each package it hasn't got, from those
/// with its catalog first. What its files don't list is taken out again by the server.
pub fn seeded(mine: Option<&str>, others: &[String], system: &str) -> Result<String> {
    let mut lock = match mine {
        Some(t) => lock::parse_for(t, system)?,
        None => Lock { version: lock::VERSION, ..Default::default() },
    };
    let mut others: Vec<Lock> = others.iter().filter_map(|t| lock::parse_for(t, system).ok()).collect();
    let sha = |l: &Lock| l.catalog.as_ref().map(|c| c.sha256.clone());
    if lock.catalog.is_none() {
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        others.iter().filter_map(sha).for_each(|s| *counts.entry(s).or_default() += 1);
        // (Of two as common, the first server's.)
        let most = counts.values().copied().max().unwrap_or(0);
        lock.catalog = others.iter().find(|l| sha(l).is_some_and(|s| counts[&s] == most)).and_then(|l| l.catalog.clone());
    }
    let own = sha(&lock);
    others.sort_by_key(|l| sha(l) != own);
    for o in others {
        for (name, l) in o.packages {
            if lock.packages.contains_key(&name) || crate::build::Builder::is_recipe(&name) {
                continue;
            }
            // A build from a catalog goes with that catalog; what's from elsewhere is itself.
            if sha(&Lock { catalog: o.catalog.clone(), ..Default::default() }) != own && crate::config::is_plain_entry(&name) {
                continue;
            }
            if let Some(d) = o.downloads.get(&name) {
                lock.downloads.insert(name.clone(), d.clone());
            }
            if let Some(r) = o.releases.get(&name) {
                lock.releases.insert(name.clone(), r.clone());
            }
            if let Some(c) = o.conda.get(&name) {
                lock.conda.insert(name.clone(), c.clone());
            }
            if let Some(f) = o.followed.get(&name) {
                lock.followed.insert(name.clone(), f.clone());
            }
            lock.packages.insert(name, l);
        }
    }
    lock::text_for(&lock, system)
}

/// `mine` without its packages for `system` and its catalog: all are looked up again (`--upgrade`).
pub fn emptied(mine: Option<&str>, system: &str) -> Result<Option<String>> {
    let Some(text) = mine else { return Ok(None) };
    let old = lock::parse_for(text, system)?;
    let lock = Lock { version: lock::VERSION, layers: old.layers, sources: old.sources, latest: old.latest, opened: old.opened, by_import: old.by_import, elsewhere: old.elsewhere, first: old.first, ..Default::default() };
    lock::text_for(&lock, system).map(Some)
}

/// What differs between two locks for `system`, a line a package: `+ caddy 2.11.1`,
/// `~ htop 3.4 → 3.5`.
pub fn differences(old: Option<&str>, new: &str, system: &str) -> Vec<String> {
    let read = |t: &str| lock::parse_for(t, system).map(|l| l.packages).unwrap_or_default();
    let (old, new) = (old.map(read).unwrap_or_default(), read(new));
    let version = |l: &lock::Locked| {
        let v = crate::tell::name_version(&l.name).1;
        if v.is_empty() { l.rev.as_ref().map(|r| r.chars().take(12).collect()).unwrap_or_default() } else { v }
    };
    let mut out = Vec::new();
    for (n, l) in &new {
        match old.get(n) {
            None => out.push(format!("+ {n} {}", version(l)).trim_end().to_string()),
            Some(o) if o.paths != l.paths => out.push(if version(o) == version(l) { format!("~ {n} {}, built again", version(l)) } else { format!("~ {n} {} → {}", version(o), version(l)) }),
            _ => {}
        }
    }
    out.extend(old.keys().filter(|n| !new.contains_key(*n)).map(|n| format!("− {n}")));
    out.into_iter().map(|l| super::clean(&l)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const X86: &str = "x86_64-linux";
    const ARM: &str = "aarch64-linux";

    fn a_lock(system: &str, catalog: &str, packages: &[(&str, &str)]) -> String {
        let packages: serde_json::Map<String, serde_json::Value> = packages.iter().map(|(n, v)| (n.to_string(), serde_json::json!({ "name": format!("{n}-{v}"), "paths": [format!("/nix/store/{system}-{catalog}-{n}-{v}")] }))).collect();
        serde_json::json!({ "version": 1, "system": system, "catalog": { "channel": "nixos-unstable", "release": catalog, "sha256": catalog.repeat(16) }, "packages": packages }).to_string()
    }

    #[test]
    fn a_new_server_gets_its_kinds_builds() {
        let others = [a_lock(X86, "aaaa", &[("caddy", "2.10"), ("htop", "3.4")]), a_lock(X86, "bbbb", &[("caddy", "2.11"), ("npm:pm2", "6.0")]), a_lock(X86, "bbbb", &[("caddy", "2.11")]), a_lock(ARM, "cccc", &[("caddy", "9")])];
        let l = lock::parse_for(&seeded(None, &others, X86).unwrap(), X86).unwrap();
        assert_eq!(l.catalog.as_ref().unwrap().release.as_deref(), Some("bbbb"), "the catalog most have");
        assert_eq!(l.packages["caddy"].name, "caddy-2.11");
        assert!(!l.packages.contains_key("htop"), "another catalog's build isn't mixed in: htop comes from this one");
        assert_eq!(l.packages["npm:pm2"].name, "npm:pm2-6.0");
        // What it has stays; what's from elsewhere is taken whatever the catalog.
        let mine = a_lock(X86, "aaaa", &[("caddy", "2.10")]);
        let l = lock::parse_for(&seeded(Some(&mine), &others, X86).unwrap(), X86).unwrap();
        assert_eq!((l.packages["caddy"].name.as_str(), l.packages["htop"].name.as_str(), l.packages["npm:pm2"].name.as_str()), ("caddy-2.10", "htop-3.4", "npm:pm2-6.0"));
        // An ARM server takes none of theirs.
        let l = lock::parse_for(&seeded(None, &others[..3], ARM).unwrap(), ARM).unwrap();
        assert!(l.packages.is_empty() && l.catalog.is_none());
    }

    #[test]
    fn an_upgrade_looks_everything_up_again() {
        let mine = a_lock(X86, "aaaa", &[("caddy", "2.10")]);
        let e = lock::parse_for(&emptied(Some(&mine), X86).unwrap().unwrap(), X86).unwrap();
        assert!(e.packages.is_empty() && e.catalog.is_none());
        assert_eq!(emptied(None, X86).unwrap(), None);
        // Another kind of computer's part of it stays.
        let e = lock::parse_for(&emptied(Some(&mine), ARM).unwrap().unwrap(), X86).unwrap();
        assert_eq!(e.packages.len(), 1);
    }

    #[test]
    fn a_locks_differences_are_said() {
        let (a, b) = (a_lock(X86, "aaaa", &[("caddy", "2.10"), ("vim", "9")]), a_lock(X86, "bbbb", &[("caddy", "2.11"), ("htop", "3.4")]));
        assert_eq!(differences(Some(&a), &b, X86), ["~ caddy 2.10 → 2.11", "+ htop 3.4", "− vim"]);
        assert_eq!(differences(None, &b, X86), ["+ caddy 2.11", "+ htop 3.4"]);
    }
}
