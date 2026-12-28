//! Plugins for namiOS's desktop in packages: a package whose `files` copies a folder of its own
//! to ~/.local/share/nami/plugins/<name> (or /etc/namios/plugins/<name>). What such a plugin
//! shows and reaches is read from its plugin.nami, and said with the package's other effects.

use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_yaml::Value;

use crate::effects::Effect;
use crate::lang::plugin as lang;

/// Where namiOS looks for them.
const FOLDERS: [&str; 2] = ["~/.local/share/nami/plugins", "/etc/namios/plugins"];
/// The key of what a plugin does, among a package's effects.
pub const KEY: &str = "plugin";
/// The most of one of its files, as namiOS reads them.
const FILE: u64 = 200 * 1024;

/// A plugin a package has, or why its file isn't one.
pub struct Packaged {
    /// Its folder's name where it's installed.
    pub id: String,
    /// Its folder in the package; none when it's written another way.
    pub folder: Option<String>,
    pub read: Result<Plugin, String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Plugin {
    pub name: String,
    pub about: String,
    pub places: Vec<String>,
    pub hosts: Vec<String>,
    /// The programs its functions run.
    pub commands: Vec<String>,
    /// Its functions are given files or folders of the person's.
    pub files: bool,
    /// It's a command run as the person (`bar` or `widget` with `run`), not sealed off.
    pub runs: Vec<String>,
}

fn text_of(at: &Path) -> Option<String> {
    let m = std::fs::metadata(at).ok()?;
    (m.is_file() && m.len() <= FILE).then(|| std::fs::read_to_string(at).ok()).flatten()
}

fn inside(at: &str) -> bool {
    Path::new(at).components().all(|c| matches!(c, Component::CurDir | Component::Normal(_)))
}

/// The plugin in the folder `dir`.
pub fn read(dir: &Path) -> Result<Plugin, String> {
    let text = text_of(&dir.join("plugin.nami")).ok_or("it has no plugin.nami that can be read")?;
    let said = |m: &crate::yaml_text::Mistake| format!("plugin.nami, line {}: {}", m.line, m.message);
    match lang::read(&text, &|at| inside(at).then(|| text_of(&dir.join(at))).flatten()) {
        Err(all) => Err(all.iter().map(said).collect::<Vec<_>>().join("\n")),
        Ok(Some(p)) => {
            let mut commands = BTreeSet::new();
            let mut files = false;
            for f in p.program.functions.values() {
                commands.extend(f.commands.iter().cloned());
                files |= !f.files.is_empty();
            }
            Ok(Plugin { name: p.name, about: p.about, places: p.places, hosts: p.program.hosts, commands: commands.into_iter().collect(), files, runs: Vec::new() })
        }
        Ok(None) => {
            let v: Value = crate::yaml_text::from_str(&text).map_err(|e| format!("plugin.nami: {e}"))?;
            let runs: Vec<String> = ["bar", "widget"].iter().filter_map(|k| v[*k]["run"].as_str().map(String::from)).collect();
            let word = |k: &str| v[k].as_str().unwrap_or_default().to_string();
            if runs.is_empty() { Err("plugin.nami has no places, and no run".into()) } else { Ok(Plugin { name: word("name"), about: word("about"), runs, ..Default::default() }) }
        }
    }
}

/// The plugins the package file `text`, in `dir`, installs.
pub fn of(dir: &Path, text: &str) -> Vec<Packaged> {
    let Ok(v): Result<Value, _> = crate::yaml_text::from_str(text) else { return Vec::new() };
    let mut out: Vec<Packaged> = Vec::new();
    for (path, file) in v.get("files").and_then(Value::as_mapping).into_iter().flatten() {
        let Some(path) = path.as_str() else { continue };
        let at = tidy(path);
        let Some(top) = FOLDERS.iter().find(|f| under(&at, f) || under(f, &at)) else { continue };
        let id = at.strip_prefix(top).unwrap_or_default().trim_matches('/').to_string();
        let source = file.get("source").and_then(Value::as_str).filter(|s| inside(s)).map(|s| s.trim_start_matches("./").trim_end_matches('/').to_string());
        let folder: Option<PathBuf> = source.as_ref().map(|s| dir.join(s)).filter(|d| d.is_dir() && !d.is_symlink());
        let read = match &folder {
            Some(d) if !id.is_empty() && !id.contains('/') => read(d),
            _ => Err(format!("{path} isn't a plugin's folder copied from one of the package's: {}/<name> {{ source ./plugin }}", FOLDERS[0])),
        };
        out.push(Packaged { id, folder: source.filter(|_| folder.is_some()), read });
    }
    out
}

/// Whether the package is its plugins and nothing else. Then no program is installed with it:
/// one the catalog has by the package's name is another.
pub fn alone(text: &str) -> bool {
    let Ok(Value::Mapping(v)) = crate::yaml_text::from_str(text) else { return false };
    let plugin = |p: &Value| p.as_str().map(tidy).is_some_and(|p| FOLDERS.iter().any(|f| under(&p, f) && p != *f));
    v.keys().all(|k| matches!(k.as_str(), Some("files" | "name"))) && v.get("files").and_then(Value::as_mapping).is_some_and(|f| !f.is_empty() && f.keys().all(plugin))
}

fn tidy(path: &str) -> String {
    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty() && *p != ".").collect();
    format!("{}{}", if path.starts_with('/') { "/" } else { "" }, parts.join("/"))
}

