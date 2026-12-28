//! `nami image`: a container image of a project, with exactly the builds its nami.lock has.
//!
//! What's in it is plain data ([`contents::Contents`]), put together here: the closure of the
//! project's packages, its app (built as `nami bundle` builds it, or its `build` task's outputs, or
//! its files) and the little a program expects around it. [`oci`] writes that as layers,
//! [`registry`] sends them. No container runtime, root or Dockerfile takes part, and nothing is run
//! in the image to make it, so an ARM image can be made on x86_64 and a Linux one on a Mac.

pub mod contents;
pub mod oci;
pub mod registry;
pub mod sbom;
mod source;
pub(crate) use source::{secret, secret_in, secret_variable, web_address};
mod start;
mod tar;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, ensure, Context, Result};

use crate::bundle::project::{App, APP};
use crate::index::Index;
use crate::lang::Facts;
use crate::profile::{Entry, Profiles};
use crate::project::{self, Project};
use crate::store::{base_name, Store, STORE_DIR};
use contents::{Contents, Data, Item, Node, Package, USER};
use source::Source;

pub struct Options {
    pub project: Option<String>,
    pub run: Option<String>,
    pub shell: bool,
    /// `NAME=value`, over the project's `environment`.
    pub environment: Vec<String>,
    /// More of the project's files, as `outputs` names them.
    pub files: Vec<String>,
    /// Packages in it that nami would leave out, and the other way round.
    pub with: Vec<String>,
    pub without: Vec<String>,
    pub locked: bool,
    /// Empty: this computer's processor.
    pub arch: Vec<String>,
}

/// What's in the image and what isn't, to tell the person.
pub struct Gathered {
    pub name: String,
    /// One for each processor.
    pub contents: Vec<Contents>,
    /// Where its files are from: `the outputs of the task build`.
    pub app_from: String,
    /// Where what it starts is from: `the task start`.
    pub entry_from: String,
    /// (what, why), of packages, files and variables.
    pub left_out: Vec<(String, String)>,
    pub notes: Vec<String>,
}

/// `x86`, `arm`, as nami's files have them, and the names others use.
fn system_of(arch: &str) -> Result<&'static str> {
    match arch {
        "x86" | "x86_64" | "amd64" => Ok("x86_64-linux"),
        "arm" | "arm64" | "aarch64" => Ok("aarch64-linux"),
        _ => Err(crate::errors::coded(crate::errors::Code::InvalidArgs, format!("--arch {arch}: an image is for x86 or arm"))),
    }
}

fn facts(system: &str) -> Facts {
    let same = |f: &Facts| (f.processor == "arm") == system.starts_with("aarch64") && f.system == "linux";
    let here = Facts::here();
    if same(&here) { here } else { Facts { system: "linux", processor: if system.starts_with("aarch64") { "arm" } else { "x86" }, host: Some(String::new()) } }
}

/// What builds a program or helps to write it, beside [`project::BUILD_TOOLS`]: a program that runs
/// has no use for them.
const FOR_WORK: &[&str] = &[
    "rustfmt", "clippy", "rust-analyzer", "cargo-watch", "cargo-nextest", "bacon", "gopls", "delve", "golangci-lint", "gotools", "air", "eslint", "prettier", "biome", "typescript", "typescript-language-server", "pnpm", "yarn", "uv", "poetry",
    "ruff", "black", "mypy", "pyright", "gdb", "lldb", "valgrind", "clang-tools", "bear", "ccache", "sccache", "mold", "patchelf", "shellcheck", "shfmt", "pre-commit", "lefthook", "just", "watchexec", "entr", "git", "gh", "docker", "podman", "docker-compose", "kubectl",
];

/// Why a listed package isn't for running the app. None: it is.
fn for_work(name: &str, index: &Index, store: &Store) -> Option<&'static str> {
    let whole = crate::index::split_version(name).0;
    let base = whole.rsplit('.').next().unwrap_or(whole);
    let one_of = |l: &[&str]| l.iter().any(|t| base == *t || base.strip_prefix(t).is_some_and(|r| r.strip_prefix(['_', '-']).unwrap_or(r).starts_with(|c: char| c.is_ascii_digit())));
    if one_of(project::BUILD_TOOLS) || base.starts_with("gcc-") || base.starts_with("dotnet-sdk") {
        return Some("a build tool");
    }
    if one_of(FOR_WORK) {
        return Some("a tool for development");
    }
    let pkg = index.get(name).ok()?;
    let programs = pkg.install_paths().iter().any(|p| store.phys(p).join("bin").is_dir());
    (pkg.outputs.contains_key("dev") && !pkg.outputs.contains_key("bin") && pkg.main_program.is_none() && pkg.apps.is_none() && !programs).then_some("a library: a program linked to it brings it")
}

