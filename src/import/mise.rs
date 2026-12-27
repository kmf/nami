//! mise's and asdf's files (`mise.toml`, `.tool-versions`) and the version files other tools have
//! (`.nvmrc`, `.python-version`), as a project's nami file; mise's own global one as a person's.
//! Its formats: <https://mise.jdx.dev/configuration.html>. Nothing in them is run: a value a
//! command makes is listed, like all else with no equivalent.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde_yaml::Mapping;
use toml::{Table, Value as Toml};

use super::{Catalog, Found};

#[path = "mise_shell.rs"]
mod shell;
#[path = "mise_tasks.rs"]
mod tasks;
#[path = "mise_tools.rs"]
mod tools;

/// mise's files of a folder, the last winning (its own order, from the other end).
const CONFIGS: [&str; 7] = [
    ".config/mise/config.toml",
    ".config/mise/mise.toml",
    ".config/mise.toml",
    ".mise/config.toml",
    "mise/config.toml",
    "mise.toml",
    ".mise.toml",
];
/// Folders of more of them, read before the ones above.
const CONF_D: [&str; 3] = [".config/mise/conf.d", ".mise/conf.d", "mise/conf.d"];
pub const TOOL_VERSIONS: &str = ".tool-versions";
/// Files that only say a language's version, and mise's name for it.
const VERSION_FILES: [(&str, &str); 4] = [(".nvmrc", "node"), (".node-version", "node"), (".python-version", "python"), (".ruby-version", "ruby")];

/// What `nami import <path>` reads here: the file it's named by, if it's one of these.
pub fn detect(path: &Path) -> Option<PathBuf> {
    if path.is_file() {
        return is_ours(path).then(|| path.to_path_buf());
    }
    if is_global(path) {
        return Some(path.join("config.toml")).filter(|f| f.is_file()).or_else(|| fragments(&path.join("conf.d")).into_iter().next());
    }
    CONFIGS.iter().rev().map(|f| path.join(f)).find(|f| f.is_file()).or_else(|| CONF_D.iter().find_map(|d| fragments(&path.join(d)).into_iter().next())).or_else(|| {
        std::iter::once(TOOL_VERSIONS).chain(VERSION_FILES.iter().map(|(f, _)| *f)).map(|f| path.join(f)).find(|f| f.is_file())
    })
}

/// Whether a folder is somebody's dotfiles, by itself or in folders as GNU Stow has them.
pub fn among_dotfiles(dir: &Path) -> bool {
    const HOME: [&str; 12] = [".bashrc", ".zshrc", ".profile", ".bash_profile", ".zprofile", ".gitconfig", ".vimrc", ".tmux.conf", ".config/fish", ".config/nvim", ".config/git", ".config/zsh"];
    let has = |d: &Path| HOME.iter().any(|f| d.join(f).exists());
    has(dir) || std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).any(|p| p.is_dir() && has(&p))
}

fn is_ours(file: &Path) -> bool {
    let name = file.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    CONFIGS.iter().any(|c| file.ends_with(c)) || name == TOOL_VERSIONS || VERSION_FILES.iter().any(|(f, _)| *f == name) || file.parent().is_some_and(|d| is_global(d) || CONF_D.iter().any(|c| d.ends_with(c)) || d.ends_with("conf.d") && d.parent().is_some_and(is_global)) && name.ends_with(".toml") || name.ends_with(".toml") && (name.starts_with("mise.") || name.starts_with(".mise."))
}

/// A person's own folder of mise's: `~/.config/mise`.
fn is_global(dir: &Path) -> bool {
    let config = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")));
    let same = |a: &Path, b: &Path| a == b || a.canonicalize().is_ok_and(|a| b.canonicalize().is_ok_and(|b| a == b));
    config.is_some_and(|c| same(dir, &c.join("mise")))
}