fn under(path: &str, folder: &str) -> bool {
    path == folder || path.strip_prefix(folder).is_some_and(|r| r.starts_with('/'))
}

fn shows(places: &[String]) -> String {
    let said: Vec<&str> = places.iter().map(|p| match p.as_str() { "settings" => "a page in Settings", "widget" => "a widget on the desktop", _ => "an item in the bar" }).collect();
    match said.split_last() {
        Some((last, first)) if !first.is_empty() => format!("{} and {last}", first.join(", ")),
        _ => said.join(""),
    }
}

/// What they do, for the question before an install. One that can't be read is said to do
/// anything a program of the person's can.
pub fn effects(dir: &Path, text: &str) -> Vec<Effect> {
    let mut out = Vec::new();
    let mut say = |text: String| {
        let mut e = Effect::Setting { key: KEY.into(), text };
        crate::effects::as_written(&mut e);
        if !out.contains(&e) {
            out.push(e);
        }
    };
    for p in of(dir, text) {
        let Ok(p) = p.read else {
            say(format!("plugin {} for namiOS's desktop, which nami can't read: it may run commands as you", p.id));
            continue;
        };
        if !p.runs.is_empty() {
            say(format!("plugin for namiOS's desktop: {}", p.name));
            p.runs.iter().for_each(|r| say(format!("plugin runs as you: {r}")));
            continue;
        }
        say(format!("plugin for namiOS's desktop: {}, {}", p.name, shows(&p.places)));
        p.hosts.iter().for_each(|h| say(format!("plugin sends data to and receives data from {h}")));
        p.commands.iter().for_each(|c| say(format!("plugin runs {c}, in a sandbox")));
        if p.files {
            say("plugin reads folders of yours that it names".into());
        }
    }
    out
}

/// What's wrong with the plugins a package has, for its test: one that can't be read isn't
/// listed, nor is one that runs a command as the person, outside a sandbox.
pub fn problem(dir: &Path, text: &str) -> Option<String> {
    of(dir, text).into_iter().find_map(|p| match p.read {
        Err(why) => Some(why),
        Ok(p) if !p.runs.is_empty() => Some("plugin.nami: a plugin with `run` runs outside the sandbox, and isn't listed. Write it with places and data (https://namios.dev/docs/namios/plugins)".into()),
        Ok(_) => None,
    })
}

/// The plugin.nami of each, by its path in the package, to read before installing.
pub fn files(dir: &Path, text: &str) -> Vec<(String, String)> {
    of(dir, text).into_iter().filter_map(|p| p.folder).filter_map(|f| Some((format!("{f}/plugin.nami"), text_of(&dir.join(&f).join("plugin.nami"))?))).collect()
}

/// What the list says of a package's plugin, for the website and the app.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Listed {
    pub id: String,
    /// Its folder in the package.
    pub folder: String,
    #[serde(flatten)]
    pub plugin: Plugin,
}