/// One processor's catalog and the project's packages from it.
struct Pinned {
    system: &'static str,
    project: Project,
    index: Index,
    entries: Vec<Entry>,
}

pub fn gather(store: &Store, o: &Options) -> Result<Gathered> {
    let file = project::locate_local(o.project.as_deref())?;
    let file = if file.is_dir() { project::file_in(&file).with_context(|| format!("no {} in {}", project::FILE, file.display()))? } else { file };
    let dir = std::fs::canonicalize(file.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new(".")))?;
    let file = dir.join(file.file_name().unwrap_or_default());
    let text = std::fs::read_to_string(&file).with_context(|| format!("reading {}", file.display()))?;
    let name = image_name(&crate::lang::title(&text).unwrap_or_else(|| dir.file_name().unwrap_or_default().to_string_lossy().into_owned()));

    let own = if crate::arch::ARM { "aarch64-linux" } else { "x86_64-linux" };
    let mut systems: Vec<&'static str> = o.arch.iter().map(|a| system_of(a)).collect::<Result<_>>()?;
    if systems.is_empty() {
        systems.push(own);
    }
    systems.sort_by_key(|s| std::cmp::Reverse(*s)); // (x86_64 first, as others list them.)
    systems.dedup();

    // What can't be made here is said before anything is downloaded for it.
    for s in systems.iter().filter(|s| **s != crate::index::SYSTEM) {
        let p = crate::config::as_if_on(&facts(s), || project::read(&file))?;
        if own_outputs(&p).is_none() {
            crate::bundle::project::buildable_for(&dir, &dir, s)?;
        }
    }
    let pinned = systems.iter().map(|s| pin(store, &file, s, o.locked)).collect::<Result<Vec<_>>>()?;
    let mut g = Gathered { name, contents: Vec::new(), app_from: String::new(), entry_from: String::new(), left_out: Vec::new(), notes: Vec::new() };
    let source = Source::of(&dir);
    for p in &pinned {
        let c = one(store, o, p, &file, &source, &mut g)?;
        g.contents.push(c);
    }
    let mut seen = BTreeSet::new();
    g.left_out.retain(|l| seen.insert(l.clone()));
    let mut seen = BTreeSet::new();
    g.notes.retain(|l| seen.insert(l.clone()));
    Ok(g)
}

/// A project's name as an image's can be: lowercase letters, digits, `-`.
fn image_name(name: &str) -> String {
    let n: String = name.to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    let n = n.split('-').filter(|p| !p.is_empty()).collect::<Vec<_>>().join("-");
    if n.is_empty() { "app".into() } else { n }
}

