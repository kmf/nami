//! `files:` in the system file: files under /etc.
//!
//! ```yaml
//! files:
//!   /etc/ssh/sshd_config.d/10-nami.conf: |       # text, as is
//!     PasswordAuthentication no
//!   /etc/myapp/config.toml:                      # nested YAML -> the file's format
//!     port: 8080
//!   /etc/myapp/certs: { source: ./certs }        # a file or dir next to the nami file
//!   /etc/sudoers.d/90-ops: { content: "%ops ALL=(ALL) ALL\n", mode: "0440" }
//! ```
//!
//! Rendered like home files (see home.rs) into one store path per change, linked from the
//! generation as `.etc`. Activation copies them into place, owned by root: /etc is read at
//! boot, maybe before /nix is mounted, and sudo and sshd want real root-owned files. A file
//! in the way is moved to `<file>.nami-backup` and restored when nami lets go of the path; a
//! managed file changed by hand is never silently lost. What nami wrote is in /nami/state/etc-files.json.
//!
//! A file with a secret in it ([`EtcSecret`]) stays sealed in the store and the generation: root
//! opens it with the computer's own key (`secrets::computer_key_path`) as it writes the file,
//! 0600 unless `mode` says. (namiOS writes its own into /run at each start.)

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};

use anyhow::{anyhow, bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_yaml::{Mapping, Value};

use crate::store::{write_atomic, Store};

/// Paths nami won't write: breaking them locks everyone out, or someone else manages them.
const REFUSED: &[(&str, &str)] = &[
    ("/etc/passwd", "user accounts aren't managed by nami yet"),
    ("/etc/shadow", "user accounts aren't managed by nami yet"),
    ("/etc/group", "user accounts aren't managed by nami yet"),
    ("/etc/gshadow", "user accounts aren't managed by nami yet"),
    ("/etc/sudoers", "a broken sudoers locks admins out; add a file under /etc/sudoers.d instead"),
    ("/etc/fstab", "a broken fstab stops the computer from booting"),
    ("/etc/crypttab", "a broken crypttab stops the computer from booting"),
    ("/etc/nami", "that's nami's own configuration"),
    ("/etc/tray", "that's nami's own configuration (its name from before)"),
    ("/etc/systemd/system", "use `services` for units"),
    ("/etc/systemd/user", "use `services` for units"),
];

pub fn check_path(path: &str) -> Result<String> {
    let p = Path::new(path);
    ensure!(p.is_absolute(), "files.{path}: must be an absolute path under /etc (a person's own: ~/... in their user.nami)");
    ensure!(!path.starts_with("/run/"), "files.{path}: a file in /run is for a computer nami made (`nami usb`), which writes it as it starts");
    let mut parts = Vec::new();
    for c in p.components() {
        match c {
            Component::RootDir => {}
            Component::Normal(n) => parts.push(n.to_string_lossy().into_owned()),
            _ => bail!("files.{path}: no '..' or '.' allowed"),
        }
    }
    ensure!(parts.first().map(String::as_str) == Some("etc") && parts.len() > 1, "files.{path}: only files under /etc (nami doesn't write elsewhere on the system)");
    let norm = format!("/{}", parts.join("/"));
    for (refused, why) in REFUSED {
        if norm == *refused || norm.starts_with(&format!("{refused}/")) {
            bail!("files.{norm}: nami won't write {refused}: {why}");
        }
    }
    Ok(norm)
}

/// A file with a secret in it: under /etc, linking to its copy in /run, or under /run itself,
/// where it's written as the computer starts.
pub fn check_secret_path(path: &str) -> Result<String> {
    if !path.starts_with("/run/") {
        return check_path(path);
    }
    let mut parts = Vec::new();
    for c in Path::new(path).components() {
        match c {
            Component::RootDir => {}
            Component::Normal(n) => parts.push(n.to_string_lossy().into_owned()),
            _ => bail!("files.{path}: no '..' or '.' allowed"),
        }
    }
    ensure!(parts.len() > 1, "files.{path}: a file in /run, like /run/nami/secrets/<name>");
    let norm = format!("/{}", parts.join("/"));
    for own in ["/run/current-system", "/run/booted-system", "/run/wrappers", "/run/opengl-driver", "/run/opengl-driver-32", "/run/nami/secrets.list"] {
        ensure!(norm != own && !norm.starts_with(&format!("{own}/")), "files.{norm}: that's the computer's own");
    }
    Ok(norm)
}

/// A file's options, the same in /etc and in a home. `mutable:` is for home files;
/// `mode:`, `owner:`, `group:`, `reload:` and `restarts:` for the computer's. `restart:` is
/// the old name of `restarts:`.
pub const OPTIONS: &[&str] = &["content", "source", "mode", "owner", "group", "mutable", "reload", "restarts", "restart"];

/// Is `m` a file's options, not its settings? Only with `content:` or `source:`: a settings
/// file may well have a `mode:`.
pub fn is_options(m: &Mapping) -> bool {
    let has = |k: &str| m.contains_key(k);
    m.keys().all(|k| k.as_str().is_some_and(|k| OPTIONS.contains(&k))) && (has("content") || has("source"))
}

/// What a file's options can't say where it is: in a home, the computer's own options; in /etc, `mutable:`.
pub fn check_options(value: &Value, home: bool) -> Result<()> {
    let Value::Mapping(m) = value else { return Ok(()) };
    if !is_options(m) {
        return Ok(());
    }
    ensure!(!(m.contains_key("content") && m.contains_key("source")), "give either `content` or `source`, not both");
    if home {
        for k in ["owner", "group"] {
            ensure!(!m.contains_key(k), "{k}: is for the computer's files in /etc; a file in your home is yours");
        }
        for k in ["reload", "restarts", "restart"] {
            ensure!(!m.contains_key(k), "{k}: is for the computer's files in /etc, when nami changes one");
        }
    } else {
        ensure!(!m.contains_key("mutable"), "mutable: is for a file in someone's home; nami keeps the computer's files in /etc as it writes them");
    }
    match m.get("mutable") {
        None | Some(Value::Bool(_)) => {}
        Some(Value::String(s)) if matches!(s.as_str(), "yes" | "no" | "on" | "off") => bail!("mutable: true or false: write {} (in YAML, {s} is text)", matches!(s.as_str(), "yes" | "on")),
        Some(_) => bail!("mutable: true or false"),
    }
    mode_of(m)?;
    Ok(())
}

pub fn mode_of(m: &Mapping) -> Result<Option<u32>> {
    let Some(v) = m.get("mode") else { return Ok(None) };
    let s = match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => bail!("mode: octal, like \"0640\""),
    };
    let mode = u32::from_str_radix(s.trim_start_matches("0o"), 8).map_err(|_| anyhow!("mode: octal, like \"0640\""))?;
    ensure!(mode <= 0o777, "mode {s}: no setuid, setgid or sticky bits");
    Ok(Some(mode))
}

pub fn is_options_value(v: &Value) -> bool {
    matches!(v, Value::Mapping(m) if is_options(m))
}

pub fn as_options(v: Value) -> Value {
    if is_options_value(&v) {
        v
    } else {
        Value::Mapping([("content".into(), v)].into_iter().collect())
    }
}

