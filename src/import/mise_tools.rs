//! `[tools]` and `.tool-versions` as packages: mise's short names by nixpkgs' (mise-names.txt), and
//! its backends (`npm:prettier`) by nami's sources.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result};
use toml::{Table, Value as Toml};

use super::shell::For;
use super::{scalar, texts, Catalog, Reader};

/// A tool one of the files lists.
pub struct Said {
    /// As it's written there.
    pub name: String,
    pub value: Toml,
    pub file: String,
    /// The table it's in, for what's said: `[tools]`, or a task's.
    pub of: String,
}

/// mise's one name for a tool with two.
pub fn short(name: &str) -> String {
    let name = name.strip_prefix("core:").unwrap_or(name);
    match name {
        "nodejs" => "node",
        "golang" => "go",
        "java-jdk" | "openjdk" => "java",
        n => n,
    }
    .to_string()
}

/// nixpkgs' name for mise's short one, or another source's address. None: nixpkgs has other
/// software by that name.
fn known(short: &str) -> Option<&str> {
    static NAMES: std::sync::LazyLock<BTreeMap<&str, &str>> = std::sync::LazyLock::new(|| include_str!("mise-names.txt").lines().filter(|l| !l.starts_with('#')).filter_map(|l| l.split_once(' ')).collect());
    match NAMES.get(short) {
        Some(&"-") => None,
        Some(n) => Some(n),
        None => Some(short),
    }
}

/// What a version asks for.
#[derive(Debug, PartialEq)]
pub enum Version {
    Newest,
    /// A whole version, or the start of one.
    At(String),
    /// One nami can't ask for, and why.
    No(String),
}

/// A version as mise, nvm and pyenv write it, for the tool mise calls `tool`.
pub fn version(tool: &str, said: &str) -> Version {
    let v = said.trim();
    // (`~> 5.0`)
    let spaced = ["~>", ">=", "^", "~", ">", "="].iter().find_map(|o| v.strip_prefix(o).map(|r| format!("{o}{}", r.trim_start())));
    let v = spaced.as_deref().unwrap_or(v);
    let no = |why: &str| Version::No(why.to_string());
    let v = match v.split_once(':') {
        Some(("prefix", v)) => v,
        Some(("ref" | "tag" | "branch" | "rev", _)) => return no("a build from its source's git repository: a package file builds one (docs: Packages)"),
        Some(("path", _)) => return no("a copy that's on this computer already"),
        Some((s, _)) if s.starts_with("sub-") => return no("a version counted back from another: nami has versions and `latest`"),
        _ => v,
    };
    match v {
        "latest" | "stable" | "*" | "" | "node" | "lts" | "lts/*" if tool != "java" || v != "lts" => return Version::Newest,
        // (Java's of today.)
        "lts" => return Version::At("25".into()),
        "system" => return no("the computer's own copy, which is on PATH in the project too"),
        _ => {}
    }
    const NODE: [(&str, &str); 9] = [("krypton", "24"), ("jod", "22"), ("iron", "20"), ("hydrogen", "18"), ("gallium", "16"), ("fermium", "14"), ("erbium", "12"), ("dubnium", "10"), ("carbon", "8")];
    if let Some(name) = v.strip_prefix("lts/").or(v.strip_prefix("lts-")) {
        return NODE.iter().find(|(n, _)| *n == name.to_lowercase()).map_or_else(|| no("not a version of Node.js nami knows"), |(_, m)| Version::At(m.to_string()));
    }
    if v.contains("||") || v.contains([' ', ',', '<']) {
        return no("a range of versions: nami takes one version, or the start of one (22, 3.12)");
    }
    if let Some(v) = v.strip_prefix(">=").or(v.strip_prefix('>')) {
        // Any from there on: the newest is one.
        return if v.starts_with(|c: char| c.is_ascii_digit()) { Version::Newest } else { no("not a version") };
    }
    let parts = |v: &str| v.trim_start_matches('v').split('.').map(str::to_string).collect::<Vec<_>>();
    let v = if let Some(v) = v.strip_prefix('^') {
        let p = parts(v);
        // (^0.2.3 is 0.2: before 1.0 the second number breaks things.)
        if p[0] == "0" { p[..p.len().min(2)].join(".") } else { p[0].clone() }
    } else if let Some(v) = v.strip_prefix("~>").or(v.strip_prefix('~')) {
        let p = parts(v.trim_start_matches(['=', ' ']));
        p[..p.len().min(2)].join(".")
    } else {
        v.trim_start_matches('=').trim_end_matches(".x").trim_end_matches(".*").to_string()
    };
    let v = v.strip_prefix('v').filter(|r| r.starts_with(|c: char| c.is_ascii_digit())).unwrap_or(&v).to_string();
    if v.starts_with(|c: char| c.is_ascii_digit()) { Version::At(v) } else { no("not a version nami can ask for") }
}

