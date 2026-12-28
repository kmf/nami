//! nix-darwin: a Mac's apps from Homebrew and the App Store as `cask`, `formula` and `appstore`
//! packages, its launchd jobs as services. The rest is macOS's own settings, which are listed.

use std::collections::BTreeMap;

use super::{valid_env_name, Custom, Kind, Reader, Tier};
use crate::nix::expr::{Thunk, Val};

/// Homebrew's own taps: what's in them goes by its name alone.
fn brew_name(name: &str) -> &str {
    name.strip_prefix("homebrew/").and_then(|r| r.split_once('/')).map_or(name, |(_, n)| n)
}

impl Reader {
    pub(super) fn darwin(&mut self, m: &BTreeMap<String, Thunk>, depth: usize) {
        let yours = self.want == Some(Tier::User);
        for (k, t) in m {
            let v = self.force(t);
            if matches!(v, Val::Null) {
                continue;
            }
            match k.as_str() {
                "imports" => self.imports(&v, Kind::Darwin, depth),
                "homebrew" => self.homebrew(&v),
                "launchd" => self.launchd(&v),
                "users" => self.darwin_users(&v),
                _ if yours => {}
                "environment" => {
                    for (k, t) in self.attrs(&v) {
                        let ev = self.force(&t);
                        match k.as_str() {
                            "systemPackages" => {
                                for item in self.ev.list(&ev) {
                                    self.package(item, "environment.systemPackages", false);
                                }
                            }
                            "etc" => self.etc(&ev),
                            "variables" => {
                                let names: Vec<String> = self.attrs(&ev).into_iter().map(|(n, _)| n).collect();
                                self.found.skip("environment.variables", format!("{}: on a Mac, variables are each person's: `environment` in user.nami", names.join(", ")));
                            }
                            "shellAliases" => self.aliases(&ev, "environment.shellAliases"),
                            // /etc/shells: nami adds the login shell it's asked for.
                            "shells" => {}
                            _ => self.found.skip(format!("environment.{k}"), "nix-darwin system configuration: no nami equivalent"),
                        }
                    }
                }
                "fonts" => {
                    for item in self.ev.select(&v, "packages").map(|p| self.ev.list(&p)).unwrap_or_default() {
                        self.package(item, "fonts.packages", false);
                    }
                }
                "programs" => {
                    for (name, t) in self.attrs(&v) {
                        let p = self.force(&t);
                        self.program(&name, &p, Kind::Darwin);
                    }
                }
                "services" => {
                    for (name, t) in self.attrs(&v) {
                        let s = self.force(&t);
                        if matches!(self.ev.select(&s, "enable"), Some(Val::Bool(true))) {
                            self.found.skip(format!("services.{name}"), format!("a nix-darwin module: it writes the launchd job from its settings. As a service in system.nami: `{name} {{ run \"...\" }}`"));
                        }
                    }
                }
                "networking" => {
                    if let Some(h) = self.ev.select(&v, "hostName").and_then(|h| h.str().map(String::from)) {
                        self.found.skip("networking.hostName", format!("the Mac's own setting: `sudo scutil --set HostName {h}`"));
                    }
                    let rest: Vec<String> = self.attrs(&v).into_iter().map(|(k, _)| k).filter(|k| k != "hostName").collect();
                    if !rest.is_empty() {
                        self.found.skip("networking", format!("{}: in System Settings", rest.join(", ")));
                    }
                }
                "time" => {
                    if let Some(tz) = self.ev.select(&v, "timeZone").and_then(|h| h.str().map(String::from)) {
                        self.found.skip("time.timeZone", format!("the Mac's own setting: `sudo systemsetup -settimezone {tz}`"));
                    }
                }
                "system" => self.mac_settings(&v),
                "security" => self.found.skip("security", format!("{}: macOS's own (Touch ID for sudo is a line in /etc/pam.d/sudo_local: `auth sufficient pam_tid.so`)", self.leaves(&v).join(", "))),
                "nixpkgs" => self.nixpkgs(&v),
                "nix" | "ids" | "documentation" => {}
                _ => self.found.skip(k, "nix-darwin system configuration: no nami equivalent"),
            }
        }
    }

    /// The options set below `v`, by path.
    fn leaves(&self, v: &Val) -> Vec<String> {
        fn walk(r: &Reader, v: &Val, at: &str, depth: usize, out: &mut Vec<String>) {
            for (k, t) in r.attrs(v) {
                let path = if at.is_empty() { k } else { format!("{at}.{k}") };
                match r.force(&t) {
                    x @ Val::Attrs(_) if depth < 3 => walk(r, &x, &path, depth + 1, out),
                    Val::Null => {}
                    _ => out.push(path),
                }
            }
        }
        let mut out = Vec::new();
        walk(self, v, "", 0, &mut out);
        out
    }

