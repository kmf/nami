//! `[tasks]` and file tasks (`mise-tasks/`) as nami's tasks. A task is converted whole or listed:
//! one that would do something else here isn't written.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use serde_yaml::{Mapping, Value};
use toml::{Table, Value as Toml};

use super::shell::{self, For};
use super::tools::{short, Said};
use super::{each, scalar, texts, File, Reader};

/// Folders of file tasks, the last winning.
const FOLDERS: [&str; 5] = ["mise-tasks", ".mise-tasks", ".mise/tasks", ".config/mise/tasks", "mise/tasks"];

/// What a task is written as, before it's converted.
struct Task {
    table: Table,
    file: String,
    /// A file task's script, from the project's folder.
    script: Option<String>,
}

type Res<T> = std::result::Result<T, String>;

impl Reader<'_> {
    pub(super) fn tasks(&mut self, files: &[File], said: &mut BTreeMap<String, Said>) {
        let mut all: BTreeMap<String, Task> = BTreeMap::new();
        let mut folders: Vec<String> = FOLDERS.iter().map(|f| f.to_string()).collect();
        for f in files {
            for (k, v) in f.table.get("task_config").and_then(Toml::as_table).into_iter().flatten() {
                match (k.as_str(), v.as_array()) {
                    ("includes", Some(l)) => folders = l.iter().filter_map(Toml::as_str).map(str::to_string).collect(),
                    ("dir", _) | ("shell", _) => self.skip(&f.name, format!("[task_config] {k}"), "nami has no setting for every task"),
                    _ => self.skip(&f.name, format!("[task_config] {k}"), "no nami equivalent"),
                }
            }
        }
        for f in &folders {
            let at = self.root.join(f);
            if f.contains("::") || f.contains('*') || f.starts_with(['/', '~']) {
                self.skip("", format!("[task_config] includes {f}"), "tasks from outside the project, or by a pattern");
            } else if at.is_file() {
                self.task_file(&at, f, &mut all);
            } else if at.is_dir() {
                self.folder_of_tasks(&at, &at, &mut all, 0);
            }
        }
        for f in files {
            for (name, v) in f.table.get("tasks").and_then(Toml::as_table).into_iter().flatten() {
                put(&mut all, name, v, &f.name);
            }
        }
        if self.global {
            // (user.nami has no tasks: each is listed as that.)
            all.into_keys().for_each(|n| self.found.skip(format!("[tasks] {n}"), "tasks belong in a project's project.nami (--to project)"));
            return;
        }
        // Who a name means: a task, or another name of one.
        let mut called: BTreeMap<String, String> = BTreeMap::new();
        for (n, t) in &all {
            for a in ["alias", "aliases"].iter().filter_map(|k| t.table.get(*k)).filter_map(texts).flatten() {
                called.entry(a).or_insert(n.clone());
            }
        }
        all.keys().for_each(|n| {
            called.insert(n.clone(), n.clone());
        });
        let mut done: BTreeMap<String, (Mapping, Vec<String>)> = BTreeMap::new();
        for (name, t) in &all {
            match self.task(name, t, &called, said) {
                Ok(made) => {
                    done.insert(name.clone(), made);
                }
                Err(why) => self.skip(&t.file, format!("[tasks] {name}"), why),
            }
        }
        // One that only runs others, none of them converted, isn't either.
        while let Some(name) = done.iter().find(|(_, (m, depends))| !m.contains_key("run") && !depends.iter().any(|d| done.contains_key(d))).map(|(n, _)| n.clone()) {
            done.remove(&name);
            self.skip(&all[&name].file, format!("[tasks] {name}"), "none of what it runs is converted");
        }
        for (name, (_, depends)) in &done {
            let gone: Vec<&str> = depends.iter().filter(|d| !done.contains_key(*d)).map(String::as_str).collect();
            if !gone.is_empty() {
                let file = all[name].file.clone();
                self.skip(&file, format!("[tasks] {name} depends {}", gone.join(", ")), "not converted, so it doesn't run first");
            }
        }
        let here: BTreeSet<String> = done.keys().cloned().collect();
        let mut anywhere = false;
        for (name, (mut m, depends)) in done {
            let depends: Vec<Value> = depends.iter().filter(|d| here.contains(*d)).map(|d| d.as_str().into()).collect();
            if !depends.is_empty() {
                m.insert("depends".into(), Value::Sequence(depends));
            }
            anywhere |= m.get("run").and_then(Value::as_str).is_some_and(|r| !r.contains("$NAMI_PROJECT"));
            // `test "cargo test"`, where the command is all there is.
            let value = if m.len() == 1 && m.contains_key("run") { m.shift_remove("run").unwrap_or_default() } else { Value::Mapping(m) };
            self.found.tasks.insert(name, value);
        }
        for (a, n) in called.iter().filter(|(a, n)| a != n && self.found.tasks.contains_key(*n)).map(|(a, n)| (a.clone(), n.clone())).collect::<Vec<_>>() {
            let m = Mapping::from_iter([(Value::from("run"), Value::from(format!("nami run {n}"))), ("description".into(), format!("The task {n}").into())]);
            self.found.tasks.insert(a, Value::Mapping(m));
        }
        if anywhere {
            self.found.warn("a task runs in the folder `nami run` is called from; mise runs one in the project's folder. `cd \"$NAMI_PROJECT\"` in its command does the same");
        }
    }

    /// A TOML file of tasks: its top level is `[tasks]`.
    fn task_file(&mut self, at: &Path, name: &str, all: &mut BTreeMap<String, Task>) {
        match std::fs::read_to_string(at).map_err(|e| e.to_string()).and_then(|t| toml::from_str::<Table>(&t).map_err(|e| e.message().to_string())) {
            Ok(t) => t.iter().for_each(|(n, v)| put(all, n, v, name)),
            Err(why) => self.skip("", name, format!("can't be read: {why}")),
        }
    }

    fn folder_of_tasks(&mut self, top: &Path, dir: &Path, all: &mut BTreeMap<String, Task>, depth: usize) {
        let mut entries: Vec<PathBuf> = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).collect();
        entries.sort();
        for p in entries {
            let Some(file) = p.file_name().and_then(|n| n.to_str()).filter(|n| !n.starts_with('.')) else { continue };
            let shown = p.strip_prefix(&self.root).unwrap_or(&p).display().to_string();
            if p.is_dir() {
                if depth < 8 {
                    self.folder_of_tasks(top, &p, all, depth + 1);
                }
                continue;
            }
            if file.ends_with(".toml") {
                self.task_file(&p, &shown, all);
                continue;
            }
            let Ok(text) = std::fs::read(&p).map(|b| String::from_utf8_lossy(&b).into_owned()) else { continue };
            if std::fs::metadata(&p).is_ok_and(|m| m.permissions().mode() & 0o111 == 0) {
                if text.starts_with("#!") {
                    self.skip("", &shown, "a script that isn't executable, so not a task of mise's either (chmod +x)");
                }
                continue;
            }
            const ENDINGS: [&str; 10] = [".sh", ".bash", ".zsh", ".fish", ".py", ".js", ".mjs", ".ts", ".rb", ".pl"];
            let stem = ENDINGS.iter().find_map(|e| file.strip_suffix(e)).unwrap_or(file);
            let folder: Vec<String> = p.parent().and_then(|d| d.strip_prefix(top).ok()).into_iter().flat_map(|d| d.iter().map(|c| c.to_string_lossy().into_owned())).collect();
            let name = if stem == "_default" { folder.join(":") } else { folder.into_iter().chain([stem.to_string()]).collect::<Vec<_>>().join(":") };
            if name.is_empty() {
                continue;
            }
            match headers(&text) {
                Ok(table) => {
                    let mut table = table;
                    if text.lines().any(|l| marked(l, "USAGE").is_some()) || text.contains("usage_") {
                        table.insert("usage".into(), Toml::String("$usage_".into()));
                    }
                    if text.contains("MISE_") && text.lines().any(|l| marked(l, "MISE").is_none() && l.contains("$MISE_") || l.contains("${MISE_")) {
                        self.skip("", &shown, "uses mise's own variables (MISE_...), which nami doesn't set; the project's folder is $NAMI_PROJECT");
                    }
                    all.insert(name, Task { table, file: shown.clone(), script: Some(shown) });
                }
                Err(why) => self.skip("", &shown, format!("its #MISE lines aren't valid: {why}")),
            }
        }
    }

    /// A task as nami's, without its `depends`, and the tasks it depends on.
    fn task(&mut self, name: &str, t: &Task, called: &BTreeMap<String, String>, said: &mut BTreeMap<String, Said>) -> Res<(Mapping, Vec<String>)> {
        let get = |k: &str| t.table.get(k);
        if get("extends").is_some() {
            return Err("`extends` a template of tasks, which nami doesn't have".into());
        }
        let vars = self.vars.clone();
        for (k, v) in get("vars").and_then(Toml::as_table).into_iter().flatten() {
            self.vars.insert(k.clone(), v.clone());
        }
        let out = self.task_with(name, t, called, said);
        self.vars = vars;
        out
    }

    fn task_with(&mut self, name: &str, t: &Task, called: &BTreeMap<String, String>, said: &mut BTreeMap<String, Said>) -> Res<(Mapping, Vec<String>)> {
        let get = |k: &str| t.table.get(k);
        let what = format!("[tasks] {name}");
        let own = |s: &str| s.contains("usage_") || s.contains("usage.");
        const ARGUMENTS: &str = "takes arguments mise reads (`usage`): nami gives a task's extra arguments to its last command as they are";

        // Its steps: commands, and the tasks among them.
        let mut depends = Vec::new();
        let mut steps: Vec<String> = Vec::new();
        for s in get("run").map(|r| r.as_array().cloned().unwrap_or_else(|| vec![r.clone()])).unwrap_or_default() {
            match &s {
                Toml::String(c) => steps.push(shell::dedent(c)),
                Toml::Table(x) if x.contains_key("task") || x.contains_key("tasks") => {
                    let names = x.get("task").or(x.get("tasks")).and_then(texts).ok_or("a step that isn't a command or a task")?;
                    let args = x.get("args").and_then(texts).unwrap_or_default();
                    if x.contains_key("env") {
                        return Err("a step runs a task with variables of its own".into());
                    }
                    for n in names {
                        let found = tasks_called(&n, called)?;
                        // Before any command, it's what the task depends on.
                        if steps.is_empty() && args.is_empty() {
                            depends.extend(found);
                        } else {
                            steps.extend(found.iter().map(|n| [vec![format!("nami run {n}")], args.iter().map(|a| shell::single(a)).collect()].concat().join(" ")));
                        }
                    }
                }
                Toml::Table(x) if x.contains_key("parallel") => {
                    steps.extend(x.get("parallel").and_then(texts).unwrap_or_default());
                    self.found.note(name, "its `parallel` steps run one after the other");
                }
                _ => return Err("a step that isn't a command or a task".into()),
            }
        }
        let script = match (&t.script, get("file").and_then(Toml::as_str)) {
            (Some(s), _) => Some(s.clone()),
            (None, Some(f)) if f.contains("://") || f.contains("::") => return Err("a script from an address".into()),
            (None, Some(f)) => Some(self.render(f, For::Path)?.trim_start_matches("./").to_string()),
            _ => None,
        };
        if let Some(s) = script {
            if s.starts_with(['/', '~', '$']) {
                return Err("a script outside the project's folder".into());
            }
            steps.push(shell::double_quoted(&format!("$NAMI_PROJECT/{s}")));
        }
        if t.script.is_some() && get("usage").is_some() || steps.iter().any(|s| own(s) || ["{{arg(", "{{ arg(", "{{option(", "{{ option(", "{{flag(", "{{ flag("].iter().any(|f| s.contains(f))) {
            return Err(ARGUMENTS.into());
        }
        if get("usage").is_some() {
            self.skip(&t.file, &what, "`usage`: nami doesn't check a task's arguments");
        }

        // Its shell, for each command that has no other.
        let with = get("shell").and_then(Toml::as_str).unwrap_or_default().to_string();
        let mut scripts = false;
        for s in &mut steps {
            let body = self.render(s, For::Command)?;
            let body = self.mises(&body, called, &t.file, &what);
            *s = match body.strip_prefix("#!") {
                Some(b) => {
                    scripts = true;
                    let (first, rest) = b.split_once('\n').unwrap_or((b, ""));
                    if !first.contains("sh") && rest.contains("$NAMI_PROJECT") {
                        return Err("a template in a script that isn't the shell's".into());
                    }
                    shell::script(first.trim(), rest, name)?
                }
                None if with.is_empty() => body,
                None => {
                    scripts = true;
                    shell::script(&with, &body, name)?
                }
            };
        }

        // What comes first in the same shell: its question, its folder, its variables.
        let mut before = Vec::new();
        if let Some(c) = get("confirm") {
            let ask = c.as_str().or_else(|| c.get("message").and_then(Toml::as_str)).ok_or("a `confirm` with no message")?;
            let ask = self.render(ask, For::Command).map_err(|why| format!("its `confirm` has {why}"))?;
            before.extend([format!("printf '%s [y/N] ' {}", shell::double_quoted(&ask)), "read -r answer".to_string(), "[ \"$answer\" = y ]".to_string()]);
        }
        let mut dir = String::new();
        if let Some(d) = get("dir").and_then(Toml::as_str).filter(|d| d.replace(' ', "") != "{{cwd}}") {
            let d = self.render(d, For::Path)?;
            let d = d.trim_start_matches("./").trim_end_matches('/');
            if d.starts_with(['/', '~', '$']) {
                return Err(format!("runs in {d}, outside the project's folder"));
            }
            dir = if d == "." { String::new() } else { d.to_string() };
            before.push(if dir.is_empty() { "cd \"$NAMI_PROJECT\"".to_string() } else { format!("cd {}", shell::double_quoted(&format!("$NAMI_PROJECT/{dir}"))) });
        }
        for (k, v) in get("env").and_then(Toml::as_table).into_iter().flatten() {
            if k == "_" {
                for (k, v) in v.as_table().into_iter().flatten() {
                    if k != "path" {
                        return Err(format!("`env` has _.{k}, and a nami task has no variables of its own"));
                    }
                    for (p, _) in each(v) {
                        let p = self.render(&p, For::Command)?;
                        let p = if p.starts_with(['/', '$']) { p } else if let Some(p) = p.strip_prefix("~/") { format!("$HOME/{p}") } else { format!("$NAMI_PROJECT/{}", p.trim_start_matches("./")) };
                        before.push(format!("export PATH={}", shell::double_quoted(&format!("{p}:$PATH"))));
                    }
                }
                continue;
            }
            if !crate::up::valid_var(k) {
                return Err(format!("`env` has {k}, which isn't a variable name"));
            }
            match v {
                Toml::Boolean(false) => before.push(format!("unset {k}")),
                v => {
                    let v = v.as_table().map_or(Some(v), |t| t.get("value").filter(|_| t.keys().all(|k| ["value", "redact", "tools"].contains(&k.as_str())))).and_then(scalar).ok_or_else(|| format!("`env` has {k} with options nami has no equivalent for"))?;
                    // (A value is text here, whatever quotes its template would be in.)
                    let v = self.render(&v, For::Command)?;
                    before.push(format!("export {k}={}", if v.contains('$') || v.contains('\'') { shell::double_quoted(&v) } else if v.chars().all(|c| c.is_alphanumeric() || "_-./:=,+@%".contains(c)) { v } else { shell::single(&v) }));
                }
            }
        }

        for d in get("depends").into_iter().flat_map(|d| d.as_array().cloned().unwrap_or_else(|| vec![d.clone()])) {
            let (d, optional) = match &d {
                Toml::Table(t) if !["args", "env", "tag"].iter().any(|k| t.contains_key(*k)) => (t.get("task").and_then(Toml::as_str).unwrap_or_default().to_string(), t.get("optional").and_then(Toml::as_bool) == Some(true)),
                Toml::String(s) => (s.trim().to_string(), false),
                _ => return Err("depends on a task with arguments or variables of its own".into()),
            };
            if d.contains(char::is_whitespace) {
                return Err(format!("depends on a task with arguments or variables of its own ({d})"));
            }
            match tasks_called(&d, called) {
                Ok(l) => depends.extend(l),
                Err(_) if optional => {}
                Err(why) => return Err(why),
            }
        }
        let mut had = BTreeSet::new();
        depends.retain(|d| d != name && had.insert(d.clone()));

        for (k, v) in get("tools").and_then(Toml::as_table).into_iter().flatten() {
            match said.entry(short(k)) {
                Entry::Vacant(e) => {
                    e.insert(Said { name: k.clone(), value: v.clone(), file: t.file.clone(), of: what.clone() });
                    self.found.note(k, "listed for one task: in nami it's the whole project's");
                }
                Entry::Occupied(e) if e.get().value != *v => self.skip(&t.file, format!("{what} tools {k}"), "the project has it at another version, and a project has one"),
                Entry::Occupied(_) => {}
            }
        }

        let mut m = Mapping::new();
        if !steps.is_empty() {
            let run = shell::command(&before, &steps, scripts && steps.len() == 1 && before.is_empty());
            // (Text of several lines ends its last one: it's written between backticks.)
            m.insert("run".into(), if run.contains('\n') { run + "\n" } else { run }.into());
        } else if get("confirm").is_some() {
            return Err("asks (`confirm`) and only runs other tasks, which run first in nami".into());
        }
        if let Some(d) = get("description").and_then(Toml::as_str) {
            match self.render(d, For::Path) {
                Ok(d) => {
                    m.insert("description".into(), d.trim().into());
                }
                Err(why) => self.skip(&t.file, format!("{what} description"), why),
            }
        }
        if !steps.is_empty() {
            self.files_of(name, t, &dir, &mut m);
        }
        const SHOWN_ONLY: [&str; 12] = ["hide", "quiet", "silent", "raw", "interactive", "output", "tags", "raw_args", "run_windows", "redactions", "cache", "watch"];
        const READ: [&str; 18] = ["run", "file", "shell", "dir", "env", "depends", "tools", "description", "alias", "aliases", "sources", "outputs", "usage", "confirm", "vars", "extends", "arg", "args"];
        for (k, v) in t.table.iter().filter(|(k, _)| !SHOWN_ONLY.contains(&k.as_str()) && !READ.contains(&k.as_str())) {
            let why = match k.as_str() {
                "depends_post" => "tasks that run after it: nami runs tasks only before",
                "wait_for" => "waits for a task only if it's in the same run: `depends` always runs it",
                "timeout" => "a nami task has no limit on its time",
                "retry" => "a nami task isn't tried again",
                "skip_if" => "a command that says it can be skipped: nami skips a task by its `inputs` and `outputs`",
                "matrix" => "a run for each of several versions: a project has one version of a tool",
                "secrets" => "from mise's secrets source: `secret \"...\"` in `environment` is for every task",
                "daemons" => "services: `nami up` starts a project's",
                k if k.starts_with("deny_") || k.starts_with("allow_") => "a sandbox: a nami task has what your shell has",
                _ => "no nami equivalent",
            };
            let names = texts(v).filter(|l| l.len() <= 4).map(|l| format!(" {}", l.join(", "))).unwrap_or_default();
            self.skip(&t.file, format!("{what} {k}{names}"), why);
        }
        Ok((m, depends))
    }

    /// `sources` and `outputs` as `inputs` and `outputs`. Without every source it would be up to
    /// date when it isn't, so then it has none, and always runs.
    fn files_of(&mut self, name: &str, t: &Task, dir: &str, m: &mut Mapping) {
        let what = format!("[tasks] {name}");
        for (theirs, ours) in [("sources", "inputs"), ("outputs", "outputs")] {
            let Some(v) = t.table.get(theirs) else { continue };
            // (`{ auto = true }`: none in particular.)
            let Some(list) = texts(v) else { continue };
            let (mut out, mut wrong, mut without): (Vec<Value>, Option<String>, Vec<String>) = (Vec::new(), None, Vec::new());
            for p in list {
                if p.starts_with('!') {
                    without.extend(Some(p).filter(|p| p != "!@gitignore"));
                    continue;
                }
                let made = if p.starts_with(['@', '^']) { Err("a group of files, or another project's".to_string()) } else { self.render(&p, For::Path).and_then(|p| within(dir, &p).ok_or_else(|| "outside the project's folder".to_string())) };
                match made {
                    Ok(p) if out.iter().any(|o| *o == p.as_str()) => {}
                    Ok(p) => out.push(p.into()),
                    Err(why) => wrong = Some(format!("{p}: {why}")),
                }
            }
            if let Some(why) = wrong {
                self.skip(&t.file, format!("{what} {theirs}"), format!("{why}{}", if ours == "inputs" { ", so the task always runs" } else { "" }));
                continue;
            }
            if !without.is_empty() {
                let more = if ours == "inputs" { "`inputs` has no exclusions, so a change to those files runs the task too" } else { "`outputs` has no exclusions" };
                self.skip(&t.file, format!("{what} {theirs} {}", without.join(", ")), more);
            }
            if !out.is_empty() {
                m.insert(ours.into(), Value::Sequence(out));
            }
        }
    }

    /// `mise run build` in a command as `nami run build`; anything else of mise's is said.
    fn mises(&mut self, command: &str, called: &BTreeMap<String, String>, file: &str, what: &str) -> String {
        let command = &command.replace("$MISE_PROJECT_ROOT", "$NAMI_PROJECT").replace("$MISE_CONFIG_ROOT", "$NAMI_PROJECT").replace("${MISE_PROJECT_ROOT}", "${NAMI_PROJECT}").replace("${MISE_CONFIG_ROOT}", "${NAMI_PROJECT}");
        let (mut out, mut rest) = (String::new(), command.as_str());
        while let Some(at) = rest.find("mise ") {
            let word = at == 0 || rest[..at].ends_with([' ', '\t', '\n', '(', ';', '&', '|', '"', '\'', '`']);
            out += &rest[..at];
            let after = &rest[at + 5..];
            let task = ["run ", "r ", "tasks run "].iter().find_map(|p| after.strip_prefix(p)).filter(|_| word);
            let name = task.map(|t| t.trim_start()).map(|t| &t[..t.find(|c: char| c.is_whitespace() || ";&|)\"'`".contains(c)).unwrap_or(t.len())]);
            match (task, name.and_then(|n| called.get(n).map(|to| (n, to)))) {
                (Some(t), Some((n, to))) if !after.lines().next().is_some_and(|l| l.contains(":::")) => {
                    let left = &t.trim_start()[n.len()..];
                    // (nami's own options come before the task's name.)
                    let forced = left.strip_prefix(" --force").filter(|r| !r.starts_with(|c: char| c.is_alphanumeric() || c == '-'));
                    out += &format!("nami run {}{to}", if forced.is_some() { "--force " } else { "" });
                    rest = forced.unwrap_or(left);
                }
                _ if word && ["exec -- ", "x -- "].iter().any(|p| after.starts_with(p)) => rest = after.split_once("-- ").map_or("", |(_, r)| r),
                _ => {
                    if word && !rest[..at].ends_with("nami ") {
                        let line = after.lines().next().unwrap_or_default().split_whitespace().take(3).collect::<Vec<_>>().join(" ");
                        self.skip(file, what, format!("its command runs mise itself (`mise {line}`)"));
                    }
                    out += "mise ";
                    rest = after;
                }
            }
        }
        out + rest
    }
}