/// What a catalog says of a version.
enum Fits {
    Yes,
    No,
    /// Not without its list of earlier versions, which can't be fetched now.
    Unknown,
}

fn fits(catalog: &Catalog, attr: &str, version: &str) -> Fits {
    let Some(index) = catalog.index else { return Fits::Unknown };
    match index.get(&format!("{attr}@{version}")) {
        Ok(_) => Fits::Yes,
        Err(e) if format!("{e:#}").contains("not a version the catalog has") => Fits::No,
        Err(_) => Fits::Unknown,
    }
}

impl Reader<'_> {
    pub(super) fn tool_versions(&mut self, path: &Path, said: &mut BTreeMap<String, Said>) -> Result<()> {
        let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        for line in text.lines() {
            let mut words = line.split('#').next().unwrap_or_default().split_whitespace();
            let Some(name) = words.next() else { continue };
            let versions: Vec<Toml> = words.map(|w| Toml::String(w.to_string())).collect();
            if line.contains("{{") || line.contains("{%") {
                self.found.skip(format!("{} {name}", super::TOOL_VERSIONS), "a template");
            } else if versions.is_empty() {
                self.found.skip(format!("{} {name}", super::TOOL_VERSIONS), "has no version");
            } else {
                said.insert(short(name), Said { name: name.to_string(), value: Toml::Array(versions), file: super::TOOL_VERSIONS.into(), of: super::TOOL_VERSIONS.into() });
            }
        }
        Ok(())
    }

    /// `.nvmrc` and the like: a version, or several, one to a line.
    pub(super) fn version_file(&mut self, path: &Path, name: &str, tool: &str, said: &mut BTreeMap<String, Said>) -> Result<()> {
        let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        let clean = |l: &str| {
            let l = l.split('#').next().unwrap_or_default().trim();
            l.strip_prefix(&format!("{tool}-")).or(l.strip_prefix("cpython-")).unwrap_or(l).to_string()
        };
        let versions: Vec<Toml> = text.lines().map(clean).filter(|l| !l.is_empty()).map(Toml::String).collect();
        if versions.is_empty() {
            self.found.skip(name, "has no version");
        } else {
            said.insert(tool.to_string(), Said { name: tool.to_string(), value: Toml::Array(versions), file: String::new(), of: name.to_string() });
        }
        Ok(())
    }

    pub(super) fn tools(&mut self, said: BTreeMap<String, Said>) {
        self.erlang = said.get("erlang").map(|s| s.value.as_array().and_then(|l| l.first()).unwrap_or(&s.value)).and_then(|v| v.get("version").and_then(scalar).or_else(|| scalar(v))).and_then(|v| match version("erlang", &v) {
            Version::At(v) => v.split('.').next().map(str::to_string),
            _ => None,
        });
        for (short, s) in said {
            if self.off.contains(&short) {
                self.skip(&s.file, format!("{} {}", s.of, s.name), "turned off (`disable_tools` in [settings])");
                continue;
            }
            self.tool(&short, &s);
        }
    }

    fn tool(&mut self, short: &str, s: &Said) {
        let what = format!("{} {}", s.of, s.name);
        let file = if s.file == s.of { "" } else { s.file.as_str() };
        // `"github:foundry-rs/foundry[bin=forge]"`: options with the name.
        let split = |n: &str| match n.split_once('[') {
            // (`pipx:black[jupyter]`'s are extras.)
            Some((n, o)) if n.contains(':') && !n.starts_with("pip") && !n.starts_with("pypi") => (n.to_string(), o.trim_end_matches(']').split(',').map(|o| o.split('=').next().unwrap_or(o).trim().to_string()).collect::<Vec<_>>()),
            _ => (n.to_string(), Vec::new()),
        };
        let (mut name, mut options) = split(short);
        let mut versions = BTreeMap::new();
        match self.aliases.get(&name).cloned() {
            Some(Toml::String(b)) => (name, options) = split(&b),
            Some(Toml::Table(t)) => {
                if let Some(b) = t.get("backend").and_then(Toml::as_str) {
                    (name, options) = split(b);
                }
                versions = t.get("versions").and_then(Toml::as_table).cloned().unwrap_or_default().into_iter().filter_map(|(k, v)| Some((k, scalar(&v)?))).collect();
            }
            _ => {}
        }
        let list: Vec<Toml> = match &s.value {
            Toml::Array(l) => l.clone(),
            v => vec![v.clone()],
        };
        let mut had = 0;
        for v in &list {
            let (asked, table) = match v {
                Toml::Table(t) => {
                    let kind = |k: &str| t.get(k).and_then(scalar).map(|v| format!("{k}:{v}"));
                    match t.get("version").and_then(scalar).or_else(|| ["prefix", "ref", "tag", "branch", "rev", "path"].iter().find_map(|k| kind(k))) {
                        Some(v) => (v, t.clone()),
                        None => ("latest".to_string(), t.clone()),
                    }
                }
                v => match scalar(v) {
                    Some(v) => (v, Table::new()),
                    None => {
                        self.skip(file, &what, "not a version");
                        continue;
                    }
                },
            };
            let oses = table.get("os").and_then(texts).unwrap_or_default();
            if !oses.is_empty() && oses.iter().all(|o| o.starts_with("windows")) {
                self.skip(file, &what, "for Windows alone");
                continue;
            }
            let asked = match self.render(&asked, For::Path) {
                Ok(a) => versions.get(&a).cloned().unwrap_or(a),
                Err(why) => {
                    self.skip(file, &what, format!("its version is {why}"));
                    continue;
                }
            };
            let what = if list.len() > 1 { format!("{what} {asked}") } else { what.clone() };
            let options: Vec<String> = options.iter().cloned().chain(table.keys().filter(|k| !["version", "prefix", "ref", "tag", "branch", "rev", "path", "os"].contains(&k.as_str())).cloned()).collect();
            if self.one(&name, &asked, had > 0, file, &what, &table, options) {
                had += 1;
                if !oses.is_empty() && !["linux", "macos"].iter().all(|o| oses.iter().any(|x| x.starts_with(o))) {
                    self.skip(file, &what, format!("`os = {oses:?}`: a project's packages are for every computer"));
                }
            }
        }
    }

    /// One version of a tool; whether it's one of the packages now. `more`: another of it is already.
    #[allow(clippy::too_many_arguments)]
    fn one(&mut self, name: &str, asked: &str, more: bool, file: &str, what: &str, table: &Table, options: Vec<String>) -> bool {
        let (backend, path) = name.split_once(':').map_or(("", name), |(b, p)| (b, p));
        // mise's own, for when and how it installs.
        const MISES: [&str; 13] = ["lazy", "minimum_release_age", "auto_update", "depends", "install_env", "uvx", "pipx", "uvx_args", "pipx_args", "locked", "crate", "npm_args", "bin_path"];
        let mut left: Vec<String> = options.into_iter().filter(|o| !MISES.contains(&o.as_str())).collect();
        let added = match backend {
            "" => match known(path) {
                None => {
                    self.skip(file, what, "nixpkgs has other software by that name");
                    false
                }
                Some(n) => match n.split_once(':') {
                    Some((source, n)) => self.registry(source, n, asked, file, what),
                    None if path == "rust" => {
                        let out = self.rust(asked, file, what, table);
                        left.retain(|o| !["components", "targets", "profile"].contains(&o.as_str()));
                        out
                    }
                    None if path == "java" => self.java(asked, more, file, what),
                    None if path == "erlang" || path == "elixir" => self.beam(path, asked, file, what),
                    None if path == "yarn" && !asked.starts_with(['1', '0']) && asked.starts_with(|c: char| c.is_ascii_digit()) => self.nixpkgs("yarn-berry", path, asked, more, file, what),
                    None => self.nixpkgs(n, path, asked, more, file, what),
                },
            },
            "npm" => self.registry("npm", path, asked, file, what),
            "pypi" | "pipx" => self.registry("pypi", path, asked, file, what),
            "cargo" => self.registry("crates", path, asked, file, what),
            "go" => self.registry("go", path, asked, file, what),
            "gem" => self.registry("gem", path, asked, file, what),
            "dotnet" => self.registry("dotnet", path, asked, file, what),
            "github" | "ubi" | "aqua" => self.registry("github", path, asked, file, what),
            "conda" => {
                left.retain(|o| o != "channel");
                match table.get("channel").and_then(Toml::as_str) {
                    Some(c) if c != crate::conda::CHANNEL => {
                        self.skip(file, what, format!("from conda's channel {c}: nami takes packages from {}", crate::conda::CHANNEL));
                        false
                    }
                    _ => self.registry("conda", &path.to_lowercase(), asked, file, what),
                }
            }
            // `spm:tuist/tuist`, or its whole address.
            "spm" => {
                let host = table.get("provider").and_then(Toml::as_str) == Some("gitlab");
                left.retain(|o| o != "provider");
                let at = path.trim_start_matches("https://").trim_end_matches('/').trim_end_matches(".git");
                let at = if at.split('/').count() == 2 { format!("{}/{at}", if host { "gitlab.com" } else { "github.com" }) } else { at.to_string() };
                if crate::langs::swift::valid(&at) {
                    self.registry("swift", &at, asked, file, what)
                } else {
                    self.skip(file, what, "not a repository on GitHub or GitLab, which nami takes Swift packages from");
                    false
                }
            }
            "gitlab" | "forgejo" => {
                let host = table.get("api_url").and_then(Toml::as_str).and_then(|u| u.split("://").nth(1)).and_then(|u| u.split('/').next()).map(str::to_string);
                left.retain(|o| o != "api_url");
                let path = match (backend, host) {
                    ("forgejo", h) => format!("{}/{path}", h.as_deref().unwrap_or("codeberg.org")),
                    (_, Some(h)) if h != "gitlab.com" => format!("{h}/{path}"),
                    _ => path.to_string(),
                };
                self.registry(backend, &path, asked, file, what)
            }
            b => {
                let last = path.rsplit(['/', ':']).next().unwrap_or(path);
                let plain = last.trim_start_matches("asdf-").trim_start_matches("vfox-").trim_start_matches("mise-").trim_end_matches(".git");
                let hint = known(plain).filter(|n| !n.contains(':') && self.catalog.is_some_and(|c| c.has(n))).map(|n| format!("; nixpkgs has {n}")).unwrap_or_default();
                self.skip(file, what, format!("from mise's {b} backend, which nami has no source for{hint}"));
                false
            }
        };
        left.sort();
        if added && !left.is_empty() {
            if left.iter().any(|l| l == "postinstall") {
                self.skip(file, what, "`postinstall`: nami runs nothing after an install; make it a task");
            }
            left.retain(|l| l != "postinstall");
            if !left.is_empty() {
                self.skip(file, what, format!("its {} {}", if left.len() == 1 { "option" } else { "options" }, left.join(", ")));
            }
        }
        added
    }

    fn add(&mut self, attr: &str, version: Option<&str>, what: &str) -> bool {
        let entry = version.map_or(attr.to_string(), |v| format!("{attr}@{v}"));
        let name = |e: &str| super::super::plain_name(e).to_string();
        if let Some((had, _)) = self.found.packages.iter().find(|(p, _)| name(p) == attr) {
            if *had != entry && version.is_some() {
                let had = had.clone();
                self.found.skip(what, format!("{had} is listed already, and a project has one version of a package"));
                return false;
            }
            return true;
        }
        self.found.package(&entry, what);
        true
    }

    /// From a language's registry, or a forge's releases, where a nami file names it as mise does.
    fn registry(&mut self, source: &str, path: &str, asked: &str, file: &str, what: &str) -> bool {
        if path.contains("://") || path.starts_with("git+") || path.contains("github:") {
            self.skip(file, what, "from a git repository or an address: nami takes registries by name");
            return false;
        }
        if source == "pypi" && path.contains('[') {
            self.skip(file, what, "with extras (`[...]`), which nami's PyPI source doesn't take");
            return false;
        }
        if source == "pypi" && path.contains('/') {
            self.skip(file, what, "from a GitHub repository: nami's PyPI source takes PyPI's names");
            return false;
        }
        let commit = source == "go" && (7..=40).contains(&asked.len()) && asked.chars().all(|c| c.is_ascii_hexdigit());
        let v = match version(path, asked) {
            // (Go's proxy knows a commit's version.)
            _ if commit => Some(asked.to_string()),
            Version::Newest => None,
            // (Go's own versions start with a v.)
            Version::At(v) if source == "go" => Some(format!("v{v}")),
            Version::At(v) => Some(v),
            Version::No(why) => {
                self.skip(file, what, format!("{asked}: {why}"));
                return false;
            }
        };
        if ["github", "gitlab", "forgejo"].contains(&source) {
            return match forge(source, path, v.as_deref()) {
                Ok(address) => self.add(&address, v.as_deref(), what),
                Err(line) => {
                    let repo = path.split('/').take(2).collect::<Vec<_>>().join("/");
                    let has = self.catalog.and_then(|c| c.of_repository(&repo)).map(|a| format!("; nixpkgs has {a}")).unwrap_or_default();
                    self.skip(file, what, format!("from {host}'s releases, which this nami doesn't install from{has}. The line for it is {line}", host = match source { "github" => "GitHub", "gitlab" => "GitLab", _ => "Forgejo" }));
                    false
                }
            };
        }
        self.add(&format!("{source}:{path}"), v.as_deref(), what)
    }

    /// A package of nixpkgs, at the version asked for or the nearest it has.
    fn nixpkgs(&mut self, attr: &str, tool: &str, asked: &str, more: bool, file: &str, what: &str) -> bool {
        if attr.contains('/') {
            self.skip(file, what, "not a name mise or asdf has for a tool");
            return false;
        }
        let Some(catalog) = self.catalog else {
            // (No catalog to ask: `check` says the rest.)
            let v = match version(tool, asked) {
                Version::Newest => None,
                Version::At(v) => Some(v),
                Version::No(why) => {
                    self.skip(file, what, format!("{asked}: {why}"));
                    return false;
                }
            };
            return self.add(attr, v.as_deref(), what);
        };
        let Some(name) = catalog.resolve(attr) else {
            self.skip(file, what, "nixpkgs has no package by that name (`nami search` looks in the other sources)");
            return false;
        };
        let v = match version(tool, asked) {
            Version::Newest if more => {
                self.skip(file, what, format!("a second version of {name}: a project has one"));
                return false;
            }
            Version::Newest => None,
            Version::At(v) => Some(v),
            Version::No(why) => {
                self.skip(file, what, format!("{asked}: {why}"));
                return false;
            }
        };
        if more {
            // nixpkgs has some versions as packages of their own: python312, nodejs_22, go_1_26.
            let v = v.unwrap_or_default();
            let parts: Vec<&str> = v.split('.').collect();
            let stem = name.trim_end_matches(|c: char| c.is_ascii_digit());
            let two = parts[..parts.len().min(2)].join("_");
            let own = [format!("{stem}{}", two.replace('_', "")), format!("{stem}_{two}"), format!("{stem}_{}", parts[0]), format!("{stem}{}", parts[0])].into_iter().find(|n| catalog.has(n));
            return match own {
                Some(n) => self.add(&n, None, what),
                None => {
                    self.skip(file, what, format!("a second version of {name}: a project has one"));
                    false
                }
            };
        }
        let Some(v) = v else { return self.add(&name, None, what) };
        // 24.11.0, else 24.11, else 24.
        let parts: Vec<&str> = v.split('.').collect();
        for n in (1..=parts.len()).rev() {
            let near = parts[..n].join(".");
            match fits(catalog, &name, &near) {
                Fits::Yes => {
                    if near != v {
                        self.found.note(format!("{name} {v} is {near}"), "nixpkgs doesn't have the exact version, so the nearest shorter one is asked for");
                    }
                    return self.add(&name, Some(&near), what);
                }
                Fits::No => {}
                Fits::Unknown => {
                    self.found.note(format!("{name} {v}"), "its version wasn't checked, since the catalog's earlier versions can't be read now: `nami shell` says if there's none");
                    return self.add(&name, Some(&v), what);
                }
            }
        }
        self.skip(file, what, format!("nixpkgs has {name}, but no {v} (`nami versions {name}` lists them)"));
        false
    }

    /// The compiler, cargo and what rustup's default profile has with them, each its own package.
    fn rust(&mut self, asked: &str, file: &str, what: &str, table: &Table) -> bool {
        if asked.starts_with("nightly") || asked.starts_with("beta") {
            self.skip(file, what, format!("{asked}: nixpkgs has Rust's stable versions"));
            return false;
        }
        let words = |k: &str| table.get(k).and_then(texts).unwrap_or_default().iter().flat_map(|c| c.split(',').map(|c| c.trim().to_string()).collect::<Vec<_>>()).filter(|c| !c.is_empty()).collect::<Vec<_>>();
        let mut want = vec!["cargo", "rustc"];
        if table.get("profile").and_then(Toml::as_str) != Some("minimal") {
            want.extend(["clippy", "rustfmt"]);
        }
        for c in words("components") {
            match c.as_str() {
                "clippy" => want.push("clippy"),
                "rustfmt" => want.push("rustfmt"),
                "rust-analyzer" => want.push("rust-analyzer"),
                "cargo" | "rustc" | "rust-std" | "rust-docs" => {}
                c => self.skip(file, what, format!("the component {c}: nixpkgs has no package for it alone")),
            }
        }
        let targets = words("targets");
        if !targets.is_empty() {
            self.skip(file, what, format!("the {} {}: nixpkgs' rustc builds for the computer it runs on", if targets.len() == 1 { "target" } else { "targets" }, targets.join(", ")));
        }
        want.sort();
        want.dedup();
        let mut all = true;
        for p in want {
            // (Its versions are its own, by the day.)
            all &= self.nixpkgs(p, "rust", if p == "rust-analyzer" { "latest" } else { asked }, false, file, what);
        }
        all
    }

    /// `temurin-21`, `corretto-17.0.9.8.1`, `21`: nixpkgs has a package to a vendor and major version.
    fn java(&mut self, asked: &str, more: bool, file: &str, what: &str) -> bool {
        let asked = asked.trim();
        let at = asked.find(|c: char| c.is_ascii_digit()).unwrap_or(asked.len());
        let vendor = asked[..at].trim_end_matches('-');
        // (mise's own default is Temurin.)
        let (vendor, word) = if ["latest", "lts"].contains(&vendor) { ("", vendor) } else { (vendor, &asked[at..]) };
        let full = match version("java", if word.is_empty() { "latest" } else { word }) {
            Version::Newest => String::new(),
            Version::At(v) => v,
            Version::No(why) => {
                self.skip(file, what, format!("{asked}: {why}"));
                return false;
            }
        };
        let major = full.split(['.', '+', '_']).next().unwrap_or_default().to_string();
        // (Java 8 was 1.8.)
        let major = if major == "1" { full.split('.').nth(1).unwrap_or("8").to_string() } else { major };
        let (stem, sep) = match vendor {
            "" | "temurin" | "adoptopenjdk" => ("temurin-bin", "-"),
            "temurin-jre" => ("temurin-jre-bin", "-"),
            "openjdk" => ("jdk", ""),
            "zulu" => ("zulu", ""),
            "corretto" => ("corretto", ""),
            "semeru" | "semeru-openj9" => ("semeru-bin", "-"),
            v => {
                self.skip(file, what, format!("{asked}: nixpkgs has no Java by {v} that nami knows (`nami search jdk --all`)"));
                return false;
            }
        };
        let attr = if major.is_empty() { stem.to_string() } else { format!("{stem}{sep}{major}") };
        if self.catalog.is_some_and(|c| !c.has(&attr)) {
            self.skip(file, what, format!("{asked}: nixpkgs has no {attr}"));
            return false;
        }
        if full != major && full.contains('.') {
            self.found.note(format!("java {asked} is {attr}"), "nixpkgs doesn't have the exact version, so the nearest shorter one is asked for");
        }
        if more {
            self.found.note(format!("java {asked}"), "a second Java: `java` is the first one's");
        }
        self.add(&attr, None, what)
    }

    /// Erlang and Elixir, which nixpkgs has by Erlang's major version: `beam28Packages.elixir_1_20`.
    fn beam(&mut self, tool: &str, asked: &str, file: &str, what: &str) -> bool {
        let (v, otp) = asked.split_once("-otp-").map_or((asked, None), |(v, o)| (v, Some(o.to_string())));
        let v = match version(tool, v) {
            Version::Newest => String::new(),
            Version::At(v) => v,
            Version::No(why) => {
                self.skip(file, what, format!("{asked}: {why}"));
                return false;
            }
        };
        let Some(catalog) = self.catalog else { return self.add(&format!("beamPackages.{tool}"), None, what) };
        let parts: Vec<&str> = v.split('.').collect();
        let major = parts[0].to_string();
        // Elixir goes with the Erlang that's listed.
        let erlang = self.erlang.clone();
        let sets: Vec<String> = if tool == "erlang" && !major.is_empty() { vec![major.clone()] } else { otp.into_iter().chain(erlang).chain(["28", "27", "29"].map(String::from)).collect() };
        let last = if tool == "erlang" || v.is_empty() { tool.to_string() } else { format!("elixir_{}", parts[..parts.len().min(2)].join("_")) };
        let Some(attr) = sets.iter().map(|s| format!("beam{s}Packages.{last}")).find(|a| catalog.has(a)) else {
            self.skip(file, what, format!("nixpkgs has no {tool} {asked}"));
            return false;
        };
        if parts.len() > if tool == "erlang" { 1 } else { 2 } {
            self.found.note(format!("{tool} {asked} is {attr}"), "nixpkgs doesn't have the exact version, so the nearest shorter one is asked for");
        }
        self.add(&attr, None, what)
    }
}

/// How a nami file has a program of a repository's releases: `from github import sharkdp/bat`, by
/// its address. The error, where this nami can't yet: how the file would have it.
pub fn forge(host: &str, path: &str, version: Option<&str>) -> std::result::Result<String, String> {
    // aqua's and ubi's `owner/repo/part` is a part of the same releases.
    let path = if host == "github" { path.split('/').take(2).collect::<Vec<_>>().join("/") } else { path.to_string() };
    if crate::lang::is_source(host) {
        return Ok(format!("{host}:{path}"));
    }
    Err(format!("`from {host} import {path}`{}", version.map(|v| format!(", in packages `{} {v}`", path.rsplit('/').next().unwrap_or(&path))).unwrap_or_default()))
}
