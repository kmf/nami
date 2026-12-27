//! `nami deploy` itself, on the person's computer: each server checked and planned, the plans
//! shown, then applied one server first and the rest a few at a time, stopping at a failure.
//!
//! One first: a change that fails, or keeps a server from being reached, is found with one server
//! changed (and gone back). Then [`AT_ONCE`] at a time: fifty servers are done in some thirteen
//! rounds, and no more than that many can fail before the rest is left alone.

use std::collections::{BTreeMap, VecDeque};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{ensure, Context, Result};
use serde::Serialize;
use serde_json::{json, Value};

use super::repo::{choose, Repo, Sent, Server, Uncommitted};
use super::ssh::{Failure, Ssh};
use super::wire::{self, Apply, Hello, Locked, Phase, Planned, State, Status, Tree, Wait};
use super::{clean, commit_words, locks, Origin};
use crate::agents::By;
use crate::errors::{self, coded_hint, reasoned, Code};
use crate::{style, tell};

pub const AT_ONCE: usize = 4;
/// Servers looked at together: nothing is changed on them.
const LOOK_AT_ONCE: usize = 16;
/// How long a changed server waits to be reached again.
const CONTACT: u64 = 60;

const MINUTE: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Default)]
pub struct Options {
    pub targets: Vec<String>,
    pub plan: bool,
    pub at_once: usize,
    pub yes: bool,
    pub plan_hash: Option<String>,
    pub dirty: bool,
    pub upgrade: bool,
    pub install_nami: bool,
    pub keep_going: bool,
    pub ssh_config: Option<PathBuf>,
}

/// Why something didn't work on a server, as `--json` says an error.
#[derive(Debug, Clone, PartialEq)]
struct Problem {
    message: String,
    hint: Option<String>,
    reason: Option<String>,
    /// Everything else a server said of it.
    all: Value,
    /// ssh got no answer.
    lost: bool,
}

impl Problem {
    fn new(message: impl Into<String>, hint: Option<String>) -> Problem {
        Problem { message: message.into(), hint, reason: None, all: Value::Null, lost: false }
    }

    fn of(f: &Failure, host: &str) -> Problem {
        Problem { reason: matches!(f, Failure::Unreachable(_)).then(|| "unreachable".to_string()), lost: !matches!(f, Failure::Failed(..)), ..Problem::new(f.said(), f.hint(host)) }
    }

    fn json(&self) -> Value {
        let mut v = if self.all.is_object() { self.all.clone() } else { json!({}) };
        v["message"] = json!(self.message);
        if let Some(h) = &self.hint {
            v["hint"] = json!(h);
        }
        if let Some(r) = &self.reason {
            v["reason"] = json!(r);
        }
        v
    }
}

/// How nami is run on a server: as root, or by its daemon.
#[derive(Debug, Clone, PartialEq)]
struct Route {
    /// `sudo -n `, `doas -n `, or nothing.
    prefix: &'static str,
    nami: String,
}

#[derive(Debug, Clone, PartialEq)]
enum Found {
    Ready(Route),
    /// nami isn't there, or is from before what this one needs; how to run a command as root.
    Missing(&'static str),
    Older(Route, String),
}

/// A server of this deploy.
struct Target {
    server: Server,
    route: Option<Route>,
    hello: Hello,
    sent: Option<Sent>,
    planned: Option<Planned>,
    problem: Option<Problem>,
}

/// Asked of each server first: a script for its `sh`, whatever its login shell.
const PROBE: &str = r#"
NAMI_NONINTERACTIVE=1; export NAMI_NONINTERACTIVE
p() { printf 'nami-probe %s=%s\n' "$1" "$2"; }
p os "$(uname -s)"; p machine "$(uname -m)"; p uid "$(id -u)"; p user "$(id -un 2>/dev/null)"; p groups "$(id -Gn 2>/dev/null)"
n=
for f in /nami/bin/nami /nix/var/nami/bin/nami /usr/local/bin/nami; do [ -x "$f" ] && { n=$f; break; }; done
[ -n "$n" ] && { p nami "$n"; p version "$("$n" --version 2>/dev/null | head -n 1)"; }
[ "$(id -u)" = 0 ] && r=yes || r=
[ -z "$r" ] && sudo -n true </dev/null >/dev/null 2>&1 && p sudo yes
[ -z "$r" ] && doas -n true </dev/null >/dev/null 2>&1 && p doas yes
hello() { how=$1; shift; o=$("$@" "$n" deploy-server hello </dev/null 2>&1) && { p as "$how"; printf '%s\n' "$o"; return 0; }; p "no-$how" "$(printf '%s' "$o" | tail -n 1)"; return 1; }
if [ -n "$n" ]; then
  if [ -n "$r" ]; then hello root env
  else hello sudo sudo -n || hello doas doas -n || hello daemon env; fi
fi
exit 0
"#;

fn field<'a>(probe: &'a str, key: &str) -> Option<&'a str> {
    let head = format!("nami-probe {key}=");
    probe.lines().find_map(|l| l.trim_end_matches('\r').strip_prefix(&head)).filter(|v| !v.is_empty())
}

/// What a probe found, and what the server's nami said of itself.
fn read_probe(host: &str, said: &str) -> Result<(Found, Hello), Problem> {
    let user = clean(field(said, "user").unwrap_or("the login"));
    match field(said, "os") {
        Some("Linux") => {}
        Some(os) => return Err(Problem::new(format!("it's {}: nami deploy is for Linux servers", clean(os)), None)),
        None => return Err(Problem::new("it didn't run a command: does its login have a shell?", Some(format!("ssh {host} sh says more.")))),
    }
    let root = field(said, "uid") == Some("0");
    let prefix = if root { Some("") } else if field(said, "sudo").is_some() { Some("sudo -n ") } else if field(said, "doas").is_some() { Some("doas -n ") } else { None };
    let admin = field(said, "groups").unwrap_or_default().split_whitespace().any(|g| ["sudo", "wheel", "admin"].contains(&g));
    let rights = |why: &str| {
        let how = format!("Connect as root (`User root` for {host} in ~/.ssh/config), or let {user} run it without a password, in /etc/sudoers.d/nami-deploy there: {user} ALL=(root) NOPASSWD: /nami/bin/nami deploy-server *");
        Problem { reason: Some("not_admin".into()), ..Problem::new(format!("{user} may not change it: {why}"), Some(how)) }
    };
    let Some(nami) = field(said, "nami") else {
        return match prefix {
            Some(p) => Ok((Found::Missing(p), Hello::default())),
            None => Err(rights("nami isn't installed, and installing it takes root")),
        };
    };
    // (Its path goes into commands: one of those looked for, never what it says.)
    let nami = ["/nami/bin/nami", "/nix/var/nami/bin/nami", "/usr/local/bin/nami"].into_iter().find(|p| *p == nami).ok_or_else(|| Problem::new("its nami is in a place nami deploy doesn't know", None))?;
    let route = |prefix| Route { prefix, nami: nami.to_string() };
    if let Some(how) = field(said, "as") {
        let hello: Hello = match wire::answer(said) {
            Ok(Ok(h)) => h,
            Ok(Err(e)) => return Err(Problem { all: e.0.clone(), ..Problem::new(e.message(), e.hint()) }),
            Err(e) => return Err(Problem::new(format!("{e:#}"), None)),
        };
        let prefix = match how {
            "sudo" => "sudo -n ",
            "doas" => "doas -n ",
            "daemon" => "env NAMI_NONINTERACTIVE=1 ",
            _ => "",
        };
        if hello.protocol > wire::PROTOCOL {
            return Err(Problem::new(format!("its nami ({}) is newer than this computer's ({})", hello.nami, env!("CARGO_PKG_VERSION")), Some("nami self-update, on this computer".into())));
        }
        if hello.protocol < wire::PROTOCOL {
            let v = hello.nami.clone();
            return Ok((Found::Older(route(prefix), v), hello));
        }
        // (It names a part of nami.lock here.)
        if !["x86_64-linux", "aarch64-linux"].contains(&hello.system.as_str()) {
            return Err(Problem::new(format!("it says it's {}: nami deploy is for x86_64 and ARM Linux", hello.system), None));
        }
        if hello.nami_os {
            return Err(Problem { reason: Some("unsupported".into()), ..Problem::new("it's namiOS, where system.nami is the whole system: nami deploy doesn't plan that yet", Some("On the computer: nami apply github:<owner>/<repo>".into())) });
        }
        return Ok((Found::Ready(route(prefix)), hello));
    }
    let version = clean(field(said, "version").unwrap_or_default().trim_start_matches("nami ").split_whitespace().next().unwrap_or("an unknown version"));
    let why = ["no-root", "no-sudo", "no-doas", "no-daemon"].iter().filter_map(|k| field(said, k)).collect::<Vec<_>>();
    // nami's words for a command it doesn't have, and its daemon's.
    if why.iter().any(|w| w.contains("nami help --all") || w.contains("isn't a nami command") || w.contains("only install, remove")) {
        return match prefix.or(admin.then_some("env NAMI_NONINTERACTIVE=1 ")) {
            Some(p) => Ok((Found::Older(route(p), version), Hello::default())),
            None => Err(rights("it isn't an administrator there")),
        };
    }
    let last = clean(why.last().copied().unwrap_or_default());
    if root {
        return Err(Problem::new(format!("nami there failed: {last}"), Some(format!("ssh {host} nami doctor"))));
    }
    Err(rights(&match admin {
        false => "it isn't an administrator there".to_string(),
        true if last.contains("password") || last.contains("administrator") => "it's an administrator, but a password is asked for".to_string(),
        true => format!("nami's daemon answered: {last}"),
    }))
}