pub fn owner_of(value: &Value) -> Result<(Option<String>, Option<String>)> {
    let Value::Mapping(m) = value else { return Ok((None, None)) };
    if !is_options(m) {
        return Ok((None, None));
    }
    let get = |k: &str| -> Result<Option<String>> {
        match m.get(k) {
            None => Ok(None),
            Some(Value::String(s)) if !s.is_empty() && !s.contains([':', '/', '\n']) => Ok(Some(s.clone())),
            Some(Value::Number(n)) => Ok(Some(n.to_string())),
            Some(_) => bail!("{k}: a user or group's name"),
        }
    };
    Ok((get("owner")?, get("group")?))
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct OnChange {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reload: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub restart: Vec<String>,
}

impl OnChange {
    pub fn is_empty(&self) -> bool {
        self.reload.is_empty() && self.restart.is_empty()
    }
}

pub fn on_change_of(value: &Value) -> Result<OnChange> {
    let Value::Mapping(m) = value else { return Ok(OnChange::default()) };
    if !is_options(m) {
        return Ok(OnChange::default());
    }
    let list = |k: &str| -> Result<Vec<String>> {
        match m.get(k) {
            None | Some(Value::Null) => Ok(Vec::new()),
            Some(Value::String(s)) => Ok(vec![s.clone()]),
            Some(Value::Sequence(l)) => l.iter().map(|v| v.as_str().map(String::from).ok_or_else(|| anyhow!("{k}: a command, or a list of them"))).collect(),
            Some(_) => bail!("{k}: a command, or a list of them"),
        }
    };
    ensure!(!(m.contains_key("restart") && m.contains_key("restarts")), "restart: and restarts: both say it: restart: is now restarts:, so keep that one");
    if m.contains_key("restart") {
        crate::config::deprecated("files", "a file's restart: is now restarts: (a service's restart: is when it starts again)");
    }
    let mut restart = list("restarts")?;
    restart.extend(list("restart")?);
    let on = OnChange { reload: list("reload")?, restart };
    for u in &on.restart {
        ensure!(!u.is_empty() && !u.contains(char::is_whitespace), "restarts: {u:?}: a unit's name, like sshd.service");
    }
    Ok(on)
}

pub fn run_on_change(what: &str, on: &OnChange) -> Vec<String> {
    let mut said = Vec::new();
    // The computer's programs, wherever this runs from, the daemon too.
    let path = ["/run/wrappers/bin", "/run/current-system/sw/bin"].iter().filter(|p| Path::new(p).is_dir()).map(|p| p.to_string()).chain(std::env::var("PATH").ok()).collect::<Vec<_>>().join(":");
    let mut run = |cmd: &mut std::process::Command, shown: &str| match cmd.env("PATH", &path).output() {
        Ok(o) if o.status.success() => said.push(format!("{what} changed: {shown}")),
        Ok(o) => said.push(format!("{what} changed, and `{shown}` failed ({}); it applies at the next start", String::from_utf8_lossy(&o.stderr).trim())),
        Err(e) => said.push(format!("{what} changed, and `{shown}` couldn't run ({e}); it applies at the next start")),
    };
    for c in &on.reload {
        run(std::process::Command::new("sh").arg("-c").arg(c), c);
    }
    // A Mac's: the launchd job nami runs by that name (crate::launchd).
    if crate::index::MAC {
        for u in &on.restart {
            said.push(match crate::launchd::restart_named(u) {
                Ok(shown) => format!("{what} changed: {shown}"),
                Err(why) => format!("{what} changed; {why}, so nothing restarted"),
            });
        }
        return said;
    }
    for u in &on.restart {
        // A unit that isn't loaded yet (its package comes with this apply) has nothing to restart.
        let state = crate::services::systemctl().args(["show", "-p", "LoadState", "--value", u]).env("PATH", &path).output();
        if state.is_ok_and(|o| !restartable(&String::from_utf8_lossy(&o.stdout))) {
            continue;
        }
        run(crate::services::systemctl().args(["try-restart", u]), &format!("systemctl try-restart {u}"));
    }
    said
}

/// Whether a unit of this `LoadState` can be restarted: one systemd has loaded. `not-found`
/// (no such unit yet) and `masked` have nothing to restart.
fn restartable(load_state: &str) -> bool {
    !matches!(load_state.trim(), "not-found" | "masked")
}

/// The content and mode if the value is the `{ content|source, mode }` wrapper, else the value itself.
pub fn unwrap_options(value: &Value) -> Result<(Value, Option<u32>)> {
    let Value::Mapping(m) = value else { return Ok((value.clone(), None)) };
    if !is_options(m) {
        return Ok((value.clone(), None));
    }
    check_options(value, false)?;
    let mode = mode_of(m)?;
    match (m.get("content"), m.get("source")) {
        (Some(c), None) => Ok((c.clone(), mode)),
        (None, Some(src)) => Ok((Value::Mapping([("source".into(), src.clone())].into_iter().collect()), mode)),
        _ => bail!("give either `content` or `source`"),
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EtcState {
    /// Store path; `/etc/a/b` is `<path>/a/b`.
    pub path: String,
    pub files: Vec<EtcFile>,
    /// Those with a secret in them: never in the store.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secrets: Vec<EtcSecret>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EtcFile {
    pub path: String,
    pub hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<u32>,
    #[serde(default, flatten)]
    pub on_change: OnChange,
}

impl EtcFile {
    fn matches(&self, path: &Path, current: &str) -> bool {
        current == self.hash && self.mode.is_none_or(|mode| {
            path.symlink_metadata().is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o7777 == mode)
        })
    }

    pub fn rel(&self) -> &str {
        self.path.trim_start_matches("/etc/")
    }
}

/// A file with a secret in it, sealed: what `files` says of it, or the text of a file whose
/// secrets git's filter sealed (home_secrets.rs), as a deployed config repo has them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EtcSecret {
    pub path: String,
    pub content: Value,
    /// `content` is a file's text with `nami-sealed:` values in it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub text: bool,
    pub mode: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    #[serde(default, flatten)]
    pub on_change: OnChange,
}

impl EtcSecret {
    pub fn render(&self, keys: &crate::secrets::Keys) -> Result<Vec<u8>> {
        let rel = self.path.trim_start_matches("/etc/");
        if self.text {
            return Ok(crate::home_secrets::open(rel, self.content.as_str().unwrap_or_default(), keys)?.into_bytes());
        }
        crate::home::render_secret(rel, &keys.reveal_value(&self.content)?)
    }

    /// Which sealed value it is: the same secret sealed again is another.
    fn sealed_id(&self) -> String {
        crate::catalog::sha256_hex(serde_json::to_string(&self.content).unwrap_or_default().as_bytes())
    }

    fn owner_ids(&self) -> Result<(u32, u32)> {
        let uid = match &self.owner {
            None => 0,
            Some(o) => o.parse().ok().or_else(|| crate::sys::account_by_name(o).map(|a| a.uid)).ok_or_else(|| anyhow!("files.{}: owner {o}: there's no such user here", self.path))?,
        };
        let gid = match &self.group {
            None => 0,
            Some(g) => g.parse().ok().or_else(|| crate::sys::group_id(g)).ok_or_else(|| anyhow!("files.{}: group {g}: there's no such group here", self.path))?,
        };
        Ok((uid, gid))
    }

    /// Whether the file is as nami last wrote it and as this says. Only root can tell; for
    /// anyone else it's taken to be.
    fn in_place(&self, dest: &Path, wrote: &Wrote, keys: Option<&crate::secrets::Keys>) -> bool {
        use std::os::unix::fs::MetadataExt;
        let Wrote::Known(wrote) = wrote else { return true };
        let Some(w) = wrote.get(&self.path) else { return false };
        let Ok(meta) = dest.symlink_metadata() else { return false };
        let on_disk = match fs::read(dest) {
            Ok(b) => crate::catalog::sha256_hex(&b),
            Err(e) => return e.kind() == std::io::ErrorKind::PermissionDenied,
        };
        let owner = crate::profile::is_root().then(|| self.owner_ids().ok()).flatten();
        meta.is_file()
            && on_disk == w.plain
            && meta.permissions().mode() & 0o7777 == self.mode
            && owner.is_none_or(|(u, g)| (meta.uid(), meta.gid()) == (u, g))
            && (w.sealed == self.sealed_id() || keys.and_then(|k| self.render(k).ok()).is_some_and(|b| crate::catalog::sha256_hex(&b) == w.plain))
    }
}

/// What nami wrote of a secret file: which sealed value, and the sha256 of the file it made.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct WroteOne {
    sealed: String,
    plain: String,
}