/// The packages for `system`, fetched: nami.lock's, and any it hasn't yet from the catalog release
/// it names, added to it.
fn pin(store: &Store, file: &Path, system: &'static str, locked: bool) -> Result<Pinned> {
    let lock_path = crate::lock::path_for(file);
    if system == crate::index::SYSTEM {
        let project = project::read(file)?;
        let entries = project::packages(store, &Profiles::personal(store)?, file, locked)?;
        let index = match crate::lock::load(&lock_path)?.catalog {
            Some(c) => Index::load_pinned(store, &c.sha256, c.source_for(store).as_deref())?,
            None => Index::load(store)?,
        };
        return Ok(Pinned { system, project, index, entries });
    }
    let project = crate::config::as_if_on(&facts(system), || project::read(file))?;
    let mut lock = crate::lock::load(&lock_path)?;
    let mut part = lock.elsewhere.remove(system).unwrap_or_default();
    // Where its catalog is: the release pinned for it, else this computer's kind's, beside it.
    let beside = part.catalog.as_ref().or(lock.catalog.as_ref()).cloned().or_else(|| crate::lock::catalog(&store.var_dir()));
    let own = std::env::var("NAMI_FOR_INDEX").ok().filter(|v| !v.is_empty()); // (Tests' own, not signed.)
    let from = match (&own, &beside) {
        (Some(v), _) => v.clone(),
        (None, Some(c)) => c.beside(store, system).with_context(|| format!("nami.lock's catalog isn't a release's, so there's none beside it for {system}"))?,
        (None, None) => bail!("no package catalog here yet; run `sudo nami update --from ...`"),
    };
    let (_, kept, _) = crate::bundle::other_catalog(store, system, &from, own.is_some(), &store.cache_dir())?;
    let data = std::fs::read(&kept)?;
    let sha256 = crate::catalog::sha256_hex(&data);
    if let Some(c) = &part.catalog {
        ensure!(c.sha256 == sha256, "{from} isn't the catalog nami.lock has for {system}; `nami shell --upgrade` moves the project to today's");
    }
    let index = Index::from_json_with_versions(store, &data, &from, system)?;
    let was = part.clone();
    part.catalog = Some(match beside.filter(|c| c.release.is_some()) {
        Some(c) => crate::lock::Catalog { sha256, source: None, ..c },
        None => crate::lock::Catalog { sha256, source: Some(from), ..Default::default() },
    });
    let mut entries = Vec::new();
    for name in &project.packages {
        entries.push(elsewheres(store, &index, name, part.packages.get(name), locked, system)?);
    }
    for e in &entries {
        part.packages.insert(e.attr.clone(), crate::lock::Locked { name: e.name.clone(), paths: e.paths.clone(), rev: None, inputs: crate::python_env::inputs(store, e) });
    }
    if part != was {
        ensure!(!locked, "nami.lock doesn't have this project's packages for {system}; run without --locked to add them");
        lock.elsewhere.insert(system.to_string(), part);
        crate::lock::save(&lock_path, &lock)?;
        crate::say!("wrote {}", lock_path.display());
    }
    Ok(Pinned { system, project, index, entries })
}

/// A package for another kind of computer than this one: ready-built, or it's refused.
fn elsewheres(store: &Store, index: &Index, name: &str, pinned: Option<&crate::lock::Locked>, locked: bool, system: &str) -> Result<Entry> {
    let to_build = |why: &str| anyhow!("{name} for {system}: {why}, and nami builds only for the kind of computer it runs on. Make this image on one, or leave it out with --without {name}");
    if let Some(l) = pinned.filter(|l| !l.paths.is_empty()) {
        if crate::python_env::parse(name).is_some() {
            return crate::python_env::pinned(store, name, l, locked);
        }
        store.realise(&l.paths).map_err(|e| e.context(format!("getting {name} for {system}")))?;
        return Ok(Entry { attr: name.into(), name: l.name.clone(), paths: l.paths.clone() });
    }
    if let Some(spec) = crate::python_env::parse(name) {
        return crate::python_env::resolve(&crate::build::Builder::new(store, index), index, &spec);
    }
    let elsewhere = crate::ops::is_remote(name) || crate::releases::is_release(name) || crate::conda::is_conda(name) || crate::langs::is_lang(name) || crate::aur::is_aur(name) || crate::build::Builder::is_recipe(name);
    if elsewhere {
        return Err(to_build("it isn't from nixpkgs, so there's no ready build of it"));
    }
    let pkg = index.get(name).with_context(|| format!("in the catalog for {system}"))?;
    if (pkg.uncached || pkg.unfree) && pkg.cache.is_none() {
        return Err(to_build("no binary cache has it"));
    }
    let paths = pkg.install_paths();
    ensure!(!paths.is_empty(), "{name} has nothing ready-built for {system}");
    store.realise(&paths).with_context(|| format!("getting {name} for {system}"))?;
    Ok(Entry { attr: name.into(), name: pkg.name.clone(), paths })
}

/// What a project says about its own app, by the first of these that it does.
enum Way {
    /// `bundle { build ... }`, or a kind of project nami builds.
    Built(App),
    /// The files a task named build says it makes.
    Outputs(Vec<String>),
    Files,
}

