//! `swift:github.com/<owner>/<repo>[@version]`: a Swift package's programs, at one of its tags.
//!
//! - A release with an artifact bundle (SE-0305: a zip of prebuilt programs, each with the
//!   triples it's for, as SwiftPM's plugins take them) that has this computer: that, with
//!   nothing built. Its sha256 is GitHub's, or the first download's.
//! - Else built from source with nixpkgs' Swift. The tag's commit is git's own answer; the
//!   dependencies are those its Package.resolved pins, each at its commit; every source archive
//!   is held to the sha256 of its first download, which nami.lock keeps. The build has no
//!   network: the dependencies are laid out as SwiftPM's own checkouts of them, and their
//!   binary targets, checked against the checksum in the manifest, as SwiftPM keeps them.
//! - SwiftPM reads a manifest by running it, and the build runs plugins and macros, all in the
//!   build sandbox: `nami install` asks first.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{bail, ensure, Context, Result};
use serde_json::Value;

use super::{Cx, Job, Lang, Resolved, Spec};
use crate::prefetch::{fragment, Check, File};
use crate::releases::assets::System;
use crate::releases::forge;

/// Where nami gets a source archive by its commit.
const HOSTS: [&str; 2] = ["github.com", "gitlab.com"];
const BUNDLE: &str = ".artifactbundle.zip";
/// The most one source archive may be.
const SOURCE_MAX: u64 = 1 << 30;

/// `github.com/owner/repo`; a GitLab group can have groups.
pub fn valid(name: &str) -> bool {
    let parts: Vec<&str> = name.split('/').collect();
    let ok = |p: &&str| !p.is_empty() && !p.starts_with(['.', '-']) && !p.ends_with(".git") && p.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b));
    HOSTS.contains(&parts[0]) && parts.iter().all(ok) && if parts[0] == "github.com" { parts.len() == 3 } else { (3..=20).contains(&parts.len()) }
}

/// A dependency's address as Package.resolved has it, as nami's name for the repository:
/// `https://github.com/apple/swift-log.git`, `git@github.com:apple/swift-log.git`.
fn repository(location: &str) -> Option<String> {
    let l = location.trim().trim_end_matches('/');
    let l = l.strip_suffix(".git").unwrap_or(l);
    let l = match l.split_once("://") {
        Some(("https" | "http" | "ssh" | "git", r)) => r.split_once('@').filter(|(u, _)| !u.contains('/')).map_or(r, |(_, r)| r).to_string(),
        Some(_) => return None,
        None => l.split_once('@').map_or(l, |(_, r)| r).replacen(':', "/", 1),
    };
    let l = l.strip_prefix("www.").map(String::from).unwrap_or(l);
    valid(&l).then_some(l)
}

/// A repository's source at a commit.
fn archive_url(repo: &str, commit: &str) -> String {
    match repo.strip_prefix("github.com/") {
        Some(r) => format!("https://codeload.github.com/{r}/tar.gz/{commit}"),
        None => format!("https://{repo}/-/archive/{commit}/{}-{commit}.tar.gz", repo.rsplit('/').next().unwrap_or(repo)),
    }
}

fn is_commit(c: &str) -> bool {
    c.len() == 40 && c.bytes().all(|b| b.is_ascii_hexdigit())
}

/// A repository's tags with their commits, from what git answers for its references.
pub fn tags(refs: &str) -> Vec<(String, String)> {
    let mut out: BTreeMap<String, String> = BTreeMap::new();
    for l in refs.lines() {
        let Some((sha, tag)) = l.split_once(" refs/tags/") else { continue };
        // (Each line has its length first, in four hex digits.)
        let Some(sha) = sha.len().checked_sub(40).and_then(|n| sha.get(n..)).filter(|s| is_commit(s)) else { continue };
        let tag = tag.split('\0').next().unwrap_or(tag).trim();
        // (An annotated tag's commit is on a line of its own, after the tag's.)
        let tag = tag.strip_suffix("^{}").unwrap_or(tag);
        if forge::valid_tag(tag) {
            out.insert(tag.to_string(), sha.to_string());
        }
    }
    out.into_iter().collect()
}

/// `v1.2.3` as 1.2.3; None for a tag that's no version. (SwiftPM reads no others either.)
fn version_of(tag: &str) -> Option<&str> {
    let v = tag.strip_prefix(['v', 'V']).unwrap_or(tag);
    (v.starts_with(|c: char| c.is_ascii_digit()) && super::valid_version(v)).then_some(v)
}

/// The newest tag that's a version `want` matches (`0.55` is 0.55.4), and its commit. A
/// prerelease only by its whole version.
pub fn pick<'t>(tags: &'t [(String, String)], want: Option<&str>) -> Option<(&'t str, &'t str, &'t str)> {
    let want = want.map(|w| w.trim_start_matches('v'));
    tags.iter()
        .filter_map(|(t, c)| Some((t.as_str(), version_of(t)?, c.as_str())))
        .filter(|(_, v, _)| match want {
            Some(w) => *v == w || (!forge::is_prerelease(v) && crate::index::version_matches(v, w)),
            None => !forge::is_prerelease(v),
        })
        .max_by(|a, b| crate::recipe::version_cmp(a.1, b.1))
}

fn all_tags(store: &crate::store::Store, repo: &str) -> Result<Option<Vec<(String, String)>>> {
    Ok(super::fetch_text(store, &format!("https://{repo}.git/info/refs?service=git-upload-pack"), None, 60)?.map(|t| tags(&t)))
}

/// A package Package.resolved pins.
#[derive(Debug, Clone, PartialEq)]
pub struct Pinned {
    pub identity: String,
    pub location: String,
    pub commit: String,
}