/// The files with secrets nami wrote. Root's alone to read (a short secret can be found from its hash).
enum Wrote {
    Known(BTreeMap<String, WroteOne>),
    NotOurs,
}

impl Wrote {
    fn read(var_dir: &Path) -> Wrote {
        match fs::read(secrets_file(var_dir)) {
            Ok(d) => Wrote::Known(serde_json::from_slice(&d).unwrap_or_default()),
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => Wrote::NotOurs,
            Err(_) => Wrote::Known(BTreeMap::new()),
        }
    }

    fn paths(&self) -> Vec<String> {
        match self {
            Wrote::Known(m) => m.keys().cloned().collect(),
            Wrote::NotOurs => Vec::new(),
        }
    }
}

fn secrets_file(var_dir: &Path) -> PathBuf {
    crate::layout::state(var_dir).join("etc-secrets.json")
}

/// The computer's own key, to open its files' secrets with.
fn computer_keys() -> Option<crate::secrets::Keys> {
    crate::secrets::Keys::file(&crate::secrets::computer_key_path()).ok()
}

/// The secret files `files` has that this computer can't open: each is said, with how to let it.
fn check_opens(secrets: &[EtcSecret]) -> Result<()> {
    if secrets.is_empty() {
        return Ok(());
    }
    let keys = computer_keys();
    let closed: Vec<&str> = secrets.iter().filter(|s| keys.as_ref().is_none_or(|k| s.render(k).is_err())).map(|s| s.path.as_str()).collect();
    if closed.is_empty() {
        return Ok(());
    }
    let name = crate::deploy::known_as().or_else(crate::config::hostname).unwrap_or_else(|| "this-computer".into());
    // Its key, made the first time a file asks for one. Only root has it.
    let key = crate::secrets::computer_key_path();
    let public = if crate::profile::is_root() { crate::secrets::make_age_key(&key, "This computer's key, to open the secrets in its system.nami")? } else { "<its key: `sudo nami apply` prints it>".into() };
    Err(crate::errors::reasoned(
        crate::errors::Code::Denied,
        "secret_closed",
        format!("{name} can't open the secrets in {}; nothing was changed", crate::tell::and_list(&closed.iter().map(|c| c.to_string()).collect::<Vec<_>>())),
        format!("In the config repo, on a computer that can open them: `nami secret allow {name} {public}`, then commit"),
        serde_json::json!({ "files": closed, "computer": name, "key": public }),
    ))
}

/// `source` naming a file whose secrets git's filter sealed: its text, still sealed.
fn sealed_source(content: &Value, base: &Path) -> Option<String> {
    let src = content.as_mapping()?.get("source")?.as_str()?;
    let at = base.join(src);
    let text = at.is_file().then(|| fs::read_to_string(&at).ok()).flatten()?;
    crate::home_secrets::has_sealed(&text).then_some(text)
}

pub fn build(store: &Store, files: &Mapping, base: &Path) -> Result<EtcState> {
    let dir = store.cache_dir().join(format!("etc-build-{}", std::process::id()));
    if dir.symlink_metadata().is_ok() {
        crate::store::remove_tree(&dir)?;
    }
    fs::create_dir_all(&dir)?;
    let result = (|| {
        let mut out: Vec<EtcFile> = Vec::new();
        let mut secrets: Vec<EtcSecret> = Vec::new();
        for (key, value) in files {
            let path = key.as_str().ok_or_else(|| anyhow!("`files`: each is a path, like /etc/app/config.toml"))?;
            let path = check_path(path)?;
            if let Some(other) = out.iter().map(|f| &f.path).chain(secrets.iter().map(|s| &s.path)).find(|f| path.starts_with(&format!("{f}/")) || f.starts_with(&format!("{path}/"))) {
                bail!("files.{path}: inside files.{other} (or the other way round)");
            }
            let (content, mode) = unwrap_options(value).with_context(|| format!("files.{path}"))?;
            let on_change = on_change_of(value).with_context(|| format!("files.{path}"))?;
            let sealed_text = sealed_source(&content, base);
            if sealed_text.is_some() || crate::secrets::contains(value) {
                let (owner, group) = owner_of(value)?;
                ensure!(sealed_text.is_some() || !matches!(&content, Value::Mapping(m) if m.contains_key("source")), "files.{path}: a file with a secret in it is written from the system file (no source:)");
                secrets.push(EtcSecret { path, text: sealed_text.is_some(), content: sealed_text.map(Value::String).unwrap_or(content), mode: mode.unwrap_or(0o600), owner, group, on_change });
                continue;
            }
            ensure!(owner_of(value)? == (None, None), "files.{path}: owner: and group: are for files with a secret in them (the rest belong to root)");
            let content = &content;
            let rel = path.trim_start_matches("/etc/");
            let dest = dir.join(rel);
            fs::create_dir_all(dest.parent().unwrap())?;
            crate::home::write_entry(&dest, rel, content, base).with_context(|| format!("files.{path}"))?;
            if let Some(mode) = mode {
                ensure!(dest.symlink_metadata()?.is_file(), "files.{path}: `mode` is for regular files");
                // NAR hashes include the owner execute bit. Hash the same bit we install.
                unfollowed(&dest, false)?.set_permissions(fs::Permissions::from_mode(0o600 | (mode & 0o100)))?;
            }
            out.push(EtcFile { hash: crate::nar::hash_path(&dest)?.0, path, mode, on_change });
        }
        out.sort_by(|a, b| a.path.cmp(&b.path));
        secrets.sort_by(|a, b| a.path.cmp(&b.path));
        check_opens(&secrets)?;
        Ok(EtcState { path: store.add_path(&dir, "etc-files")?, files: out, secrets })
    })();
    crate::store::remove_tree(&dir)?;
    result
}

fn load(state_file: &Path) -> BTreeMap<String, String> {
    fs::read(state_file).ok().and_then(|d| serde_json::from_slice(&d).ok()).unwrap_or_default()
}