fn one(store: &Store, o: &Options, p: &Pinned, file: &Path, source: &Source, g: &mut Gathered) -> Result<Contents> {
    let dir = &source.dir;
    let index = &p.index;
    let first = |attr: &str| -> Result<String> {
        let path = index.get(attr)?.install_paths().into_iter().next().with_context(|| format!("the catalog has no ready-built {attr}"))?;
        store.realise(std::slice::from_ref(&path))?;
        Ok(path)
    };

    // The app.
    let way = way(store, p, file, source)?;
    let mut version = None;
    let (mut app, mut built_entry, mut runtime, mut app_env) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    match way {
        Way::Built(a) => {
            g.app_from = format!("built as `nami bundle` builds it: {}", a.kind);
            app = source::tree(&a.tree)?;
            (version, built_entry, runtime, app_env) = (a.version, a.entry, a.runtime, a.environment);
        }
        Way::Outputs(files) => {
            g.app_from = "the outputs of the task build".into();
            for f in files {
                match source::secret(&f, &dir.join(&f)).filter(|_| !in_dependencies(&f)) {
                    Some(why) => g.left_out.push((f, why.into())),
                    None => app.push(source::item(dir, &f)?),
                }
            }
            if dir.join("package.json").is_file() && !app.iter().any(|i| i.path.starts_with("app/node_modules/")) && has_dependencies(dir) {
                g.notes.push("package.json has dependencies, and the task build has no node_modules in its `outputs`: they aren't in the image".into());
            }
        }
        Way::Files => {
            g.app_from = if source.tracked { "the files git tracks" } else { "the project's files" }.into();
            app = source.items()?;
            if dir.join("requirements.txt").is_file() {
                g.notes.push("requirements.txt isn't installed: list its packages under `with` of python3, or give the project a pyproject.toml".into());
            }
        }
    }
    let used_source = !matches!(g.app_from.as_str(), "the outputs of the task build");
    if used_source {
        g.left_out.extend(source.left_out.iter().map(|(f, why)| (f.clone(), why.to_string())));
        for f in source.untracked.iter().take(5) {
            g.left_out.push((f.clone(), "git doesn't track it".into()));
        }
        if source.untracked.len() > 5 {
            g.left_out.push((format!("{} more files", source.untracked.len() - 5), "git doesn't track them".into()));
        }
    }
    for pattern in &o.files {
        if let Some(why) = crate::uptodate::wrong(pattern) {
            bail!("--files {why}");
        }
        let found = crate::globs::files(dir, pattern, true);
        ensure!(!found.is_empty(), "--files {pattern}: no file here matches");
        for f in found {
            if let Some(why) = source::secret(&f, &dir.join(&f)) {
                bail!("--files {pattern}: {f} is a secret ({why}): it doesn't go in an image. Mount it when the container runs");
            }
            app.push(source::item(dir, &f)?);
        }
    }
    app.sort_by(|a, b| a.path.cmp(&b.path));
    app.dedup_by(|a, b| a.path == b.path);
    let looked = look(&app, p.system, dir)?;

    // The packages.
    let family = |n: &str| crate::index::split_version(n).0.trim_end_matches(|c: char| c.is_ascii_digit() || c == '_').to_string();
    let named = |l: &[String], e: &Entry| l.iter().any(|w| *w == e.attr || *w == crate::index::split_version(&e.attr).0 || Some(w.as_str()) == e.attr.split(" with ").next());
    for w in o.with.iter().chain(&o.without) {
        ensure!(p.entries.iter().any(|e| named(std::slice::from_ref(w), e)), "{w} isn't in the project's `packages`");
    }
    let command = match (&o.run, p.project.tasks.get("start")) {
        (Some(r), _) => Some((r.clone(), "--run")),
        (None, Some(t)) => {
            let run = t.run.clone().context("the task start has no `run`: say what the image starts with --run")?;
            if !t.depends.is_empty() {
                g.notes.push(format!("the task start depends on {}, which doesn't run in the container", crate::tell::and_list(&t.depends)));
            }
            Some((run, "the task start"))
        }
        (None, None) => None,
    };
    // The one the command names is in, whatever it is.
    let program = command.as_ref().and_then(|(c, _)| start::words(c)).map(|w| w[0].clone());
    let runs = |e: &Entry| program.as_deref().is_some_and(|n| !n.contains('/') && e.paths.iter().any(|b| store.phys(&format!("{b}/bin/{n}")).exists()));
    let mut listed: Vec<Entry> = Vec::new();
    for e in &p.entries {
        if named(&o.without, e) {
            g.left_out.push((e.attr.clone(), "--without".into()));
        } else if let Some(why) = for_work(&e.attr, index, store).filter(|_| !named(&o.with, e) && !runs(e)) {
            g.left_out.push((e.attr.clone(), why.into()));
        } else {
            listed.push(e.clone());
        }
    }
    for r in runtime {
        if !p.entries.iter().any(|e| family(&e.attr) == family(&r) || e.attr.starts_with(&format!("{} with ", family(&r)))) {
            let paths = vec![first(&r)?];
            listed.push(Entry { name: base_name(&paths[0]).get(33..).unwrap_or_default().into(), attr: r, paths });
        }
    }
    if o.shell {
        for attr in ["bash", "coreutils"] {
            let paths = vec![first(attr)?];
            listed.push(Entry { name: base_name(&paths[0]).get(33..).unwrap_or_default().into(), attr: attr.into(), paths });
        }
    }

    // What a program built for other distributions asks of them.
    let mut base = contents::base(USER, &format!("{}/etc/ssl/certs/ca-bundle.crt", first("cacert")?));
    let certificates = first("cacert")?;
    let mut roots: Vec<String> = listed.iter().flat_map(|e| e.paths.clone()).collect();
    roots.push(certificates);
    roots.extend(looked.references.iter().filter(|r| store.is_valid(r)).map(|r| format!("{STORE_DIR}/{r}")));
    let mut library_path = Vec::new();
    if looked.foreign {
        let glibc = index.get("glibc")?.outputs.get("out").cloned().flatten().context("the catalog has no glibc")?;
        store.realise(std::slice::from_ref(&glibc))?;
        let loader = if p.system.starts_with("aarch64") { "lib/ld-linux-aarch64.so.1" } else { "lib64/ld-linux-x86-64.so.2" };
        base.push(Item::link(loader, &format!("{glibc}/lib/{}", loader.rsplit('/').next().unwrap_or_default())));
        roots.push(glibc);
    }
    for (soname, by) in &looked.needs {
        let found = crate::recipe::package_with_library(store, index, soname).and_then(|n| {
            let out = crate::build::library_output(index, &n)?;
            store.realise(std::slice::from_ref(&out)).ok()?;
            store.phys(&format!("{out}/lib/{soname}")).exists().then_some(out)
        });
        match found {
            Some(out) => {
                if !roots.contains(&out) {
                    roots.push(out.clone());
                }
                if !library_path.contains(&format!("{out}/lib")) {
                    library_path.push(format!("{out}/lib"));
                }
            }
            None => g.notes.push(format!("{by} needs {soname}, which nami finds in no package")),
        }
    }

    // Its environment.
    let mut path: Vec<String> = ["bin", "lib/app/bin"].iter().filter(|d| app.iter().any(|i| i.path.starts_with(&format!("app/{d}/")))).map(|d| format!("{APP}/{d}")).collect();
    path.extend(listed.iter().flat_map(|e| &e.paths).filter(|b| store.phys(&format!("{b}/bin")).is_dir()).map(|b| format!("{b}/bin")));
    if o.shell {
        base.push(Item::link("bin/sh", &format!("{}/bin/bash", first("bash")?)));
        base.push(Item::link("usr/bin/env", &format!("{}/bin/env", first("coreutils")?)));
    }
    let mut environment = BTreeMap::from([("PATH".to_string(), path.join(":")), ("HOME".to_string(), USER.home.to_string()), ("SSL_CERT_FILE".to_string(), "/etc/ssl/certs/ca-certificates.crt".to_string())]);
    if !library_path.is_empty() {
        environment.insert("LD_LIBRARY_PATH".into(), library_path.join(":"));
    }
    environment.extend(app_env);
    set_environment(&mut environment, &p.project, o, g)?;
    let services = crate::up::resolve(&p.project.services, dir).unwrap_or_default();
    for (s, k) in services.iter().flat_map(|s| s.exports.iter().map(move |(k, _)| (&s.name, k))).filter(|(_, k)| !environment.contains_key(*k)) {
        g.left_out.push((k.clone(), format!("the service {s} sets it on your computer: give the container its own")));
    }

    // What starts.
    let (entry, from) = match command {
        Some((c, from)) => (command_entry(&c, from, o.shell, dir)?, from.to_string()),
        None if !built_entry.is_empty() => (built_entry, "its program".into()),
        None => match only_program(&app) {
            Some(one) => (vec![format!("./{one}")], "the only program among its files".into()),
            None => bail!("nothing says what the image starts: add a task named start to project.nami (`start \"node server.js\"`), or use --run \"node server.js\""),
        },
    };
    let package = |at: &str| {
        let at = store.phys(at);
        let m = at.metadata().ok()?;
        use std::os::unix::fs::PermissionsExt;
        (m.is_file() && m.permissions().mode() & 0o111 != 0).then(|| start::head_of(&at)).flatten()
    };
    let paths: Vec<String> = environment["PATH"].split(':').map(String::from).collect();
    let programs = start::Programs { app: &app, path: &paths, package: &package };
    let entry = if entry[0] == "/bin/sh" {
        if start::shell_stays(&entry) {
            g.notes.push(format!("{from} is several commands: the shell is process 1, and passes no signal on. One command, or `exec` before the last, stops at once"));
        }
        entry
    } else {
        let found = programs.entry(entry.clone(), o.shell).with_context(|| from.clone())?;
        if let Some(script) = start::missing_script(&entry, &app) {
            bail!("{from} runs {script}, which isn't in the image. If a build makes it, list it in `outputs` of the task build; `--files {script}` adds a file of the project");
        }
        found
    };
    g.entry_from = from;

    let packages = closure(store, index, &roots, &listed)?;
    let mut labels = BTreeMap::from([("title".to_string(), g.name.clone())]);
    let version = p.project.bundle.as_ref().and_then(|b| b.get("version")).and_then(|v| v.as_str().map(String::from)).or(version);
    labels.extend(version.iter().map(|v| ("version".to_string(), v.clone())));
    let mut made = 1;
    match &source.commit {
        Some(c) => {
            labels.insert("revision".into(), c.id.clone());
            labels.extend(c.url.iter().map(|u| ("source".to_string(), u.clone())));
            made = c.time;
        }
        None if source.tracked => {
            let some: Vec<String> = source.changed.iter().take(3).cloned().chain((source.changed.len() > 3).then(|| format!("{} more", source.changed.len() - 3))).collect();
            let what = if some.is_empty() { "nothing here is committed yet".into() } else { format!("changed since the last commit: {}", crate::tell::and_list(&some)) };
            g.notes.push(format!("the image names no commit; {what}"));
        }
        None => {}
    }
    if let Some(t) = std::env::var("SOURCE_DATE_EPOCH").ok().and_then(|t| t.parse().ok()) {
        made = t;
    }
    labels.insert("created".into(), oci::time(made));
    Ok(Contents { name: g.name.clone(), version, system: p.system, packages, base, app, user: USER, environment, entry, dir: APP, labels, made })
}

