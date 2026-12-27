//! `nami image`: where the image goes, and what's said of it.

use std::path::{Path, PathBuf};

use anyhow::{bail, ensure, Context, Result};
use serde_json::json;

use crate::image::contents::{Contents, Node};
use crate::image::oci::{self, Made};
use crate::image::registry::{self, Name};
use crate::image::{self, sbom, Gathered, Options};
use crate::store::Store;
use crate::{errors, log, tell};

pub(crate) struct Where {
    pub tag: Option<String>,
    pub output: Option<PathBuf>,
    pub load: bool,
    pub push: Option<String>,
    pub sbom: Option<PathBuf>,
    pub dry_run: bool,
    pub json: bool,
}

pub(crate) fn image(store: &Store, options: Options, to: Where) -> Result<()> {
    // What's wrong with a name is said before anything is built.
    let push = to.push.as_deref().map(Name::parse).transpose()?;
    if let Some(t) = &to.tag {
        Name::parse(t)?;
    }
    let several = options.arch.len() > 1;
    let engine = to.load.then(engine).transpose()?;
    ensure!(!(to.load && several), "--load takes an image for one processor: Docker's own store keeps no more. --push or -o takes several");
    // (The build may run in another folder.)
    let here = std::env::current_dir()?;
    let at = |p: &Path| here.join(p);

    // Stdout is for the digest, or the JSON; what a build prints isn't.
    errors::stdout_aside();
    let made = make(store, &options, &to, push.as_ref(), engine, &at);
    errors::stdout_back();
    log::settle();
    let (g, made) = made?;
    let (made, mut value) = match made {
        Some((made, v)) => (Some(made), v),
        None => (None, json!({ "dry_run": true })),
    };
    if to.json {
        value["name"] = json!(g.name);
        value["images"] = g.contents.iter().enumerate().map(|(n, c)| about(c, &g, made.as_ref().map(|m| &m.images[n]), to.dry_run)).collect();
        value["left_out"] = g.left_out.iter().map(|(what, why)| json!({ "what": what, "why": why })).collect();
        value["notes"] = json!(g.notes);
        println!("{}", serde_json::to_string(&value)?);
    } else if to.dry_run {
        for c in &g.contents {
            println!("{}", list(c));
        }
    } else if let Some(d) = value["digest"].as_str().filter(|_| !std::io::IsTerminal::is_terminal(&std::io::stdout())) {
        // For scripts; a terminal has it above.
        println!("{}", value["pushed"].as_str().unwrap_or(d));
    }
    Ok(())
}

type Done = (Gathered, Option<(Made, serde_json::Value)>);

fn make(store: &Store, options: &Options, to: &Where, push: Option<&Name>, engine: Option<&'static str>, at: &dyn Fn(&Path) -> PathBuf) -> Result<Done> {
    let g = image::gather(store, options)?;
    if to.dry_run {
        said(&g, None);
        return Ok((g, None));
    }
    let tag = to.tag.clone().or(to.push.clone()).unwrap_or_else(|| format!("{}:latest", g.name));
    let work = image::workspace(store);
    let made = oci::write(&g.contents, &tag, &work.0)?;
    let compressed: u64 = made.images.iter().map(|i| i.size()).sum();
    let mut v = json!({ "digest": made.top.digest, "size": compressed, "unpacked": g.contents.iter().map(Contents::size).sum::<u64>() });

    let mut lines = Vec::new();
    let file = to.output.clone().or_else(|| (!to.load && push.is_none()).then(|| PathBuf::from(format!("{}.tar", g.name))));
    if let Some(f) = &file {
        oci::archive(&made, &tag, &at(f))?;
        v["archive"] = json!(at(f));
        v["tag"] = json!(tag);
        lines.push(format!("✓ {}", f.display()));
    }
    if let Some(engine) = engine {
        let f = match &file {
            Some(f) => at(f),
            None => {
                let f = work.0.join("image.tar");
                oci::archive(&made, &tag, &f)?;
                f
            }
        };
        log::status(&format!("Loading {tag} into {engine}"));
        let o = std::process::Command::new(engine).args(["load", "-i"]).arg(&f).output().with_context(|| format!("running {engine} load"))?;
        ensure!(o.status.success(), "{engine} load failed: {}", String::from_utf8_lossy(&o.stderr).trim());
        v["loaded"] = json!({ "by": engine, "tag": tag });
        lines.push(format!("✓ {tag} in {engine}"));
    }
    if let Some(name) = push {
        let sent = registry::push(name, &made)?;
        let whole = format!("{}/{}", name.host, name.path);
        v["pushed"] = json!(format!("{whole}@{}", made.top.digest));
        v["sent"] = json!({ "layers": sent.blobs, "bytes": sent.bytes, "there_already": sent.had });
        let had = if sent.had > 0 { format!(", {} there already", sent.had) } else { String::new() };
        lines.push(format!("✓ {whole}:{} · sent {} ({}{had})", name.tag, tell::size(sent.bytes), tell::count(sent.blobs, "layer", "layers")));
    }
    if let Some(f) = &to.sbom {
        let all: Vec<serde_json::Value> = g.contents.iter().zip(&made.images).map(|(c, i)| sbom::spdx(c, i)).collect();
        for (doc, i) in all.iter().zip(&made.images) {
            // (A document describes one image: with several, each has its own file.)
            let f = if all.len() == 1 { at(f) } else { at(&f.with_file_name(format!("{}-{}", oci::processor(i.system), f.file_name().unwrap_or_default().to_string_lossy()))) };
            std::fs::write(&f, serde_json::to_vec_pretty(doc)?).with_context(|| format!("writing {}", f.display()))?;
            lines.push(format!("✓ {}: the packages in it, as SPDX", f.display()));
        }
    }
    for l in &lines {
        crate::say!("{l}");
    }
    crate::say!("  {}", made.top.digest);
    said(&g, Some(&made));
    if let Some(f) = file.filter(|_| !to.load && push.is_none()) {
        crate::say!("");
        crate::say!("  Run it: docker load -i {} && docker run --rm --read-only --tmpfs /tmp {tag}", f.display());
    }
    Ok((g, Some((made, v))))
}