/// `f` for each of `items`, `n` at a time.
fn each<T: Send, R: Send>(items: Vec<T>, n: usize, f: impl Fn(T) -> R + Sync) -> Vec<R> {
    let queue = Mutex::new(items.into_iter().enumerate().collect::<VecDeque<_>>());
    let out = Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for _ in 0..n.max(1).min(queue.lock().unwrap().len().max(1)) {
            s.spawn(|| loop {
                let Some((i, item)) = queue.lock().unwrap().pop_front() else { break };
                let r = f(item);
                out.lock().unwrap().push((i, r));
            });
        }
    });
    let mut out = out.into_inner().unwrap();
    out.sort_by_key(|(i, _)| *i);
    out.into_iter().map(|(_, r)| r).collect()
}

/// A line for the person: on stdout, or stderr when stdout is for JSON.
fn say(line: &str) {
    if errors::json() {
        eprintln!("{}", style::err().line(line));
    } else {
        println!("{}", style::out().line(line));
    }
    let _ = std::io::stdout().flush();
}

struct Deploy<'a> {
    ssh: &'a Ssh,
}

impl Deploy<'_> {
    /// Runs an op of `nami deploy-server` and reads its answer.
    fn ask<T: serde::de::DeserializeOwned>(&self, host: &str, route: &Route, op: &str, request: &impl Serialize, body: &[u8], limit: Duration, fresh: bool) -> Result<T, Problem> {
        let mut input = serde_json::to_vec(request).map_err(|e| Problem::new(e.to_string(), None))?;
        input.push(b'\n');
        input.extend_from_slice(body);
        let said = self.ssh.run(host, &format!("{}{} deploy-server {op}", route.prefix, route.nami), &input, limit, fresh).map_err(|f| Problem::of(&f, host))?;
        match wire::answer(&said) {
            Ok(Ok(v)) => Ok(v),
            Ok(Err(e)) => Err(Problem { reason: Some(e.reason().to_string()).filter(|r| !r.is_empty()), all: e.0.clone(), ..Problem::new(e.message(), e.hint()) }),
            Err(e) => Err(Problem::new(format!("{e:#}"), None)),
        }
    }

    fn probe(&self, host: &str) -> Result<(Found, Hello), Problem> {
        let said = self.ssh.run(host, "sh", PROBE.as_bytes(), Duration::from_secs(45), false).map_err(|f| Problem::of(&f, host))?;
        read_probe(host, &said)
    }

    /// The installer, or `nami self-update`: each checks nami's signature.
    fn install(&self, host: &str, found: &Found) -> Result<(), Problem> {
        let said = match found {
            Found::Missing(prefix) => self.ssh.run(host, &format!("{prefix}sh"), installer().map_err(|e| Problem::new(format!("{e:#}"), None))?.as_bytes(), 20 * MINUTE, false),
            Found::Older(r, _) => self.ssh.run(host, &format!("{}{} self-update", r.prefix, r.nami), b"", 20 * MINUTE, false),
            Found::Ready(_) => return Ok(()),
        };
        said.map(drop).map_err(|f| match f {
            Failure::Failed(_, why) => Problem::new(format!("nami wasn't installed: {why}"), None),
            f => Problem::of(&f, host),
        })
    }

    /// Sends the files, unless they're there, and plans them.
    fn plan(&self, t: &Target, sent: &Sent, dirty: bool, agent: Option<&str>) -> Result<Planned, Problem> {
        self.send(t, sent)?;
        self.ask(&t.server.name, t.route(), "plan", &Tree { tree: sent.tree.clone(), server: t.server.name.clone(), agent: agent.map(String::from), dirty, refresh: false }, b"", 30 * MINUTE, false)
    }

    fn send(&self, t: &Target, sent: &Sent) -> Result<(), Problem> {
        let host = &t.server.name;
        let request = Tree { tree: sent.tree.clone(), ..Default::default() };
        if !self.ask::<bool>(host, t.route(), "has", &request, b"", MINUTE, false)? {
            self.ask::<Value>(host, t.route(), "receive", &request, &sent.data, 10 * MINUTE, false)?;
        }
        Ok(())
    }

    /// Over a new connection, within half a minute: a firewall or a network may take a moment.
    fn reached(&self, host: &str, route: &Route) -> Result<(), Problem> {
        let start = Instant::now();
        loop {
            match self.ask::<Value>(host, route, "hello", &json!({}), b"", Duration::from_secs(20), true) {
                Ok(_) => return Ok(()),
                Err(p) if start.elapsed() > Duration::from_secs(30) => return Err(p),
                Err(_) => std::thread::sleep(Duration::from_secs(2)),
            }
        }
    }

    /// One server's plan applied, to its end: made and reached again, or gone back.
    fn apply(&self, t: &Target, apply: &Apply) -> Outcome {
        let (host, route) = (t.server.name.as_str(), t.route());
        let mut state: State = match self.ask(host, route, "apply", apply, b"", MINUTE, false) {
            Ok(s) => s,
            // (Whether it began isn't known when its answer got lost.)
            Err(p) => return Outcome { result: if p.lost { Done::Unknown } else { Done::Failed }, change: None, problem: Some(p) },
        };
        let (mut lost, mut said_lost): (Option<Instant>, bool) = (None, false);
        loop {
            match state.phase {
                Phase::Deployed => return Outcome { result: Done::Deployed, change: state.change, problem: None },
                Phase::Failed | Phase::WentBack | Phase::Stuck => {
                    let e = wire::Refused(state.error.clone().unwrap_or(Value::Null));
                    let p = Problem { reason: Some(e.reason().to_string()).filter(|r| !r.is_empty()), all: e.0.clone(), ..Problem::new(e.message(), e.hint()) };
                    let result = match state.phase {
                        Phase::Failed => Done::Failed,
                        Phase::WentBack => Done::WentBack,
                        _ => Done::Stuck,
                    };
                    // It had lost contact, and says itself that all is as before: a look from here.
                    if let (Done::WentBack, true, Err(still)) = (result, said_lost, self.reached(host, route)) {
                        let message = format!("it went back to {}, and still doesn't take a new connection ({}). Before that: {}", state.before.map_or("how it was before nami's first change".into(), |b| format!("change {b}")), still.message, p.message);
                        return Outcome { result: Done::Stuck, change: state.before, problem: Some(Problem { message, reason: Some("still_unreachable".into()), hint: Some("Look at the server by its console. The files from before are in /nami/state/deploy/jobs/<deploy> there.".into()), ..p }) };
                    }
                    return Outcome { result, change: state.before, problem: Some(p) };
                }
                // Reached the way anyone would reach it now: the change stays.
                Phase::Waiting => match self.ask::<State>(host, route, "confirm", &Wait { id: state.id.clone(), ..Default::default() }, b"", Duration::from_secs(30), true) {
                    Ok(s) => {
                        // (The connection from before the change may be as good as gone.)
                        self.ssh.forget(host);
                        state = s;
                        continue;
                    }
                    Err(p) if !said_lost => {
                        said_lost = true;
                        say(&format!("⚠ {host} doesn't take a new connection after the change ({}): it goes back by itself in {} s unless it does", p.message, state.seconds_left));
                    }
                    Err(_) => {}
                },
                Phase::Applying => {}
            }
            let seconds = if state.phase == Phase::Waiting { 2 } else { 15 };
            match self.ask::<State>(host, route, "wait", &Wait { id: state.id.clone(), from: Some(state.phase), seconds }, b"", Duration::from_secs(seconds + 30), false) {
                Ok(s) => {
                    lost = None;
                    state = s;
                }
                Err(p) => {
                    self.ssh.forget(host);
                    let since = *lost.get_or_insert_with(Instant::now);
                    if !p.lost || since.elapsed() > Duration::from_secs(apply.contact_seconds + 90) {
                        let seconds = apply.contact_seconds;
                        return Outcome { result: Done::Unknown, change: None, problem: Some(Problem { hint: Some(format!("The change goes back by itself when {host} isn't reached within {seconds} s of it. Once it answers: nami deploy status {host}")), ..p }) };
                    }
                    std::thread::sleep(Duration::from_secs(1));
                }
            }
        }
    }
}