/// `v` as the task `name`: over one already read, or adding to it where it has no command.
fn put(all: &mut BTreeMap<String, Task>, name: &str, v: &Toml, file: &str) {
    let table = match v {
        Toml::Table(t) => t.clone(),
        v => Table::from_iter([("run".to_string(), v.clone())]),
    };
    let command = ["run", "file", "run_windows"].iter().any(|k| table.contains_key(*k));
    match all.get_mut(name) {
        Some(had) if !command => had.table.extend(table),
        _ => {
            all.insert(name.to_string(), Task { table, file: file.to_string(), script: None });
        }
    }
}

/// The tasks a name, another name of one, or `lint:*` means.
fn tasks_called(name: &str, called: &BTreeMap<String, String>) -> Res<Vec<String>> {
    if name.contains("{{") {
        return Err(format!("depends on a task by a template ({name})"));
    }
    if name.starts_with("//") || name.starts_with(['^', ':']) {
        return Err(format!("depends on a task of another project ({name})"));
    }
    if let Some(n) = called.get(name) {
        return Ok(vec![n.clone()]);
    }
    if name.contains('*') {
        // `lint:*` is one part more, `lint:**` any number.
        let glob = crate::globs::Glob::new(&name.replace(':', "/"));
        let found: Vec<String> = called.iter().filter(|(a, n)| a == n && glob.matches(&crate::globs::parts(&a.replace(':', "/")))).map(|(n, _)| n.clone()).collect();
        if !found.is_empty() {
            return Ok(found);
        }
    }
    Err(format!("depends on {name}, which isn't a task here"))
}