/// Package.resolved, in any of its three formats.
pub fn resolved(text: &str) -> Result<Vec<Pinned>> {
    let v: Value = serde_json::from_str(text).context("reading its Package.resolved")?;
    let old = v["object"]["pins"].as_array();
    let pins = old.or(v["pins"].as_array()).context("its Package.resolved has no pins")?;
    let mut out = Vec::new();
    for p in pins {
        let s = |k: &str| p[k].as_str().unwrap_or_default().to_string();
        let location = if old.is_some() { s("repositoryURL") } else { s("location") };
        let kind = if old.is_some() { "remoteSourceControl".to_string() } else { s("kind") };
        let name = repository(&location);
        let said = if location.is_empty() { s("identity") } else { location.clone() };
        ensure!(kind == "remoteSourceControl" && name.is_some(), "it depends on {said}, which nami can't pin: it takes packages from {}", HOSTS.join(" and "));
        let commit = p["state"]["revision"].as_str().unwrap_or_default().to_ascii_lowercase();
        ensure!(is_commit(&commit), "its Package.resolved has no commit for {said}");
        // (SwiftPM knows a package by the end of its address, in small letters.)
        let identity = name.as_deref().and_then(|n| n.rsplit('/').next()).unwrap_or_default().to_ascii_lowercase();
        out.push(Pinned { identity, location, commit });
    }
    Ok(out)
}

/// A manifest without its comments.
fn uncommented(manifest: &str) -> String {
    manifest.lines().map(|l| if l.trim_start().starts_with("//") { "" } else { l.split(" //").next().unwrap_or(l) }).collect::<Vec<_>>().join("\n")
}

/// Whether a manifest names a package from elsewhere. Read as text: running it comes after the
/// question.
fn has_dependencies(manifest: &str) -> bool {
    let m: String = uncommented(manifest).split_whitespace().collect();
    m.contains(".package(url:") || m.contains(".package(id:") || (m.contains(".package(name:") && m.contains("url:"))
}

/// A manifest's binary targets from an address: (name, address, sha256).
pub fn binary_targets(manifest: &str) -> Vec<(String, String, String)> {
    let m = uncommented(manifest);
    let mut out = Vec::new();
    for part in m.split(".binaryTarget(").skip(1) {
        let part = part.split(')').next().unwrap_or_default();
        let field = |k: &str| -> Option<String> { Some(part.split_once(&format!("{k}:"))?.1.trim_start().strip_prefix('"')?.split('"').next()?.to_string()) };
        if let (Some(name), Some(url), Some(sha)) = (field("name"), field("url"), field("checksum")) {
            out.push((name, url, sha.to_ascii_lowercase()));
        }
    }
    out
}

/// nixpkgs' packages of the system's libraries a manifest names: by their pkg-config module, by
/// Debian's package, or as linked by name, there or in a module map (`link "z"`).
pub fn system_libraries(manifest: &str, maps: &str) -> Vec<String> {
    let m = uncommented(manifest);
    let names = crate::recipe::names::build_names();
    let quoted = |s: &str| -> Vec<String> { s.split('"').skip(1).step_by(2).map(String::from).collect() };
    let debian = |n: &str| crate::recipe::names::deb_package(n).flatten();
    let module = |n: &str| names.pkg_config.get(n).cloned().flatten();
    let mut out = Vec::new();
    for part in m.split("pkgConfig:").skip(1) {
        out.extend(quoted(part).first().and_then(|n| module(n)));
    }
    for part in m.split(".apt(").skip(1) {
        out.extend(quoted(part.split(')').next().unwrap_or_default()).iter().filter_map(|n| debian(n)));
    }
    let linked = m.split(".linkedLibrary(").skip(1).filter_map(|p| quoted(p).first().cloned());
    let mapped = maps.lines().filter_map(|l| l.trim().strip_prefix("link ")?.trim().strip_prefix('"')?.split('"').next().map(String::from));
    for n in linked.chain(mapped) {
        out.extend(module(&n).or_else(|| debian(&format!("lib{n}-dev"))).or_else(|| (n == "z").then(|| "zlib".into())));
    }
    out.sort();
    out.dedup();
    out
}

/// `// swift-tools-version:5.9`: the oldest Swift that reads the manifest.
fn tools_version(manifest: &str) -> Option<String> {
    let l = manifest.lines().find(|l| !l.trim().is_empty())?;
    let v = l.split_once("swift-tools-version")?.1.trim_start_matches([':', ' ', '\t']);
    let v = v.split([';', ' ']).next()?.trim();
    v.starts_with(|c: char| c.is_ascii_digit()).then(|| v.to_string())
}

fn swift_version(cx: &Cx) -> Result<String> {
    let name = &cx.index.get("swift")?.name;
    Ok(name.rsplit('-').next().unwrap_or(name).to_string())
}

/// `url` in this computer's cache, by `key`: what a question looked at is there for the build.
fn cached(cx: &Cx, key: &str, url: &str, sha256: Option<&str>) -> Result<PathBuf> {
    let dir = cx.store.cache_dir().join("sources").join("swift");
    fs::create_dir_all(&dir).with_context(|| format!("making {}", dir.display()))?;
    for e in fs::read_dir(&dir)?.flatten() {
        let old = e.metadata().and_then(|m| m.modified()).ok().and_then(|m| m.elapsed().ok()).is_some_and(|a| a.as_secs() > 30 * 86_400);
        if old {
            let _ = fs::remove_file(e.path());
        }
    }
    let at = dir.join(key);
    let is_it = |p: &Path| sha256.is_none_or(|s| crate::keep::sha256_file(p).is_ok_and(|h| h == s));
    if at.is_file() && is_it(&at) {
        return Ok(at);
    }
    crate::say!("fetching {url}");
    let tmp = dir.join(format!(".{key}.{}", std::process::id()));
    let r = cx.store.http().get(url).call().map_err(|e| anyhow::anyhow!("fetching {url}: {e}"))?;
    let mut f = fs::File::create(&tmp)?;
    let n = std::io::copy(&mut std::io::Read::take(r.into_reader(), SOURCE_MAX + 1), &mut f).with_context(|| format!("fetching {url}"))?;
    if n > SOURCE_MAX || !is_it(&tmp) {
        let _ = fs::remove_file(&tmp);
        ensure!(n <= SOURCE_MAX, "{url} is larger than {} GB", SOURCE_MAX >> 30);
        bail!("{url} isn't the file its sha256 names");
    }
    fs::rename(&tmp, &at)?;
    Ok(at)
}