impl Target {
    fn route(&self) -> &Route {
        self.route.as_ref().expect("only servers that were checked are asked")
    }

    fn plan(&self) -> Option<&crate::plan::Plan> {
        self.planned.as_ref()?.plan.as_ref()
    }
}

/// What installs nami: the installer from namios.dev, which checks what it downloads against nami's keys.
fn installer() -> Result<String> {
    let url = std::env::var("NAMI_INSTALL_URL").unwrap_or_else(|_| format!("{}/install", crate::site::SERVED_FROM));
    ensure!((url.starts_with("https://") || url.starts_with("http://")) && url.chars().all(|c| c.is_ascii_alphanumeric() || ":/.-_".contains(c)), "NAMI_INSTALL_URL isn't an address");
    Ok(format!(
        "set -e\nt=$(mktemp)\ntrap 'rm -f \"$t\"' EXIT\nif command -v curl >/dev/null 2>&1; then curl -fsSL --connect-timeout 20 '{url}' > \"$t\"\nelif command -v wget >/dev/null 2>&1; then wget -qO- '{url}' > \"$t\"\nelse echo 'it needs curl or wget there' >&2; exit 1; fi\nsh \"$t\" --no-app </dev/null >&2\n"
    ))
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Done {
    Deployed,
    /// It had it already.
    Unchanged,
    /// Nothing was changed.
    Failed,
    WentBack,
    Stuck,
    /// No answer: which it is isn't known here.
    Unknown,
    NotStarted,
}

impl Done {
    fn word(self) -> &'static str {
        match self {
            Done::Deployed => "deployed",
            Done::Unchanged => "unchanged",
            Done::Failed => "failed",
            Done::WentBack => "went_back",
            Done::Stuck => "stuck",
            Done::Unknown => "unknown",
            Done::NotStarted => "not_started",
        }
    }

    fn has_it(self) -> bool {
        matches!(self, Done::Deployed | Done::Unchanged)
    }
}

#[derive(Debug, Clone, PartialEq)]
struct Outcome {
    result: Done,
    change: Option<u64>,
    problem: Option<Problem>,
}

/// The hash of every server's plan together: the same servers, files and plans.
fn hash_of(plans: &BTreeMap<&str, (&str, &str)>) -> String {
    let text: String = plans.iter().map(|(server, (plan, tree))| format!("{server} {plan} {tree}\n")).collect();
    crate::catalog::sha256_hex(format!("nami deploy 1\n{text}").as_bytes())
}

/// Applies `todo` with `apply`: the first alone, then `at_once` at a time, no more once one fails
/// unless `keep_going`.
fn roll(todo: Vec<usize>, at_once: usize, keep_going: bool, apply: impl Fn(usize) -> Outcome + Sync) -> BTreeMap<usize, Outcome> {
    let mut todo = VecDeque::from(todo);
    let mut out = BTreeMap::new();
    let Some(first) = todo.pop_front() else { return out };
    let o = apply(first);
    let failed = AtomicBool::new(!o.result.has_it());
    out.insert(first, o);
    if !failed.load(Ordering::SeqCst) || keep_going {
        let more = each(todo.iter().copied().collect(), at_once, |i| {
            if failed.load(Ordering::SeqCst) && !keep_going {
                return (i, None);
            }
            let o = apply(i);
            if !o.result.has_it() {
                failed.store(true, Ordering::SeqCst);
            }
            (i, Some(o))
        });
        out.extend(more.into_iter().filter_map(|(i, o)| Some((i, o?))));
    }
    for i in todo {
        out.entry(i).or_insert(Outcome { result: Done::NotStarted, change: None, problem: None });
    }
    out
}

/// The repo's servers, read, and those this run is for.
fn select(repo: &Repo, targets: &[String]) -> Result<Vec<Server>> {
    let mut read: BTreeMap<String, Server> = BTreeMap::new();
    let mut bad: BTreeMap<String, anyhow::Error> = BTreeMap::new();
    for n in &repo.servers {
        match repo.server(n, false) {
            Ok(s) => drop(read.insert(n.clone(), s)),
            Err(e) => drop(bad.insert(n.clone(), e)),
        }
    }
    // One that can't be read stops this only when it's meant, or may be.
    if let Some(e) = targets.iter().find_map(|t| bad.remove(t)) {
        return Err(e);
    }
    if targets.iter().any(|t| !read.contains_key(t)) || targets.is_empty() {
        if let Some((_, e)) = bad.pop_first() {
            return Err(e);
        }
    }
    let all: Vec<Server> = read.into_values().collect();
    let names = choose(&all, targets, crate::config::hostname().as_deref())?;
    let mut all: BTreeMap<String, Server> = all.into_iter().map(|s| (s.name.clone(), s)).collect();
    let chosen: Vec<Server> = names.iter().filter_map(|n| all.remove(n)).collect();
    if chosen.is_empty() {
        return Err(coded_hint(Code::NotFound, "there's no server to deploy to", "A server is a folder at the repo's top, named as ssh reaches it, with its system.nami."));
    }
    Ok(chosen)
}

fn open(root: &Path, uncommitted: Uncommitted) -> Result<Repo> {
    Repo::open(root, &std::env::current_dir()?, uncommitted)
}

fn names(l: &[&str]) -> String {
    tell::and_list(&l.iter().map(|s| s.to_string()).collect::<Vec<_>>())
}

/// `--yes` is to servers that were named: a repo has laptops too, and a plain `nami deploy` is for every
/// computer in it. (A plan's hash says exactly which.)
fn named_for_yes(o: &Options) -> Result<()> {
    if o.targets.is_empty() && o.yes && o.plan_hash.is_none() {
        return Err(coded_hint(Code::InvalidArgs, "--yes needs the servers' names, or a set's: without one, nami deploy is for every computer in the repo; nothing was changed", "nami deploy web1 --yes. Or for all of them: nami deploy --plan, then nami deploy --plan-hash <hash>."));
    }
    Ok(())
}