pub fn state_file(var_dir: &Path) -> PathBuf {
    crate::layout::etc_files(var_dir)
}

/// Before going back from a change just made: its files as they are now count as what nami wrote. A
/// `reload` may write its own file anew (`ufw reload` does); taken for a hand's edit, that stays.
pub fn as_left(root: &Path, var_dir: &Path) -> Result<()> {
    let at = |p: &str| root.join(p.trim_start_matches('/'));
    let mut files = load(&state_file(var_dir));
    let mut any = false;
    for (p, recorded) in files.iter_mut().filter(|(p, _)| check_path(p).is_ok()) {
        if let Some(h) = hash(&at(p)).filter(|h| h != recorded) {
            (*recorded, any) = (h, true);
        }
    }
    if any {
        write_atomic(&state_file(var_dir), &serde_json::to_vec_pretty(&files)?)?;
    }
    let Wrote::Known(mut wrote) = Wrote::read(var_dir) else { return Ok(()) };
    let mut any = false;
    for (p, one) in wrote.iter_mut().filter(|(p, _)| check_path(p).is_ok()) {
        if let Some(plain) = fs::read(at(p)).ok().map(|b| crate::catalog::sha256_hex(&b)).filter(|h| *h != one.plain) {
            // (No sealed one is this: the change before writes its own again.)
            (*one, any) = (WroteOne { sealed: String::new(), plain }, true);
        }
    }
    if any {
        crate::secrets::install_file(&secrets_file(var_dir), &serde_json::to_vec_pretty(&wrote)?, 0o600)?;
    }
    Ok(())
}

/// Whether the file at `path` (/etc/...) is there and not nami's: a package's in its place
/// moves it aside.
pub fn is_own(root: &Path, var_dir: &Path, path: &str) -> bool {
    path.starts_with("/etc/") && !load(&state_file(var_dir)).contains_key(path) && root.join(path.trim_start_matches('/')).symlink_metadata().is_ok()
}

pub fn describe(root: &Path, var_dir: &Path, new: Option<&EtcState>) -> Vec<String> {
    let old = load(&state_file(var_dir));
    let files = new.map(|n| n.files.as_slice()).unwrap_or(&[]);
    let mut out = Vec::new();
    for p in old.keys().filter(|p| !files.iter().any(|f| &f.path == *p)) {
        out.push(format!("remove {p}"));
    }
    for f in files {
        let path = root.join(f.path.trim_start_matches('/'));
        let now = hash(&path);
        match (old.get(&f.path), now) {
            (_, Some(h)) if f.matches(&path, &h) => {}
            (Some(_), _) => out.push(format!("update {}", f.path)),
            (None, Some(_)) => out.push(format!("write {} (the file there is kept as {}.nami-backup)", f.path, f.path)),
            (None, None) => out.push(format!("write {}", f.path)),
        }
    }
    let (wrote, secrets) = (Wrote::read(var_dir), new.map(|n| n.secrets.as_slice()).unwrap_or(&[]));
    for p in wrote.paths().iter().filter(|p| !secrets.iter().any(|s| &s.path == *p)) {
        out.push(format!("remove {p} (it has a secret)"));
    }
    let keys = (!secrets.is_empty()).then(computer_keys).flatten();
    for s in secrets {
        let dest = root.join(s.path.trim_start_matches('/'));
        if s.in_place(&dest, &wrote, keys.as_ref()) {
            continue;
        }
        let had = matches!(&wrote, Wrote::Known(m) if m.contains_key(&s.path));
        let kept = if !had && dest.symlink_metadata().is_ok() { format!("; the file there is kept as {}.nami-backup", s.path) } else { String::new() };
        out.push(format!("{} {} (it has a secret{kept})", if had { "update" } else { "write" }, s.path));
    }
    out.extend(crate::tmpfiles::off(root, new).iter().map(crate::tmpfiles::Off::describe));
    out
}

/// The paths activating `new` writes or removes: what's on disk differs from the generation,
/// or nami stops managing it.
pub fn changes(root: &Path, var_dir: &Path, new: Option<&EtcState>) -> Vec<String> {
    let old = load(&state_file(var_dir));
    let files = new.map(|n| n.files.as_slice()).unwrap_or(&[]);
    let mut out: Vec<String> = old.keys().filter(|p| !files.iter().any(|f| &f.path == *p)).cloned().collect();
    for f in files {
        let path = root.join(f.path.trim_start_matches('/'));
        if !hash(&path).is_some_and(|h| f.matches(&path, &h)) {
            out.push(f.path.clone());
        }
    }
    let (wrote, secrets) = (Wrote::read(var_dir), new.map(|n| n.secrets.as_slice()).unwrap_or(&[]));
    out.extend(wrote.paths().into_iter().filter(|p| !secrets.iter().any(|s| &s.path == p)));
    let keys = (!secrets.is_empty()).then(computer_keys).flatten();
    out.extend(secrets.iter().filter(|s| !s.in_place(&root.join(s.path.trim_start_matches('/')), &wrote, keys.as_ref())).map(|s| s.path.clone()));
    out
}

/// Files the system reads at boot or on request: after an activation changed some, apply them
/// now the way the distro would, on the real system only.
pub fn apply_now(root: &Path, changed: &[String]) -> Vec<String> {
    let mut said = Vec::new();
    // (A Mac reads none of these.)
    if root != Path::new("/") || crate::index::MAC {
        return said;
    }
    let run = |said: &mut Vec<String>, cmd: &str, args: &[&str], what: &str| match std::process::Command::new(cmd).args(args).output() {
        Ok(o) if o.status.success() => said.push(format!("applied {what}")),
        Ok(o) => said.push(format!("{what}: `{cmd} {}` failed ({}); it applies at the next boot", args.join(" "), String::from_utf8_lossy(&o.stderr).trim())),
        Err(e) => said.push(format!("{what}: couldn't run {cmd} ({e}); it applies at the next boot")),
    };
    let (mut udev, mut env, mut modprobe) = (false, false, false);
    for p in changed {
        let exists = Path::new(p).exists();
        if p.starts_with("/etc/tmpfiles.d/") && exists {
            run(&mut said, "systemd-tmpfiles", &["--create", p], p);
        } else if p.starts_with("/etc/sysctl.d/") && exists {
            run(&mut said, "sysctl", &["-q", "-p", p], p);
        } else if p.starts_with("/etc/modules-load.d/") && exists {
            let text = fs::read_to_string(p).unwrap_or_default();
            let modules: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with(['#', ';'])).collect();
            if !modules.is_empty() {
                run(&mut said, "modprobe", &[&["-a"], modules.as_slice()].concat(), p);
            }
        } else if p.starts_with("/etc/udev/rules.d/") {
            udev = true;
        } else if p.starts_with("/etc/environment.d/") || p.starts_with("/etc/profile.d/") {
            env = true;
        } else if p.starts_with("/etc/modprobe.d/") {
            modprobe = true;
        }
    }
    if udev {
        run(&mut said, "udevadm", &["control", "--reload"], "udev rules (to devices plugged in from now; `sudo udevadm trigger` for the rest)");
    }
    if env {
        said.push("environment variables for everyone: they apply from the next login".into());
    }
    if modprobe {
        said.push("kernel module options: they apply when the module next loads (or after a reboot)".into());
    }
    said
}