    /// `system.defaults` and the like: each with the command that sets it.
    fn mac_settings(&mut self, v: &Val) {
        for (k, t) in self.attrs(v) {
            let sv = self.force(&t);
            match k.as_str() {
                "stateVersion" | "primaryUser" | "configurationRevision" | "checks" | "darwinRevision" | "darwinVersionSuffix" | "darwinLabel" => {}
                "defaults" => {
                    for (domain, t) in self.attrs(&sv) {
                        let settings = self.force(&t);
                        if domain.starts_with("Custom") {
                            for (d, t) in self.attrs(&settings) {
                                let s = self.force(&t);
                                self.defaults(&format!("system.defaults.{domain}.\"{d}\""), &d, &s);
                            }
                            continue;
                        }
                        let id = match domain.as_str() {
                            "NSGlobalDomain" | ".GlobalPreferences" => "-g".to_string(),
                            "trackpad" => "com.apple.AppleMultitouchTrackpad".into(),
                            "menuExtraClock" => "com.apple.menuextra.clock".into(),
                            "ActivityMonitor" | "LaunchServices" | "WindowManager" => format!("com.apple.{domain}"),
                            d if !d.contains('.') && d.chars().all(|c| c.is_ascii_lowercase()) => format!("com.apple.{d}"),
                            d => d.to_string(),
                        };
                        self.defaults(&format!("system.defaults.{domain}"), &id, &settings);
                    }
                }
                _ => self.found.skip(format!("system.{k}"), format!("{}: macOS's own settings", self.leaves(&sv).join(", "))),
            }
        }
    }

    fn defaults(&mut self, what: &str, domain: &str, v: &Val) {
        let mut set = Vec::new();
        for (k, t) in self.attrs(v) {
            let value = match self.force(&t) {
                Val::Bool(b) => format!("-bool {b}"),
                Val::Int(n) => format!("-int {n}"),
                Val::Float(f) => format!("-float {f}"),
                Val::Str(s, true) => format!("-string '{}'", s.replace('\'', r"'\''")),
                Val::Null => continue,
                _ => "...".into(),
            };
            set.push(format!("`defaults write {domain} {k} {value}`"));
        }
        if !set.is_empty() {
            self.found.skip(what, format!("macOS preferences go in `settings` in your user.nami, by domain (-g is NSGlobalDomain). The commands that set them: {}", set.join(", ")));
        }
    }

    fn homebrew(&mut self, v: &Val) {
        if !matches!(self.ev.select(v, "enable"), Some(Val::Bool(true))) {
            return;
        }
        let yours = self.want == Some(Tier::User);
        for (k, t) in self.attrs(v) {
            let hv = self.force(&t);
            match k.as_str() {
                "masApps" => {
                    let apps = self.attrs(&hv);
                    if !yours && !apps.is_empty() {
                        let names: Vec<String> = apps.into_iter().map(|(n, _)| n).collect();
                        self.found.skip("homebrew.masApps", format!("{}: App Store apps are each person's: `nami import` with `--to user` puts them in user.nami", names.join(", ")));
                        continue;
                    }
                    for (name, t) in apps {
                        match self.force(&t) {
                            Val::Int(id) => {
                                self.found.package(&format!("appstore:{id}"), &format!("homebrew.masApps: {name}"));
                                self.found.warn(format!("appstore {id} is {name}"));
                            }
                            _ => self.found.skip(format!("homebrew.masApps.{name}"), "its id isn't a number"),
                        }
                    }
                }
                _ if yours => {}
                "casks" => self.brews("casks", "cask", &hv),
                "brews" => self.brews("brews", "formula", &hv),
                // A tap's packages are named by it: `ada/tools/hello`.
                "taps" => {
                    let taps = self.brew_list(&hv).into_iter().map(|(n, _)| n).filter(|n| !n.starts_with("homebrew/")).collect::<Vec<_>>();
                    if !taps.is_empty() {
                        self.found.warn(format!("homebrew.taps ({}): nami reads a tap's package by its whole name, `<owner>/<tap>/<name>`; one listed by its name alone is taken from Homebrew's own", taps.join(", ")));
                    }
                }
                "whalebrews" | "vscode" | "extraConfig" => {
                    let empty = matches!(&hv, Val::List(l) if l.is_empty()) || matches!(&hv, Val::Str(s, _) if s.is_empty());
                    if !empty {
                        self.found.skip(format!("homebrew.{k}"), "Homebrew's own: no nami equivalent");
                    }
                }
                // How brew runs; nami installs without it.
                _ => {}
            }
        }
    }