/// Whether `file` is a person's, for every folder, rather than a project's.
pub fn global(file: &Path) -> bool {
    file.parent().is_some_and(|d| is_global(d) || d.ends_with("conf.d") && d.parent().is_some_and(is_global))
}

/// The folder a file is for: `.config/mise/config.toml` is the one `.config` is in.
pub fn root_of(file: &Path) -> PathBuf {
    if global(file) {
        return std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"));
    }
    let up = |n: usize| file.ancestors().nth(n).unwrap_or(Path::new("/")).to_path_buf();
    if CONF_D.iter().any(|c| file.parent().is_some_and(|d| d.ends_with(c))) {
        let c = CONF_D.iter().find(|c| file.parent().is_some_and(|d| d.ends_with(c))).unwrap_or(&"");
        return up(c.split('/').count() + 1);
    }
    match CONFIGS.iter().filter(|c| file.ends_with(c)).max_by_key(|c| c.len()) {
        Some(c) => up(c.split('/').count()),
        None if file.parent().is_some_and(|d| d.ends_with(".config")) => up(2),
        None => up(1),
    }
}

/// The .toml files of a conf.d, in the order mise reads them.
fn fragments(dir: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_file() && p.extension().is_some_and(|e| e == "toml") && !p.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.'))).collect();
    out.sort();
    out
}

/// One of the files, and how it's named in what's said.
struct File {
    name: String,
    table: Table,
}

/// What reading them goes by.
struct Reader<'a> {
    root: PathBuf,
    /// A person's own: in user.nami there's no `$NAMI_PROJECT`.
    global: bool,
    catalog: Option<&'a Catalog<'a>>,
    found: Found,
    /// `[vars]`, and the variables `[env]` sets, as mise has them.
    vars: BTreeMap<String, Toml>,
    env: BTreeMap<String, Toml>,
    /// The variables done, as nami has them. None: being read (one that names itself).
    done: HashMap<String, Option<String>>,
    /// Another name for a tool, and where that comes from (`[tool_alias]`).
    aliases: BTreeMap<String, Toml>,
    /// More than one file: each thing that isn't converted says which it's in.
    several: bool,
    /// The tools `disable_tools` has mise leave alone.
    off: BTreeSet<String>,
    /// The major version of the Erlang the files list.
    erlang: Option<String>,
}

/// Reads the file and, for one of mise's, the others mise reads with it.
pub fn read(file: &Path, catalog: Option<&Catalog>) -> Result<Found> {
    let root = root_of(file);
    let global = global(file);
    let mut r = Reader { root: root.clone(), global, catalog, found: Found::default(), vars: BTreeMap::new(), env: BTreeMap::new(), done: HashMap::new(), aliases: BTreeMap::new(), several: false, off: BTreeSet::new(), erlang: None };
    let name = file.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    let versions = VERSION_FILES.iter().any(|(f, _)| *f == name);
    if versions || name == TOOL_VERSIONS {
        let mut said = BTreeMap::new();
        for (f, tool) in VERSION_FILES.iter().filter(|_| versions) {
            let at = root.join(f);
            if at.is_file() && !said.contains_key(*tool) {
                r.version_file(&at, f, tool, &mut said)?;
            }
        }
        if !versions {
            r.tool_versions(file, &mut said)?;
        }
        r.tools(said);
        return Ok(r.found);
    }

    let mut paths: Vec<PathBuf> = Vec::new();
    let base = if global { file.parent().map(|d| if d.ends_with("conf.d") { d.parent().unwrap_or(d) } else { d }).unwrap_or(&root).to_path_buf() } else { root.clone() };
    if global {
        paths.extend(fragments(&base.join("conf.d")));
        paths.push(base.join("config.toml"));
    } else {
        paths.extend(CONF_D.iter().flat_map(|d| fragments(&root.join(d))));
        paths.extend(CONFIGS.iter().map(|c| root.join(c)));
    }
    paths.retain(|p| p.is_file());
    if !paths.iter().any(|p| p == file) {
        paths.push(file.to_path_buf());
    }
    let mut files = Vec::new();
    for p in &paths {
        let name = p.strip_prefix(&base).unwrap_or(p).display().to_string();
        let text = std::fs::read_to_string(p).with_context(|| format!("reading {}", p.display()))?;
        let table: Table = toml::from_str(&text).map_err(|e| anyhow::anyhow!("{name} isn't valid TOML: {}", e.to_string().trim_end()))?;
        files.push(File { name, table });
    }
    r.not_read(&base, &paths);
    let mut said = BTreeMap::new();
    let old = root.join(TOOL_VERSIONS);
    if !global && old.is_file() {
        r.tool_versions(&old, &mut said)?;
    }
    r.several = files.len() > 1;
    r.files(files, said);
    Ok(r.found)
}