/// After an activation changed these, run their `reload:` and `restart:`, on the real system only:
/// as `new` says, and for a file that went, as `was` (the change before) did.
pub fn run_changed(root: &Path, changed: &[String], new: Option<&EtcState>, was: Option<&EtcState>) -> Vec<String> {
    if root != Path::new("/") {
        return Vec::new();
    }
    on_changed(changed, new, was).into_iter().flat_map(|(p, on)| run_on_change(p, on)).collect()
}

fn on_changed<'a>(changed: &[String], new: Option<&'a EtcState>, was: Option<&'a EtcState>) -> Vec<(&'a str, &'a OnChange)> {
    let there: Vec<&str> = on_changes(new).map(|(p, _)| p).collect();
    on_changes(new).chain(on_changes(was).filter(|(p, _)| !there.contains(p))).filter(|(p, on)| !on.is_empty() && changed.iter().any(|c| c == p)).collect()
}

fn on_changes(state: Option<&EtcState>) -> impl Iterator<Item = (&str, &OnChange)> {
    let (files, secrets) = state.map(|n| (n.files.as_slice(), n.secrets.as_slice())).unwrap_or((&[], &[]));
    files.iter().map(|f| (f.path.as_str(), &f.on_change)).chain(secrets.iter().map(|s| (s.path.as_str(), &s.on_change)))
}

/// The commands the files in `changed` run (`reload`).
pub fn reloads(changed: &[String], new: Option<&EtcState>, was: Option<&EtcState>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for c in on_changed(changed, new, was).into_iter().flat_map(|(_, on)| &on.reload) {
        if !out.contains(c) {
            out.push(c.clone());
        }
    }
    out
}

/// The units the files in `changed` restart (`restarts`).
pub fn restarts(changed: &[String], new: Option<&EtcState>, was: Option<&EtcState>) -> Vec<String> {
    let mut out: Vec<String> = on_changed(changed, new, was).into_iter().flat_map(|(_, on)| on.restart.clone()).collect();
    out.sort();
    out.dedup();
    out
}

pub fn status(root: &Path, active: Option<&EtcState>) -> Vec<(String, bool)> {
    let plain = active.into_iter().flat_map(|s| &s.files).map(|f| {
        let path = root.join(f.path.trim_start_matches('/'));
        (f.path.clone(), !hash(&path).is_some_and(|h| f.matches(&path, &h)))
    });
    let wrote = Wrote::read(&crate::migrate::var_dir(root));
    let secrets = active.into_iter().flat_map(|s| &s.secrets).map(|s| (s.path.clone(), !s.in_place(&root.join(s.path.trim_start_matches('/')), &wrote, None)));
    // Its folders only when they're off: they're not files nami wrote.
    let folders = crate::tmpfiles::off(root, active).into_iter().map(|o| (o.folder, true));
    plain.chain(secrets).chain(folders).collect()
}

/// Make /etc under `root` match `new`, copying from the active generation's `.etc`.
pub fn activate(root: &Path, var_dir: &Path, link_base: &Path, new: Option<&EtcState>) -> Result<Vec<String>> {
    let sf = state_file(var_dir);
    let old = load(&sf);
    let files = new.map(|n| n.files.as_slice()).unwrap_or(&[]);
    let mut said = Vec::new();
    // Opened before anything is written, so one that can't be leaves /etc as it is. Those that go
    // do so first, and those there are come last: a path may change from one kind to the other.
    let secrets = SecretFiles::open(var_dir, new.map(|n| n.secrets.as_slice()).unwrap_or(&[]))?;
    if files.is_empty() && old.is_empty() && secrets.is_none() {
        return Ok(said);
    }
    let secrets = secrets.map(|s| s.remove_old(root, &mut said)).transpose()?;
    let mut now = BTreeMap::new();
    for (p, recorded) in &old {
        if files.iter().any(|f| &f.path == p) || check_path(p).is_err() {
            continue;
        }
        let dest = root.join(p.trim_start_matches('/'));
        match hash(&dest) {
            Some(h) if &h == recorded => {
                remove(&dest)?;
                said.push(format!("removed {p}"));
            }
            Some(_) => said.push(format!("kept {p}: changed since nami wrote it, so it's yours now")),
            None => {}
        }
        restore_backup(&dest, &mut said)?;
    }
    for f in files {
        let path = check_path(&f.path)?;
        let dest = root.join(path.trim_start_matches('/'));
        if place(&link_base.join(f.rel()), &dest, &f.hash, old.get(&path).map(String::as_str), f.mode, &mut said)? {
            said.push(format!("wrote {path}"));
        }
        now.insert(path, f.hash.clone());
    }
    fs::create_dir_all(sf.parent().unwrap_or(var_dir))?;
    write_atomic(&sf, &serde_json::to_vec_pretty(&now)?)?;
    if let Some(s) = secrets {
        s.write(root, var_dir, &mut said)?;
    }
    Ok(said)
}

/// The files with secrets a change writes, opened with the computer's key, and those nami wrote.
struct SecretFiles<'a> {
    new: Vec<(&'a EtcSecret, Vec<u8>, (u32, u32))>,
    wrote: BTreeMap<String, WroteOne>,
}

impl<'a> SecretFiles<'a> {
    /// None: there are none, and were none.
    fn open(var_dir: &Path, secrets: &'a [EtcSecret]) -> Result<Option<Self>> {
        let Wrote::Known(wrote) = Wrote::read(var_dir) else { bail!("only root writes the computer's files") };
        if secrets.is_empty() && wrote.is_empty() {
            return Ok(None);
        }
        check_opens(secrets)?;
        let keys = computer_keys();
        let mut new = Vec::new();
        for s in secrets {
            check_path(&s.path)?;
            let data = s.render(keys.as_ref().context("this computer has no key")?).with_context(|| format!("files.{}", s.path))?;
            new.push((s, data, s.owner_ids()?));
        }
        Ok(Some(SecretFiles { new, wrote }))
    }

    fn remove_old(mut self, root: &Path, said: &mut Vec<String>) -> Result<Self> {
        let gone: Vec<String> = self.wrote.keys().filter(|p| !self.new.iter().any(|(s, ..)| &s.path == *p)).cloned().collect();
        for p in gone {
            let was = self.wrote.remove(&p);
            if check_path(&p).is_err() {
                continue;
            }
            let dest = root.join(p.trim_start_matches('/'));
            match fs::read(&dest) {
                Ok(b) if was.is_some_and(|w| w.plain == crate::catalog::sha256_hex(&b)) => {
                    remove(&dest)?;
                    said.push(format!("removed {p}"));
                }
                Ok(_) => said.push(format!("kept {p}: changed since nami wrote it, so it's yours now")),
                Err(_) => {}
            }
            restore_backup(&dest, said)?;
        }
        Ok(self)
    }