    /// Each entry's name, with what else is said of it.
    fn brew_list(&self, v: &Val) -> Vec<(String, Vec<String>)> {
        self.ev
            .list(v)
            .iter()
            .filter_map(|item| match item {
                Val::Str(s, _) => Some((s.clone(), Vec::new())),
                Val::Attrs(_) => {
                    let name = self.ev.select(item, "name")?.str()?.to_string();
                    let more = self.attrs(item).into_iter().filter(|(k, t)| k != "name" && !matches!(self.force(t), Val::Null | Val::Bool(false))).map(|(k, _)| k).collect();
                    Some((name, more))
                }
                _ => None,
            })
            .collect()
    }

    fn brews(&mut self, option: &str, source: &str, v: &Val) {
        for (name, more) in self.brew_list(v) {
            let entry = format!("{source}:{}", brew_name(&name));
            let problem = if source == "cask" { crate::casks::check_entry(&entry) } else { crate::formulae::check_entry(&entry) };
            if let Some((crate::config::Severity::Error, why, _)) = problem {
                self.found.skip(format!("homebrew.{option}: {name}"), why);
                continue;
            }
            self.found.package(&entry, &format!("homebrew.{option}"));
            // (nami updates every cask, a greedy one too, and links a formula always.)
            let more: Vec<&str> = more.iter().map(String::as_str).filter(|k| !["greedy", "link"].contains(k)).collect();
            if !more.is_empty() {
                self.found.skip(format!("homebrew.{option}: {name}"), format!("{} (the package itself is converted)", more.join(", ")));
            }
        }
    }

    fn darwin_users(&mut self, v: &Val) {
        let users = self.ev.select(v, "users").map(|u| self.attrs(&u)).unwrap_or_default();
        let n = users.len();
        for (user, t) in users {
            let u = self.force(&t);
            if self.want == Some(Tier::User) && !self.is_me(&user, n) {
                continue;
            }
            self.login_shell(&user, &u, false);
            let Some(pkgs) = self.ev.select(&u, "packages") else { continue };
            if self.want == Some(Tier::User) {
                for item in self.ev.list(&pkgs) {
                    self.package(item, &format!("users.users.{user}.packages"), false);
                }
            } else if !self.ev.list(&pkgs).is_empty() {
                self.found.skip(format!("users.users.{user}.packages"), format!("{user}'s own apps: `nami import` with `--to user` puts them in their user.nami"));
            }
        }
    }

    /// `launchd.daemons` and `launchd.agents` run for the computer, `launchd.user.agents` for a
    /// person; home-manager's `launchd.agents` have launchd's keys under `config`.
    fn launchd(&mut self, v: &Val) {
        let yours = self.want == Some(Tier::User);
        let get = |r: &Self, v: &Val, k: &str| r.ev.select(v, k).map(|x| r.attrs(&x)).unwrap_or_default();
        if yours {
            let user = self.ev.select(v, "user").map(|u| get(self, &u, "agents")).unwrap_or_default();
            for (name, t) in user {
                let j = self.force(&t);
                self.launchd_job(&format!("launchd.user.agents.{name}"), &name, &j, "serviceConfig", true);
            }
            return;
        }
        for (name, t) in get(self, v, "daemons") {
            let j = self.force(&t);
            self.launchd_job(&format!("launchd.daemons.{name}"), &name, &j, "serviceConfig", false);
        }
        for (name, _) in get(self, v, "agents") {
            self.found.skip(format!("launchd.agents.{name}"), "a job in every person's session: put it in `services` in each person's user.nami");
        }
        for (name, _) in self.ev.select(v, "user").map(|u| get(self, &u, "agents")).unwrap_or_default() {
            self.found.skip(format!("launchd.user.agents.{name}"), "a person's: `nami import` with `--to user` puts it in user.nami");
        }
    }

    pub(super) fn hm_launchd(&mut self, v: &Val) {
        for (name, t) in self.ev.select(v, "agents").map(|a| self.attrs(&a)).unwrap_or_default() {
            let j = self.force(&t);
            if !matches!(self.ev.select(&j, "enable"), Some(Val::Bool(false))) {
                self.launchd_job(&format!("launchd.agents.{name}"), &name, &j, "config", true);
            }
        }
    }