/// What nami looks at in a source archive: its manifest, its pins, whether it has submodules.
struct Source {
    manifest: String,
    /// Its module maps, which name the system's libraries their headers are of.
    maps: String,
    resolved: Option<String>,
    submodules: bool,
}

fn look(archive: &Path, what: &str) -> Result<Source> {
    // (Its files are in one folder, the repository's name and commit.)
    let t = crate::archive::peek(archive, &|p| p.ends_with("/module.modulemap") || matches!(p.split_once('/').map_or(p, |(_, r)| r), "Package.swift" | "Package.resolved")).with_context(|| format!("reading {what}'s source"))?;
    let maps = t.texts(|p| p.ends_with("module.modulemap")).map(|(_, s)| s).collect::<Vec<_>>().join("\n");
    Ok(Source { maps, manifest: t.text("Package.swift").with_context(|| format!("{what} isn't a Swift package: it has no Package.swift"))?.to_string(), resolved: t.text("Package.resolved").map(String::from), submodules: t.has(".gitmodules") })
}

/// This computer in an artifact bundle's `supportedTriples`, the best first.
fn is_here(triple: &str, s: System) -> Option<u8> {
    let cpu = triple.split('-').next()?;
    let ok = if s.arm { ["arm64", "aarch64"].contains(&cpu) } else { cpu == "x86_64" };
    // (A static program first.)
    let rank = match s.mac {
        true if triple.contains("-macosx") => 0,
        false if triple.contains("linux") && triple.ends_with("musl") => 0,
        false if triple.contains("linux") => 1,
        _ => return None,
    };
    ok.then_some(rank)
}

/// The programs of an artifact bundle's info.json for a computer: (name, its place in the bundle).
pub fn variants(info: &Value, s: System) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for (name, a) in info["artifacts"].as_object().into_iter().flatten().filter(|(_, a)| a["type"] == "executable") {
        let best = a["variants"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| {
                let rank = v["supportedTriples"].as_array()?.iter().filter_map(|t| is_here(t.as_str()?, s)).min()?;
                Some((rank, v["path"].as_str()?.to_string()))
            })
            .min();
        let inside = |p: &str| !p.starts_with('/') && !p.split('/').any(|c| c.is_empty() || c == "." || c == "..");
        if let Some((_, path)) = best.filter(|(_, p)| inside(p)) {
            out.push((name.clone(), path));
        }
    }
    out
}

/// A bundle's info.json, and where the bundle is in its zip.
fn bundle_info(zip: &Path) -> Result<(String, Value)> {
    let mut found = None;
    crate::archive::each_in_zip(&fs::read(zip)?, &mut |e, r| {
        let dir = e.path.strip_suffix("info.json").filter(|d| d.is_empty() || (d.ends_with(".artifactbundle/") && d.matches('/').count() == 1));
        if let (Some(d), None) = (dir, &found) {
            let mut s = String::new();
            std::io::Read::read_to_string(&mut std::io::Read::take(r, 16 << 20), &mut s)?;
            found = Some((d.to_string(), serde_json::from_str(&s)?));
        }
        Ok(())
    })?;
    found.context("it has no info.json")
}

fn address(spec: &Spec) -> Option<crate::releases::Address> {
    let (host, repo) = spec.name.split_once('/')?;
    let forge = if host == "github.com" { crate::releases::Forge::Github } else { crate::releases::Forge::Gitlab };
    Some(crate::releases::Address { forge, host: host.into(), repo: repo.into(), version: None })
}

/// The release's artifact bundle that has this computer: its file, fetched. None: it has none.
fn bundle(cx: &Cx, spec: &Spec, tag: &str, commit: &str) -> Result<Option<(File, PathBuf)>> {
    let Some(of) = address(spec) else { return Ok(None) };
    let get: forge::Get = &forge::fetch;
    let Some(r) = (forge::Releases { get, of: &of }).at(tag)? else { return Ok(None) };
    let own = of.name().to_ascii_lowercase();
    let mut l: Vec<&forge::File> = r.files.iter().filter(|f| f.name.to_ascii_lowercase().ends_with(BUNDLE)).collect();
    // (Of several, the one by the repository's name first.)
    l.sort_by_key(|f| (!f.name.to_ascii_lowercase().starts_with(&own), f.name.len(), f.name.clone()));
    for f in l {
        let at = cached(cx, &format!("{commit}-{}", crate::build::sanitize(&f.name)), &f.url, f.sha256.as_deref())?;
        match bundle_info(&at) {
            Ok((_, info)) if !variants(&info, System::here()).is_empty() => {
                return Ok(Some((File { url: f.url.clone(), name: f.name.clone(), sha256: f.sha256.clone(), check: Check::None }, at)));
            }
            _ => {}
        }
    }
    Ok(None)
}