    fn write(mut self, root: &Path, var_dir: &Path, said: &mut Vec<String>) -> Result<()> {
        for (s, data, owner) in self.new {
            let dest = root.join(s.path.trim_start_matches('/'));
            let plain = crate::catalog::sha256_hex(&data);
            let now = fs::read(&dest).ok().map(|b| crate::catalog::sha256_hex(&b));
            let ours = self.wrote.get(&s.path).map(|w| w.plain.clone());
            if now.as_ref() != Some(&plain) && dest.symlink_metadata().is_ok() && (now.is_none() || now != ours) {
                let backup = free_backup(&dest, ours.is_some());
                fs::rename(&dest, &backup)?;
                said.push(format!("moved {} to {} ({})", dest.display(), backup.display(), if ours.is_some() { "it was changed by hand" } else { "it was there before" }));
            }
            // (Written even when its text is the same: its mode and owner are too.)
            crate::secrets::install_file_owned(&dest, &data, s.mode, crate::profile::is_root().then_some(owner)).with_context(|| format!("writing {}", s.path))?;
            if now.as_ref() != Some(&plain) {
                said.push(format!("wrote {}", s.path));
            }
            self.wrote.insert(s.path.clone(), WroteOne { sealed: s.sealed_id(), plain });
        }
        crate::secrets::install_file(&secrets_file(var_dir), &serde_json::to_vec_pretty(&self.wrote)?, 0o600)
    }
}

/// Copy `src` to `dest` unless it already has `wanted`, then only fix the mode. `recorded` is the
/// hash nami last wrote there. A file that isn't nami's, or was changed by hand, is moved aside
/// first. Returns whether it wrote.
pub fn place(src: &Path, dest: &Path, wanted: &str, recorded: Option<&str>, mode: Option<u32>, said: &mut Vec<String>) -> Result<bool> {
    let current = hash(dest);
    if current.as_deref() == Some(wanted) {
        if let Some(m) = mode.filter(|_| dest.symlink_metadata().is_ok_and(|d| d.is_file())) {
            unfollowed(dest, false)?.set_permissions(fs::Permissions::from_mode(m))?;
        }
        return Ok(false);
    }
    // The new copy first, so a failure leaves what's there alone.
    let parent = dest.parent().ok_or_else(|| anyhow!("{} has no parent", dest.display()))?;
    fs::create_dir_all(parent)?;
    let tmp = parent.join(format!(".{}.nami-new", dest.file_name().unwrap_or_default().to_string_lossy()));
    if tmp.symlink_metadata().is_ok() {
        remove(&tmp)?;
    }
    copy_out(src, &tmp, mode).with_context(|| format!("copying {}", src.display()))?;
    if current.is_some() || dest.symlink_metadata().is_ok() {
        if recorded.is_some() && current.as_deref() == recorded {
            remove(dest)?; // ours, untouched
        } else {
            // The plain name is what was there before nami, which comes back when the file goes.
            let backup = free_backup(dest, recorded.is_some());
            fs::rename(dest, &backup)?;
            let why = if recorded.is_some() { "it was changed by hand" } else { "it was there before" };
            said.push(format!("moved {} to {} ({why})", dest.display(), backup.display()));
        }
    }
    fs::rename(&tmp, dest)?;
    Ok(true)
}

/// Copy out of the read-only store: files 0644, or 0755 if executable, unless `mode` says;
/// directories 0755.
fn copy_out(src: &Path, dest: &Path, mode: Option<u32>) -> Result<()> {
    let meta = fs::symlink_metadata(src)?;
    if meta.is_dir() {
        fs::create_dir(dest)?;
        for e in fs::read_dir(src)? {
            let e = e?;
            copy_out(&e.path(), &dest.join(e.file_name()), None)?;
        }
        unfollowed(dest, true)?.set_permissions(fs::Permissions::from_mode(0o755))?;
    } else if meta.file_type().is_symlink() {
        std::os::unix::fs::symlink(fs::read_link(src)?, dest)?;
    } else {
        // A new file of our own, never through a link someone left there; its mode set on it.
        use std::os::unix::fs::OpenOptionsExt;
        let mut out = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).custom_flags(libc::O_NOFOLLOW).open(dest)?;
        std::io::copy(&mut fs::File::open(src)?, &mut out)?;
        let exec = meta.permissions().mode() & 0o111 != 0;
        out.set_permissions(fs::Permissions::from_mode(mode.unwrap_or(if exec { 0o755 } else { 0o644 })))?;
    }
    Ok(())
}

/// `path` opened as itself, never a link: a folder if `dir`, else a plain file.
fn unfollowed(path: &Path, dir: bool) -> Result<fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    let flags = libc::O_NOFOLLOW | libc::O_NONBLOCK | if dir { libc::O_DIRECTORY } else { 0 };
    let f = fs::OpenOptions::new().read(true).custom_flags(flags).open(path).with_context(|| format!("opening {}", path.display()))?;
    anyhow::ensure!(dir || f.metadata()?.is_file(), "{} isn't a plain file", path.display());
    Ok(f)
}

pub fn hash(path: &Path) -> Option<String> {
    path.symlink_metadata().ok()?;
    crate::nar::hash_path(path).ok().map(|(h, _)| h)
}

pub fn remove(path: &Path) -> Result<()> {
    if path.symlink_metadata()?.is_dir() {
        fs::remove_dir_all(path)?;
    } else {
        fs::remove_file(path)?;
    }
    Ok(())
}

fn backup_of(path: &Path) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(".nami-backup");
    PathBuf::from(s)
}

fn free_backup(dest: &Path, edited: bool) -> PathBuf {
    let first = backup_of(dest);
    if !edited && first.symlink_metadata().is_err() {
        return first;
    }
    (1..).map(|n| PathBuf::from(format!("{}-{n}", first.display()))).find(|p| p.symlink_metadata().is_err()).unwrap()
}