/// Test keys and the like in others' packages are theirs, and public.
fn in_dependencies(f: &str) -> bool {
    f.split('/').any(|p| p == "node_modules" || p == "site-packages")
}

fn has_dependencies(dir: &Path) -> bool {
    std::fs::read(dir.join("package.json")).ok().and_then(|d| serde_json::from_slice::<serde_json::Value>(&d).ok()).is_some_and(|p| p["dependencies"].as_object().is_some_and(|d| !d.is_empty()))
}

/// The one program among its files that isn't a script.
fn only_program(app: &[Item]) -> Option<String> {
    let mut found = app.iter().filter(|i| i.mode & 0o111 != 0 && matches!(&i.node, Node::File(Data::Here(at, _)) if start::head_of(at).is_some_and(|h| h.starts_with(b"\x7fELF"))) && !in_dependencies(&i.path) && !i.path.contains(".so"));
    let one = found.next()?;
    found.next().is_none().then(|| one.path.trim_start_matches("app/").to_string())
}

/// The task that says which files it makes, where `bundle { build }` doesn't come first.
fn own_outputs(p: &Project) -> Option<&project::Task> {
    let own_build = p.bundle.as_ref().is_some_and(|b| b.get("build").is_some());
    p.tasks.get("build").filter(|t| t.run.is_some() && !t.outputs.is_empty() && !own_build)
}