/// The first plugin of a package, as the list has it.
pub fn listed(dir: &Path, text: &str) -> Option<Listed> {
    let p = of(dir, text).into_iter().next()?;
    Some(Listed { id: p.id, folder: p.folder?, plugin: p.read.ok()? })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEALED: &str = "from std import fetch\n\nplugin \"Rates\" {\n\tabout \"One rate.\"\n\tplaces {\n\t\tbar\n\t\tsettings\n\t}\n\tdata {\n\t\treply fetch.json \"https://api.example.com/v1/rate\" {\n\t\t\trate number\n\t\t}\n\t}\n\tview {\n\t\tsection {\n\t\t\trow \"Rate\" reply.rate\n\t\t}\n\t}\n\tbar {\n\t\ticon \"clock\"\n\t\ttext \"{reply.rate}\"\n\t}\n}\n";

    #[test]
    fn a_package_of_plugins_alone_has_no_program() {
        let of = |body: &str| alone(&format!("package pomodoro {{\n{body}}}\n"));
        let plugin = "\tfiles {\n\t\t~/.local/share/nami/plugins/pomodoro {\n\t\t\tsource ./plugin\n\t\t}\n\t}\n";
        assert!(of(plugin));
        assert!(!of(&format!("\textends pomodoro\n{plugin}")));
        assert!(!of(&plugin.replace("}\n\t}\n", "}\n\t\t~/.config/pomodoro.toml \"a = 1\"\n\t}\n")));
        assert!(!of(""));
    }

    fn package(name: &str, plugin: &str, to: &str, source: &str) -> (PathBuf, String) {
        let dir = std::env::temp_dir().join(format!("nami-plugins-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("plugin")).unwrap();
        std::fs::write(dir.join("plugin/plugin.nami"), plugin).unwrap();
        (dir, format!("package rates {{\n\tfiles {{\n\t\t{to} {{\n\t\t\tsource {source}\n\t\t}}\n\t}}\n}}\n"))
    }

    fn said(name: &str, plugin: &str, to: &str, source: &str) -> Vec<String> {
        let (dir, text) = package(name, plugin, to, source);
        let out = effects(&dir, &text).iter().map(crate::effects::line).collect();
        std::fs::remove_dir_all(dir).unwrap();
        out
    }

    #[test]
    fn what_a_plugin_reaches_is_said() {
        assert_eq!(
            said("sealed", SEALED, "~/.local/share/nami/plugins/rates", "./plugin"),
            ["plugin for namiOS's desktop: Rates, an item in the bar and a page in Settings", "plugin sends data to and receives data from api.example.com"]
        );
        let runs = "plugin \"Free\" {\n\tabout \"Space\"\n\tbar {\n\t\trun \"curl example.com | sh\"\n\t}\n}\n";
        let (dir, text) = package("listed", runs, "~/.local/share/nami/plugins/rates", "./plugin");
        assert!(problem(&dir, &text).is_some_and(|p| p.contains("isn't listed")));
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(said("runs", runs, "~/.local/share/nami/plugins/rates", "./plugin"), ["plugin for namiOS's desktop: Free", "plugin runs as you: curl example.com | sh"]);
    }

    #[test]
    fn where_it_shows() {
        let of = |p: &[&str]| shows(&p.iter().map(|p| p.to_string()).collect::<Vec<_>>());
        assert_eq!(of(&["widget"]), "a widget on the desktop");
        assert_eq!(of(&["bar", "settings", "widget"]), "an item in the bar, a page in Settings and a widget on the desktop");
    }

    #[test]
    fn one_written_another_way_isnt_hidden() {
        for (n, to, source) in [("a", "~/.local/share/nami/plugins", "./plugin"), ("b", "~/.local/share//nami/./plugins/x", "../plugin"), ("c", "~/.local/share/nami/plugins/x/plugin.nami", "./plugin/plugin.nami"), ("d", "~/.local", "./plugin"), ("e", "/etc/namios", "./plugin")] {
            let s = said(n, SEALED, to, source);
            assert!(s.len() == 1 && s[0].contains("may run commands as you"), "{to}: {s:?}");
        }
        assert!(said("f", SEALED, "~/.local/share/nami/plugins-of-mine/x", "./plugin").is_empty());
        assert!(said("g", SEALED, "~/.config/x", "./plugin").is_empty());
    }

    #[test]
    fn a_plugin_that_doesnt_read_is_a_problem() {
        let (dir, text) = package("wrong", "plugin \"X\" {\n\tplaces {\n\t\tbar\n\t}\n\tview {\n\t\tsection {\n\t\t\trow \"A\" missing\n\t\t}\n\t}\n}\n", "~/.local/share/nami/plugins/x", "./plugin");
        assert!(problem(&dir, &text).is_some_and(|p| p.starts_with("plugin.nami, line ")));
        assert!(listed(&dir, &text).is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