pub fn deploy(root: &Path, o: &Options) -> Result<()> {
    named_for_yes(o)?;
    let mut repo = open(root, if o.dirty { Uncommitted::Take } else { Uncommitted::Refuse })?;
    let servers = select(&repo, &o.targets)?;
    let ssh = Ssh::new(o.ssh_config.clone())?;
    let d = Deploy { ssh: &ssh };
    let by = crate::agents::by_now();
    say(&format!("{} at {} · {}", clean(repo.address.trim_end_matches('/').rsplit(['/', ':']).next().unwrap_or_default().trim_end_matches(".git")), commit_words(&repo.commit, repo.dirty), names(&servers.iter().map(|s| s.name.as_str()).collect::<Vec<_>>())));

    // Each reached, its rights and its nami, before anything is sent.
    let mut targets = check(&d, servers, o, by.agent.as_deref())?;
    if o.upgrade {
        for t in targets.iter_mut().filter(|t| t.problem.is_none()) {
            t.server = repo.server(&t.server.name, true)?;
        }
        let written = complete(&d, &repo, &mut targets, true)?;
        if !repo.dirty {
            return upgraded(&repo, &targets, &written);
        }
        again(&mut repo, &mut targets)?;
    }
    plan_all(&d, &repo, &mut targets, by.agent.as_deref())?;
    if targets.iter().any(|t| t.incomplete().is_some()) {
        let written = complete(&d, &repo, &mut targets, false)?;
        if !written.is_empty() && !repo.dirty {
            problems(&targets);
            return Err(commit_first(&repo, &written));
        }
        again(&mut repo, &mut targets)?;
        plan_all(&d, &repo, &mut targets, by.agent.as_deref())?;
        for t in targets.iter_mut().filter(|t| t.problem.is_none()) {
            t.problem = t.incomplete().map(|why| Problem::new(why, None));
        }
    }
    let ready: Vec<&Target> = targets.iter().filter(|t| t.problem.is_none()).collect();
    let plans: BTreeMap<&str, (&str, &str)> = ready.iter().filter_map(|t| Some((t.server.name.as_str(), (t.plan()?.hash.as_str(), t.sent.as_ref()?.tree.as_str())))).collect();
    let hash = hash_of(&plans);
    let failed = targets.len() - ready.len();
    let changes = ready.iter().any(|t| t.todo());
    // (A plan of some of the servers has no hash of its own, but with --keep-going.)
    let whole = failed == 0 || o.keep_going && !ready.is_empty();
    if whole {
        keep_plan(&hash, &plans);
    }
    if o.plan {
        return print_plan(&repo, &targets, whole.then_some(hash.as_str()), changes, &ssh_args(o));
    }
    if errors::json() || o.plan_hash.is_some() {
        problems(&targets);
    } else {
        show(&targets);
    }
    if !whole {
        return Err(refused(&targets));
    }
    if let Some(given) = &o.plan_hash {
        same_plan(given, &hash, &plans)?;
    }
    if !changes {
        let c = commit_words(&repo.commit, repo.dirty);
        say(&format!("✓ Nothing to change · {} {c}", if ready.len() == 1 { format!("{} has", ready[0].server.name) } else { format!("{} servers have", ready.len()) }));
        return finish(&repo, &hash, &targets, ready.iter().map(|t| (t.server.name.clone(), Outcome { result: Done::Unchanged, change: None, problem: None })).collect());
    }
    // What the servers' rules for agents don't allow is a person's to do.
    if let Some(agent) = &by.agent {
        let no: Vec<String> = ready.iter().filter_map(|t| t.planned.as_ref().filter(|p| !p.agent_refused.is_empty()).map(|p| format!("{}: {} ({} there)", t.server.name, p.agent_refused.join(", "), p.agent_rules))).collect();
        if !no.is_empty() {
            return Err(coded_hint(Code::NeedsPerson, format!("{agent} may not do this without a person: deploy to {}. Nothing was changed", no.join("; ")), format!("Ask the person to run it: nami deploy{} --plan-hash {hash}", ssh_args(o))));
        }
    }
    let order: Vec<usize> = (0..targets.len()).filter(|i| targets[*i].problem.is_none() && targets[*i].todo()).collect();
    ask(&targets, &order, o, &hash)?;

    let who = By { deploy: None, ..by };
    let started = Instant::now();
    let out = roll(order, o.at_once, o.keep_going, |i| {
        let t = &targets[i];
        let start = Instant::now();
        let sent = t.sent.as_ref().expect("planned");
        let origin = Origin { repo: repo.address.clone(), commit: repo.commit.clone(), dirty: repo.dirty, server: t.server.name.clone(), tree: sent.tree.clone() };
        let contact = std::env::var("NAMI_DEPLOY_CONTACT_SECONDS").ok().and_then(|s| s.parse().ok()).unwrap_or(CONTACT);
        say(&format!("→ {}", t.server.name));
        let r = d.apply(t, &Apply { tree: sent.tree.clone(), plan_hash: t.plan().expect("planned").hash.clone(), origin, by: who.clone(), contact_seconds: contact });
        say(&line_of(&t.server.name, &r, Some(start.elapsed())));
        if let Some(h) = r.problem.as_ref().and_then(|p| p.hint.clone()) {
            say(&format!("  {h}"));
        }
        r
    });
    let mut all: Vec<(String, Outcome)> = Vec::new();
    for (i, t) in targets.iter().enumerate() {
        let o = match (&t.problem, out.get(&i)) {
            (Some(p), _) => Outcome { result: Done::NotStarted, change: None, problem: Some(p.clone()) },
            (None, Some(o)) => o.clone(),
            (None, None) => Outcome { result: Done::Unchanged, change: None, problem: None },
        };
        all.push((t.server.name.clone(), o));
    }
    if all.iter().all(|(_, o)| o.result.has_it()) {
        say(&format!("✓ {} at {} in {}", if all.len() == 1 { all[0].0.clone() } else { format!("{} servers", all.len()) }, commit_words(&repo.commit, repo.dirty), tell::duration(started.elapsed())));
    }
    finish(&repo, &hash, &targets, all)
}

impl Target {
    fn incomplete(&self) -> Option<String> {
        self.planned.as_ref()?.incomplete.clone()
    }

    /// Whether there's anything to do: a change, or new files for the same one.
    fn todo(&self) -> bool {
        self.planned.as_ref().is_some_and(|p| !p.in_use)
    }
}

/// Reaches each server, and offers to install nami where it isn't or is too old.
fn check(d: &Deploy, servers: Vec<Server>, o: &Options, agent: Option<&str>) -> Result<Vec<Target>> {
    let names: Vec<String> = servers.iter().map(|s| s.name.clone()).collect();
    let mut found = each(names.clone(), LOOK_AT_ONCE, |n| d.probe(&n));
    let lacking: Vec<usize> = (0..found.len()).filter(|i| matches!(found[*i], Ok((Found::Missing(_) | Found::Older(..), _)))).collect();
    if !lacking.is_empty() {
        let words = |i: usize| match &found[i] {
            Ok((Found::Older(_, v), _)) => format!("{} has nami {v}, which nami deploy needs a newer one of", names[i]),
            _ => format!("{} has no nami", names[i]),
        };
        let said: Vec<String> = lacking.iter().map(|i| words(*i)).collect();
        let mut yes = o.install_nami;
        if yes && let Some(a) = agent {
            return Err(coded_hint(Code::NeedsPerson, format!("{a} may not install nami on a server without a person. Nothing was changed"), "Ask the person to run it."));
        }
        if !yes && agent.is_none() && errors::may_ask() && !errors::json() {
            said.iter().for_each(|l| say(&format!("⚠ {l}")));
            yes = question(&format!("Install it on {} now, with its signed installer?", tell::and_list(&lacking.iter().map(|i| names[*i].clone()).collect::<Vec<_>>())))?;
        }
        if yes {
            let work: Vec<(usize, Found)> = lacking.iter().filter_map(|i| Some((*i, found[*i].as_ref().ok()?.0.clone()))).collect();
            let done = each(work, AT_ONCE, |(i, f)| {
                say(&format!("→ installing nami on {}", names[i]));
                (i, d.install(&names[i], &f).and_then(|_| d.probe(&names[i])))
            });
            for (i, r) in done {
                found[i] = match r {
                    Ok((Found::Ready(r), h)) => {
                        say(&format!("✓ {} has nami {}", names[i], h.nami));
                        Ok((Found::Ready(r), h))
                    }
                    Ok(_) => Err(Problem::new("nami was installed, and it's still too old for this computer's", Some("A release with nami deploy has to be out first.".into()))),
                    Err(p) => Err(p),
                };
            }
        } else {
            for (i, l) in lacking.iter().zip(said) {
                found[*i] = Err(Problem { reason: Some("nami_missing".into()), ..Problem::new(l.split_once(' ').map(|(_, r)| r.to_string()).unwrap_or(l), Some("`--install-nami` installs it, with nami's signed installer.".into())) });
            }
        }
    }
    Ok(servers
        .into_iter()
        .zip(found)
        .map(|(server, f)| {
            let mut t = Target { server, route: None, hello: Hello::default(), sent: None, planned: None, problem: None };
            match f {
                Ok((Found::Ready(r), h)) if h.busy.is_none() => (t.route, t.hello) = (Some(r), h),
                Ok((_, h)) => t.problem = Some(Problem::new(format!("another deploy is being made there, by {}", h.busy.unwrap_or_default()), None)),
                Err(p) => t.problem = Some(p),
            }
            t
        })
        .collect())
}