    fn launchd_job(&mut self, what: &str, name: &str, job: &Val, keys: &str, yours: bool) {
        let mut c = Custom::default();
        let word = |s: &String| if s.chars().all(|c| c.is_ascii_alphanumeric() || "-_./:=,@+".contains(c)) && !s.is_empty() { s.clone() } else { format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"").replace('$', "$$")) };
        let (mut program, mut args, mut script) = (None, Vec::new(), None);
        for (k, t) in self.attrs(job) {
            let v = self.force(&t);
            match (k.as_str(), &v) {
                (_, Val::Null) | ("enable", _) => {}
                ("command", Val::Str(s, true)) | ("script", Val::Str(s, true)) => script = Some(s.clone()),
                ("environment", _) => self.job_env(&mut c, &v),
                // Its programs are found by name, in nami's profile.
                ("path", _) => {}
                (k, _) if k == keys => {
                    for (k, t) in self.attrs(&v) {
                        let v = self.force(&t);
                        match (k.as_str(), &v) {
                            (_, Val::Null) | ("Label", _) => {}
                            ("Program", Val::Str(s, true)) => program = Some(s.clone()),
                            ("ProgramArguments", _) => match self.strs(&v) {
                                Some(a) => args = a,
                                None => c.other.push("ProgramArguments (refers to values only Nix knows)".into()),
                            },
                            // nami's services start when they're loaded.
                            ("RunAtLoad", Val::Bool(true)) | ("KeepAlive" | "RunAtLoad", Val::Bool(false)) => {}
                            ("KeepAlive", Val::Bool(true)) => c.restart = Some("always".into()),
                            ("EnvironmentVariables", _) => self.job_env(&mut c, &v),
                            ("UserName", Val::Str(u, true)) if !yours => c.user = Some(u.clone()),
                            ("WorkingDirectory", Val::Str(d, true)) if d.starts_with('/') => c.dir = Some(d.clone()),
                            ("StartCalendarInterval", _) => match self.calendar(&v) {
                                Some(at) => c.at = Some(at),
                                None => c.other.push("StartCalendarInterval (more than one time of the day or week)".into()),
                            },
                            // nami keeps each service's log itself.
                            ("StandardOutPath" | "StandardErrorPath", _) => {}
                            _ => c.other.push(k),
                        }
                    }
                }
                _ => c.other.push(k),
            }
        }
        match (script, args.as_slice()) {
            (Some(s), _) => c.script = Some(s),
            (None, [sh, flag, body]) if program.is_none() && sh.rsplit('/').next().is_some_and(|s| s == "sh" || s == "bash") && flag == "-c" => c.script = Some(body.clone()),
            (None, []) => c.run = program.as_ref().map(&word),
            (None, a) => {
                let first = program.as_ref().unwrap_or(&a[0]);
                c.run = Some(std::iter::once(first).chain(&a[1..]).map(&word).collect::<Vec<_>>().join(" "));
            }
        }
        if c.run.is_none() && c.script.is_none() && c.other.is_empty() {
            return self.found.skip(what, "no command of its own: it changes a job another module makes");
        }
        match c.value() {
            Ok(value) => self.add_service(name, value, what, yours),
            Err(why) => self.found.skip(what, why),
        }
    }

    fn job_env(&self, c: &mut Custom, v: &Val) {
        for (n, t) in self.attrs(v) {
            match self.force(&t) {
                Val::Str(s, true) if valid_env_name(&n) => {
                    // The PATH nix-darwin makes; a service of nami's has the profile's programs.
                    if n != "PATH" {
                        c.env.insert(n, s);
                    }
                }
                Val::Null => {}
                _ => c.other.push(format!("{n} (refers to values only Nix knows)")),
            }
        }
    }

    /// launchd's calendar as systemd's: one time, of the day, week or month.
    fn calendar(&self, v: &Val) -> Option<String> {
        let one = match v {
            Val::List(_) => match self.ev.list(v).as_slice() {
                [one] => one.clone(),
                _ => return None,
            },
            v => v.clone(),
        };
        let get = |k: &str| match self.ev.select(&one, k) {
            Some(Val::Int(n)) => Some(Some(n)),
            Some(Val::Null) | None => Some(None),
            _ => None,
        };
        let (minute, hour, day, week, month) = (get("Minute")?, get("Hour")?, get("Day")?, get("Weekday")?, get("Month")?);
        let time = match (hour, minute) {
            (Some(h), m) if m.is_some() => format!("{h:02}:{:02}", m?),
            (None, Some(m)) if day.is_none() && week.is_none() && month.is_none() => return Some(format!("*-*-* *:{m:02}")),
            // Without a minute launchd runs every minute of the hour.
            _ => return None,
        };
        let days = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
        let week = match week {
            Some(w) => format!("{} ", days.get(usize::try_from(w).ok()?)?),
            None => String::new(),
        };
        let part = |n: Option<i64>| n.map_or("*".to_string(), |n| format!("{n:02}"));
        Some(if week.is_empty() { format!("*-{}-{} {time}", part(month), part(day)) } else if day.is_none() && month.is_none() { format!("{week}{time}") } else { return None })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(want: Tier, json: serde_json::Value, kind: Kind) -> super::super::Found {
        let mut conv = super::super::evaluated::Conv::new(None, want);
        let v = conv.val(&json, &mut Vec::new());
        let mut r = Reader::new(Some(want));
        r.module(v, kind, 0);
        r.found
    }

    #[test]
    fn a_macs_apps() {
        let config = serde_json::json!({
            "homebrew": {
                "enable": true,
                "casks": ["iina", { "name": "ghostty", "greedy": true }, "homebrew/cask-fonts/font-hack", "a/b"],
                "brews": ["blueutil", { "name": "syncthing", "restart_service": true }],
                "masApps": { "Xcode": 497799835 },
                "onActivation": { "cleanup": "zap" },
            },
            "environment": { "systemPackages": [{ "__pkg": { "name": "jq-1.8", "pname": "jq" } }] },
            "system": { "primaryUser": "ada", "defaults": { "dock": { "autohide": true, "tilesize": 48 }, "NSGlobalDomain": { "KeyRepeat": 2 } } },
        });
        let f = read(Tier::System, config.clone(), Kind::Darwin);
        let names: Vec<&str> = f.packages.iter().map(|(p, _)| p.as_str()).collect();
        assert_eq!(names, ["jq", "formula:blueutil", "formula:syncthing", "cask:iina", "cask:ghostty", "cask:font-hack"]);
        let why = |w: &str| f.unconverted.iter().find(|u| u.what == w).unwrap_or_else(|| panic!("{w}: {:?}", f.unconverted)).why.clone();
        assert!(why("homebrew.casks: a/b").contains("cask:owner/tap/token"));
        assert!(why("homebrew.brews: syncthing").starts_with("restart_service"));
        assert!(why("homebrew.masApps").starts_with("Xcode:"));
        assert!(why("system.defaults.dock").contains("`defaults write com.apple.dock autohide -bool true`"));
        assert!(why("system.defaults.NSGlobalDomain").contains("`defaults write -g KeyRepeat -int 2`"));
        // Yours: the App Store's apps alone.
        let f = read(Tier::User, config, Kind::Darwin);
        assert_eq!(f.packages.iter().map(|(p, _)| p.as_str()).collect::<Vec<_>>(), ["appstore:497799835"]);
        assert!(f.unconverted.is_empty(), "{:?}", f.unconverted);
    }

    #[test]
    fn launchd_jobs_are_services() {
        let job = |c: serde_json::Value| serde_json::json!({ "launchd": { "daemons": { "job": { "serviceConfig": c } } } });
        let f = read(Tier::System, job(serde_json::json!({ "ProgramArguments": ["/usr/bin/rsync", "-a", "/a b", "/c"], "StartCalendarInterval": [{ "Hour": 3, "Minute": 30 }], "UserName": "ada", "EnvironmentVariables": { "X": "1" } })), Kind::Darwin);
        let s = &f.services["job"];
        assert_eq!((s["run"].as_str(), s["at"].as_str(), s["user"].as_str(), s["env"]["X"].as_str()), (Some("/usr/bin/rsync -a \"/a b\" /c"), Some("*-*-* 03:30"), Some("ada"), Some("1")), "{:?}", f.unconverted);
        // What nami has no word for is said, not dropped.
        let f = read(Tier::System, job(serde_json::json!({ "Program": "/bin/x", "WatchPaths": ["/tmp"] })), Kind::Darwin);
        assert!(f.services.is_empty() && f.unconverted[0].why.contains("WatchPaths"), "{:?}", f.unconverted);
        // home-manager's, as yours.
        let f = read(Tier::User, serde_json::json!({ "launchd": { "agents": { "sync": { "enable": true, "config": { "ProgramArguments": ["/bin/sh", "-c", "echo hi"], "KeepAlive": true } } } } }), Kind::HomeManager);
        assert_eq!((f.user_services["sync"]["script"].as_str(), f.user_services["sync"]["restart"].as_str()), (Some("echo hi"), Some("always")));
    }
}
