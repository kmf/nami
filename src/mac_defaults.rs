//! macOS user preferences. The generation carries the desired values. Only
//! local private state remembers what to restore when we let go of a key.

use crate::settings::Settings;
use anyhow::{Result, ensure};
use serde_yaml::Value;

use std::collections::{BTreeMap, BTreeSet};

type Domains<T> = BTreeMap<String, BTreeMap<String, T>>;

fn keys<T>(domains: &Domains<T>) -> impl Iterator<Item = (String, String)> + '_ {
    domains.iter().flat_map(|(domain, entries)| entries.keys().map(move |key| (domain.clone(), key.clone())))
}

/// Generation diffs list names only. A preview also sees changes made outside nami.
pub fn diff(before: &Settings, after: &Settings) -> Vec<String> {
    let mut lines = Vec::new();
    for (domain, key) in keys(before).chain(keys(after)).collect::<BTreeSet<_>>() {
        let old = before.get(&domain).and_then(|m| m.get(&key));
        let new = after.get(&domain).and_then(|m| m.get(&key));
        let mark = match (old, new) {
            (None, Some(_)) => "+",
            (Some(_), None) => "−",
            (Some(a), Some(b)) if a != b => "~",
            _ => continue,
        };
        lines.push(format!("{mark} {domain} {key}"));
    }
    lines
}

pub fn gnome(domain: &str) -> bool {
    domain.starts_with("org.gnome.")
}

/// Check the file before package expansion. A package can add keys even to a
/// domain the user also configured. GNOME schemas stay Linux-only.
pub fn explicit(file: &Value, domain: &str, key: &str) -> bool {
    !gnome(domain) && file["settings"][domain].get(key).is_some()
}

pub fn check(domain: &str, key: &str, value: &Value) -> Result<()> {
    ensure!(
        domain.starts_with(|c: char| c.is_ascii_alphanumeric())
            && domain.bytes().all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c)),
        "settings: expected an application identifier or NSGlobalDomain, got {domain:?}"
    );
    ensure!(!key.is_empty() && !key.contains(char::is_control), "settings.{domain}: invalid key {key:?}");
    ensure!(
        matches!(value, Value::Bool(_) | Value::String(_))
            || value.is_i64()
            || (value.is_f64() && value.as_f64().is_some_and(f64::is_finite)),
        "settings.{domain}.{key}: expected text, true/false, a signed integer or a finite decimal"
    );
    Ok(())
}

#[cfg(any(test, target_os = "macos"))]
#[derive(serde::Serialize, serde::Deserialize)]
struct Saved {
    original: Option<Value>,
    applied: Value,
}

/// No step means nothing to do. A step with no target clears an override.
#[cfg(any(test, target_os = "macos"))]
fn step(wanted: Option<&Value>, saved: Option<&Saved>, live: Option<&Value>) -> Option<(&'static str, Option<Value>)> {
    match (wanted, saved) {
        (Some(v), Some(s)) if s.applied == *v && live == wanted => None,
        (Some(v), _) if live == wanted => Some(("manage", Some(v.clone()))),
        (Some(v), _) => Some(("set", Some(v.clone()))),
        (None, Some(s)) if live == Some(&s.applied) => Some(("restore", s.original.clone())),
        (None, Some(_)) => Some(("stop managing", live.cloned())),
        (None, None) => None,
    }
}

#[cfg(target_os = "macos")]
pub use mac::reconcile;

#[cfg(target_os = "macos")]
mod mac {
    use super::*;
    use anyhow::{Context, bail};
    use objc2_core_foundation::*;
    use std::fs;
    use std::path::Path;

    type State = Domains<Saved>;

    fn read(value: &CFType) -> Result<Value> {
        if let Some(b) = value.downcast_ref::<CFBoolean>() {
            return Ok(b.as_bool().into());
        }
        if let Some(s) = value.downcast_ref::<CFString>() {
            return Ok(s.to_string().into());
        }
        if let Some(n) = value.downcast_ref::<CFNumber>() {
            if n.is_float_type() {
                if let Some(f) = n.as_f64().filter(|v| v.is_finite()) {
                    return Ok(f.into());
                }
            } else if let Some(i) = n.as_i64() {
                return Ok(i.into());
            }
        }
        bail!("existing value cannot be saved as a scalar")
    }

    fn scalar(v: &Value) -> Result<CFRetained<CFType>> {
        Ok(match v {
            Value::String(s) => CFString::from_str(s).into(),
            Value::Bool(b) => CFBoolean::new(*b).into(),
            Value::Number(n) if n.is_i64() => CFNumber::new_i64(n.as_i64().unwrap()).into(),
            Value::Number(n) if n.is_f64() => CFNumber::new_f64(n.as_f64().unwrap()).into(),
            _ => bail!("invalid preference value"),
        })
    }

    fn save(path: &Path, state: &State) -> Result<()> {
        fs::create_dir_all(path.parent().unwrap())?;
        crate::store::write_atomic_mode(path, &serde_json::to_vec(state)?, 0o600)
    }