/// A path from `dir` as one from the project's folder, `..` taken out. None: outside it.
fn within(dir: &str, path: &str) -> Option<String> {
    if path.starts_with(['/', '~', '$']) {
        return None;
    }
    let mut out: Vec<&str> = Vec::new();
    for p in dir.split('/').chain(path.split('/')) {
        match p {
            "" | "." => {}
            ".." => {
                out.pop()?;
            }
            p => out.push(p),
        }
    }
    Some(if out.is_empty() { "**".to_string() } else { out.join("/") })
}

/// `#MISE description="..."`: what's after the word, in a comment of any of its kinds.
fn marked<'l>(line: &'l str, word: &str) -> Option<&'l str> {
    let l = line.trim_start();
    let l = ["#", "//", "--", "::"].iter().find_map(|c| l.strip_prefix(c))?.trim_start();
    let l = l.strip_prefix('[').map_or_else(|| l.strip_prefix(word), |l| l.strip_prefix(word).and_then(|l| l.strip_prefix(']')))?;
    l.starts_with(char::is_whitespace).then_some(l)
}

/// The settings in a script's `#MISE` lines.
fn headers(text: &str) -> Res<Table> {
    let toml: Vec<&str> = text.lines().filter_map(|l| marked(l, "MISE")).collect();
    let text = toml.join("\n");
    toml::from_str(&text).map_err(|e| e.message().to_string())
}
