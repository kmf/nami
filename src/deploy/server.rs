//! `nami deploy-server <op>`: a server's side of `nami deploy`, run over ssh as root, or by nami's
//! daemon for an administrator. Its files are in /nami/state/deploy:
//!
//! - `trees/<hash>/`: what was sent, unpacked: `repo/` and `layers/`.
//! - `jobs/<id>/`: one deploy: its request, its state, its log, and what was there before.
//! - `current.json`: the deploy the server has, for `nami deploy status`.
//!
//! A change is made by a process of its own ([`run`]), which outlives the ssh connection, the
//! daemon and the deployer. Made, it waits to be reached over a new connection; not reached in
//! time, it goes back to the change and the files before. One whose process died part way (a
//! restart) goes back as nami's daemon starts ([`recover`]).

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, ensure, Context, Result};
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::wire::{self, Apply, Deployed, Hello, Locked, Phase, Planned, State, Status, Tree, Wait};
use super::{path_ok, Origin, Staged};
use crate::cmd::apply::{apply_config_with, plan_built};
use crate::errors::{coded, reasoned, Code};
use crate::index::Index;
use crate::profile::Profiles;
use crate::store::Store;
use crate::{config, etc, lock, profile};

/// What `nami deploy-server` takes; the daemon runs these for an administrator, nothing else.
pub const OPS: &[&str] = &["hello", "has", "receive", "plan", "lock", "apply", "wait", "confirm", "status"];

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;

/// Units a server is reached by: those running before a change run again when it goes back.
const REACHED_BY: &[&str] = &["ssh.service", "sshd.service", "ssh.socket", "sshd.socket", "systemd-networkd.service", "NetworkManager.service", "networking.service"];

/// Trees and jobs kept besides those in use.
const KEEP: usize = 5;

fn dir(root: &Path) -> PathBuf {
    crate::layout::state(&crate::migrate::var_dir(root)).join("deploy")
}