fn way(store: &Store, p: &Pinned, file: &Path, source: &Source) -> Result<Way> {
    let dir = &source.dir;
    if let Some(task) = own_outputs(&p.project) {
        // As `nami run build` runs it, in its own folder and with its own environment.
        let env = project::prepare(store, &Profiles::personal(store)?, file, false, false)?;
        std::env::set_current_dir(dir)?;
        let code = crate::cmd::project::run_task(&env, &p.project.tasks, "build", &[], false)?;
        ensure!(code == 0, "the task build failed (above), so there's no image");
        if let Some(none) = crate::uptodate::missing(dir, task) {
            bail!("the task build didn't make {none}, which is in its `outputs`");
        }
        let mut files: Vec<String> = task.outputs.iter().flat_map(|p| crate::globs::files(dir, p, true)).collect();
        files.sort();
        files.dedup();
        return Ok(Way::Outputs(files));
    }
    let work = store.cache_dir().join("image").join(format!("{}-{}", project::key(dir), p.system)).join("src");
    source.copy_to(&work)?;
    Ok(match crate::bundle::project::app(store, &p.index, &work, dir, p.system)? {
        Some(a) => Way::Built(a),
        None => Way::Files,
    })
}

/// What `command` starts, with a shell only where it takes one and it's asked for.
fn command_entry(command: &str, from: &str, shell: bool, dir: &Path) -> Result<Vec<String>> {
    let words = match start::words(command) {
        Some(w) => w,
        None if shell => return Ok(start::in_shell(command)),
        None => bail!("{from} takes a shell to read ({}), and the image has none: `--shell` puts one in, or write it as one program and its arguments", command.trim()),
    };
    // npm runs a script in a shell of its own and stays in front of it.
    let runner = ["npm", "pnpm", "yarn"].contains(&words[0].as_str());
    if runner && !shell {
        let script = words.iter().skip(1).find(|w| *w != "run" && !w.starts_with('-')).cloned().unwrap_or_default();
        let says = std::fs::read(dir.join("package.json")).ok().and_then(|d| serde_json::from_slice::<serde_json::Value>(&d).ok()).and_then(|p| p["scripts"][&script].as_str().map(String::from));
        bail!(
            "{from} is `{}`, which runs its script in a shell, and the image has none. {}, or `--shell` puts one in",
            command.trim(),
            says.map_or("Name the program itself".to_string(), |s| format!("Name the program itself: --run {s:?}"))
        );
    }
    Ok(words)
}