/// Whether this computer compiles Swift packages. (On a Mac SwiftPM doesn't find nixpkgs' SDK in
/// the build sandbox yet: `xcrun --find swiftc`, "unable to find sdk: 'macosx'".)
fn compiles_here(name: &str, tag: &str, why: Option<&str>) -> Result<()> {
    ensure!(
        !crate::index::MAC,
        "nami does not compile Swift packages on macOS, and release {tag} of {name} has no artifact bundle (*{BUNDLE}) with a program for {}{}",
        System::here().said(),
        why.map(|w| format!(" ({w})")).unwrap_or_default()
    );
    Ok(())
}

fn source_file(repo: &str, commit: &str, place: &str) -> File {
    File { url: format!("{}#{place}", archive_url(repo, commit)), name: format!("{}-{}.tar.gz", repo.rsplit('/').next().unwrap_or(repo), &commit[..12]), sha256: None, check: Check::None }
}

pub fn resolve(cx: &Cx, spec: &Spec) -> Result<Resolved> {
    let all = all_tags(cx.store, &spec.name)?.with_context(|| format!("{} isn't there, or isn't a public repository", spec.name))?;
    let (tag, version, commit) = pick(&all, spec.version.as_deref()).with_context(|| match &spec.version {
        Some(v) => format!("{} has no tag for version {v}", spec.name),
        None => format!("{} has no tag that's a version", spec.name),
    })?;
    let mut notes = Vec::new();
    match bundle(cx, spec, tag, commit) {
        Ok(Some((file, at))) => {
            notes.push(format!("the artifact bundle of release {tag}, prebuilt: {}", if file.sha256.is_some() { "its sha256 is GitHub's, made as the file was uploaded" } else { "the release publishes no sha256, so nami.lock has this first download's" }));
            let local = BTreeMap::from([(file.url.clone(), at)]);
            return Ok(Resolved { version: version.to_string(), files: vec![file], notes, count: 1, local, ..Default::default() });
        }
        Ok(None) => {}
        Err(e) => notes.push(format!("couldn't look for an artifact bundle in release {tag} ({e:#}): it's built from source")),
    }
    // (Said before a source or the compiler is downloaded.)
    compiles_here(&spec.name, &tag.to_string(), notes.first().map(String::as_str))?;
    let mut local = BTreeMap::new();
    let mut fetch = |f: &File, commit: &str| -> Result<PathBuf> {
        let at = cached(cx, &format!("{commit}-{}", f.name), crate::prefetch::plain_url(&f.url), None)?;
        local.insert(f.url.clone(), at.clone());
        Ok(at)
    };
    let root = source_file(&spec.name, commit, "root");
    let own = look(&fetch(&root, commit)?, &spec.name)?;
    let have = swift_version(cx)?;
    let too_new = |s: &Source| tools_version(&s.manifest).filter(|v| crate::recipe::version_cmp(v, &have).is_gt());
    if let Some(need) = too_new(&own) {
        bail!("{} {version} needs Swift {need}, and nixpkgs here has Swift {have}; an older version may build (swift:{}@<version>)", spec.name, spec.name);
    }
    let pins = match &own.resolved {
        Some(t) => resolved(t).with_context(|| format!("{} {version}", spec.name))?,
        None => {
            ensure!(!has_dependencies(&own.manifest), "{} {version} has dependencies and no Package.resolved, which says at which versions: nami builds a Swift package only from pinned ones", spec.name);
            Vec::new()
        }
    };
    let mut files = vec![root];
    let mut submodules: Vec<String> = if own.submodules { vec![spec.name.clone()] } else { Vec::new() };
    let mut artifacts = Vec::new();
    let mut targets = |identity: &str, manifest: &str| {
        for (name, url, sha) in binary_targets(manifest) {
            artifacts.push((identity.to_string(), name, url, sha));
        }
    };
    targets(&spec.name.rsplit('/').next().unwrap_or_default().to_ascii_lowercase(), &own.manifest);
    for p in &pins {
        let repo = repository(&p.location).expect("one of nami's hosts");
        let f = source_file(&repo, &p.commit, &format!("{}={}", p.identity, p.location));
        let s = look(&fetch(&f, &p.commit)?, &repo)?;
        if let Some(need) = too_new(&s) {
            bail!("{} {version} needs {repo}, which needs Swift {need}, and nixpkgs here has Swift {have}", spec.name);
        }
        if s.submodules {
            submodules.push(repo.clone());
        }
        targets(&p.identity, &s.manifest);
        files.push(f);
    }
    for (identity, name, url, sha) in artifacts {
        ensure!(url.starts_with("https://") && !url.contains('#') && crate::keep::is_sha256(&sha) && crate::build::sanitize(&name) == name, "{} {version}: the binary target {name} of {identity} isn't one nami can pin", spec.name);
        files.push(File { name: super::file_name(&url), url: format!("{url}#artifact/{identity}/{name}"), sha256: Some(sha), check: Check::None });
    }
    if !submodules.is_empty() {
        notes.push(format!("{} git submodules, which a source archive hasn't: a build that needs them fails", if submodules.len() == 1 { format!("{} has", submodules[0]) } else { format!("{} have", crate::tell::and_list(&submodules)) }));
    }
    let count = pins.len() + 1;
    let mut runs = vec![format!("compiles {count} Swift package{} with nixpkgs' Swift {have} in nami's build sandbox (no network): their manifests (Package.swift), plugins and macros run there", if count == 1 { "" } else { "s" })];
    // (Several GB, the first time: said before the yes, when it can be.)
    let compiler: Vec<String> = [STDENV, "swift", "swiftpm"].iter().filter_map(|t| cx.program_path(t).ok()).collect();
    if let Ok((n, bytes, _)) = cx.store.to_fetch(&compiler)
        && n > 0
    {
        runs.push(format!("downloads nixpkgs' Swift first: {} unpacked", crate::agents::size_text(bytes)));
    }
    Ok(Resolved { version: version.to_string(), files, runs, notes, count, local, ..Default::default() })
}