fn is_hex(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// `deploy-server <op> [--base64]`, as the daemon may run it.
pub fn args_ok(args: &[String]) -> Result<()> {
    let ok = args.get(1).is_some_and(|op| OPS.contains(&op.as_str())) && args.len() <= 3 && args.get(2).is_none_or(|a| a == "--base64");
    ensure!(ok, "nami deploy-server is nami deploy's, on a server");
    Ok(())
}

/// The command. Not root: the daemon runs it, for an administrator it serves without asking.
pub fn command(root: &Path, op: &str, id: Option<&str>, base64: bool) -> Result<()> {
    if op == "run" {
        ensure!(profile::is_root(), "nami deploy-server run is a deploy's own process, as root");
        return run(root, id.context("which deploy?")?);
    }
    ensure!(OPS.contains(&op), "nami deploy-server is nami deploy's, on a server");
    let mut input = Vec::new();
    std::io::stdin().lock().take(wire::MAX_TREE + (1 << 20)).read_to_end(&mut input)?;
    if base64 {
        input = B64.decode(String::from_utf8_lossy(&input).trim()).context("the request doesn't read")?;
    }
    // (Its state is for anyone on the server to read.)
    if !profile::is_root() && op != "status" {
        let said = B64.encode(&input);
        // The daemon reads one line, of at most 16 MB.
        if said.len() > (15 << 20) {
            return answer(Err(coded(Code::NeedsAdmin, "the server's files are over 11 MB, the most nami's daemon takes: connect as root, or allow sudo without a password for `/nami/bin/nami deploy-server`")));
        }
        // SAFETY: nothing else runs in this process yet.
        unsafe { std::env::set_var("NAMI_NONINTERACTIVE", "1") };
        let args = ["deploy-server".to_string(), op.to_string(), "--base64".to_string()];
        let code = crate::daemon::client::run_with(&crate::store::daemon_socket(root), &args, Path::new("/"), Some(said)).or_else(|e| answer(Err(e)).map(|_| 1))?;
        std::process::exit(code);
    }
    let end = input.iter().position(|b| *b == b'\n').unwrap_or(input.len());
    let request: Value = serde_json::from_slice(&input[..end]).unwrap_or(Value::Null);
    let body = input.get(end + 1..).unwrap_or_default();
    // What nami says along the way goes to stderr: stdout is for the answer.
    crate::errors::stdout_aside();
    let result = one(root, op, request, body);
    crate::errors::stdout_back();
    answer(result)
}

fn answer(r: Result<Value>) -> Result<()> {
    let v = match r {
        Ok(v) => json!({ "ok": v }),
        Err(e) => crate::errors::json_with_args(&e, &[]),
    };
    println!("{}{v}", wire::MARK);
    std::io::stdout().flush()?;
    if v.get("error").is_some() {
        std::process::exit(1);
    }
    Ok(())
}

fn one(root: &Path, op: &str, request: Value, body: &[u8]) -> Result<Value> {
    fn read<T: serde::de::DeserializeOwned>(v: Value) -> Result<T> {
        serde_json::from_value(v).context("the request isn't one this nami knows")
    }
    Ok(match op {
        "hello" => serde_json::to_value(hello(root)?)?,
        "has" => json!(tree_dir(root, &read::<Tree>(request)?.tree)?.is_dir()),
        "receive" => {
            receive(root, &read::<Tree>(request)?.tree, body)?;
            Value::Null
        }
        "plan" => serde_json::to_value(plan(root, &read(request)?)?)?,
        "lock" => serde_json::to_value(complete(root, &read(request)?)?)?,
        "apply" => serde_json::to_value(start(root, &read(request)?)?)?,
        "wait" => serde_json::to_value(wait(root, &read(request)?)?)?,
        "confirm" => serde_json::to_value(confirm(root, &read(request)?)?)?,
        "status" => serde_json::to_value(status(root)?)?,
        _ => bail!("nami deploy-server is nami deploy's, on a server"),
    })
}

fn hello(root: &Path) -> Result<Hello> {
    recover(root);
    Ok(Hello {
        protocol: wire::PROTOCOL,
        nami: env!("CARGO_PKG_VERSION").into(),
        system: crate::index::SYSTEM.into(),
        nami_os: crate::nami_os::here(),
        systemd: root.join("run/systemd/system").is_dir(),
        busy: running(root).map(|j| j.busy()),
    })
}

// ---------- The files sent ----------

fn tree_dir(root: &Path, tree: &str) -> Result<PathBuf> {
    ensure!(is_hex(tree, 64), "{tree:?} isn't a hash");
    Ok(dir(root).join("trees").join(tree))
}

/// A folder of root's alone.
fn private_dir(d: &Path) -> Result<()> {
    std::fs::create_dir_all(d).with_context(|| format!("making {}", d.display()))?;
    std::fs::set_permissions(d, std::fs::Permissions::from_mode(0o700))?;
    Ok(())
}

fn receive(root: &Path, tree: &str, body: &[u8]) -> Result<()> {
    let dest = tree_dir(root, tree)?;
    if dest.is_dir() {
        return Ok(());
    }
    std::fs::create_dir_all(dir(root))?;
    let trees = dir(root).join("trees");
    private_dir(&trees)?;
    let mut nar = Vec::new();
    zstd::Decoder::new(body)?.take(wire::MAX_TREE + 1).read_to_end(&mut nar).context("the files don't unpack")?;
    ensure!(nar.len() as u64 <= wire::MAX_TREE, "the files sent are over {}", crate::tell::size(wire::MAX_TREE));
    ensure!(super::repo::tree_id(&nar) == tree, "the files that arrived aren't those that were sent");
    let part = trees.join(format!(".part-{}", std::process::id()));
    let _ = crate::store::remove_tree(&part);
    crate::nar::unpack(&mut &nar[..], &part)?;
    let checked = check_tree(&part, Path::new(""));
    if let Err(e) = checked.and_then(|_| std::fs::rename(&part, &dest).map_err(Into::into)) {
        let _ = crate::store::remove_tree(&part);
        return Err(e);
    }
    Ok(())
}

/// Every name plain, every link inside its part (`repo/`, or a repo in `layers/`).
fn check_tree(top: &Path, rel: &Path) -> Result<()> {
    for e in std::fs::read_dir(top.join(rel))? {
        let e = e?;
        let at = rel.join(e.file_name());
        let name = at.to_str().filter(|n| path_ok(n)).ok_or_else(|| anyhow!("a file sent has a name nami doesn't take: {:?}", super::clean(&at.to_string_lossy())))?;
        let kind = e.file_type()?;
        if kind.is_dir() {
            check_tree(top, &at)?;
        } else if kind.is_symlink() {
            let to = std::fs::read_link(e.path())?;
            let part = if name.starts_with("layers/") { 2 } else { 1 };
            let inside = name.splitn(part + 1, '/').nth(part).unwrap_or_default();
            ensure!(!inside.is_empty() && to.to_str().is_some_and(|t| super::link_ok(inside, t)), "{name} is a link that leads out of the files sent");
        }
    }
    Ok(())
}

fn files_in(top: &Path) -> Result<Vec<String>> {
    fn go(top: &Path, rel: &Path, out: &mut Vec<String>) -> Result<()> {
        for e in std::fs::read_dir(top.join(rel))? {
            let e = e?;
            let at = rel.join(e.file_name());
            if e.file_type()?.is_dir() { go(top, &at, out)? } else { out.extend(at.to_str().map(String::from)) }
        }
        Ok(())
    }
    let mut out = Vec::new();
    go(top, Path::new(""), &mut out)?;
    out.sort();
    Ok(out)
}

/// Every nami.lock among sent files, by its path in the repo.
fn locks_in(repo: &Path) -> Result<BTreeMap<String, String>> {
    Ok(files_in(repo)?.into_iter().filter(|f| f.rsplit('/').next() == Some("nami.lock")).filter_map(|f| Some((f.clone(), std::fs::read_to_string(repo.join(&f)).ok()?))).collect())
}

// ---------- Plans ----------

/// The folder a server's config is in: /etc/nami-config, as `nami apply <repo>` has it.
fn config_folder(root: &Path) -> PathBuf {
    let etc = root.join("etc");
    if !etc.join("nami-config").exists() && etc.join("tray-config").is_dir() { etc.join("tray-config") } else { etc.join("nami-config") }
}

/// Until dropped: this nami plans or applies files sent for `server`.
struct Deploying;

impl Deploying {
    fn begin(root: &Path, tree: &str, server: &str) -> Result<(Deploying, PathBuf)> {
        ensure!(super::host_ok(server), "{server:?} isn't a server's name");
        let top = tree_dir(root, tree)?;
        ensure!(top.is_dir(), "the files to plan aren't here");
        let from = top.join("repo").canonicalize()?;
        super::ACTIVE.store(true, Ordering::Relaxed);
        *super::NAME.lock().unwrap_or_else(|e| e.into_inner()) = Some(server.to_string());
        *super::STAGED.lock().unwrap_or_else(|e| e.into_inner()) = Some(Staged { from: from.clone(), to: config_folder(root) });
        // Pinned repos' files come with the rest: the server needn't reach where they're from.
        // SAFETY: called before this process starts a thread.
        unsafe { std::env::set_var("NAMI_LAYERS_DIR", top.join("layers")) };
        crate::layers::set_mode(crate::layers::Mode::Locked);
        let file = crate::oldnames::find_in(&from.join(server), config::SYSTEM_FILE);
        ensure!(file.is_file(), "{server} has no {}", config::SYSTEM_FILE);
        Ok((Deploying, file))
    }
}

impl Drop for Deploying {
    fn drop(&mut self) {
        super::ACTIVE.store(false, Ordering::Relaxed);
        *super::STAGED.lock().unwrap_or_else(|e| e.into_inner()) = None;
        *super::NAME.lock().unwrap_or_else(|e| e.into_inner()) = None;
        crate::after_apply::set_deploying(false);
    }
}

/// The catalog a deploy's nami.lock names, wherever this server's own has moved on to: a package
/// folder builds the same on every server, and a new name is found in the same catalog.
pub fn pinned_index(store: &Store, lock: &lock::Lock, locked: bool) -> Result<Option<Index>> {
    let Some(c) = &lock.catalog else { return Ok(Index::load(store).ok()) };
    match Index::load_pinned(store, &c.sha256, c.source_for(store).as_deref()) {
        Ok(i) => Ok(Some(i)),
        // (Packages that are locked and in a binary cache need no catalog.)
        Err(e) if locked => {
            eprintln!("nami.lock's catalog isn't to be had here: {e:#}");
            Ok(None)
        }
        Err(e) => Err(e).context("nami.lock's catalog"),
    }
}

/// A plan's words for its files: their places as the computer's.
fn placed(root: &Path, tree: &str, v: &mut Value) {
    let (from, to) = (tree_dir(root, tree).map(|t| t.join("repo").display().to_string()).unwrap_or_default(), config_folder(root).display().to_string());
    fn go(v: &mut Value, from: &str, to: &str) {
        match v {
            Value::String(s) if s.contains(from) => *s = s.replace(from, to),
            Value::Array(l) => l.iter_mut().for_each(|v| go(v, from, to)),
            Value::Object(m) => m.values_mut().for_each(|v| go(v, from, to)),
            _ => {}
        }
    }
    if !from.is_empty() {
        go(v, &from, &to);
    }
}

/// The same for an error, whose text is all the deployer sees.
fn placed_error(root: &Path, tree: &str, e: anyhow::Error) -> anyhow::Error {
    let mut v = crate::errors::json_with_args(&e, &[]);
    placed(root, tree, &mut v);
    let (code, _) = crate::errors::classify(&e);
    let e = &v["error"];
    let reason = e["reason"].as_str().and_then(|r| crate::errors::REASONS.iter().find(|(w, ..)| *w == r)).map(|(w, ..)| *w);
    let data: serde_json::Map<String, Value> = e.as_object().into_iter().flatten().filter(|(k, _)| !["code", "reason", "message", "hint"].contains(&k.as_str())).map(|(k, v)| (k.clone(), v.clone())).collect();
    anyhow::Error::new(crate::errors::Coded { code, message: e["message"].as_str().unwrap_or_default().to_string(), hint: e["hint"].as_str().map(String::from), reason, data: Some(Value::Object(data)) })
}

fn plan(root: &Path, t: &Tree) -> Result<Planned> {
    ensure!(!crate::nami_os::here(), "on namiOS, system.nami is the whole system, which nami deploy doesn't plan yet");
    plan_here(root, t).map_err(|e| placed_error(root, &t.tree, e))
}

fn plan_here(root: &Path, t: &Tree) -> Result<Planned> {
    let store = Store::open_direct(root, true)?;
    let profiles = Profiles::system(&store);
    let (_deploying, file) = Deploying::begin(root, &t.tree, &t.server)?;
    let repo = tree_dir(root, &t.tree)?.join("repo");
    let before = locks_in(&repo)?;
    let text = std::fs::read_to_string(&file)?;
    let mut out = Planned::default();
    // (Its name in the repo is its hostname already, or the person's choice: nothing left out.)
    let named = config::parse_config(&text, config::SYSTEM_FILE).ok().and_then(|c| c.os).and_then(|o| o.hostname).as_deref() == Some(t.server.as_str());
    out.notes = config::not_on_this_distro(&text, crate::machine::distro_name().as_deref(), None).into_iter().map(|d| d.message).filter(|m| !(named && m.starts_with("`hostname`"))).collect();
    let made = plan_built(&store, &profiles, &file, true, false);
    let after = locks_in(&repo)?;
    if after != before {
        // A package folder's sources, pinned as they were fetched: for the repo to have, not only here.
        let _ = crate::store::remove_tree(&tree_dir(root, &t.tree)?);
        out.incomplete = Some("a package folder's nami.lock has no checksum for what it downloads".into());
        return Ok(out);
    }
    let plan = match made {
        Ok((p, _)) => p,
        Err(e) => {
            let words = format!("{e:#}");
            if words.contains("without --locked") {
                out.incomplete = Some(words.split(';').next().unwrap_or(&words).to_string());
                return Ok(out);
            }
            return Err(e);
        }
    };
    let now = current(root);
    // (What was deployed before it was committed is recorded as the commit's, once it is.)
    out.in_use = !plan.changes && now.is_some_and(|n| n.origin.tree == t.tree && n.change == profiles.current_generation() && (t.dirty || !n.origin.dirty) && config_drift(root, &n).is_empty());
    if t.agent.is_some() && !out.in_use {
        (out.agent_refused, out.agent_rules) = agent_refused(&store, &profiles, &file)?;
    }
    // What only namiOS sets up is in the notes, not among what this server will have.
    let left_out = config::only_on_nami_os_keys(&text);
    let mut plan = plan;
    plan.effects.retain(|e| !matches!(&e.effect, crate::effects::Effect::Setting { key, .. } if e.package.is_none() && left_out.contains(key)));
    let mut v = serde_json::to_value(&plan)?;
    placed(root, &t.tree, &mut v);
    out.plan = Some(serde_json::from_value(v)?);
    Ok(out)
}

/// What this server's agents.nami, as it is now, doesn't let an agent deploy of `file`.
fn agent_refused(store: &Store, profiles: &Profiles, file: &Path) -> Result<(Vec<String>, String)> {
    let base = file.parent().context("no folder")?;
    let change = crate::agents::change_in(profiles, file, None, &std::fs::read_to_string(file)?, base, Index::load(store).ok().as_ref())?;
    crate::agents::refuses_deploy(change)
}

/// Every nami.lock of the files sent, with what they lack resolved here. Nothing is changed.
fn complete(root: &Path, t: &Tree) -> Result<Locked> {
    let store = Store::open_direct(root, true)?;
    if t.refresh {
        Index::refresh(&store).context("the newest catalog")?;
    }
    let profiles = Profiles::system(&store);
    let (_deploying, file) = Deploying::begin(root, &t.tree, &t.server)?;
    let top = tree_dir(root, &t.tree)?;
    let repo = top.join("repo");
    let before = locks_in(&repo)?;
    let result = plan_built(&store, &profiles, &file, false, false).and_then(|(plan, built)| {
        // One that's in no catalog can't be locked: an apply here would leave it out.
        let gone: Vec<&str> = plan.warnings.iter().filter_map(|w| w["message"].as_str()).filter(|m| m.contains("isn't in the catalog") || m.contains("no binary cache has it")).collect();
        if !gone.is_empty() {
            return Err(coded(Code::NotFound, gone.join("; ")));
        }
        let mut locks = locks_in(&repo)?;
        let own = lock::path_for(&file).strip_prefix(repo.canonicalize()?).ok().and_then(|p| p.to_str()).map(String::from).context("nami.lock isn't among the files")?;
        locks.insert(own, lock::text_for(&built.lock, crate::index::SYSTEM)?);
        locks.retain(|k, v| before.get(k) != Some(v));
        Ok(Locked { locks })
    });
    // (Sent again with its locks: this one was only to find them.)
    let _ = crate::store::remove_tree(&top);
    result.map_err(|e| placed_error(root, &t.tree, e))
}

// ---------- A change ----------

/// The process that makes a deploy's change: its number may be another's after a restart.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct Runner {
    pid: u32,
    started: String,
    boot: String,
}