/// Sends every server its files and has it plan them.
fn plan_all(d: &Deploy, repo: &Repo, targets: &mut [Target], agent: Option<&str>) -> Result<()> {
    for t in targets.iter_mut().filter(|t| t.problem.is_none()) {
        t.sent = Some(repo.send(&t.server, &BTreeMap::new())?);
        t.planned = None;
        // A remote set that wasn't pinned until now: the repo's lock lacks it.
        if t.server.pinned_now {
            t.planned = Some(Planned { incomplete: Some("a remote set isn't pinned in nami.lock".into()), ..Default::default() });
        }
    }
    let work: Vec<&Target> = targets.iter().filter(|t| t.problem.is_none() && t.planned.is_none()).collect();
    if !work.is_empty() {
        // (A first plan downloads what its services' units are read from.)
        eprintln!("{}", style::err().dim(&format!("Planning on {}", names(&work.iter().map(|t| t.server.name.as_str()).collect::<Vec<_>>()))));
    }
    let mut done: BTreeMap<String, Result<Planned, Problem>> = each(work, LOOK_AT_ONCE, |t| (t.server.name.clone(), d.plan(t, t.sent.as_ref().expect("made above"), repo.dirty, agent))).into_iter().collect();
    for t in targets.iter_mut() {
        match done.remove(&t.server.name) {
            Some(Ok(p)) => t.planned = Some(p),
            Some(Err(p)) => t.problem = Some(p),
            None => {}
        }
    }
    Ok(())
}

/// The repo and its servers again, once locks were written (`--dirty`).
fn again(repo: &mut Repo, targets: &mut [Target]) -> Result<()> {
    if repo.dirty {
        repo.read_again()?;
        for t in targets.iter_mut().filter(|t| t.problem.is_none()) {
            t.server = repo.server(&t.server.name, false)?;
        }
    }
    Ok(())
}

/// A nami.lock written in the working tree, and what's new in it.
struct Written {
    file: String,
    differences: Vec<String>,
}

/// Every nami.lock that lacks something, completed on its server and written here. With
/// `upgrade`, all of them, from the newest catalog.
fn complete(d: &Deploy, repo: &Repo, targets: &mut [Target], upgrade: bool) -> Result<Vec<Written>> {
    let mut texts: BTreeMap<String, String> = if upgrade { BTreeMap::new() } else { repo.servers.iter().filter_map(|n| Some((n.clone(), repo.server(n, false).ok()?.lock_text?))).collect() };
    let mut written: Vec<Written> = Vec::new();
    let mut places: BTreeMap<String, String> = BTreeMap::new();
    let mut kinds: Vec<String> = Vec::new();
    for t in targets.iter_mut().filter(|t| t.problem.is_none()) {
        let Some(why) = t.incomplete().or(upgrade.then(String::new)) else { continue };
        let (name, system) = (t.server.name.clone(), t.hello.system.clone());
        say(&format!("→ {name}: {}", if upgrade { "looking up the newest versions" } else { "resolving what nami.lock lacks" }));
        let others: Vec<String> = texts.iter().filter(|(n, _)| **n != name).map(|(_, l)| l.clone()).collect();
        let had = t.server.lock_text.clone();
        let own = if upgrade { locks::emptied(had.as_deref(), &system)? } else { had.clone() };
        let seed = locks::seeded(own.as_deref(), &others, &system)?;
        // Package folders' locks completed for an earlier server, too.
        let mut with = places.clone();
        with.insert(t.server.lock.clone(), seed.clone());
        let sent = repo.send(&t.server, &with)?;
        let refresh = upgrade && !kinds.contains(&system);
        kinds.push(system.clone());
        let request = Tree { tree: sent.tree.clone(), server: name.clone(), agent: None, dirty: false, refresh };
        let done: Result<Locked, Problem> = d.send(t, &sent).and_then(|_| d.ask(&name, t.route.as_ref().expect("checked"), "lock", &request, b"", 30 * MINUTE, false));
        let mut found = match done {
            Ok(l) => l.locks,
            Err(p) => {
                t.problem = Some(p);
                continue;
            }
        };
        // (What was added here, a set's pin or another server's builds, is new to the repo too.)
        found.entry(t.server.lock.clone()).or_insert(seed);
        found.retain(|rel, text| *rel != t.server.lock || Some(&*text) != had.as_ref());
        if found.is_empty() {
            if !upgrade {
                t.problem = Some(Problem::new(why, None));
            }
            continue;
        }
        for (rel, text) in found {
            let place = repo.lock_place(&t.server, &rel)?;
            let lock = crate::lock::parse_for(&text, &system).with_context(|| format!("{name} answered with a nami.lock that doesn't read"))?;
            ensure!(lock.version == crate::lock::VERSION, "{name} answered with a nami.lock of another version");
            let before = std::fs::read_to_string(&place).ok();
            let mut differences = locks::differences(before.as_deref(), &text, &system);
            if differences.is_empty() {
                differences.push("checksums and pins".into());
            }
            crate::store::write_atomic(&place, text.as_bytes()).with_context(|| format!("writing {}", place.display()))?;
            if rel == t.server.lock {
                texts.insert(name.clone(), text);
            } else {
                places.insert(rel.clone(), text);
            }
            say(&format!("✓ Wrote {rel}"));
            differences.iter().for_each(|l| say(&format!("  {l}")));
            written.push(Written { file: rel, differences });
        }
    }
    if let (true, Some(t)) = (written.is_empty(), targets.iter().find(|t| t.problem.is_some())) {
        let p = t.problem.as_ref().expect("found by it");
        if targets.iter().all(|t| t.problem.is_some()) {
            return Err(refused(targets));
        }
        say(&format!("✗ {}: {}", t.server.name, p.message));
    }
    Ok(written)
}

fn files_of(written: &[Written]) -> Vec<String> {
    written.iter().map(|w| w.file.clone()).collect()
}

fn commit_command(repo: &Repo, written: &[Written]) -> String {
    let files = files_of(written).iter().map(|f| crate::other_linux::shell_quote(f)).collect::<Vec<_>>().join(" ");
    format!("git -C {} add -- {files} && git -C {} commit -m 'nami.lock'", crate::other_linux::shell_quote(&repo.top.display().to_string()), crate::other_linux::shell_quote(&repo.top.display().to_string()))
}

fn commit_first(repo: &Repo, written: &[Written]) -> anyhow::Error {
    let (files, command) = (files_of(written), commit_command(repo, written));
    reasoned(
        Code::Conflict,
        "lock_written",
        format!("{} lacked something: it's written now, and nothing was deployed", tell::and_list(&files)),
        format!("Read what's new, commit it, then deploy again: {command}"),
        json!({ "files": files, "changes": written.iter().map(|w| json!({ "file": w.file, "changes": w.differences })).collect::<Vec<_>>(), "fix": { "description": "Commit the locks, then deploy again", "command": command } }),
    )
}

/// `--upgrade`, once the locks are written.
fn upgraded(repo: &Repo, targets: &[Target], written: &[Written]) -> Result<()> {
    problems(targets);
    if targets.iter().any(|t| t.problem.is_some()) {
        return Err(refused(targets));
    }
    if errors::json() {
        println!("{}", json!({ "ok": true, "locks": written.iter().map(|w| json!({ "file": w.file, "changes": w.differences })).collect::<Vec<_>>() }));
    } else if written.is_empty() {
        say("✓ Every package is at its newest version");
    } else {
        say(&format!("✓ {} written · nothing was deployed", tell::count(written.len(), "nami.lock", "nami.lock files")));
        say(&format!("  Commit, then deploy: {}", commit_command(repo, written)));
    }
    Ok(())
}