/// Other files that mise reads for one person or one environment: a shared file can't have them.
impl Reader<'_> {
    fn not_read(&mut self, base: &Path, read: &[PathBuf]) {
        let folders: &[&str] = if self.global { &[""] } else { &["", ".config", ".config/mise", ".mise", "mise"] };
        for d in folders {
            let mut names: Vec<String> = std::fs::read_dir(base.join(d)).into_iter().flatten().flatten().filter_map(|e| e.file_name().into_string().ok()).collect();
            names.sort();
            for n in names {
                let own = |p: &str| n.strip_prefix(p).and_then(|r| r.strip_suffix(".toml")).map(str::to_string);
                let Some(what) = own("mise.").or_else(|| own(".mise.")).or_else(|| own("config.").filter(|_| self.global || !d.is_empty() && *d != ".config")) else { continue };
                let path = Path::new(d).join(&n);
                if read.contains(&base.join(&path)) {
                    continue;
                }
                let why = match what.as_str() {
                    "local" => "one person's changes to the project: `nami import` reads the shared files".to_string(),
                    w if w.ends_with("local") => "one person's changes to the project: `nami import` reads the shared files".to_string(),
                    "override" => "changes to every project: nami has no such file".to_string(),
                    w => format!("read by mise only with MISE_ENV={w}: a nami file has no environments"),
                };
                self.found.skip(path.display().to_string(), why);
            }
        }
        for d in if self.global { vec!["conf.d"] } else { CONF_D.to_vec() } {
            for e in std::fs::read_dir(base.join(d)).into_iter().flatten().flatten().filter(|e| e.path().join("mise.toml").is_file()) {
                self.found.skip(format!("{d}/{}/mise.toml", e.file_name().to_string_lossy()), "a folder with files of its own: import it by itself (nami import <folder>)");
            }
        }
    }

    /// `what` isn't converted; with several files, in which.
    fn skip(&mut self, file: &str, what: impl std::fmt::Display, why: impl Into<String>) {
        let what = if self.several && !file.is_empty() { format!("{file} {what}") } else { what.to_string() };
        self.found.skip(what, why);
    }

    fn files(&mut self, files: Vec<File>, mut said: BTreeMap<String, tools::Said>) {
        // What others refer to first, whichever file it's in.
        for f in &files {
            for (k, v) in f.table.get("vars").and_then(Toml::as_table).into_iter().flatten().filter(|(k, _)| *k != "_") {
                self.vars.insert(k.clone(), v.clone());
            }
            let off = f.table.get("settings").and_then(|s| s.get("disable_tools")).and_then(Toml::as_array);
            self.off.extend(off.into_iter().flatten().filter_map(Toml::as_str).map(tools::short));
            for key in ["alias", "tool_alias"] {
                for (k, v) in f.table.get(key).and_then(Toml::as_table).into_iter().flatten() {
                    self.aliases.insert(tools::short(k), v.clone());
                }
            }
            for t in groups(f.table.get("env")) {
                self.env.extend(t.iter().filter(|(k, _)| *k != "_").map(|(k, v)| (k.clone(), v.clone())));
            }
        }
        let mut of: BTreeMap<String, String> = BTreeMap::new();
        let mut paths = Vec::new();
        for f in &files {
            for t in groups(f.table.get("env")) {
                of.extend(t.keys().map(|k| (k.clone(), f.name.clone())));
                if let Some(d) = t.get("_") {
                    // (A nearer file's folders come first on PATH.)
                    let more = self.directives(&f.name, "[env]", d);
                    paths.splice(0..0, more);
                }
            }
        }
        self.variables(&of);
        if !paths.is_empty() {
            self.found.env.insert("PATH".into(), format!("{}:$PATH", paths.join(":")));
        }
        let mut own = BTreeSet::new();
        for f in &files {
            for (k, v) in &f.table {
                match k.as_str() {
                    "env" | "vars" | "tasks" | "alias" | "tool_alias" | "tools" | "task_config" | "task_templates" => {}
                    "settings" | "min_version" | "monorepo_root" | "experimental_monorepo_root" => {
                        own.insert(k.clone());
                    }
                    _ => {
                        let why = match k.as_str() {
                            "hooks" | "watch_files" => "commands mise runs by itself, on `cd`, an install or a change: nami runs none; make them tasks",
                            "plugins" => "plugins that install tools: nami has its own sources",
                            "daemons" | "daemon_providers" | "daemons_settings" => "services: see `services` in a project (nami new . --from postgres)",
                            "secrets" => "mise's secrets source: add values with `secret \"...\"` and `nami secret seal`",
                            "redactions" => "nami doesn't hide values in a task's output",
                            _ => "no nami equivalent",
                        };
                        let names = v.as_table().filter(|t| !t.is_empty() && t.len() <= 4).map(|t| t.keys().cloned().collect::<Vec<_>>().join(", "));
                        self.skip(&f.name, names.map_or(format!("[{k}]"), |n| format!("[{k}] {n}")), why);
                    }
                }
            }
            for (k, v) in f.table.get("tools").and_then(Toml::as_table).into_iter().flatten() {
                said.insert(tools::short(k), tools::Said { name: k.clone(), value: v.clone(), file: f.name.clone(), of: "[tools]".into() });
            }
        }
        if !own.is_empty() {
            self.found.warn(format!("mise's own settings aren't imported: {}", own.into_iter().collect::<Vec<_>>().join(", ")));
        }
        self.tasks(&files, &mut said);
        self.tools(said);
    }

    /// `[env]`'s variables.
    fn variables(&mut self, of: &BTreeMap<String, String>) {
        for (k, v) in self.env.clone() {
            let file = of.get(&k).cloned().unwrap_or_default();
            let what = format!("[env] {k}");
            if !crate::up::valid_var(&k) {
                self.skip(&file, what, "not a valid variable name");
                continue;
            }
            if k == "PATH" {
                self.skip(&file, what, "mise ignores it: folders go in `_.path`");
                continue;
            }
            let value = match &v {
                Toml::Table(t) => {
                    for (o, x) in t {
                        match (o.as_str(), x) {
                            ("value", _) | (_, Toml::Boolean(false)) => {}
                            ("tools", _) => {}
                            ("default", _) => self.skip(&file, &what, "`default`: nami sets it even where the variable already has a value"),
                            ("required", Toml::String(help)) => self.skip(&file, &what, format!("`required`: nami doesn't check that a variable is set ({help})")),
                            ("required", _) => self.skip(&file, &what, "`required`: nami doesn't check that a variable is set"),
                            ("redact", _) => self.skip(&file, &what, "`redact`: nami doesn't hide values in a task's output; `secret \"...\"` keeps one encrypted in the file"),
                            ("age", _) => self.skip(&file, &what, "encrypted for mise: add its value with `secret \"...\"` and `nami secret seal`"),
                            (o, _) => self.skip(&file, &what, format!("its option {o}")),
                        }
                    }
                    match t.get("value").or(t.get("default")) {
                        Some(v) => v.clone(),
                        None => continue,
                    }
                }
                Toml::Boolean(false) => {
                    self.skip(&file, what, "unsets the variable: nami only sets them");
                    continue;
                }
                v => v.clone(),
            };
            match scalar(&value).ok_or_else(|| "not a plain value".to_string()).and_then(|_| self.variable(&k)) {
                Ok(v) => {
                    self.found.env.insert(k, v);
                }
                Err(why) => self.skip(&file, what, why),
            }
        }
    }

    /// The value of a variable `[env]` sets, as nami has it.
    fn variable(&mut self, name: &str) -> std::result::Result<String, String> {
        match self.done.get(name) {
            Some(Some(v)) => return Ok(v.clone()),
            // (Its own value: the one the shell has.)
            Some(None) => return Ok(format!("${{{name}}}")),
            None => {}
        }
        let raw = match self.env.get(name) {
            Some(Toml::Table(t)) => t.get("value").or(t.get("default")).and_then(scalar),
            Some(v) => scalar(v),
            None => None,
        };
        let raw = raw.ok_or_else(|| format!("${name} has no value here"))?;
        self.done.insert(name.to_string(), None);
        let out = self.render(&raw, shell::For::Variable).and_then(|v| self.expand(&v));
        match &out {
            Ok(v) => self.done.insert(name.to_string(), Some(v.clone())),
            Err(_) => self.done.remove(name),
        };
        out
    }

    /// `$NAME` and `${NAME}` in a value: one the file sets by its value, since nami's are the shell's.
    fn expand(&mut self, text: &str) -> std::result::Result<String, String> {
        let (mut out, mut rest) = (String::new(), text);
        while let Some(at) = rest.find('$') {
            out += &rest[..at];
            let after = &rest[at + 1..];
            if let Some(r) = after.strip_prefix('$') {
                // A `$` itself. nami has no way to write one before a name.
                if r.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_' || c == '{') {
                    return Err("has a literal $ before a name, which nami replaces with that variable".into());
                }
                out.push('$');
                rest = r;
                continue;
            }
            let (name, len) = match after.strip_prefix('{') {
                Some(r) => {
                    let end = r.find('}').ok_or("has a ${ that's never closed")?;
                    (&r[..end], end + 2)
                }
                None => {
                    let end = after.find(|c: char| !c.is_ascii_alphanumeric() && c != '_').unwrap_or(after.len());
                    (&after[..end], end)
                }
            };
            if name.is_empty() {
                out.push('$');
                rest = after;
                continue;
            }
            let plain = &name[..name.find(':').or(name.find('-')).unwrap_or(name.len())];
            if self.env.contains_key(plain) && !matches!(self.done.get(plain), Some(None)) {
                out += &self.variable(plain)?;
            } else if plain != name {
                return Err(format!("uses ${{{name}}}: nami has no default for a variable that isn't set"));
            } else if plain == "NAMI_PROJECT" || crate::up::valid_var(plain) {
                out += &format!("${}", &after[..len]);
            } else {
                return Err(format!("uses ${{{name}}}"));
            }
            rest = &after[len..];
        }
        Ok(out + rest)
    }

    /// `_.path`, `_.file` and the rest of `_`; the folders for PATH. `of`: `[env]`, or a task's.
    fn directives(&mut self, file: &str, of: &str, v: &Toml) -> Vec<String> {
        let mut out = Vec::new();
        let Some(t) = v.as_table() else { return out };
        for (k, v) in t {
            match k.as_str() {
                "path" => {
                    for (p, options) in each(v) {
                        if options.get("position").and_then(Toml::as_str) == Some("append") {
                            self.skip(file, format!("{of} _.path {p}"), "`position = \"append\"`: a folder in the file's PATH comes before the tools");
                            continue;
                        }
                        match self.folder(&p) {
                            Ok(p) if p.contains(':') => self.skip(file, format!("{of} _.path {p}"), "a folder with `:` in its name can't be on PATH"),
                            Ok(p) => out.push(p),
                            Err(why) => self.skip(file, format!("{of} _.path {p}"), why),
                        }
                    }
                }
                "file" => {
                    for (p, _) in each(v) {
                        self.env_file(file, of, &p);
                    }
                }
                "source" => {
                    for (p, _) in each(v) {
                        self.skip(file, format!("{of} _.source {p}"), "variables a script sets: `nami import` runs nothing. Add them to `environment`");
                    }
                }
                "python" => {
                    let venv = v.get("venv").and_then(|v| each(v).into_iter().next());
                    let Some((p, options)) = venv.filter(|_| of == "[env]") else {
                        self.skip(file, format!("{of} _.python"), "no nami equivalent");
                        continue;
                    };
                    match self.folder(&p) {
                        Ok(at) => {
                            self.found.env.insert("VIRTUAL_ENV".into(), at.clone());
                            out.push(format!("{at}/bin"));
                            if options.get("create").and_then(Toml::as_bool) == Some(true) {
                                self.skip(file, format!("{of} _.python.venv"), format!("`create`: nami doesn't make it; `nami run -- python3 -m venv {p}` does"));
                            }
                        }
                        Err(why) => self.skip(file, format!("{of} _.python.venv {p}"), why),
                    }
                }
                k => self.skip(file, format!("{of} _.{k}"), "from a plugin of mise's"),
            }
        }
        out
    }

    /// A path in the file, as a nami file has it: from the project's folder.
    fn folder(&mut self, p: &str) -> std::result::Result<String, String> {
        let p = self.render(p, shell::For::Variable).and_then(|p| self.expand(&p))?;
        Ok(if let Some(rest) = p.strip_prefix("~/") {
            format!("$HOME/{rest}")
        } else if p.starts_with(['/', '$']) {
            p
        } else {
            let p = p.trim_start_matches("./").trim_end_matches('/');
            if p.is_empty() || p == "." { self.home().to_string() } else { format!("{}/{p}", self.home()) }
        })
    }

    /// The folder mise calls `config_root`.
    fn home(&self) -> &'static str {
        if self.global { "$HOME" } else { "$NAMI_PROJECT" }
    }

    /// The variables of a file `_.file` names, where it's one everybody with the project has.
    fn env_file(&mut self, file: &str, of: &str, p: &str) {
        let what = format!("{of} _.file {p}");
        if of != "[env]" {
            return self.skip(file, what, "a task has no variables of its own from a file");
        }
        let path = match self.render(p, shell::For::Path) {
            Ok(p) => p,
            Err(why) => return self.skip(file, what, why),
        };
        if path.contains(['*', '$']) || path.starts_with('~') {
            return self.skip(file, what, "not a file of the project by its name");
        }
        let at = self.root.join(path.trim_start_matches("./"));
        let inside = at.canonicalize().is_ok_and(|a| self.root.canonicalize().is_ok_and(|r| a.starts_with(r)));
        if !at.is_file() {
            return self.skip(file, what, "there's no such file: nami reads none when a project starts, so its variables go in `environment`");
        }
        if !inside {
            return self.skip(file, what, "outside the project's folder");
        }
        let rel = at.strip_prefix(&self.root).unwrap_or(&at).display().to_string();
        if crate::globs::Ignored::of(&self.root, "").has(&rel, false) {
            return self.skip(file, what, "git ignores it, so its values aren't copied into a file that's shared: add them to `environment`, a secret one with `secret \"...\"` and `nami secret seal`");
        }
        let Ok(text) = std::fs::read_to_string(&at) else { return self.skip(file, what, "can't be read") };
        let read: std::result::Result<Vec<(String, String)>, String> = match at.extension().and_then(|e| e.to_str()) {
            Some("json" | "yaml") => serde_yaml::from_str::<Mapping>(&text).map_err(|_| "isn't a list of variables".to_string()).map(|m| m.iter().filter_map(|(k, v)| Some((k.as_str()?.to_string(), crate::yaml_text::scalar_text(v)?))).collect()),
            Some("toml") => toml::from_str::<Table>(&text).map_err(|_| "isn't a list of variables".to_string()).map(|t| t.iter().filter_map(|(k, v)| Some((k.clone(), scalar(v)?))).collect()),
            _ => Ok(dotenv(&text)),
        };
        let read = match read {
            Ok(r) => r,
            Err(why) => return self.skip(file, what, why),
        };
        let (mut copied, mut secret) = (0, Vec::new());
        for (k, v) in read {
            if !crate::up::valid_var(&k) || self.env.contains_key(&k) || self.found.env.contains_key(&k) {
                continue;
            }
            if !v.is_empty() && ["SECRET", "TOKEN", "PASSWORD", "PASSWD", "PRIVATE", "CREDENTIAL", "API_KEY", "APIKEY", "ACCESS_KEY"].iter().any(|w| k.to_uppercase().contains(w)) {
                secret.push(k);
                continue;
            }
            match self.expand(&v) {
                Ok(v) => {
                    self.found.env.insert(k, v);
                    copied += 1;
                }
                Err(why) => self.skip(file, format!("{what} {k}"), why),
            }
        }
        if !secret.is_empty() {
            self.skip(file, format!("{what} {}", secret.join(", ")), "named like secrets, so their values aren't copied: `secret \"...\"` and `nami secret seal` keep one encrypted");
        }
        if copied > 0 {
            self.found.warn(format!("{copied} {} copied from {rel}: nami doesn't read that file, so a change goes in project.nami", if copied == 1 { "variable is" } else { "variables are" }));
        }
    }
}