impl Runner {
    fn me() -> Runner {
        let pid = std::process::id();
        Runner { pid, started: crate::sys::process_start(pid).unwrap_or_default(), boot: boot_id() }
    }

    fn alive(&self) -> bool {
        self.boot == boot_id() && !self.started.is_empty() && crate::sys::process_start(self.pid).as_ref() == Some(&self.started)
    }
}

fn boot_id() -> String {
    std::fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap_or_default().trim().to_string()
}

/// A job's file: its state, and what going back needs.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Record {
    state: State,
    /// When it goes back unless it's confirmed, in Unix seconds.
    deadline: u64,
    runner: Option<Runner>,
    made: u64,
    /// Units to start again when it goes back.
    ran: Vec<String>,
    /// Commands to run again when it goes back: its files' `reload`.
    #[serde(default)]
    reload: Vec<String>,
    /// /etc files as they were, but for nami's record of them: in the job's `files/`, in this order.
    files: Vec<String>,
    /// The switch to the change began.
    began: bool,
}

impl Record {
    /// Over, with this error: gone back, or never begun, or stuck between.
    fn settle(&mut self, e: &anyhow::Error) {
        let e = crate::errors::json_with_args(e, &[])["error"].clone();
        self.state.phase = if e["reason"] == "go_back_failed" { Phase::Stuck } else if self.began { Phase::WentBack } else { Phase::Failed };
        self.state.error = Some(e);
    }
}

struct Job {
    dir: PathBuf,
    request: Apply,
    record: Record,
}

impl Job {
    fn at(root: &Path, id: &str) -> Result<Job> {
        ensure!(is_hex(id, 16), "{id:?} isn't a deploy");
        let dir = dir(root).join("jobs").join(id);
        let read = |f: &str| std::fs::read(dir.join(f)).map_err(|_| coded(Code::NotFound, format!("this server has no deploy {id}")));
        Ok(Job { request: serde_json::from_slice(&read("request.json")?)?, record: serde_json::from_slice(&read("state.json")?)?, dir })
    }