/// The flags of this run a command in a hint needs again.
fn ssh_args(o: &Options) -> String {
    let mut out: String = o.targets.iter().map(|t| format!(" {}", crate::other_linux::shell_quote(t))).collect();
    if let Some(c) = &o.ssh_config {
        out += &format!(" --ssh-config {}", crate::other_linux::shell_quote(&c.display().to_string()));
    }
    for (on, flag) in [(o.dirty, " --dirty"), (o.keep_going, " --keep-going")] {
        if on {
            out += flag;
        }
    }
    out
}

fn line_of(name: &str, o: &Outcome, took: Option<Duration>) -> String {
    let why = o.problem.as_ref().map(|p| p.message.clone()).unwrap_or_default();
    let took = took.map(|t| format!(" · {}", tell::duration(t))).unwrap_or_default();
    match o.result {
        Done::Deployed => format!("✓ {name}{}{took}", o.change.map(|c| format!(" · change {c}")).unwrap_or_default()),
        Done::Unchanged => format!("✓ {name} has it already"),
        Done::Failed => format!("✗ {name}: {why} · nothing was changed there"),
        Done::WentBack => format!("✗ {name} went back: {why}"),
        Done::Stuck => format!("✗ {name}: {why}"),
        Done::Unknown => format!("✗ {name} doesn't answer: {why}"),
        Done::NotStarted => format!("  {name} wasn't started"),
    }
}

/// What each server's plan says, those with the same plan together.
fn show(targets: &[Target]) {
    let mut groups: Vec<(Vec<&str>, Vec<String>)> = Vec::new();
    for t in targets {
        let lines = match (&t.problem, &t.planned) {
            (Some(p), _) => {
                let mut l = vec![format!("✗ {}", p.message)];
                l.extend(p.hint.clone().map(|h| format!("  {h}")));
                l
            }
            (None, Some(p)) => {
                let mut l: Vec<String> = match &p.plan {
                    _ if p.in_use => vec!["✓ Nothing to change".into()],
                    Some(plan) if plan.changes => crate::plan::human(plan),
                    Some(_) => vec!["Only its files in /etc/nami change".into()],
                    None => vec![format!("⚠ {}", p.incomplete.clone().unwrap_or_default())],
                };
                l.extend(p.notes.iter().map(|n| format!("⚠ {n}")));
                l.extend(p.agent_refused.iter().map(|r| format!("⚠ an agent may not {r} ({} there)", p.agent_rules)));
                l
            }
            (None, None) => Vec::new(),
        };
        let lines: Vec<String> = lines.iter().map(|l| clean(l)).collect();
        match groups.iter_mut().find(|(_, l)| *l == lines) {
            Some((n, _)) => n.push(&t.server.name),
            None => groups.push((vec![&t.server.name], lines)),
        }
    }
    let paint = style::out();
    for (servers, lines) in groups {
        println!("{}", paint.bold(&servers.join(", ")));
        lines.iter().for_each(|l| println!("  {}", paint.line(l)));
    }
}

fn problems(targets: &[Target]) {
    for t in targets {
        if let Some(p) = &t.problem {
            say(&format!("✗ {}: {}", t.server.name, p.message));
            if let Some(h) = &p.hint {
                say(&format!("  {h}"));
            }
        }
    }
}

fn plan_json(t: &Target) -> Value {
    if let Some(p) = &t.problem {
        return json!({ "server": t.server.name, "error": p.json() });
    }
    let p = t.planned.clone().unwrap_or_default();
    let mut v = json!({ "server": t.server.name, "system": t.hello.system, "changes": p.plan.as_ref().is_some_and(|p| p.changes), "in_use": p.in_use, "plan_hash": p.plan.as_ref().map(|p| p.hash.clone()), "plan": p.plan, "notes": p.notes });
    if !p.agent_refused.is_empty() {
        v["agent_refused"] = json!(p.agent_refused);
    }
    v
}

fn refused(targets: &[Target]) -> anyhow::Error {
    let bad: Vec<&Target> = targets.iter().filter(|t| t.problem.is_some()).collect();
    let one = |t: &&Target| format!("{}: {}", t.server.name, t.problem.as_ref().map(|p| p.message.clone()).unwrap_or_default());
    let message = if bad.len() == 1 { one(&bad[0]) } else { format!("{} of {} servers can't be deployed to: {}", bad.len(), targets.len(), bad.iter().map(|t| t.server.name.clone()).collect::<Vec<_>>().join(", ")) };
    reasoned(
        Code::Failed,
        "server_not_ready",
        format!("{message}; nothing was changed"),
        "Fix what each says above, or `--keep-going` to deploy to the others.",
        json!({ "servers": targets.iter().map(plan_json).collect::<Vec<_>>() }),
    )
}

fn print_plan(repo: &Repo, targets: &[Target], hash: Option<&str>, changes: bool, args: &str) -> Result<()> {
    if errors::json() {
        if targets.iter().any(|t| t.problem.is_some()) && hash.is_none() {
            return Err(refused(targets));
        }
        println!("{}", json!({ "repo": repo.address, "commit": repo.commit, "dirty": repo.dirty, "hash": hash, "changes": changes, "servers": targets.iter().map(plan_json).collect::<Vec<_>>() }));
        return Ok(());
    }
    show(targets);
    let Some(hash) = hash else { return Err(refused(targets)) };
    if changes {
        say(&format!("Plan {} · nothing was changed yet · nami deploy{args} --plan-hash {hash}", &hash[..12]));
    }
    Ok(())
}

/// Plans shown, by their hash, to say later which server's changed.
fn plans_dir() -> Option<PathBuf> {
    Some(crate::new::cache_home()?.join("nami/deploy-plans"))
}

fn keep_plan(hash: &str, plans: &BTreeMap<&str, (&str, &str)>) {
    let Some(dir) = plans_dir() else { return };
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let _ = std::fs::write(dir.join(format!("{hash}.json")), serde_json::to_vec(plans).unwrap_or_default());
    let mut all: Vec<_> = std::fs::read_dir(&dir).into_iter().flatten().flatten().filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path()))).collect();
    all.sort();
    let extra = all.len().saturating_sub(20);
    all.into_iter().take(extra).for_each(|(_, p)| drop(std::fs::remove_file(p)));
}

/// `--plan-hash`: on only while every server's plan is the one looked at.
fn same_plan(given: &str, now: &str, plans: &BTreeMap<&str, (&str, &str)>) -> Result<()> {
    let g = given.trim().to_ascii_lowercase();
    if g.len() >= 12 && now.starts_with(&g) {
        return Ok(());
    }
    let kept: Option<BTreeMap<String, (String, String)>> = plans_dir().and_then(|d| std::fs::read_dir(d).ok()).into_iter().flatten().flatten().find(|e| g.len() >= 12 && e.file_name().to_string_lossy().starts_with(&g)).and_then(|e| serde_json::from_slice(&std::fs::read(e.path()).ok()?).ok());
    let changed: Vec<String> = match kept {
        Some(old) => {
            let mut c: Vec<String> = plans
                .iter()
                .filter_map(|(s, (plan, tree))| match old.get(*s) {
                    None => Some(format!("{s} wasn't in it")),
                    Some((_, t)) if t != tree => Some(format!("{s}'s files changed")),
                    Some((p, _)) if p != plan => Some(format!("{s} itself changed")),
                    _ => None,
                })
                .collect();
            c.extend(old.keys().filter(|s| !plans.contains_key(s.as_str())).map(|s| format!("{s} isn't in it now")));
            c
        }
        None => vec![format!("it's {} now", &now[..12])],
    };
    Err(reasoned(
        Code::Conflict,
        "plan_changed",
        format!("the plan changed since you looked: {}; nothing was changed", changed.join("; ")),
        format!("Look at it again (`nami deploy --plan`), then apply its hash: {now}"),
        json!({ "changed": changed, "hash": now }),
    ))
}