/// The project's `environment` and `--env`, without what's secret or this computer's.
fn set_environment(out: &mut BTreeMap<String, String>, project: &Project, o: &Options, g: &mut Gathered) -> Result<()> {
    for (k, v) in &project.env {
        if v.starts_with(crate::secrets::MARK) {
            g.left_out.push((k.clone(), "a secret: give it when the container runs".into()));
            continue;
        }
        if secret_variable(k, v) {
            g.left_out.push((k.clone(), "it looks like a secret: give it when the container runs".into()));
            continue;
        }
        let theirs = std::cell::RefCell::new(None);
        let value = project::expand(v, |n| match n {
            "NAMI_PROJECT" => Some(APP.to_string()),
            _ => out.get(n).cloned().or_else(|| {
                *theirs.borrow_mut() = Some(n.to_string());
                None
            }),
        });
        match theirs.into_inner() {
            Some(n) => g.left_out.push((k.clone(), format!("${n} in it is your computer's: --env {k}=... sets it"))),
            None => {
                out.insert(k.clone(), value);
            }
        }
    }
    for e in &o.environment {
        let (k, v) = e.split_once('=').filter(|(k, _)| crate::up::valid_var(k)).with_context(|| format!("--env {e}: write it as NAME=value"))?;
        // (Its value isn't said.)
        ensure!(!secret_variable(k, v), "--env {k}: it looks like a secret, and anyone who can pull an image can read it: give it when the container runs");
        out.insert(k.to_string(), v.to_string());
        g.left_out.retain(|(what, _)| what != k);
    }
    Ok(())
}

/// What the app's files ask of the image around them.
#[derive(Debug, Default)]
struct Looked {
    /// The store paths they name.
    references: BTreeSet<String>,
    /// One is a program for other distributions, whose loader is at a fixed path.
    foreign: bool,
    /// Libraries none of them has, by the file that needs each.
    needs: BTreeMap<String, String>,
}