    /// Preview and apply use the same live read, including on an unchanged generation.
    pub fn reconcile(home: &Path, wanted: &Settings, apply: bool) -> Result<Vec<String>> {
        let path = home.join(".local/state/nami/defaults.json");
        let mut state: State = match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).with_context(|| path.display().to_string())?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => State::new(),
            Err(e) => return Err(e.into()),
        };
        let mut steps = Vec::new();
        // These are immutable framework constants. Read the exact scope we write,
        // so an inherited global default is never saved as an app override.
        let (user, host) = unsafe { (kCFPreferencesCurrentUser, kCFPreferencesAnyHost) };
        for (domain, key) in keys(wanted).chain(keys(&state)).collect::<BTreeSet<_>>() {
            let id = CFString::from_str(&domain);
            let app = if domain == "NSGlobalDomain" { unsafe { kCFPreferencesAnyApplication } } else { &id };
            let name = CFString::from_str(&key);
            let label = format!("{domain} {key}");
            if CFPreferencesAppValueIsForced(&name, app) {
                crate::say!("settings: {label} is managed, skipping");
                continue;
            }
            let current = || CFPreferencesCopyValue(&name, app, user, host).as_deref().map(read).transpose();
            let old = state.get(&domain).and_then(|m| m.get(&key));
            let desired = wanted.get(&domain).and_then(|m| m.get(&key));
            let live = match current() {
                Ok(v) => v,
                Err(e) if desired.is_some() => bail!("settings: {label}: {e}"),
                // A non-scalar now belongs to the app. Leave it alone.
                Err(_) => None,
            };
            if let Some(v) = desired {
                check(&domain, &key, v)?;
            }
            let Some((verb, target)) = step(desired, old, live.as_ref()) else { continue };
            steps.push(format!("{verb} {label}"));
            if !apply {
                continue;
            }
            if let Some(value) = desired
                && old.is_none_or(|s| s.applied != *value)
            {
                // Persist the original before the first write, even on a partial apply.
                let original = old.map_or_else(|| live.clone(), |s| s.original.clone());
                let saved = Saved { original, applied: value.clone() };
                state.entry(domain.clone()).or_default().insert(key.clone(), saved);
                save(&path, &state)?;
            }
            if live != target {
                let value = target.as_ref().map(scalar).transpose()?;
                // Only CFString, CFNumber, CFBoolean or NULL (remove this key).
                unsafe { CFPreferencesSetValue(&name, value.as_deref(), app, user, host) };
                ensure!(
                    CFPreferencesSynchronize(app, user, host) && current()? == target,
                    "settings: could not save {label}"
                );
            }
            if desired.is_none() {
                let entries = state.get_mut(&domain).unwrap();
                entries.remove(&key);
                if entries.is_empty() {
                    state.remove(&domain);
                }
                save(&path, &state)?;
            }
        }
        Ok(steps)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{self, SYSTEM_FILE, USER_FILE};
    use std::path::Path;

    #[test]
    fn mac_defaults_in_user_files() {
        let text = config::OPTIONS.iter().find(|o| o.key == "settings").unwrap().example;
        crate::lang::Facts::of("macos-arm").unwrap().within(|| {
            let settings = config::load_text(text, USER_FILE, Path::new(".")).unwrap().settings.unwrap();
            let dock = &settings["com.apple.dock"];
            assert_eq!(dock["autohide"], true);
            assert!(dock["autohide-delay"].is_f64());
            assert_eq!(dock["orientation"], "left");
            assert_eq!(settings["NSGlobalDomain"]["KeyRepeat"], 2);
            assert!(!settings.contains_key("org.gnome.desktop.interface"));
            let system = text.replace("user ada", "system laptop");
            let system = config::load_text(&system, SYSTEM_FILE, Path::new(".")).unwrap();
            assert!(system.settings.is_none());
            assert!(system.os.is_some());
            let bad = text.replace("autohide true", "autohide {\n\t\t\t\t\twidth 1\n\t\t\t\t}");
            assert!(
                config::check(&bad, USER_FILE, Path::new("."), None)
                    .iter()
                    .any(|d| d.message.contains("settings.com.apple.dock.autohide"))
            );
        });
        crate::lang::Facts::of("linux-x86").unwrap().within(|| {
            let settings = config::load_text(text, USER_FILE, Path::new(".")).unwrap().settings.unwrap();
            assert_eq!(settings["org.gnome.desktop.interface"]["clock-format"], "24h");
            assert!(!settings.contains_key("com.apple.dock"));
        });
        assert!(check("/tmp/file", "a", &true.into()).is_err());
        assert!(check("domain", "a", &Value::Null).is_err());
    }

    #[test]
    fn mac_defaults_restore_only_our_own_changes() {
        let original = Value::from("42");
        let applied = Value::from(42);
        let other = Value::from(7);
        let mut saved = Saved { original: Some(original.clone()), applied: applied.clone() };
        assert_eq!(step(Some(&applied), None, Some(&applied)), Some(("manage", Some(applied.clone()))));
        assert_eq!(step(Some(&applied), Some(&saved), Some(&applied)), None);
        assert_eq!(step(Some(&applied), Some(&saved), Some(&other)), Some(("set", Some(applied.clone()))));
        assert_eq!(step(None, Some(&saved), Some(&applied)), Some(("restore", Some(original))));
        assert_eq!(step(None, Some(&saved), Some(&other)), Some(("stop managing", Some(other))));
        saved.original = None;
        assert_eq!(step(None, Some(&saved), Some(&applied)), Some(("restore", None)));
    }

    #[test]
    fn mac_defaults_affect_plans() {
        let empty = crate::plan::Plan::default().seal();
        let mut plan = empty.clone();
        plan.settings.push("set com.apple.dock autohide".into());
        let plan = plan.seal();
        assert!(plan.changes);
        let before = serde_yaml::from_str("app: {a: 1, b: true, c: kept}").unwrap();
        let after = serde_yaml::from_str("app: {b: false, c: kept, d: 2}").unwrap();
        assert_eq!(diff(&before, &after), ["− app a", "~ app b", "+ app d"]);
        assert_ne!(plan.hash, empty.hash);
        assert!(crate::plan::human(&plan).contains(&"Settings".to_string()));
        let changes = crate::profile::Diff { settings: diff(&before, &after), ..Default::default() };
        assert_eq!(changes.lines(&[]), ["Settings", "  − app a", "  ~ app b", "  + app d"]);
    }

    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "writes only a fresh disposable macOS preference domain"]
    fn mac_defaults_round_trip() {
        use std::{fs, os::unix::fs::PermissionsExt, process::Command};
        let unique = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let domain = format!("dev.namios.test.p{}x{unique}", std::process::id());
        let home = std::env::temp_dir().join(&domain);
        fs::create_dir(&home).unwrap();
        struct Clean<'a>(&'a str, &'a Path);
        impl Drop for Clean<'_> {
            fn drop(&mut self) {
                let _ = Command::new("/usr/bin/defaults").args(["delete", self.0]).output();
                let _ = fs::remove_dir_all(self.1);
            }
        }
        let _cleanup = Clean(&domain, &home);
        let defaults = |verb: &str, args: &[&str]| {
            let out = Command::new("/usr/bin/defaults").args([verb, &domain]).args(args).output().unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8(out.stdout).unwrap().trim().to_owned()
        };
        defaults("write", &["size", "-string", "42"]);
        defaults("write", &["other", "-int", "7"]);
        let text = format!(
            "user ada {{\n\tsettings {{\n\t\t{domain} {{\n\t\t\thidden true\n\t\t\tsize 42\n\t\t\tdelay 0.25\n\t\t\tlabel \"hello world\"\n\t\t}}\n\t}}\n}}\n"
        );
        let mut wanted = config::load_text(&text, USER_FILE, &home).unwrap().settings.unwrap();
        let state = home.join(".local/state/nami/defaults.json");
        let preview = reconcile(&home, &wanted, false).unwrap();
        assert_eq!(preview.len(), 4);
        assert!(!state.exists());
        assert_eq!(defaults("read-type", &["size"]), "Type is string");
        assert_eq!(reconcile(&home, &wanted, true).unwrap(), preview);
        assert_eq!(fs::metadata(&state).unwrap().permissions().mode() & 0o777, 0o600);
        for (k, kind) in [("hidden", "boolean"), ("size", "integer"), ("delay", "float"), ("label", "string")] {
            assert_eq!(defaults("read-type", &[k]), format!("Type is {kind}"));
        }
        assert_eq!(defaults("read", &["label"]), "hello world");
        assert!(reconcile(&home, &wanted, true).unwrap().is_empty());
        defaults("write", &["size", "-int", "1"]);
        assert_eq!(reconcile(&home, &wanted, false).unwrap().len(), 1);
        assert_eq!(reconcile(&home, &wanted, true).unwrap().len(), 1);
        assert_eq!(defaults("read", &["size"]), "42");
        let previous = wanted.clone();
        wanted.get_mut(&domain).unwrap().insert("size".into(), 60.into());
        reconcile(&home, &wanted, true).unwrap();
        assert_eq!(defaults("read", &["size"]), "60");
        reconcile(&home, &previous, true).unwrap();
        assert_eq!(defaults("read", &["size"]), "42");
        defaults("write", &["label", "-string", "external"]);
        reconcile(&home, &Settings::new(), true).unwrap();
        assert_eq!(defaults("read-type", &["size"]), "Type is string");
        assert_eq!(defaults("read", &["size"]), "42");
        assert_eq!(defaults("read", &["label"]), "external");
        assert_eq!(defaults("read", &["other"]), "7");
        let remaining = defaults("read", &[]);
        assert!(!remaining.contains("hidden") && !remaining.contains("delay"));
        assert!(reconcile(&home, &Settings::new(), false).unwrap().is_empty());
        defaults("write", &["size", "-array", "a", "b"]);
        assert!(reconcile(&home, &wanted, false).is_err());
        assert_eq!(defaults("read-type", &["size"]), "Type is array");
        fs::write(&state, b"{").unwrap();
        assert!(reconcile(&home, &wanted, true).is_err());
        assert_eq!(fs::read(&state).unwrap(), b"{");
        println!("{domain} passed preview, apply, repeat, repair, rollback and removal");
    }
}