fn question(what: &str) -> Result<bool> {
    eprint!("{what} [y/N] ");
    std::io::stderr().flush()?;
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    Ok(matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes"))
}

fn ask(targets: &[Target], order: &[usize], o: &Options, hash: &str) -> Result<()> {
    if o.yes || o.plan_hash.is_some() {
        return Ok(());
    }
    let named: Vec<&str> = order.iter().map(|i| targets[*i].server.name.as_str()).collect();
    if o.targets.is_empty() && errors::may_ask() && !errors::json() {
        say(&format!("No server was named, so this changes every computer in the repo that isn't up to date ({}):", named.len()));
        named.iter().for_each(|n| say(&format!("  {n}")));
    }
    let how = match named.as_slice() {
        [one] => format!("Deploy to {one}?"),
        [first, second] => format!("Deploy to {first}, then {second}?"),
        [first, rest @ ..] => {
            let each = if o.at_once == 1 { ", one by one".to_string() } else if rest.len() > o.at_once { format!(", {} at a time", o.at_once) } else { " together".to_string() };
            format!("Deploy to {first}, then {}{each}?", if rest.len() > 5 { format!("the {} others", rest.len()) } else { names(rest) })
        }
        [] => return Ok(()),
    };
    if !errors::may_ask() || errors::json() {
        return Err(errors::needs_input(&how, &if o.targets.is_empty() { format!("the servers' names with --yes, or --plan-hash {hash} for this plan of {}", names(&named)) } else { format!("--yes, or --plan-hash {hash} for this plan alone") }));
    }
    if question(&how)? {
        return Ok(());
    }
    Err(errors::coded(Code::Denied, "nothing was changed"))
}

/// Which servers have the change, which don't, and which went back. An error unless all have it.
fn finish(repo: &Repo, hash: &str, targets: &[Target], all: Vec<(String, Outcome)>) -> Result<()> {
    let servers: Vec<Value> = all
        .iter()
        .map(|(n, o)| {
            let plan = targets.iter().find(|t| t.server.name == *n).and_then(|t| t.plan()).map(|p| p.hash.clone());
            let mut v = json!({ "server": n, "result": o.result.word(), "change": o.change, "plan_hash": plan });
            if let Some(p) = &o.problem {
                v["error"] = p.json();
            }
            v
        })
        .collect();
    let of = |f: &dyn Fn(Done) -> bool| -> Vec<&str> { all.iter().filter(|(_, o)| f(o.result)).map(|(n, _)| n.as_str()).collect() };
    let has = of(&Done::has_it);
    if has.len() == all.len() {
        if errors::json() {
            println!("{}", json!({ "ok": true, "repo": repo.address, "commit": repo.commit, "dirty": repo.dirty, "hash": hash, "servers": servers }));
        }
        return Ok(());
    }
    let commit = commit_words(&repo.commit, repo.dirty);
    let groups = [
        (format!("Have {commit}"), has.clone()),
        ("Went back".into(), of(&|r| r == Done::WentBack)),
        ("Failed, unchanged".into(), of(&|r| r == Done::Failed)),
        ("Couldn't go back all the way".into(), of(&|r| r == Done::Stuck)),
        ("Not known: no answer".into(), of(&|r| r == Done::Unknown)),
        ("Not started".into(), of(&|r| r == Done::NotStarted)),
    ];
    for (what, who) in groups.iter().filter(|(_, w)| !w.is_empty()) {
        say(&format!("{what}: {}", who.join(", ")));
    }
    let failed = of(&|r| !r.has_it() && r != Done::NotStarted);
    Err(reasoned(
        Code::Failed,
        "deploy_stopped",
        format!("{} of {} servers {} {commit}: it failed on {}", has.len(), all.len(), if has.len() == 1 { "has" } else { "have" }, if failed.is_empty() { "the checks before it began".to_string() } else { names(&failed) }),
        "Fix what failed, commit, and deploy again: servers that have the change are left as they are.",
        json!({ "commit": repo.commit, "dirty": repo.dirty, "servers": servers }),
    ))
}

/// `nami deploy status`.
pub fn status(root: &Path, targets: &[String], ssh_config: Option<PathBuf>) -> Result<()> {
    let repo = open(root, Uncommitted::Ignore)?;
    let servers = select(&repo, targets)?;
    let ssh = Ssh::new(ssh_config)?;
    let d = Deploy { ssh: &ssh };
    let work: Vec<&Server> = servers.iter().collect();
    // (Its state is for anyone to read: no rights are needed.)
    let found: Vec<Result<Status, Problem>> = each(work, LOOK_AT_ONCE, |s| {
        let said = d.ssh.run(&s.name, "sh", STATUS.as_bytes(), Duration::from_secs(90), false).map_err(|f| Problem::of(&f, &s.name))?;
        if said.lines().any(|l| l.trim() == "nami-probe missing=yes") {
            return Err(Problem { reason: Some("nami_missing".into()), ..Problem::new("nami isn't installed there", Some("nami deploy --install-nami installs it.".into())) });
        }
        match wire::answer(&said) {
            Ok(Ok(v)) => Ok(v),
            Ok(Err(e)) => Err(Problem { all: e.0.clone(), ..Problem::new(e.message(), e.hint()) }),
            Err(_) => Err(Problem::new("its nami is from before nami deploy", Some("nami deploy --install-nami updates it.".into()))),
        }
    });
    let mut json_out = Vec::new();
    let width = servers.iter().map(|s| s.name.len()).max().unwrap_or(0);
    let now = tell::now();
    for (s, f) in servers.iter().zip(&found) {
        let name = format!("{:<width$}", s.name);
        let st = match f {
            Ok(st) => st,
            Err(p) => {
                say(&format!("✗ {name}  {}", p.message));
                if let Some(h) = &p.hint {
                    say(&format!("  {h}"));
                }
                let mut v = json!({ "server": s.name, "reachable": !p.lost, "error": p.json() });
                if p.lost {
                    v["error"]["reason"] = json!("unreachable");
                }
                json_out.push(v);
                continue;
            }
        };
        // The commit's files for it, against those it was sent.
        let current = st.deployed.as_ref().and_then(|dep| Some(repo.send(s, &BTreeMap::new()).ok()?.tree == dep.origin.tree));
        let behind = st.deployed.as_ref().and_then(|dep| repo.behind(&dep.origin.commit));
        let mut v = serde_json::to_value(st)?;
        v["server"] = json!(s.name);
        v["reachable"] = json!(true);
        v["current"] = json!(current);
        v["behind"] = json!(behind);
        if let Some(dep) = &st.deployed {
            v["deployed"] = json!({ "repo": dep.origin.repo, "commit": dep.origin.commit, "dirty": dep.origin.dirty, "by": dep.by, "at": dep.at, "change": dep.change });
        }
        json_out.push(v);
        let change = st.change.map_or("nothing applied".to_string(), |c| format!("change {c}"));
        let dep = match &st.deployed {
            Some(dep) => {
                let who = dep.by.agent.as_deref().or(dep.by.person.as_deref()).unwrap_or("someone");
                let old = match (current, behind) {
                    (Some(false), Some(n)) if n > 0 => format!(" · {} behind", tell::count(n, "commit", "commits")),
                    (Some(false), _) => " · not this commit's files".to_string(),
                    _ => String::new(),
                };
                format!("{} by {who}, {}{old}", commit_words(&dep.origin.commit, dep.origin.dirty), tell::ago(dep.at, now))
            }
            None => "never deployed to".into(),
        };
        let good = st.drift.is_empty() && st.failed_units.is_empty() && st.deployed.is_some() && current != Some(false);
        say(&format!("{} {name}  {change} · {dep}", if good { "✓" } else { "⚠" }));
        for l in st.drift.iter().map(|l| clean(l)).chain(st.failed_units.iter().map(|u| format!("{} failed", clean(u)))).chain(st.busy.iter().map(|b| format!("a deploy is being made there, by {b}"))) {
            say(&format!("    ⚠ {l}"));
        }
    }
    if errors::json() {
        println!("{}", json!({ "repo": repo.address, "commit": repo.commit, "servers": json_out }));
    }
    Ok(())
}

const STATUS: &str = r#"
for f in /nami/bin/nami /nix/var/nami/bin/nami /usr/local/bin/nami; do
  [ -x "$f" ] || continue
  sudo -n "$f" deploy-server status </dev/null 2>/dev/null && exit 0
  "$f" deploy-server status </dev/null 2>/dev/null
  exit 0
done
echo nami-probe missing=yes
"#;

#[cfg(test)]
mod tests {
    use super::*;

    const HELLO: &str = "nami-deploy {\"ok\":{\"protocol\":1,\"nami\":\"0.42.0\",\"system\":\"aarch64-linux\",\"nami_os\":false,\"systemd\":true}}";

    fn probe(lines: &[&str]) -> Result<(Found, Hello), Problem> {
        read_probe("web1", &format!("Welcome!\n{}\n", lines.join("\n")))
    }

    #[test]
    fn a_probe_says_how_nami_runs_there() {
        let base = ["nami-probe os=Linux", "nami-probe uid=1000", "nami-probe user=ada", "nami-probe groups=ada sudo", "nami-probe nami=/nami/bin/nami", "nami-probe version=nami 0.41.0"];
        let with = |more: &[&str]| probe(&[&base[..], more].concat());
        let (f, h) = with(&["nami-probe sudo=yes", "nami-probe as=sudo", HELLO]).unwrap();
        assert_eq!(f, Found::Ready(Route { prefix: "sudo -n ", nami: "/nami/bin/nami".into() }));
        assert_eq!(h.system, "aarch64-linux");
        let (f, _) = with(&["nami-probe no-sudo=sudo: a password is required", "nami-probe as=daemon", HELLO]).unwrap();
        assert!(matches!(f, Found::Ready(r) if r.prefix.starts_with("env ")));
        // One from before nami deploy.
        let (f, _) = with(&["nami-probe sudo=yes", "nami-probe no-sudo=hint: nami help --all lists them all", "nami-probe no-daemon=hint: nami help --all lists them all"]).unwrap();
        assert_eq!(f, Found::Older(Route { prefix: "sudo -n ", nami: "/nami/bin/nami".into() }, "0.41.0".into()));
        // No rights: said, with what to do.
        let p = with(&["nami-probe no-sudo=sudo: a password is required", "nami-probe no-daemon=error: Not changed: that needs an admin's password."]).unwrap_err();
        assert!(p.message.contains("a password is asked for") && p.hint.unwrap().contains("NOPASSWD: /nami/bin/nami deploy-server *"), "{}", p.message);
        let p = probe(&["nami-probe os=Linux", "nami-probe uid=1000", "nami-probe user=eve", "nami-probe groups=eve", "nami-probe nami=/nami/bin/nami", "nami-probe no-daemon=x"]).unwrap_err();
        assert_eq!((p.reason.as_deref(), p.message.as_str()), (Some("not_admin"), "eve may not change it: it isn't an administrator there"));
        // None there.
        assert_eq!(probe(&["nami-probe os=Linux", "nami-probe uid=0", "nami-probe user=root"]).unwrap().0, Found::Missing(""));
        assert!(probe(&["nami-probe os=Linux", "nami-probe uid=1000", "nami-probe user=ada", "nami-probe groups=ada sudo"]).is_err());
        assert!(probe(&["nami-probe os=Darwin"]).unwrap_err().message.contains("Linux servers"));
        assert!(probe(&[]).unwrap_err().message.contains("didn't run a command"));
    }

    #[test]
    fn a_server_cannot_choose_what_runs_here_or_there() {
        let p = probe(&["nami-probe os=Linux", "nami-probe uid=0", "nami-probe nami=/tmp/x; rm -rf ~", "nami-probe as=root", HELLO]).unwrap_err();
        assert!(p.message.contains("a place nami deploy doesn't know"));
        let p = probe(&["nami-probe os=Linux", "nami-probe uid=0", "nami-probe nami=/nami/bin/nami", "nami-probe as=root", &HELLO.replace("aarch64-linux", "../../x")]).unwrap_err();
        assert!(p.message.contains("it says it's ../../x"), "{}", p.message);
        let p = probe(&["nami-probe os=\u{1b}[2JPlan9"]).unwrap_err();
        assert!(!p.message.contains('\u{1b}'), "{:?}", p.message);
    }

    fn ok(change: u64) -> Outcome {
        Outcome { result: Done::Deployed, change: Some(change), problem: None }
    }

    #[test]
    fn one_first_then_a_few_and_no_more_after_a_failure() {
        let (now, most, begun) = (Mutex::new(0usize), Mutex::new(0usize), Mutex::new(Vec::new()));
        let apply = |i: usize| {
            begun.lock().unwrap().push(i);
            {
                let mut n = now.lock().unwrap();
                *n += 1;
                let mut m = most.lock().unwrap();
                *m = (*m).max(*n);
                assert!(i != 0 || *n == 1, "the first is alone");
            }
            std::thread::sleep(Duration::from_millis(20));
            *now.lock().unwrap() -= 1;
            ok(i as u64)
        };
        let out = roll((0..9).collect(), 3, false, apply);
        assert_eq!(out.len(), 9);
        assert!(out.values().all(|o| o.result == Done::Deployed));
        assert!(*most.lock().unwrap() <= 3 && begun.lock().unwrap()[0] == 0);
        // The first fails: nothing else begins.
        let fail = |at: usize| move |i: usize| if i == at { Outcome { result: Done::WentBack, change: Some(1), problem: None } } else { ok(2) };
        let out = roll(vec![0, 1, 2], 2, false, fail(0));
        assert_eq!(out.values().map(|o| o.result).collect::<Vec<_>>(), [Done::WentBack, Done::NotStarted, Done::NotStarted]);
        // One by one, the third fails.
        let out = roll((0..5).collect(), 1, false, fail(2));
        assert_eq!(out.values().map(|o| o.result).collect::<Vec<_>>(), [Done::Deployed, Done::Deployed, Done::WentBack, Done::NotStarted, Done::NotStarted]);
        let out = roll((0..5).collect(), 1, true, fail(2));
        assert_eq!(out.values().filter(|o| o.result == Done::Deployed).count(), 4, "--keep-going");
        assert!(roll(Vec::new(), 4, false, ok_never).is_empty());
    }

    fn ok_never(_: usize) -> Outcome {
        unreachable!()
    }

    #[test]
    fn the_hash_is_every_servers_plan_and_files() {
        let a = BTreeMap::from([("web1", ("p1", "t1")), ("web2", ("p2", "t2"))]);
        let h = hash_of(&a);
        assert_eq!(h, hash_of(&a.clone()));
        for b in [BTreeMap::from([("web1", ("p1", "t1"))]), BTreeMap::from([("web1", ("p1", "t1")), ("web2", ("p3", "t2"))]), BTreeMap::from([("web1", ("p1", "t1")), ("web2", ("p2", "t3"))]), BTreeMap::from([("web1", ("p1", "t1")), ("web3", ("p2", "t2"))])] {
            assert_ne!(hash_of(&b), h);
        }
        assert!(same_plan(&h, &h, &a).is_ok() && same_plan(&h[..12], &h, &a).is_ok());
        for bad in ["", &h[..8], "0123456789abcdef"] {
            let v = errors::json_of(&same_plan(bad, &h, &a).unwrap_err());
            assert_eq!((v["error"]["code"].as_str(), v["error"]["reason"].as_str(), v["error"]["hash"].as_str()), (Some("conflict"), Some("plan_changed"), Some(h.as_str())));
        }
    }

    #[test]
    fn yes_is_to_servers_that_were_named() {
        let o = |targets: &[&str], yes: bool, hash: Option<&str>| Options { targets: targets.iter().map(|t| t.to_string()).collect(), yes, plan_hash: hash.map(String::from), ..Default::default() };
        let e = named_for_yes(&o(&[], true, None)).unwrap_err();
        assert_eq!(errors::classify(&e).0, Code::InvalidArgs);
        for fine in [o(&["web1"], true, None), o(&["web"], true, None), o(&[], false, None), o(&[], true, Some("0123456789ab")), o(&[], false, Some("0123456789ab"))] {
            assert!(named_for_yes(&fine).is_ok(), "{fine:?}");
        }
    }

    #[test]
    fn the_installer_is_run_from_an_address_alone() {
        assert!(installer().unwrap().contains("'https://namios.dev/install'"));
    }
}