const STDENV: &str = "swiftPackages.stdenv";

/// The sources laid out as SwiftPM leaves a workspace once it has fetched them, built, and each
/// executable product installed with the resources beside it.
const SCRIPT: &str = r#"export HOME=$NIX_BUILD_TOP/home TERM=dumb
set -o pipefail
mkdir -p "$HOME" src/.build "$out/bin"
tar -xzf "$set/root.tar.gz" -C src --strip-components=1 --no-same-owner
src=$PWD/src
: > .deps; : > .artifacts
while IFS=$'\t' read -r identity location file; do
  [ -n "$identity" ] || continue
  mkdir -p "$src/.build/checkouts/$identity"
  tar -xzf "$set/$file" -C "$src/.build/checkouts/$identity" --strip-components=1 --no-same-owner
  jq --arg i "$identity" --arg l "$location" '[(.object.pins // .pins)[] | select((.location // .repositoryURL) == $l)][0] | {basedOn: null, packageRef: {identity: $i, kind: "remoteSourceControl", location: $l, name: $i}, state: {name: "sourceControlCheckout", checkoutState: (.state | with_entries(select(.value != null)))}, subpath: $i}' "$src/Package.resolved" >> .deps
done < .packages
while IFS=$'\t' read -r identity location target url sha file; do
  [ -n "$identity" ] || continue
  at=$src/.build/artifacts/$identity/$target
  mkdir -p "$at"
  unzip -q "$set/$file" -d "$at"
  rm -rf "$at/__MACOSX"
  made=$(find "$at" -mindepth 1 -maxdepth 1 \( -name '*.xcframework' -o -name '*.artifactbundle' \) | head -1)
  # (A bundle's zip can have its files with no folder around them.)
  if [ -z "$made" ] && [ -f "$at/info.json" ]; then
    mkdir "$NIX_BUILD_TOP/bundle"; mv "$at"/* "$NIX_BUILD_TOP/bundle/"; made=$at/$target.artifactbundle; mv "$NIX_BUILD_TOP/bundle" "$made"
  fi
  case $made in
    *.artifactbundle) kind=$(jq -c '{typedArtifactsArchive: {_0: [.artifacts[].type]}}' "$made/info.json") ;;
    *) kind='{"xcframework": {}}' ;;
  esac
  ref=remoteSourceControl; [ "$location" != - ] || { ref=root; location=$src; }
  jq -n --arg i "$identity" --arg r "$ref" --arg l "$location" --arg t "$target" --arg u "$url" --arg s "$sha" --arg p "$made" --argjson k "$kind" '{kind: $k, packageRef: {identity: $i, kind: $r, location: $l, name: $i}, path: $p, source: {type: "remote", url: $u, checksum: $s}, targetName: $t}' >> .artifacts
done < .binaries
jq -n --slurpfile d .deps --slurpfile a .artifacts '{object: {artifacts: $a, dependencies: $d, prebuilts: []}, version: 7}' > "$src/.build/workspace-state.json"
cd "$src"
# A module map can name a header where a distribution has it: here it's in nixpkgs' library.
{ grep -rlF '"/usr/include/' --include=module.modulemap . || true; } | while IFS= read -r map; do
  for h in $(grep -o '"/usr/include/[^"]*"' "$map" | tr -d '"' | sort -u); do
    for d in $NAMI_SYSTEM; do
      [ ! -f "$d/include/${h#/usr/include/}" ] || { sed -i "s|\"$h\"|\"$d/include/${h#/usr/include/}\"|" "$map"; break; }
    done
  done
done

swift package --disable-sandbox dump-package > "$NIX_BUILD_TOP/manifest.json"
jq -r '.products[] | select(.type | has("executable")) | .name' "$NIX_BUILD_TOP/manifest.json" > "$NIX_BUILD_TOP/products"
# (An executable target with no product of its own is one too.)
if [ ! -s "$NIX_BUILD_TOP/products" ]; then
  jq -r '.targets[] | select(.type == "executable") | .name' "$NIX_BUILD_TOP/manifest.json" > "$NIX_BUILD_TOP/products"
fi
[ -s "$NIX_BUILD_TOP/products" ] || { echo "nami: this Swift package has no executable product"; exit 1; }
flags=(--disable-sandbox -c release -j "$NIX_BUILD_CORES")
# The system's libraries it names, for Swift's own C importer and its linker.
for p in $NAMI_SYSTEM; do
  [ ! -d "$p/include" ] || flags+=(-Xcc -isystem -Xcc "$p/include")
  [ ! -d "$p/lib" ] || flags+=(-Xlinker "-L$p/lib")
done
concatTo flags swiftpmFlags swiftpmFlagsArray
while IFS= read -r p; do
  if ! swift build "${flags[@]}" --product "$p" 2>&1 | tee "$NIX_BUILD_TOP/said"; then
    # (It asks for all of them again when one isn't pinned: the one that isn't here is said.)
    lacks=$(sed -n 's/.*Failed to clone repository \(.*\):$/\1/p' "$NIX_BUILD_TOP/said" | sort -u | while read -r l; do grep -qF "$l" "$NIX_BUILD_TOP/.packages" || echo "$l"; done | sed -n 1p)
    [ -z "$lacks" ] || echo "nami: it needs $lacks, which its Package.resolved doesn't pin"
    exit 1
  fi
done < "$NIX_BUILD_TOP/products"
made=$(swift build "${flags[@]}" --show-bin-path)
lib=$out/libexec/$NAMI_NAME
mkdir -p "$lib"
while IFS= read -r p; do
  install -Dm755 "$made/$p" "$lib/$p"
  ln -s "../libexec/$NAMI_NAME/$p" "$out/bin/$p"
done < "$NIX_BUILD_TOP/products"
# What a program reads beside itself: its resources, and libraries of its own.
for r in "$made"/*.resources "$made"/*.bundle "$made"/*.so "$made"/*.dylib; do
  [ ! -e "$r" ] || cp -R "$r" "$lib/"
done
"#;

pub fn build(cx: &Cx, spec: &Spec, r: &Resolved) -> Result<String> {
    let what = spec.entry();
    if let [f] = r.files.as_slice()
        && f.url.to_ascii_lowercase().ends_with(BUNDLE)
    {
        let host = spec.name.split('/').next().unwrap_or_default();
        ensure!(f.url.starts_with(&format!("https://{host}/")), "{what}: {} isn't from {host}", f.url);
        return prebuilt(cx, spec, r);
    }
    compiles_here(&spec.name, &r.version, None)?;
    let (mut packages, mut binaries) = (Vec::new(), Vec::new());
    let locations: BTreeMap<&str, &str> = r.files.iter().filter_map(|f| fragment(&f.url)).filter(|f| !f.starts_with("artifact/")).filter_map(|f| f.split_once('=')).collect();
    let mut rels: BTreeMap<String, String> = BTreeMap::new();
    for f in &r.files {
        let place = fragment(&f.url).with_context(|| format!("{what}: {} isn't one of a Swift package's files", f.url))?;
        let clean = |s: &str| !s.is_empty() && !s.starts_with(['.', '-']) && crate::build::sanitize(s) == s;
        let rel = if place == "root" {
            "root.tar.gz".to_string()
        } else if let Some((identity, target)) = place.strip_prefix("artifact/").and_then(|p| p.split_once('/')) {
            ensure!(clean(identity) && clean(target), "{what}: nami can't use the binary target {place}");
            let rel = format!("artifact-{identity}-{target}.zip");
            binaries.push(vec![identity.into(), locations.get(identity).copied().unwrap_or("-").into(), target.into(), crate::prefetch::plain_url(&f.url).into(), f.sha256.clone().unwrap_or_default(), rel.clone()]);
            rel
        } else {
            let (identity, location) = place.split_once('=').with_context(|| format!("{what}: {} isn't one of a Swift package's files", f.url))?;
            ensure!(clean(identity) && repository(location).is_some(), "{what}: nami can't use the dependency {place}");
            let rel = format!("{identity}.tar.gz");
            packages.push(vec![identity.into(), location.into(), rel.clone()]);
            rel
        };
        rels.insert(f.url.clone(), rel);
    }
    ensure!(rels.values().any(|r| r == "root.tar.gz"), "{what}: nami.lock has no source of its own");
    let rel = |f: &File| -> Result<String> { Ok(rels[&f.url].clone()) };
    let (set, _) = super::fetch_set(cx, &format!("swift-{}-{}-sources", spec.short(), r.version), r, &rel, &|_| Vec::new())?;
    let mut job = Job::new(&format!("swift-{}", spec.short()), &r.version, SCRIPT);
    job.stdenv = STDENV.into();
    job.tools = ["swift", "swiftpm", "jq", "unzip"].map(String::from).to_vec();
    job.env.insert("NAMI_SYSTEM".into(), String::new());
    if !crate::index::MAC {
        // What every program's Foundation is on Linux, found beside it as it's patched.
        job.libs = ["swift-corelibs-foundation", "swift-foundation", "swift-corelibs-libdispatch"].map(|l| format!("swiftPackages.{l}")).to_vec();
        let mut system = std::collections::BTreeSet::new();
        for rel in rels.values().filter(|r| r.ends_with(".tar.gz")) {
            let s = look(&cx.store.phys(&set).join(rel), &what)?;
            system.extend(system_libraries(&s.manifest, &s.maps).into_iter().filter(|a| cx.index.get(a).is_ok()));
        }
        let outputs = system.iter().filter_map(|a| cx.index.get(a).ok()).flat_map(|p| ["dev", "lib", "out"].into_iter().filter_map(|o| p.outputs.get(o).cloned().flatten()).collect::<Vec<_>>());
        job.env.insert("NAMI_SYSTEM".into(), outputs.collect::<Vec<_>>().join(" "));
        job.libs.extend(system);
        job.tools.push("pkg-config".into());
        job.autopatch = true;
    }
    job.inputs = vec![set.clone()];
    job.env.insert("set".into(), set);
    job.env.insert("NAMI_NAME".into(), spec.short());
    // (swiftpm brings build steps of its own.)
    job.env.insert("dontUseSwiftpmInstall".into(), "1".into());
    job.files = vec![(".packages".into(), super::lines(&packages)), (".binaries".into(), super::lines(&binaries))];
    job.run(cx)
}

/// An artifact bundle's programs for this computer, made a package as a release's are.
fn prebuilt(cx: &Cx, spec: &Spec, r: &Resolved) -> Result<String> {
    let f = &r.files[0];
    let rel = crate::build::sanitize(&f.name);
    let (set, _) = super::fetch_set(cx, &format!("swift-{}-{}-bundle", spec.short(), r.version), r, &|_| Ok(rel.clone()), &|_| Vec::new())?;
    let zip = cx.store.phys(&set).join(&rel);
    let (dir, info) = bundle_info(&zip).with_context(|| format!("reading {}", f.name))?;
    let programs = variants(&info, System::here());
    ensure!(!programs.is_empty(), "{} has no program for {}", f.name, System::here().said());
    let scratch = super::Scratch::new("swift")?;
    let whole = scratch.path().join("bundle");
    crate::archive::unpack_bytes(&fs::read(&zip)?, &whole, false)?;
    let whole = whole.join(dir);
    crate::releases::files::build_from(cx, &spec.entry(), &spec.short(), &r.version, &f.name, &|top| {
        for (name, path) in &programs {
            // Its folder with what's beside it, unless that's the whole bundle.
            let at = whole.join(path);
            ensure!(at.is_file(), "{} has no {path}, which its info.json names", f.name);
            let folder = at.parent().filter(|p| *p != whole.as_path());
            let to = top.join("bin");
            fs::create_dir_all(&to)?;
            match folder {
                Some(d) => copy(d, &to)?,
                None => drop(fs::copy(&at, to.join(name))?),
            }
            let file = at.file_name().and_then(|n| n.to_str()).unwrap_or(name);
            if folder.is_some() && file != name && !to.join(name).exists() {
                fs::rename(to.join(file), to.join(name))?;
            }
        }
        Ok(())
    })
}

/// The files and folders of `from` in `to`.
fn copy(from: &Path, to: &Path) -> Result<()> {
    fs::create_dir_all(to)?;
    for e in fs::read_dir(from)?.flatten() {
        let (t, at) = (e.file_type()?, to.join(e.file_name()));
        if t.is_dir() {
            copy(&e.path(), &at)?;
        } else if t.is_symlink() {
            if at.symlink_metadata().is_err() {
                std::os::unix::fs::symlink(fs::read_link(e.path())?, &at)?;
            }
        } else {
            fs::copy(e.path(), &at)?;
        }
    }
    Ok(())
}

// ---------- search and info ----------

/// Swift has no registry to search: a package found by its address.
pub fn search(store: &crate::store::Store, q: &str) -> Result<Vec<crate::query::Item>> {
    let name = q.trim().trim_start_matches("https://").trim_end_matches('/').trim_end_matches(".git").to_string();
    let spec = Spec { lang: Lang::Swift, name, version: None };
    if !valid(&spec.name) {
        return Ok(Vec::new());
    }
    Ok(info(store, &spec)?.into_iter().collect())
}

pub fn info(store: &crate::store::Store, spec: &Spec) -> Result<Option<crate::query::Item>> {
    let Some(all) = all_tags(store, &spec.name)? else { return Ok(None) };
    let Some((_, version, _)) = pick(&all, spec.version.as_deref()) else { return Ok(None) };
    // (Its description is a lookup GitHub limits: gone without.)
    let about = address(spec).and_then(|of| (forge::Releases { get: &forge::fetch, of: &of }).repository().ok().flatten()).unwrap_or_default();
    let s = |k: &str| about[k].as_str().map(str::trim).filter(|s| !s.is_empty()).map(String::from);
    let license = about["license"]["spdx_id"].as_str().filter(|l| *l != "NOASSERTION").map(String::from);
    Ok(Some(super::item(Lang::Swift, &spec.name, version, s("description"), s("homepage").or_else(|| Some(format!("https://{}", spec.name))), license, false)))
}

/// Its tags that are versions, newest first: (version, whether it's a prerelease).
pub fn versions(store: &crate::store::Store, spec: &Spec) -> Result<Vec<(String, bool)>> {
    let all = all_tags(store, &spec.name)?.with_context(|| format!("{} isn't there, or isn't a public repository", spec.name))?;
    let mut l: Vec<String> = all.iter().filter_map(|(t, _)| version_of(t).map(String::from)).collect();
    l.sort_by(|a, b| crate::recipe::version_cmp(b, a));
    l.dedup();
    Ok(l.into_iter().map(|v| { let p = forge::is_prerelease(&v); (v, p) }).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINUX: System = System { mac: false, arm: false };

    #[test]
    fn addresses() {
        for ok in ["github.com/nicklockwood/SwiftFormat", "gitlab.com/group/sub/tool"] {
            assert!(valid(ok), "{ok}");
        }
        for bad in ["nicklockwood/SwiftFormat", "github.com/x", "github.com/a/b/c", "example.org/a/b", "github.com/../b", "github.com/a/b.git", "github.com/a/b c", "github.com/-a/b"] {
            assert!(!valid(bad), "{bad}");
        }
        for (l, r) in [
            ("https://github.com/apple/swift-log.git", "github.com/apple/swift-log"),
            ("https://github.com/apple/swift-log/", "github.com/apple/swift-log"),
            ("git@github.com:apple/swift-log.git", "github.com/apple/swift-log"),
            ("ssh://git@github.com/apple/swift-log", "github.com/apple/swift-log"),
            ("https://www.github.com/apple/swift-log", "github.com/apple/swift-log"),
        ] {
            assert_eq!(repository(l).as_deref(), Some(r), "{l}");
        }
        for bad in ["https://example.org/a/b", "file:///tmp/x", "/tmp/x", ""] {
            assert_eq!(repository(bad), None, "{bad}");
        }
        assert_eq!(archive_url("gitlab.com/g/s/t", "abc"), "https://gitlab.com/g/s/t/-/archive/abc/t-abc.tar.gz");
    }

    #[test]
    fn the_newest_tag_that_fits() {
        let (a, b, c) = ("a".repeat(40), "b".repeat(40), "c".repeat(40));
        let refs = format!("001e# service=git-upload-pack\n0000015b{a} HEAD\0multi_ack\n003f{a} refs/heads/main\n003e{b} refs/tags/0.54.0\n003e{b} refs/tags/0.55.0\n0041{c} refs/tags/0.55.0^{{}}\n003e{a} refs/tags/v0.55.3\n003e{a} refs/tags/0.56.0-beta-1\n003e{a} refs/tags/latest\n003f{a} refs/tags/protobuf-32.1\n");
        let t = tags(&refs);
        assert_eq!(t.iter().find(|(t, _)| t == "0.55.0").map(|(_, c)| c.as_str()), Some(c.as_str()), "an annotated tag's commit");
        assert_eq!(pick(&t, None), Some(("v0.55.3", "0.55.3", a.as_str())));
        assert_eq!(pick(&t, Some("0.54")).unwrap().1, "0.54.0");
        assert_eq!(pick(&t, Some("0.56")), None);
        assert_eq!(pick(&t, Some("0.56.0-beta-1")).unwrap().0, "0.56.0-beta-1");
        assert_eq!(pick(&t, Some("0.5")), None);
    }

    #[test]
    fn pins_of_each_format() {
        let c = "3fd7c1f1b2f3a4b5c6d7e8f901234567890abcde";
        let v1 = format!(r#"{{"object": {{"pins": [{{"package": "PathKit", "repositoryURL": "https://github.com/kylef/PathKit.git", "state": {{"branch": null, "revision": "{c}", "version": "1.0.1"}}}}]}}, "version": 1}}"#);
        let v3 = format!(r#"{{"originHash": "x", "pins": [{{"identity": "pathkit", "kind": "remoteSourceControl", "location": "https://github.com/kylef/PathKit.git", "state": {{"revision": "{c}", "version": "1.0.1"}}}}], "version": 3}}"#);
        let want = vec![Pinned { identity: "pathkit".into(), location: "https://github.com/kylef/PathKit.git".into(), commit: c.into() }];
        assert_eq!(resolved(&v1).unwrap(), want);
        assert_eq!(resolved(&v3).unwrap(), want);
        let e = |t: &str| resolved(t).unwrap_err().to_string();
        assert!(e(&v3.replace("github.com", "example.org")).contains("https://example.org/kylef/PathKit.git, which nami can't pin"));
        assert!(e(&v3.replace("remoteSourceControl", "registry")).contains("can't pin"));
        assert!(e(&v3.replace(c, "main")).contains("no commit"));
    }

    #[test]
    fn a_manifest_read_as_text() {
        let m = "// swift-tools-version:5.9\nimport PackageDescription\nlet package = Package(\n  name: \"x\",\n  // .package(url: \"https://github.com/a/b\", from: \"1.0.0\"),\n  targets: [\n    .binaryTarget(\n      name: \"SwiftLintBinary\",\n      url: \"https://github.com/realm/SwiftLint/releases/download/0.65.1/SwiftLintBinary.artifactbundle.zip\",\n      checksum: \"ABAB\"\n    ),\n    .binaryTarget(name: \"Here\", path: \"x.xcframework\"),\n  ])\n";
        assert_eq!(tools_version(m).as_deref(), Some("5.9"));
        assert_eq!(tools_version("// swift-tools-version: 6.1;(experimental)\n").as_deref(), Some("6.1"));
        assert!(!has_dependencies(m), "one in a comment");
        assert!(has_dependencies("  .package(\n    url: \"https://github.com/a/b\", from: \"1.0.0\")") && has_dependencies(".package(name: \"b\", url: \"https://github.com/a/b\")") && !has_dependencies(".package(path: \"../b\")"));
        assert_eq!(binary_targets(m), [("SwiftLintBinary".to_string(), "https://github.com/realm/SwiftLint/releases/download/0.65.1/SwiftLintBinary.artifactbundle.zip".to_string(), "abab".to_string())]);
    }

    #[test]
    fn libraries_of_the_system() {
        // Kanna's, on Linux.
        let m = ".systemLibrary(name: \"libxml2\", path: \"Modules\", pkgConfig: \"libxml-2.0\", providers: [.brew([\"libxml2\"]), .apt([\"libxml2-dev\"])]),\n.target(name: \"x\", linkerSettings: [.linkedLibrary(\"sqlite3\"), .linkedLibrary(\"z\")])";
        assert_eq!(system_libraries(m, ""), ["libxml2", "sqlite", "zlib"]);
        assert_eq!(system_libraries(".target(name: \"x\")", "module zlibLinux [system] {\n    header \"shim.h\"\n    link \"z\"\n    export *\n}"), ["zlib"]);
    }

    #[test]
    fn an_artifact_bundles_programs() {
        // SwiftFormat's info.json, shortened.
        let info = serde_json::json!({"schemaVersion": "1.0", "artifacts": {
            "swiftformat": {"type": "executable", "version": "0.55.3", "variants": [
                {"path": "swiftformat-0.55.3-macos/bin/swiftformat", "supportedTriples": ["x86_64-apple-macosx", "arm64-apple-macosx"]},
                {"path": "swiftformat-0.55.3-linux-gnu/bin/swiftformat", "supportedTriples": ["x86_64-unknown-linux-gnu"]},
                {"path": "swiftformat-0.55.3-linux-musl/bin/swiftformat", "supportedTriples": ["x86_64-swift-linux-musl"]}]},
            "lib": {"type": "staticLibrary", "variants": [{"path": "x", "supportedTriples": ["x86_64-unknown-linux-gnu"]}]},
            "out": {"type": "executable", "variants": [{"path": "../../x", "supportedTriples": ["x86_64-unknown-linux-gnu"]}]}}});
        let at = |s: System| variants(&info, s);
        assert_eq!(at(LINUX), [("swiftformat".to_string(), "swiftformat-0.55.3-linux-musl/bin/swiftformat".to_string())]);
        assert_eq!(at(System { mac: true, arm: true })[0].1, "swiftformat-0.55.3-macos/bin/swiftformat");
        assert!(at(System { mac: false, arm: true }).is_empty(), "none for Linux on ARM");
    }
}