    fn save(&self) -> Result<()> {
        crate::secrets::install_file(&self.dir.join("state.json"), &serde_json::to_vec_pretty(&self.record)?, 0o600)?;
        // On the disk before anyone acts on it: after a power cut, it says what to go back to.
        for p in [self.dir.join("state.json"), self.dir.clone()] {
            std::fs::File::open(&p)?.sync_all().with_context(|| format!("writing {} to the disk", p.display()))?;
        }
        Ok(())
    }

    fn who(&self) -> String {
        let by = &self.request.by;
        super::clean(by.agent.as_deref().or(by.person.as_deref()).unwrap_or("someone"))
    }

    /// Who makes it. One that waits for a deployer that's gone ends by itself: when.
    fn busy(&self) -> String {
        match self.state() {
            State { phase: Phase::Waiting, seconds_left, .. } => format!("{}: it goes back by itself in {seconds_left} s unless it's confirmed", self.who()),
            _ => self.who(),
        }
    }

    fn state(&self) -> State {
        let mut s = self.record.state.clone();
        s.seconds_left = if s.phase == Phase::Waiting { self.record.deadline.saturating_sub(profile::now()) } else { 0 };
        s
    }

    /// Not finished, and its process runs, or is about to (a job is a moment old before it does).
    fn live(&self) -> bool {
        !self.record.state.phase.is_final() && self.record.runner.as_ref().map_or(profile::now().saturating_sub(self.record.made) < 30, Runner::alive)
    }
}

fn jobs(root: &Path) -> Vec<Job> {
    let mut all: Vec<Job> = std::fs::read_dir(dir(root).join("jobs")).into_iter().flatten().flatten().filter_map(|e| Job::at(root, e.file_name().to_str()?).ok()).collect();
    all.sort_by_key(|j| j.record.made);
    all
}

fn running(root: &Path) -> Option<Job> {
    jobs(root).into_iter().find(Job::live)
}

fn new_id() -> Result<String> {
    let mut b = [0u8; 8];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut b)?;
    Ok(b.iter().map(|b| format!("{b:02x}")).collect())
}

/// Begins a deploy, in a process of its own.
fn start(root: &Path, a: &Apply) -> Result<State> {
    ensure!(tree_dir(root, &a.tree)?.is_dir(), "the files to apply aren't here");
    ensure!(is_hex(&a.plan_hash, 64), "{:?} isn't a plan's hash", a.plan_hash);
    let jobs_dir = dir(root).join("jobs");
    std::fs::create_dir_all(dir(root))?;
    private_dir(&jobs_dir)?;
    // One at a time: whoever holds this makes its job.
    let turn = std::fs::File::create(jobs_dir.join("lock"))?;
    turn.lock()?;
    recover(root);
    if let Some(j) = running(root) {
        return Err(coded(Code::Conflict, format!("another deploy is being made here, by {}; nothing was changed", j.busy())));
    }
    let id = new_id()?;
    let dir = jobs_dir.join(&id);
    private_dir(&dir)?;
    let state = State { id: id.clone(), phase: Phase::Applying, before: None, change: None, seconds_left: 0, error: None };
    let job = Job { dir: dir.clone(), request: a.clone(), record: Record { state: state.clone(), deadline: 0, runner: None, made: profile::now(), ran: Vec::new(), reload: Vec::new(), files: Vec::new(), began: false } };
    crate::secrets::install_file(&dir.join("request.json"), &serde_json::to_vec_pretty(a)?, 0o600)?;
    job.save()?;
    detach(root, &id, &dir.join("log"))?;
    Ok(state)
}

/// `nami deploy-server run <id>`, outside of this process's session and (with systemd) of the
/// login's or the daemon's unit, so ending either doesn't end it.
fn detach(root: &Path, id: &str, log: &Path) -> Result<()> {
    let me = crate::cmd::daemon::daemon_program();
    let args = ["deploy-server", "run", "--id", id];
    if root == Path::new("/") && Path::new("/run/systemd/system").is_dir() {
        let unit = format!("nami-deploy-{id}");
        let mut c = Command::new("systemd-run");
        c.args(["--quiet", "--collect", "--no-ask-password", &format!("--unit={unit}"), "--description=A change by nami deploy", &format!("--property=StandardOutput=append:{}", log.display()), &format!("--property=StandardError=append:{}", log.display())]);
        if c.arg("--").arg(&me).args(args).stdin(Stdio::null()).status().is_ok_and(|s| s.success()) {
            return Ok(());
        }
    }
    use std::os::unix::process::CommandExt;
    let out = std::fs::OpenOptions::new().create(true).append(true).open(log)?;
    let mut c = Command::new(&me);
    c.args(args).current_dir("/").stdin(Stdio::null()).stdout(out.try_clone()?).stderr(out);
    // SAFETY: setsid is safe to call between fork and exec.
    unsafe {
        c.pre_exec(|| {
            libc::setsid();
            Ok(())
        })
    };
    c.spawn().context("starting the deploy")?;
    Ok(())
}

/// A deploy's own process.
fn run(root: &Path, id: &str) -> Result<()> {
    let mut job = Job::at(root, id)?;
    ensure!(job.record.runner.is_none() && job.record.state.phase == Phase::Applying, "deploy {id} was begun already");
    job.record.runner = Some(Runner::me());
    job.save()?;
    let by = job.request.by.clone();
    // Who made it, for the change and for the server's agents.nami.
    // SAFETY: this process has no other thread.
    unsafe {
        std::env::set_var("NAMI_NONINTERACTIVE", "1");
        std::env::set_var("NAMI_AGENT", by.agent.as_deref().unwrap_or("none"));
        for (k, v) in [("NAMI_FOR", &by.person), ("NAMI_AGENT_SESSION", &by.session), ("NAMI_WHY", &by.why)] {
            match v {
                Some(v) => std::env::set_var(k, v),
                None => std::env::remove_var(k),
            }
        }
    }
    *super::ORIGIN.lock().unwrap_or_else(|e| e.into_inner()) = Some(job.request.origin.clone());
    let done = make(root, &mut job);
    if let Err(e) = done {
        eprintln!("{e:#}");
        let e = placed_error(root, &job.request.tree, e);
        job.record.settle(&e);
        job.save()?;
    }
    tidy(root);
    Ok(())
}