/// `[env]` as its tables: one, or the groups of `[[env]]`.
fn groups(v: Option<&Toml>) -> Vec<&Table> {
    match v {
        Some(Toml::Table(t)) => vec![t],
        Some(Toml::Array(l)) => l.iter().filter_map(Toml::as_table).collect(),
        _ => Vec::new(),
    }
}

/// Text, numbers and `true` as mise makes them a variable's value.
fn scalar(v: &Toml) -> Option<String> {
    match v {
        Toml::String(s) => Some(s.clone()),
        Toml::Integer(n) => Some(n.to_string()),
        Toml::Float(f) => Some(f.to_string()),
        Toml::Boolean(b) => Some(b.to_string()),
        _ => None,
    }
}

/// A path, one with options, or several of either.
fn each(v: &Toml) -> Vec<(String, Table)> {
    match v {
        Toml::String(s) => vec![(s.clone(), Table::new())],
        Toml::Array(l) => l.iter().flat_map(each).collect(),
        Toml::Table(t) => t.get("path").map(each).unwrap_or_default().into_iter().map(|(p, _)| (p, t.clone())).collect(),
        _ => Vec::new(),
    }
}

/// One text or several.
fn texts(v: &Toml) -> Option<Vec<String>> {
    match v {
        Toml::String(s) => Some(vec![s.clone()]),
        Toml::Array(l) => l.iter().map(|x| x.as_str().map(String::from)).collect(),
        _ => None,
    }
}

/// The `KEY=value` lines of a .env file.
fn dotenv(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|l| {
            let l = l.trim();
            let (k, v) = l.strip_prefix("export ").unwrap_or(l).split_once('=').filter(|_| !l.starts_with('#'))?;
            let v = v.trim();
            let quoted = |q: char| v.strip_prefix(q).and_then(|r| r.split_once(q)).map(|(v, _)| v);
            let v = match (quoted('\''), quoted('"')) {
                (Some(v), _) => v.replace('$', "$$"),
                (_, Some(v)) => v.replace("\\n", "\n"),
                _ => v.split(" #").next().unwrap_or(v).trim_end().to_string(),
            };
            Some((k.trim().to_string(), v))
        })
        .collect()
}

#[cfg(test)]
#[path = "mise_tests.rs"]
mod tests;