pub fn restore_backup(dest: &Path, said: &mut Vec<String>) -> Result<()> {
    let mut backup = backup_of(dest);
    // tray's name for it: `<file>.tray-backup`.
    if backup.symlink_metadata().is_err() {
        let mut s = dest.as_os_str().to_owned();
        s.push(".tray-backup");
        backup = PathBuf::from(s);
    }
    if backup.symlink_metadata().is_ok() && dest.symlink_metadata().is_err() {
        fs::rename(&backup, dest)?;
        said.push(format!("restored {} from its .nami-backup", dest.display()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A file's `restarts:` naming a unit that isn't there yet (its package comes with this
    /// apply) restarts nothing, and says nothing.
    #[test]
    fn restarts_only_a_loaded_unit() {
        assert!(restartable("loaded\n"));
        assert!(!restartable("not-found\n"));
        assert!(!restartable("masked"));
        // systemctl said nothing (no systemd): tried, and its failure said.
        assert!(restartable(""));
    }

    #[test]
    fn copies_out_never_write_through_a_link() {
        let tmp = std::env::temp_dir().join(format!("nami-etc-copy-links-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("etc")).unwrap();
        fs::write(tmp.join("src"), "new\n").unwrap();
        fs::write(tmp.join("victim"), "keep\n").unwrap();
        // A link where the copy goes: refused, its target untouched.
        std::os::unix::fs::symlink(tmp.join("victim"), tmp.join("etc/planted")).unwrap();
        assert!(copy_out(&tmp.join("src"), &tmp.join("etc/planted"), Some(0o600)).is_err());
        assert_eq!(fs::read_to_string(tmp.join("victim")).unwrap(), "keep\n");
        // A link left where place's new copy goes: removed, and the file placed.
        std::os::unix::fs::symlink(tmp.join("victim"), tmp.join("etc/.x.conf.nami-new")).unwrap();
        let wanted = hash(&tmp.join("src")).unwrap();
        assert!(place(&tmp.join("src"), &tmp.join("etc/x.conf"), &wanted, None, Some(0o640), &mut Vec::new()).unwrap());
        assert_eq!(fs::read_to_string(tmp.join("etc/x.conf")).unwrap(), "new\n");
        assert_eq!(fs::symlink_metadata(tmp.join("etc/x.conf")).unwrap().permissions().mode() & 0o777, 0o640);
        assert_eq!(fs::read_to_string(tmp.join("victim")).unwrap(), "keep\n");
        // Already right, but a link: its target's mode isn't changed.
        fs::set_permissions(tmp.join("victim"), fs::Permissions::from_mode(0o644)).unwrap();
        let victim = hash(&tmp.join("victim")).unwrap();
        std::os::unix::fs::symlink(tmp.join("victim"), tmp.join("etc/y.conf")).unwrap();
        let _ = place(&tmp.join("victim"), &tmp.join("etc/y.conf"), &victim, None, Some(0o600), &mut Vec::new());
        assert_eq!(fs::metadata(tmp.join("victim")).unwrap().permissions().mode() & 0o777, 0o644);
        let _ = fs::remove_dir_all(&tmp);
    }

    /// A file that goes restarts what it did as it came: sshd reads its settings without it.
    #[test]
    fn a_file_that_goes_restarts_too() {
        let file = |p: &str, unit: &str| EtcFile { path: p.into(), hash: String::new(), mode: None, on_change: OnChange { reload: Vec::new(), restart: vec![unit.into()] } };
        let state = |f: Vec<EtcFile>| EtcState { path: String::new(), files: f, secrets: Vec::new() };
        let (was, new) = (state(vec![file("/etc/a", "a.service"), file("/etc/b", "old.service")]), state(vec![file("/etc/b", "b.service")]));
        let changed = ["/etc/a".to_string(), "/etc/b".to_string()];
        assert_eq!(restarts(&changed, Some(&new), Some(&was)), ["a.service", "b.service"]);
        assert_eq!(restarts(&changed[1..], Some(&new), Some(&was)), ["b.service"]);
        assert_eq!(restarts(&changed, None, Some(&was)), ["a.service", "old.service"]);
    }

    /// A sealed file is opened as it's written, private, and is never in the store; its removal
    /// brings back what was there.
    #[test]
    fn a_secret_file_is_opened_into_place() {
        let tmp = std::env::temp_dir().join(format!("nami-etc-secret-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let (root, var) = (tmp.join("root"), tmp.join("var"));
        fs::create_dir_all(root.join("etc/app")).unwrap();
        fs::create_dir_all(&var).unwrap();
        fs::write(root.join("etc/app/env"), "before\n").unwrap();
        let id = tmp.join("age.key");
        let public = crate::secrets::make_age_key(&id, "a test's").unwrap();
        let keys = crate::secrets::Keys::file(&id).unwrap();
        let secret = |plain: &str| EtcSecret { path: "/etc/app/env".into(), content: Value::String(crate::secrets::marked_for(plain, &public)), text: false, mode: 0o640, owner: None, group: None, on_change: OnChange::default() };
        let write = |s: &EtcSecret| {
            let Wrote::Known(wrote) = Wrote::read(&var) else { panic!() };
            let mut said = Vec::new();
            let files = SecretFiles { new: vec![(s, s.render(&keys).unwrap(), (0, 0))], wrote }.remove_old(&root, &mut said).unwrap();
            files.write(&root, &var, &mut said).unwrap();
            said
        };
        let first = secret("TOKEN=one\n");
        assert!(!first.in_place(&root.join("etc/app/env"), &Wrote::read(&var), Some(&keys)));
        let said = write(&first);
        assert!(said.iter().any(|l| l == "wrote /etc/app/env") && said.iter().any(|l| l.contains("it was there before")), "{said:?}");
        let f = root.join("etc/app/env");
        assert_eq!(fs::read_to_string(&f).unwrap(), "TOKEN=one\n");
        assert_eq!(fs::metadata(&f).unwrap().permissions().mode() & 0o7777, 0o640);
        assert_eq!(fs::metadata(secrets_file(&var)).unwrap().permissions().mode() & 0o7777, 0o600);
        assert!(!fs::read_to_string(secrets_file(&var)).unwrap().contains("TOKEN"));
        // (Owner aside: a test isn't root.) The same secret sealed again is in place; another isn't.
        if !crate::profile::is_root() {
            assert!(first.in_place(&f, &Wrote::read(&var), None));
            assert!(secret("TOKEN=one\n").in_place(&f, &Wrote::read(&var), Some(&keys)));
            assert!(!secret("TOKEN=two\n").in_place(&f, &Wrote::read(&var), Some(&keys)));
            fs::write(&f, "edited\n").unwrap();
            assert!(!first.in_place(&f, &Wrote::read(&var), Some(&keys)));
            fs::write(&f, "TOKEN=one\n").unwrap();
        }
        // A file git's filter sealed: its text, its sealed values opened.
        let sealed = crate::secrets::marked_for("hunter2", &public);
        let text = format!("user=ada\npassword={}{}\n", crate::home_secrets::SEALED, crate::secrets::marked(&sealed).unwrap());
        let two = EtcSecret { content: Value::String(text), text: true, ..secret("") };
        assert_eq!(String::from_utf8(two.render(&keys).unwrap()).unwrap(), "user=ada\npassword=hunter2\n");
        // Gone from the file: gone, and what was there is back.
        let Wrote::Known(wrote) = Wrote::read(&var) else { panic!() };
        SecretFiles { new: Vec::new(), wrote }.remove_old(&root, &mut Vec::new()).unwrap();
        assert_eq!(fs::read_to_string(&f).unwrap(), "before\n");
        fs::remove_dir_all(&tmp).unwrap();
    }

    #[test]
    fn only_etc_and_not_the_dangerous_parts() {
        assert_eq!(check_path("/etc//ssh/sshd_config.d/10-nami.conf").unwrap(), "/etc/ssh/sshd_config.d/10-nami.conf");
        for (p, says) in [
            ("etc/x", "absolute"),
            ("/usr/local/x", "only files under /etc"),
            ("/etc", "only files under /etc"),
            ("/etc/../root/x", "'..'"),
            ("/etc/passwd", "user accounts"),
            ("/etc/sudoers", "sudoers.d"),
            ("/etc/fstab", "booting"),
            ("/etc/nami/system.nami", "nami's own"),
            ("/etc/systemd/system/x.service", "use `services`"),
        ] {
            let e = check_path(p).unwrap_err().to_string();
            assert!(e.contains(says), "{p}: {e}");
        }
        assert!(check_path("/etc/sudoers.d/90-ops").is_ok());
        assert!(check_path("/etc/passwd.d/x").is_ok()); // only the file itself (and what's under it)
    }

    #[test]
    fn mode_wrapper() {
        let v: Value = serde_yaml::from_str("content: hi\nmode: \"0440\"").unwrap();
        let (c, m) = unwrap_options(&v).unwrap();
        assert_eq!((c.as_str(), m), (Some("hi"), Some(0o440)));
        let settings: Value = serde_yaml::from_str("port: 8080").unwrap();
        assert_eq!(unwrap_options(&settings).unwrap(), (settings.clone(), None));
        // reload: and restart: are the file's options, not its content.
        let v: Value = serde_yaml::from_str("source: ./x\nmode: \"0600\"\nreload: nmcli connection reload\nrestarts: [a.service]").unwrap();
        assert_eq!(unwrap_options(&v).unwrap(), (serde_yaml::from_str("source: ./x").unwrap(), Some(0o600)));
        assert_eq!(on_change_of(&v).unwrap(), OnChange { reload: vec!["nmcli connection reload".into()], restart: vec!["a.service".into()] });
        let v: Value = serde_yaml::from_str("source: ./x\nrestart: sshd.service").unwrap();
        assert_eq!(on_change_of(&v).unwrap().restart, vec!["sshd.service"]);
        assert!(on_change_of(&serde_yaml::from_str("content: x\nrestart: two words").unwrap()).is_err());
        assert!(on_change_of(&settings).unwrap().is_empty());
        assert!(unwrap_options(&serde_yaml::from_str("content: x\nmode: \"4755\"").unwrap()).is_err());
        let dark: Value = serde_yaml::from_str("mode: dark").unwrap();
        assert_eq!(unwrap_options(&dark).unwrap(), (dark.clone(), None));
        let old: Value = serde_yaml::from_str("content: x\nrestart: [b.service]").unwrap();
        assert_eq!(on_change_of(&old).unwrap().restart, vec!["b.service"]);
        // The options are the same everywhere; each place refuses what isn't its.
        let y = |s: &str| serde_yaml::from_str::<Value>(s).unwrap();
        assert!(unwrap_options(&y("content: x\nmutable: true")).unwrap_err().to_string().contains("mutable: is for a file in someone's home"));
        assert!(check_options(&y("content: x\nowner: ada"), true).unwrap_err().to_string().contains("owner: is for the computer's files in /etc"));
        assert!(check_options(&y("content: x\nrestarts: a.service"), true).is_err());
        assert!(check_options(&y("content: x\nmode: \"0400\"\nmutable: true"), true).is_ok());
        assert!(check_options(&y("content: x\nsource: ./y"), true).is_err());
    }

    #[test]
    fn backup_and_restore() {
        let tmp = std::env::temp_dir().join(format!("nami-etc-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let (root, var) = (tmp.join("root"), tmp.join("var"));
        fs::create_dir_all(root.join("etc/myapp")).unwrap();
        fs::write(root.join("etc/myapp/app.conf"), "theirs\n").unwrap();
        let generation = |n: u32, text: &str, mode: Option<u32>| -> (PathBuf, EtcState) {
            let base = tmp.join(format!("gen{n}"));
            fs::create_dir_all(base.join("myapp")).unwrap();
            fs::write(base.join("myapp/app.conf"), text).unwrap();
            let file = EtcFile { path: "/etc/myapp/app.conf".into(), hash: hash(&base.join("myapp/app.conf")).unwrap(), mode, on_change: OnChange::default() };
            (base, EtcState { path: String::new(), files: vec![file], secrets: Vec::new() })
        };
        let dest = root.join("etc/myapp/app.conf");
        let backup = root.join("etc/myapp/app.conf.nami-backup");

        let (b1, s1) = generation(1, "port = 1\n", Some(0o640));
        assert_eq!(describe(&root, &var, Some(&s1)), vec!["write /etc/myapp/app.conf (the file there is kept as /etc/myapp/app.conf.nami-backup)"]);
        assert_eq!(changes(&root, &var, Some(&s1)), vec!["/etc/myapp/app.conf"]);
        let said = activate(&root, &var, &b1, Some(&s1)).unwrap();
        assert!(said.iter().any(|s| s.contains("it was there before")), "{said:?}");
        assert_eq!(fs::read_to_string(&dest).unwrap(), "port = 1\n");
        assert_eq!(fs::metadata(&dest).unwrap().permissions().mode() & 0o777, 0o640);
        assert_eq!(fs::read_to_string(&backup).unwrap(), "theirs\n");
        assert_eq!(status(&root, Some(&s1)), vec![("/etc/myapp/app.conf".to_string(), false)]);
        assert!(describe(&root, &var, Some(&s1)).is_empty());
        assert!(changes(&root, &var, Some(&s1)).is_empty());

        // A new generation replaces nami's own (untouched) file without a backup.
        let (b2, s2) = generation(2, "port = 2\n", None);
        activate(&root, &var, &b2, Some(&s2)).unwrap();
        assert_eq!(fs::read_to_string(&dest).unwrap(), "port = 2\n");
        assert_eq!(fs::metadata(&dest).unwrap().permissions().mode() & 0o777, 0o644);
        assert!(!root.join("etc/myapp/app.conf.nami-backup-1").exists());

        // Changed by hand, then the spec changes: the edit is moved aside.
        fs::write(&dest, "edited\n").unwrap();
        assert_eq!(status(&root, Some(&s2)), vec![("/etc/myapp/app.conf".to_string(), true)]);
        activate(&root, &var, &b1, Some(&s1)).unwrap();
        assert_eq!(fs::read_to_string(root.join("etc/myapp/app.conf.nami-backup-1")).unwrap(), "edited\n");
        assert_eq!(fs::read_to_string(&dest).unwrap(), "port = 1\n");

        // No longer managed: the original comes back.
        assert_eq!(describe(&root, &var, None), vec!["remove /etc/myapp/app.conf"]);
        assert_eq!(changes(&root, &var, None), vec!["/etc/myapp/app.conf"]);
        activate(&root, &var, &b1, None).unwrap();
        assert_eq!(fs::read_to_string(&dest).unwrap(), "theirs\n");
        assert!(!backup.exists());
        assert!(load(&state_file(&var)).is_empty());

        // Managed, written anew by its own reload, and gone back from: what was there comes back, or
        // the change before's.
        activate(&root, &var, &b1, Some(&s1)).unwrap();
        fs::write(&dest, "port=1\n").unwrap();
        as_left(&root, &var).unwrap();
        activate(&root, &var, &b1, None).unwrap();
        assert_eq!(fs::read_to_string(&dest).unwrap(), "theirs\n");
        assert!(!backup.exists());
        activate(&root, &var, &b1, Some(&s1)).unwrap();
        activate(&root, &var, &b2, Some(&s2)).unwrap();
        fs::write(&dest, "port=2\n").unwrap();
        as_left(&root, &var).unwrap();
        activate(&root, &var, &b1, Some(&s1)).unwrap();
        assert_eq!(fs::read_to_string(&dest).unwrap(), "port = 1\n");
        assert_eq!(fs::read_dir(root.join("etc/myapp")).unwrap().count(), 3, "app.conf, theirs, and the edit from before");
        activate(&root, &var, &b1, None).unwrap();

        // Managed again, edited, then unmanaged: the edit stays.
        activate(&root, &var, &b1, Some(&s1)).unwrap();
        fs::write(&dest, "mine now\n").unwrap();
        let said = activate(&root, &var, &b1, None).unwrap();
        assert!(said.iter().any(|s| s.contains("kept /etc/myapp/app.conf")), "{said:?}");
        assert_eq!(fs::read_to_string(&dest).unwrap(), "mine now\n");
        fs::remove_dir_all(&tmp).unwrap();
    }
}