/// Makes the change, waits to be reached, and goes back when it isn't, or when something fails.
fn make(root: &Path, job: &mut Job) -> Result<()> {
    let a = job.request.clone();
    // Held to the end: nothing else changes the server until the deploy is settled.
    let store = Store::open_direct(root, true)?;
    let profiles = Profiles::system(&store);
    let before = profiles.current_generation();
    job.record.state.before = before;
    let (deploying, staged) = Deploying::begin(root, &a.tree, &a.origin.server)?;
    let (plan, built) = plan_built(&store, &profiles, &staged, true, false)?;
    crate::plan::check(&crate::plan::dir(&store.cache_dir()), &a.plan_hash, &plan)?;
    // The plan said so; the rules here are what decides, before the ones sent are in place.
    if let Some(agent) = &a.by.agent {
        let (no, rules) = agent_refused(&store, &profiles, &staged)?;
        if !no.is_empty() {
            return Err(crate::errors::coded_hint(Code::NeedsPerson, format!("{agent} may not do this without a person: {}. Nothing was changed", no.join("; ")), format!("The rules: {rules}.")));
        }
    }
    // An agent whose rules want a try: this is it. The apply checks that it passed.
    if plan.changes && crate::agents::try_first(true)?.is_some() {
        crate::plan_try::run(&store, &profiles, &plan, &built)?;
    }
    let changed = etc::changes(root, &store.var_dir(), built.etc.as_ref());
    let was = profiles.current()?.and_then(|m| m.etc);
    job.record.ran = running_units(REACHED_BY.iter().map(|u| u.to_string()).chain(etc::restarts(&changed, built.etc.as_ref(), was.as_ref())));
    job.record.reload = etc::reloads(&changed, built.etc.as_ref(), was.as_ref());
    job.record.files = changed;
    keep_before(root, job)?;
    keep_room(&job.dir).context("keeping room to go back in")?;
    to_disk();
    job.record.began = true;
    job.save()?;
    let made = (|| -> Result<()> {
        let file = lay_out(root, &a.tree, &a.origin.server)?;
        crate::after_apply::set_deploying(true);
        apply_config_with(&store, &profiles, &file, true, false, false)
    })();
    let after = profiles.current_generation();
    if let Err(e) = made {
        // A service failed, and the apply went back by itself; or it stopped after the switch; or
        // before it, and only the files in /etc/nami go back: then nothing was changed.
        let by_itself = crate::errors::json_with_args(&e, &[])["error"]["reason"] == "went_back";
        go_back(root, &store, job, before, after.filter(|_| !by_itself))?;
        job.record.began = by_itself || after != before;
        return Err(e);
    }
    job.record.state.change = after;
    if plan.changes {
        let limit = Duration::from_secs(a.contact_seconds.clamp(5, 600));
        job.record.state.phase = Phase::Waiting;
        job.record.deadline = profile::now() + limit.as_secs();
        job.save()?;
        let (start, sign) = (Instant::now(), job.dir.join("confirmed"));
        while !sign.exists() {
            if start.elapsed() >= limit {
                eprintln!("not reached in {} s: going back", limit.as_secs());
                go_back(root, &store, job, before, after)?;
                drop(deploying);
                return Err(lost(limit.as_secs(), before));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    let _ = std::fs::remove_file(job.dir.join("room"));
    let files = files_in(&tree_dir(root, &a.tree)?.join("repo"))?;
    let mut hashes = BTreeMap::new();
    for f in files {
        if let Ok(data) = std::fs::read(config_folder(root).join(&f)) {
            hashes.insert(f, crate::catalog::sha256_hex(&data));
        }
    }
    let now = Deployed { origin: a.origin.clone(), by: crate::agents::by_now(), at: profile::now(), change: after, files: hashes };
    crate::secrets::install_file(&dir(root).join("current.json"), &serde_json::to_vec_pretty(&now)?, 0o644)?;
    std::fs::set_permissions(dir(root), std::fs::Permissions::from_mode(0o755))?;
    // (The change itself before the word that it stays.)
    to_disk();
    job.record.state.phase = Phase::Deployed;
    job.save()
}

/// Everything written so far, on the disk.
fn to_disk() {
    // SAFETY: takes nothing and can't fail.
    unsafe { libc::sync() };
}

fn lost(seconds: u64, before: Option<u64>) -> anyhow::Error {
    let to = before.map_or("how it was before nami's first change".to_string(), |b| format!("change {b}"));
    reasoned(
        Code::Failed,
        "contact_lost",
        format!("the change was made, and then the server wasn't reached over a new connection within {seconds} s, so it went back to {to}"),
        "The change to its network, firewall or sshd kept new connections out. Its log is in /nami/state/deploy/jobs on the server.",
        json!({ "went_back_to": before }),
    )
}

fn running_units(names: impl Iterator<Item = String>) -> Vec<String> {
    let mut names: Vec<String> = names.collect();
    names.sort();
    names.dedup();
    let out = crate::services::systemctl().arg("is-active").args(&names).output().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    names.into_iter().zip(out.lines()).filter(|(_, s)| *s == "active").map(|(n, _)| n).collect()
}

/// `cp -a`: owners, modes and links as they are.
fn copy_as_is(from: &Path, to: &Path) -> Result<()> {
    let program = crate::daemon::system_program("cp").unwrap_or_else(|| "cp".into());
    let ok = Command::new(program).arg("-a").arg("--").arg(from).arg(to).stdin(Stdio::null()).status().context("running cp")?.success();
    ensure!(ok, "copying {} failed", from.display());
    Ok(())
}

fn remove_any(p: &Path) -> Result<()> {
    match p.symlink_metadata() {
        Ok(m) if m.is_dir() => crate::store::remove_tree(p).with_context(|| format!("removing {}", p.display())),
        Ok(_) => std::fs::remove_file(p).with_context(|| format!("removing {}", p.display())),
        Err(_) => Ok(()),
    }
}

/// The places a deploy writes the computer's config to.
fn config_places(root: &Path) -> [(PathBuf, &'static str); 2] {
    [(root.join("etc/nami"), "nami"), (config_folder(root), "nami-config")]
}

/// What going back may need to write on a disk that filled up meanwhile: a file of that size, taken
/// away as it begins.
const ROOM: libc::off_t = 16 << 20;

fn keep_room(dir: &Path) -> Result<()> {
    let at = dir.join("room");
    let f = std::fs::File::create(&at)?;
    set_aside(f).map_err(|e| {
        let _ = std::fs::remove_file(&at);
        e.into()
    })
}

#[cfg(target_os = "linux")]
fn set_aside(f: std::fs::File) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    // SAFETY: an open file of our own.
    match unsafe { libc::posix_fallocate(f.as_raw_fd(), 0, ROOM) } {
        0 => Ok(()),
        // (A file system that can't set any aside.)
        libc::EINVAL | libc::EOPNOTSUPP => Ok(()),
        e => Err(std::io::Error::from_raw_os_error(e)),
    }
}

/// macOS has no posix_fallocate: the file is written.
#[cfg(not(target_os = "linux"))]
fn set_aside(mut f: std::fs::File) -> std::io::Result<()> {
    use std::io::Read;
    std::io::copy(&mut std::io::repeat(0).take(ROOM as u64), &mut f)?;
    f.sync_all()
}

/// Copies of what the deploy changes, in its job's folder.
fn keep_before(root: &Path, job: &Job) -> Result<()> {
    let kept = job.dir.join("before");
    private_dir(&kept)?;
    for (at, name) in config_places(root) {
        if at.symlink_metadata().is_ok() {
            copy_as_is(&at, &kept.join(name))?;
        }
    }
    let files = job.dir.join("files");
    private_dir(&files)?;
    for (i, f) in job.record.files.iter().enumerate() {
        let at = root.join(f.trim_start_matches('/'));
        if at.symlink_metadata().is_ok() {
            copy_as_is(&at, &files.join(i.to_string()))?;
        }
    }
    Ok(())
}

/// The change before, the config and the /etc files as they were, and the units the server is
/// reached by running. `after`: the change to leave, if it's in use. Each part is tried whatever
/// the one before it did.
fn go_back(root: &Path, store: &Store, job: &Job, before: Option<u64>, after: Option<u64>) -> Result<()> {
    let _ = std::fs::remove_file(job.dir.join("room"));
    let profiles = Profiles::system(store);
    let mut failed = Vec::new();
    let mut part = |what: &str, r: Result<()>| {
        if let Err(e) = r {
            eprintln!("going back: {what}: {e:#}");
            failed.push(format!("{what}: {e:#}"));
        }
    };
    if let Some(a) = after.filter(|a| Some(*a) == profiles.current_generation() && after != before) {
        profiles.stop_leaving(a, before);
        part("the change before", match before {
            Some(b) => profiles.switch_back(b),
            None => profiles.back_to_nothing(),
        });
        crate::after_apply::forget();
    }
    part("the config in /etc/nami", restore_config(root, job));
    let mut restored = false;
    for (i, f) in job.record.files.iter().enumerate() {
        // As it was, a hand's edit too: it may be what kept the server within reach.
        let (at, kept) = (root.join(f.trim_start_matches('/')), job.dir.join("files").join(i.to_string()));
        let same = match (etc::hash(&at), etc::hash(&kept)) {
            (Some(a), Some(b)) => a == b && mode_of(&at) == mode_of(&kept),
            (a, b) => a.is_none() && b.is_none(),
        };
        if !same {
            restored = true;
            part(f, remove_any(&at).and_then(|_| if kept.symlink_metadata().is_ok() { copy_as_is(&kept, &at) } else { Ok(()) }));
        }
    }
    if restored {
        // What read the file the change wrote reads the one from before.
        for line in etc::run_on_change("the files from before", &etc::OnChange { reload: job.record.reload.clone(), restart: Vec::new() }) {
            eprintln!("{line}");
        }
        for u in &job.record.ran {
            let _ = crate::services::systemctl().args(["reset-failed", u]).output();
            let _ = crate::services::systemctl().args(["try-restart", u]).output();
        }
    }
    crate::after_apply::revive(&job.record.ran);
    if failed.is_empty() {
        return Ok(());
    }
    Err(reasoned(
        Code::Failed,
        "go_back_failed",
        format!("the change failed, and it couldn't go back all the way: {}", failed.join("; ")),
        "Look at the server by hand. `nami undo --system` goes back to an earlier change, and the config as it was is in /nami/state/deploy/jobs/<deploy>/before.",
        json!({ "went_back_to": before }),
    ))
}

fn mode_of(p: &Path) -> Option<u32> {
    p.symlink_metadata().ok().map(|m| m.permissions().mode())
}

fn restore_config(root: &Path, job: &Job) -> Result<()> {
    let kept = job.dir.join("before");
    ensure!(kept.is_dir(), "there's no copy of it");
    for (at, name) in config_places(root) {
        let new = at.with_file_name(format!(".{name}.nami-back"));
        remove_any(&new)?;
        if kept.join(name).symlink_metadata().is_ok() {
            copy_as_is(&kept.join(name), &new)?;
        }
        remove_any(&at)?;
        if new.symlink_metadata().is_ok() {
            std::fs::rename(&new, &at)?;
        }
    }
    Ok(())
}

/// Puts sent files in /etc/nami-config, laid out as in the repo, with /etc/nami a link to the
/// server's folder. What the last deploy put there and this one doesn't have goes; anything else
/// there stays. Returns system.nami's place.
fn lay_out(root: &Path, tree: &str, server: &str) -> Result<PathBuf> {
    let top = tree_dir(root, tree)?;
    let repo = top.join("repo");
    let (cfg, link) = (config_folder(root), root.join("etc/nami"));
    let own = cfg.join(server);
    let make = |d: &Path| -> Result<()> {
        let below: Vec<&Path> = d.ancestors().take_while(|a| a.starts_with(&cfg)).collect();
        for a in below.into_iter().rev() {
            match a.symlink_metadata() {
                Ok(m) if m.is_dir() => continue,
                Ok(_) => std::fs::remove_file(a)?,
                Err(_) => {}
            }
            std::fs::create_dir(a).with_context(|| format!("making {}", a.display()))?;
            crate::cmd::setup::share_with_admins(a, 0o2755)?;
        }
        Ok(())
    };
    std::fs::create_dir_all(root.join("etc"))?;
    make(&cfg)?;
    // A folder of its own until now goes where the server's folder is, with what's in it.
    if link.symlink_metadata().is_ok_and(|m| m.is_dir()) && own.symlink_metadata().is_err() {
        std::fs::rename(&link, &own)?;
    }
    make(&own)?;
    let files = files_in(&repo)?;
    let old = current(root).map(|c| c.files).unwrap_or_default();
    for gone in old.keys().filter(|f| path_ok(f) && !files.contains(f)) {
        let _ = std::fs::remove_file(cfg.join(gone));
    }
    // system.nami and nami.lock under another of their names would be read in place of these.
    for name in [config::SYSTEM_FILE, "nami.lock"] {
        for s in crate::oldnames::spellings(name).into_iter().chain([name.to_string()]) {
            if !files.contains(&format!("{server}/{s}")) {
                let _ = std::fs::remove_file(own.join(s));
            }
        }
    }
    // (Where a config repo's checkout was: nami's edits here don't go there any more.)
    let _ = std::fs::remove_file(own.join(".from"));
    for f in &files {
        let (from, to) = (repo.join(f), cfg.join(f));
        make(to.parent().unwrap_or(&cfg))?;
        remove_any(&to)?;
        if from.symlink_metadata()?.is_symlink() {
            std::os::unix::fs::symlink(std::fs::read_link(&from)?, &to)?;
            continue;
        }
        let exec = std::fs::metadata(&from)?.permissions().mode() & 0o111 != 0;
        // (Closed until it has its owner and mode: system.nami has secrets, if sealed ones.)
        crate::secrets::install_file(&to, &std::fs::read(&from)?, 0o600)?;
        if profile::is_system_file(f.rsplit('/').next().unwrap_or(f)) {
            profile::for_admins(&to)?;
        } else {
            std::fs::set_permissions(&to, std::fs::Permissions::from_mode(if exec { 0o755 } else { 0o644 }))?;
        }
    }
    let target = Path::new(cfg.file_name().context("no folder")?).join(server);
    if std::fs::read_link(&link).ok().as_deref() != Some(target.as_path()) {
        if link.symlink_metadata().is_ok_and(|m| m.is_dir()) {
            // The server's folder was there already: what's in the old one is set aside.
            let aside = root.join("etc/nami.before-deploy");
            remove_any(&aside)?;
            std::fs::rename(&link, &aside)?;
        } else {
            let _ = std::fs::remove_file(&link);
        }
        std::os::unix::fs::symlink(&target, &link)?;
    }
    // Pinned repos' files, where nami looks for them from now on.
    let layers = crate::layers::system_dir();
    for e in std::fs::read_dir(top.join("layers")).into_iter().flatten().flatten() {
        let to = layers.join(e.file_name());
        if !to.exists() {
            std::fs::create_dir_all(&layers)?;
            copy_as_is(&e.path(), &to)?;
        }
    }
    let file = crate::oldnames::find_in(&own, config::SYSTEM_FILE);
    Ok(std::fs::canonicalize(&file).unwrap_or(file))
}

/// After `nami undo` to a change a deploy made: that deploy's files again, sets and package
/// folders included. False when they're no longer here.
pub fn undone_to(root: &Path, origin: &Origin) -> Result<bool> {
    if !super::host_ok(&origin.server) || !tree_dir(root, &origin.tree)?.is_dir() {
        return Ok(false);
    }
    lay_out(root, &origin.tree, &origin.server)?;
    Ok(true)
}

fn wait(root: &Path, w: &Wait) -> Result<State> {
    let end = Instant::now() + Duration::from_secs(w.seconds.min(60));
    loop {
        let job = Job::at(root, &w.id)?;
        if !job.live() && !job.record.state.phase.is_final() {
            recover(root);
            return Ok(Job::at(root, &w.id)?.state());
        }
        if Some(job.record.state.phase) != w.from || Instant::now() >= end {
            return Ok(job.state());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The deployer, over a new connection: the change stays.
fn confirm(root: &Path, w: &Wait) -> Result<State> {
    let job = Job::at(root, &w.id)?;
    if job.record.state.phase == Phase::Waiting {
        crate::secrets::install_file(&job.dir.join("confirmed"), b"", 0o600)?;
    }
    wait(root, &Wait { id: w.id.clone(), from: Some(Phase::Waiting), seconds: 20 })
}

/// Deploys whose process ended before they were settled (the server restarted, or it was killed)
/// go back. Called as nami's daemon starts, and before anything else is done here.
pub fn recover(root: &Path) {
    for mut job in jobs(root) {
        if job.record.state.phase.is_final() || job.live() {
            continue;
        }
        let id = job.record.state.id.clone();
        eprintln!("nami deploy: {id} ended part way: going back");
        let r = (|| -> Result<()> {
            if !job.record.began {
                return Ok(());
            }
            let store = Store::open_direct(root, true)?;
            // (Settled by another nami, while this one waited for the store.)
            if Job::at(root, &id)?.record.state.phase.is_final() {
                return Ok(());
            }
            let now = Profiles::system(&store).current_generation();
            go_back(root, &store, &job, job.record.state.before, now)
        })();
        if Job::at(root, &id).is_ok_and(|j| j.record.state.phase.is_final()) {
            continue;
        }
        let before = job.record.state.before;
        let e = match r {
            Ok(()) => reasoned(Code::Failed, "contact_lost", if job.record.began { "the change was being made as its process ended (did the server restart?), so it went back" } else { "its process ended before it changed anything" }, "Deploy again.", json!({ "went_back_to": before })),
            Err(e) => e,
        };
        job.record.settle(&e);
        if let Err(e) = job.save() {
            eprintln!("nami deploy: {id}: {e:#}");
        }
    }
}

/// Removes trees no change here was made from, and old jobs.
fn tidy(root: &Path) {
    let old = |d: &Path, used: &dyn Fn(&str) -> bool| {
        let mut all: Vec<(std::time::SystemTime, PathBuf)> = std::fs::read_dir(d).into_iter().flatten().flatten().filter(|e| e.path().is_dir() && !used(&e.file_name().to_string_lossy())).filter_map(|e| Some((e.metadata().ok()?.created().or_else(|_| e.metadata()?.modified()).ok()?, e.path()))).collect();
        all.sort();
        let extra = all.len().saturating_sub(KEEP);
        for (_, p) in all.into_iter().take(extra) {
            let _ = crate::store::remove_tree(&p);
        }
    };
    let mut used: Vec<String> = current(root).map(|c| c.origin.tree).into_iter().collect();
    if let Ok(store) = Store::open_direct_readonly(root) {
        let p = Profiles::system(&store);
        used.extend(p.generations().unwrap_or_default().into_iter().filter_map(|g| p.manifest(g).ok()?.by?.deploy).map(|o| o.tree));
    }
    used.extend(jobs(root).into_iter().filter(Job::live).map(|j| j.request.tree));
    old(&dir(root).join("trees"), &|n| used.iter().any(|u| u == n));
    let live: Vec<String> = jobs(root).into_iter().filter(Job::live).map(|j| j.record.state.id).collect();
    old(&dir(root).join("jobs"), &|n| live.iter().any(|l| l == n));
}

// ---------- Its state ----------

/// The deploy this server has, if it's been deployed to.
pub fn current(root: &Path) -> Option<Deployed> {
    serde_json::from_slice(&std::fs::read(dir(root).join("current.json")).ok()?).ok()
}

/// The files a deploy put in /etc/nami-config that were changed there since. (One this login may
/// not read is taken to be as it was.)
fn config_drift(root: &Path, d: &Deployed) -> Vec<String> {
    let cfg = config_folder(root);
    let mut out = Vec::new();
    for (f, sha) in d.files.iter().filter(|(f, _)| path_ok(f)) {
        let shown = cfg.join(f);
        match std::fs::read(&shown) {
            Ok(b) if crate::catalog::sha256_hex(&b) == *sha => {}
            Ok(_) => out.push(format!("{} was changed", shown.display())),
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {}
            Err(_) => out.push(format!("{} is gone", shown.display())),
        }
    }
    out
}

fn status(root: &Path) -> Result<Status> {
    let store = Store::open_direct_readonly(root)?;
    let profiles = Profiles::system(&store);
    let deployed = current(root);
    let change = profiles.current_generation();
    let mut drift = Vec::new();
    let manifest = profiles.current()?;
    if let Some(d) = &deployed {
        if d.change != change {
            let by = manifest.as_ref().and_then(|m| m.by.as_ref()).map(|b| b.words()).filter(|w| !w.is_empty()).map(|w| format!(", made {w}")).unwrap_or_default();
            let was = d.change.map_or("none".to_string(), |c| c.to_string());
            drift.push(match change {
                Some(c) if d.change.is_some_and(|w| c < w) => format!("went back to change {c}: the deploy made change {was}"),
                Some(c) => format!("change {c} is in use{by}: the deploy made change {was}"),
                None => format!("no change is in use: the deploy made change {was}"),
            });
        }
        drift.extend(config_drift(root, d));
    }
    if let Some(m) = &manifest {
        drift.extend(etc::status(root, m.etc.as_ref()).into_iter().filter(|(_, changed)| *changed).map(|(p, _)| format!("{p} was changed by hand")));
        if let (Some(units), Some(target)) = (&m.services, profiles.services_target()) {
            let a = crate::services::Activation::new(target, Path::new(""), Some(units), &[]);
            drift.extend(a.plan.describe().into_iter().filter(|l| !l.starts_with('(')).map(|l| format!("its services differ: {l}")));
        }
    }
    let failed = crate::services::systemctl().args(["list-units", "--state=failed", "--plain", "--no-legend", "--no-pager"]).output().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    let failed_units = failed.lines().filter_map(|l| l.split_whitespace().find(|w| w.contains('.')).map(String::from)).collect();
    Ok(Status { nami: env!("CARGO_PKG_VERSION").into(), system: crate::index::SYSTEM.into(), change, deployed, drift, failed_units, busy: running(root).map(|j| j.busy()) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deploy::repo::Scratch;

    fn a_root(name: &str) -> (Scratch, PathBuf) {
        let s = Scratch::new(&std::env::temp_dir(), &format!("nami-deploy-server-{name}")).unwrap();
        let root = s.path().to_path_buf();
        std::fs::create_dir_all(root.join("nami/state")).unwrap();
        std::fs::create_dir_all(root.join("etc")).unwrap();
        (s, root)
    }

    /// Files as a deployer sends them: their NAR, compressed, and its hash.
    fn pack(files: &[(&str, &str)], links: &[(&str, &str)]) -> (String, Vec<u8>) {
        let s = Scratch::new(&std::env::temp_dir(), "nami-deploy-pack").unwrap();
        let top = s.path().join("t");
        std::fs::create_dir_all(top.join("repo")).unwrap();
        std::fs::create_dir_all(top.join("layers")).unwrap();
        for (f, t) in files {
            std::fs::create_dir_all(top.join(f).parent().unwrap()).unwrap();
            std::fs::write(top.join(f), t).unwrap();
        }
        for (f, t) in links {
            std::fs::create_dir_all(top.join(f).parent().unwrap()).unwrap();
            std::os::unix::fs::symlink(t, top.join(f)).unwrap();
        }
        let mut nar = Vec::new();
        crate::nar::dump(&top, &mut nar).unwrap();
        (crate::deploy::repo::tree_id(&nar), zstd::encode_all(&nar[..], 1).unwrap())
    }

    #[test]
    #[cfg_attr(target_os = "macos", ignore = "a Mac is no server, and moves no read-only folder")]
    fn only_the_files_that_were_named_are_taken() {
        let (_s, root) = a_root("receive");
        let (tree, data) = pack(&[("repo/web1/system.nami", "system {\n}\n")], &[("repo/web1/x", "../shared/x"), ("layers/a/b", "c")]);
        receive(&root, &tree, &data).unwrap();
        assert!(tree_dir(&root, &tree).unwrap().join("repo/web1/system.nami").is_file());
        receive(&root, &tree, &data).unwrap();
        let other = "0".repeat(64);
        assert!(receive(&root, &other, &data).unwrap_err().to_string().contains("aren't those that were sent"));
        for bad in ["../../etc", "x", &"g".repeat(64), &format!("{}/..", "0".repeat(61))] {
            assert!(receive(&root, bad, &data).is_err() && tree_dir(&root, bad).is_err(), "{bad}");
        }
        for (at, to) in [("repo/web1/key", "/etc/shadow"), ("repo/web1/key", "../../layers/x"), ("repo/x", ".."), ("layers/a/x", "../b"), ("layers/x", "a")] {
            let (tree, data) = pack(&[], &[(at, to)]);
            assert!(receive(&root, &tree, &data).unwrap_err().to_string().contains("leads out"), "{at} -> {to}");
            assert!(!tree_dir(&root, &tree).unwrap().exists());
        }
        assert_eq!(std::fs::read_dir(dir(&root).join("trees")).unwrap().count(), 1, "nothing half unpacked is left");
    }

    #[test]
    fn the_daemon_runs_a_deploys_ops_alone() {
        let args = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        for op in OPS {
            assert!(args_ok(&args(&["deploy-server", op, "--base64"])).is_ok(), "{op}");
        }
        for bad in [&["deploy-server"][..], &["deploy-server", "run"], &["deploy-server", "run", "--id"], &["deploy-server", "plan", "--id"], &["deploy-server", "plan", "--base64", "x"]] {
            assert!(args_ok(&args(bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_jobs_id_is_never_a_path() {
        let (_s, root) = a_root("ids");
        for bad in ["", "../../x", "0123456789abcde/", "0123456789ABCDEF"] {
            assert!(Job::at(&root, bad).err().unwrap().to_string().contains("isn't a deploy"), "{bad}");
        }
        assert!(Job::at(&root, "0123456789abcdef").err().unwrap().to_string().contains("has no deploy"));
        assert!(is_hex(&new_id().unwrap(), 16));
    }

    /// Going back puts the config and the /etc files as they were, a hand's edits too.
    #[test]
    fn what_was_there_comes_back() {
        let (_s, root) = a_root("back");
        std::fs::create_dir_all(root.join("etc/nami")).unwrap();
        std::fs::write(root.join("etc/nami/system.nami"), "system {\n}\n").unwrap();
        std::fs::create_dir_all(root.join("etc/ssh")).unwrap();
        std::fs::write(root.join("etc/ssh/a.conf"), "Port 22\n").unwrap();
        let jobs = dir(&root).join("jobs/0123456789abcdef");
        private_dir(&jobs).unwrap();
        let state = State { id: "0123456789abcdef".into(), phase: Phase::Applying, before: None, change: None, seconds_left: 0, error: None };
        let job = Job { dir: jobs, request: Apply::default(), record: Record { state, deadline: 0, runner: None, made: 0, ran: Vec::new(), reload: Vec::new(), files: vec!["/etc/ssh/a.conf".into(), "/etc/new".into()], began: true } };
        keep_before(&root, &job).unwrap();
        // What a deploy does: the folder becomes a link, the files change.
        std::fs::rename(root.join("etc/nami"), root.join("etc/other")).unwrap();
        std::fs::create_dir_all(root.join("etc/nami-config/web1")).unwrap();
        std::os::unix::fs::symlink("nami-config/web1", root.join("etc/nami")).unwrap();
        std::fs::write(root.join("etc/ssh/a.conf"), "Port 1\n").unwrap();
        std::fs::write(root.join("etc/new"), "x").unwrap();
        let store = Store::open_direct_readonly(&root).unwrap();
        go_back(&root, &store, &job, None, None).unwrap();
        assert!(root.join("etc/nami").symlink_metadata().unwrap().is_dir());
        assert_eq!(std::fs::read_to_string(root.join("etc/nami/system.nami")).unwrap(), "system {\n}\n");
        assert!(!root.join("etc/nami-config").exists());
        assert_eq!(std::fs::read_to_string(root.join("etc/ssh/a.conf")).unwrap(), "Port 22\n");
        assert!(!root.join("etc/new").exists());
    }

    #[test]
    fn a_job_whose_process_is_gone_isnt_live() {
        let me = Runner::me();
        assert!(me.alive());
        assert!(!Runner { boot: "another start".into(), ..me.clone() }.alive());
        assert!(!Runner { started: "1".into(), ..me }.alive());
    }
}