fn look(app: &[Item], system: &str, dir: &Path) -> Result<Looked> {
    let mut out = Looked::default();
    let mut has: BTreeSet<String> = BTreeSet::new();
    let mut needed: Vec<(String, String)> = Vec::new();
    let machine = if system.starts_with("aarch64") { 183 } else { 62 };
    for i in app {
        let data = match &i.node {
            Node::File(Data::Here(at, _)) => std::fs::read(at).with_context(|| format!("reading {}", at.display()))?,
            Node::File(Data::Bytes(b)) => b.clone(),
            Node::Link(to) => {
                out.references.extend(crate::bundle::store_refs(to.as_bytes()));
                continue;
            }
            Node::Folder => continue,
        };
        let shown = i.path.trim_start_matches("app/");
        let macho = [[0xcf, 0xfa, 0xed, 0xfe], [0xca, 0xfe, 0xba, 0xbe]].iter().any(|m| data.starts_with(m)) && i.mode & 0o111 != 0;
        let elf = data.len() > 64 && data.starts_with(b"\x7fELF");
        if elf && data[4] == 2 && u16::from_le_bytes([data[18], data[19]]) == machine {
            out.references.extend(crate::bundle::store_refs(&data));
            let Some(l) = crate::elf::linking(&data) else { continue };
            has.extend(l.soname.clone());
            has.insert(i.path.rsplit('/').next().unwrap_or_default().to_string());
            // (musl's build beside glibc's, as npm's packages have.)
            if l.needed.iter().any(|n| n.starts_with("libc.musl-") || n == "libc.so") {
                continue;
            }
            out.foreign |= l.program && crate::elf::interpreter(&data).is_some_and(|i| !i.starts_with(STORE_DIR));
            // nixpkgs' linker writes down where each library is: only another's leaves it open.
            let known = l.runpath.as_deref().or(l.rpath.as_deref()).is_some_and(|r| r.contains(STORE_DIR));
            if !known {
                needed.extend(l.needed.into_iter().map(|n| (n, shown.to_string())));
            }
        } else if elf || macho {
            // Another computer's: fine beside this one's in a package that has both, not as what's built.
            let words = ["arm64", "aarch64", "armv7", "arm", "x64", "x86_64", "x86", "amd64", "ia32", "darwin", "macos", "riscv64", "ppc64", "s390x", "loong64", "prebuilds"];
            let told = shown.split(['/', '-', '_', '.']).any(|w| words.contains(&w)) || shown.contains("x86_64");
            ensure!(
                told || (in_dependencies(shown) && !shown.contains("/build/Release/")),
                "{shown} in {} is built for {}, and the image is for {}: build it for that one",
                dir.display(),
                if macho { "macOS" } else { "another processor" },
                if machine == 183 { "Linux on ARM" } else { "Linux on x86_64" }
            );
        } else {
            out.references.extend(crate::bundle::store_refs(&data));
        }
    }
    let loader = |n: &str| n.starts_with("ld-linux") || ["libc.so.6", "libm.so.6", "libdl.so.2", "libpthread.so.0", "librt.so.1", "libresolv.so.2", "libutil.so.1"].contains(&n);
    // (A Python or Node.js extension is started by nixpkgs' own, whose glibc is there.)
    out.needs = needed.into_iter().rev().filter(|(n, _)| !has.contains(n) && !loader(n) && !n.starts_with("libpython")).collect();
    Ok(out)
}

fn closure(store: &Store, index: &Index, roots: &[String], listed: &[Entry]) -> Result<Vec<Package>> {
    let mut out = Vec::new();
    for base in store.closure(roots)? {
        let i = store.path_info(&base)?;
        let entry = listed.iter().find(|e| e.paths.iter().any(|p| base_name(p) == base));
        let license = entry.and_then(|e| index.get(&e.attr).ok()).and_then(|p| p.license.clone());
        out.push(Package {
            here: store.phys(&format!("{STORE_DIR}/{base}")),
            references: i.references.into_iter().filter(|r| *r != base).collect(),
            nar_hash: i.nar_hash,
            size: i.nar_size,
            listed: entry.map(|e| e.attr.clone()),
            license,
            base,
        });
    }
    for r in roots {
        ensure!(out.iter().any(|p| p.base == base_name(r)), "{r} isn't in the store");
    }
    Ok(out)
}

/// Where an image's blobs are written before they go somewhere: nami's cache, gone afterwards.
pub fn workspace(store: &Store) -> Workspace {
    Workspace(store.cache_dir().join("image").join(format!("blobs-{}", std::process::id())))
}

pub struct Workspace(pub PathBuf);

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests;