/// `nodejs 22.12.0 90 MB`.
fn sized(p: &crate::image::contents::Package) -> String {
    format!("{} {}", tell::shown(p.name()), tell::size(p.size))
}

fn command(entry: &[String]) -> String {
    let short = |w: &String| {
        let w = if w.starts_with("/nix/store/") { w.rsplit('/').next().unwrap_or(w) } else { w };
        if w.is_empty() || w.contains([' ', '"', '\'', '$']) { format!("{w:?}") } else { w.to_string() }
    };
    entry.iter().map(short).collect::<Vec<_>>().join(" ")
}

fn said(g: &Gathered, made: Option<&Made>) {
    for (n, c) in g.contents.iter().enumerate() {
        let mut first = vec![format!("linux/{}", oci::processor(c.system))];
        if let Some(i) = made.map(|m| &m.images[n]) {
            first.push(format!("{} compressed", tell::size(i.size())));
        }
        first.push(format!("{} unpacked", tell::size(c.size())));
        if let Some(i) = made.map(|m| &m.images[n]) {
            first.push(tell::count(i.layers.len(), "layer", "layers"));
        }
        crate::say!("  {}", first.join(" · "));
        crate::say!("  starts     {}  ({})", command(&c.entry), g.entry_from);
        crate::say!("  as         user {} in {}", c.user.id, c.dir);
        crate::say!("  app        {}, {}  ({})", tell::count(c.app.len(), "file", "files"), tell::size(c.app_size()), g.app_from);
        let named: Vec<String> = c.packages.iter().filter(|p| p.listed.is_some()).map(|p| tell::shown(p.name())).collect();
        let rest = c.packages.len() - named.len();
        crate::say!("  packages   {}", if named.is_empty() { format!("the {rest} the app needs") } else { format!("{}, and the {rest} they need", named.join(", ")) });
        let own: Vec<&str> = c.environment.keys().map(String::as_str).filter(|k| !["PATH", "HOME", "SSL_CERT_FILE"].contains(k)).collect();
        if !own.is_empty() {
            crate::say!("  variables  {}", own.join(", "));
        }
        let mut big: Vec<_> = c.packages.iter().collect();
        big.sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.base.cmp(&b.base)));
        crate::say!("  largest    {}", big.iter().take(4).map(|p| sized(p)).collect::<Vec<_>>().join(", "));
    }
    for (what, why) in &g.left_out {
        crate::say!("  left out   {what}: {why}");
    }
    for n in &g.notes {
        crate::say!("  note: {n}");
    }
}

/// `--dry-run`: every store path and file.
fn list(c: &Contents) -> String {
    let mut out = vec![format!("linux/{}", oci::processor(c.system))];
    out.extend(c.packages.iter().map(|p| format!("  /nix/store/{}  {}", p.base, tell::size(p.size))));
    for i in c.base.iter().chain(&c.app) {
        out.push(match &i.node {
            Node::Folder => format!("  /{}/", i.path),
            Node::Link(to) => format!("  /{} -> {to}", i.path),
            Node::File(_) => format!("  /{}  {}", i.path, tell::size(i.size())),
        });
    }
    out.extend(c.environment.iter().map(|(k, v)| format!("  {k}={v}")));
    out.join("\n")
}

fn about(c: &Contents, g: &Gathered, image: Option<&oci::Image>, all: bool) -> serde_json::Value {
    let mut v = json!({
        "platform": format!("linux/{}", oci::processor(c.system)),
        "version": c.version,
        "entrypoint": c.entry,
        "entrypoint_from": g.entry_from,
        "app_from": g.app_from,
        "user": c.user.id,
        "folder": c.dir,
        "environment": c.environment,
        "labels": c.labels,
        "unpacked": c.size(),
        "packages": c.packages.iter().map(|p| json!({ "path": format!("/nix/store/{}", p.base), "listed": p.listed, "size": p.size })).collect::<Vec<_>>(),
        "app": { "files": c.app.len(), "size": c.app_size() },
    });
    if all {
        v["files"] = c.base.iter().chain(&c.app).map(|i| json!({ "path": format!("/{}", i.path), "size": i.size() })).collect();
    }
    if let Some(i) = image {
        v["digest"] = json!(i.manifest.digest);
        v["size"] = json!(i.size());
        v["layers"] = i.layers.iter().map(|l| json!({ "digest": l.blob.digest, "size": l.blob.size, "unpacked": l.unpacked, "has": l.about })).collect();
    }
    v
}

fn engine() -> Result<&'static str> {
    let has = |p: &str| std::env::var_os("PATH").is_some_and(|path| std::env::split_paths(&path).any(|d| d.join(p).is_file()));
    match ["docker", "podman"].into_iter().find(|p| has(p)) {
        Some(e) => Ok(e),
        None => bail!("--load: no docker or podman on this computer; without it, nami writes an archive either of them loads"),
    }
}
