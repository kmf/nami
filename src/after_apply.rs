//! After a change: did it break anything it started? The services a change starts or restarts
//! are watched for a few seconds, and on a computer's change whether it still has a network if
//! it had one. If one failed, or keeps restarting, or the network went, the computer goes back
//! to the change before: by itself when nobody can answer (`--yes`, `--json`, the daily update,
//! an agent), after a yes when someone's at the terminal. `nami apply --keep` keeps the change
//! anyway. Only what the change touched counts: a service that had failed before it isn't its
//! fault. The file stays as it was written, so it can be fixed and applied again.
//!
//! [`watch`] is called as the services are switched (profile.rs, before they stop); [`check`]
//! after the change is made (cmd/apply.rs).

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::Result;

use crate::errors::{Code, Coded};
use crate::profile::Profiles;

/// What a change touched, as it switched.
struct Watched {
    user: bool,
    /// The units it started or restarted, each with its state before.
    units: Vec<(String, String)>,
    /// Those of them a changed /etc file restarted (`restarts`), which ran before: started
    /// again when the change goes back, as systemd's try-restart leaves a failed one alone.
    ran: Vec<String>,
    /// The computer had a default route before (a computer's change, on Linux).
    network: bool,
}

thread_local! {
    static WATCHED: RefCell<Option<Watched>> = const { RefCell::new(None) };
}

/// A deploy's first change to a server goes back to nothing when it breaks something.
static DEPLOYING: AtomicBool = AtomicBool::new(false);

pub fn set_deploying(on: bool) {
    DEPLOYING.store(on, Ordering::Relaxed);
}

static KEEP: AtomicBool = AtomicBool::new(false);

/// `nami apply --keep`: keep the change even if what it started failed.
pub fn set_keep(on: bool) {
    KEEP.store(on, Ordering::Relaxed);
}

/// The units `activation` will start or restart, and those `restarts` names for the /etc files that
/// change, with their states now; for a computer's change, whether it has a network now.
pub fn watch(activation: &crate::services::Activation, restarts: &[String], system: bool) {
    let target = activation.target();
    if !target.live || target.launchd {
        return;
    }
    let mut names: Vec<String> = activation.plan.start.iter().chain(&activation.plan.restart).cloned().collect();
    names.sort();
    names.dedup();
    let before = crate::services::states(target, &names);
    // (A new unit's failure is this change's, whatever systemd remembers of one with its name: the
    // same change made before, and gone back.)
    let mut units: Vec<(String, String)> = names.into_iter().zip(before).map(|(u, s)| if activation.is_new(&u) { (u, "new".into()) } else { (u, s) }).collect();
    let others: Vec<String> = restarts.iter().filter(|r| !units.iter().any(|(u, _)| u == *r)).cloned().collect();
    let states = if others.is_empty() { Vec::new() } else { crate::services::states(target, &others) };
    let others: Vec<(String, String)> = others.into_iter().zip(states).filter(|(_, s)| s == "active").collect();
    let ran = others.iter().map(|(u, _)| u.clone()).collect();
    units.extend(others);
    WATCHED.with(|w| *w.borrow_mut() = Some(Watched { user: target.user, units, ran, network: system && has_default_route() }));
}

/// After going back: systemd forgets the failure of units that went with the change.
fn forget_gone(user: bool, units: &[String]) {
    for u in units {
        let mut show = crate::services::systemctl();
        let mut reset = crate::services::systemctl();
        if user {
            show.arg("--user");
            reset.arg("--user");
        }
        if show.args(["show", "-p", "LoadState", "--value", u]).output().is_ok_and(|o| String::from_utf8_lossy(&o.stdout).trim() == "not-found") {
            let _ = reset.args(["reset-failed", u]).output();
        }
    }
}

/// After going back: system units that ran before the change and don't now are started.
pub fn revive(units: &[String]) {
    for u in units {
        let state = states(false, std::slice::from_ref(u));
        if state.first().is_some_and(|(a, _)| a == "active" || a == "activating" || a == "reloading") {
            continue;
        }
        let _ = crate::services::systemctl().args(["reset-failed", u]).output();
        match crate::services::systemctl().args(["start", u]).output() {
            Ok(o) if o.status.success() => crate::say!("started {u} again"),
            Ok(o) => crate::say!("warning: couldn't start {u} again: {}", String::from_utf8_lossy(&o.stderr).trim()),
            Err(e) => crate::say!("warning: couldn't start {u} again: {e}"),
        }
    }
}

/// Forgets what was watched: a change that goes back watches nothing of its own.
pub fn forget() {
    WATCHED.with(|w| w.borrow_mut().take());
}

/// Whether the computer has a default route (IPv4 or IPv6): there's a way out.
pub fn has_default_route() -> bool {
    let v4 = std::fs::read_to_string("/proc/net/route").unwrap_or_default();
    let v6 = std::fs::read_to_string("/proc/net/ipv6_route").unwrap_or_default();
    v4.lines().skip(1).any(|l| l.split_whitespace().nth(1) == Some("00000000"))
        || v6.lines().any(|l| l.split_whitespace().next() == Some("00000000000000000000000000000000") && l.split_whitespace().nth(1) == Some("00"))
}

/// `ActiveState` and `SubState` of each unit.
fn states(user: bool, units: &[String]) -> Vec<(String, String)> {
    units
        .iter()
        .map(|u| {
            let mut cmd = crate::services::systemctl();
            if user {
                cmd.arg("--user");
            }
            let out = cmd.args(["show", "--property=ActiveState,SubState", "--value", u]).output().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
            let mut l = out.lines();
            (l.next().unwrap_or("unknown").to_string(), l.next().unwrap_or("").to_string())
        })
        .collect()
}

/// What broke, from the units' states now: failed, or restarting after failing.
pub fn broken(units: &[(String, String)], now: &[(String, String)]) -> Vec<String> {
    units
        .iter()
        .zip(now)
        .filter(|((_, before), (active, sub))| before != "failed" && (active == "failed" || sub == "auto-restart"))
        .map(|((u, _), _)| u.clone())
        .collect()
}

/// Waits for the watched units to settle (at least 3 s, at most 15 s), and says what broke.
fn settle(w: &Watched) -> (Vec<String>, bool) {
    let names: Vec<String> = w.units.iter().map(|(u, _)| u.clone()).collect();
    let start = Instant::now();
    loop {
        let now = states(w.user, &names);
        let settling = now.iter().any(|(a, s)| a == "activating" || a == "deactivating" || a == "reloading" || s == "auto-restart");
        let network_gone = w.network && !has_default_route();
        let waited = start.elapsed();
        if (waited >= Duration::from_secs(3) && !settling && !network_gone) || waited >= Duration::from_secs(15) {
            return (broken(&w.units, &now), network_gone);
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// After a change from `before` to `after`: if what it started broke, go back to `before`.
pub fn check(profiles: &Profiles, before: Option<u64>, after: Option<u64>) -> Result<()> {
    let Some(w) = WATCHED.with(|w| w.borrow_mut().take()) else { return Ok(()) };
    let (Some(after), true) = (after, before != after) else { return Ok(()) };
    if w.units.is_empty() && !w.network {
        return Ok(());
    }
    let (failed, network_gone) = settle(&w);
    if failed.is_empty() && !network_gone {
        return Ok(());
    }
    let journal = |u: &str| if w.user { format!("journalctl --user -u {u}") } else { format!("journalctl -u {u}") };
    let mut what: Vec<String> = failed.iter().map(|u| format!("{u} failed")).collect();
    if network_gone {
        what.push("the network went".into());
    }
    let what = crate::tell::and_list(&what);
    let paint = crate::style::err();
    for u in &failed {
        eprintln!("{}", paint.line(&format!("✗ {u} failed after change {after} · its log: {}", journal(u))));
    }
    if network_gone {
        eprintln!("{}", paint.line(&format!("✗ The network went after change {after}")));
    }
    let undo = crate::tell::undo_command(profiles.is_system());
    let deploying = DEPLOYING.load(Ordering::Relaxed);
    if before.is_none() && deploying {
        profiles.stop_leaving(after, None);
        profiles.back_to_nothing()?;
        forget();
        forget_gone(w.user, &failed);
        revive(&w.ran);
        return Err(went_back(&what, after, None, failed, network_gone, None));
    }
    let Some(back) = before else {
        eprintln!("{}", paint.line(&format!("⚠ This is the first change, so there's nothing to go back to · {undo} takes it out")));
        return Ok(());
    };
    if KEEP.load(Ordering::Relaxed) {
        eprintln!("{}", paint.line(&format!("⚠ Kept anyway (--keep) · {undo} goes back to change {back}")));
        return Ok(());
    }
    if crate::errors::may_ask() && !crate::errors::json() {
        eprint!("Go back to change {back}? [Y/n] ");
        let mut line = String::new();
        let _ = std::io::stdin().read_line(&mut line);
        if line.trim().eq_ignore_ascii_case("n") || line.trim().eq_ignore_ascii_case("no") {
            eprintln!("{}", paint.line(&format!("⚠ Kept · {undo} goes back to change {back}")));
            return Ok(());
        }
    }
    profiles.stop_leaving(after, Some(back));
    profiles.switch_back(back)?;
    forget();
    forget_gone(w.user, &failed);
    if !w.user {
        revive(&w.ran);
    }
    let file = if profiles.is_system() { "system.nami" } else { "your file" };
    Err(went_back(&what, after, Some(back), failed, network_gone, (!deploying).then_some(file)))
}

/// `file`: the person's, which stays as it is. None on a server that's deployed to: its files go back too.
fn went_back(what: &str, after: u64, back: Option<u64>, failed: Vec<String>, network_gone: bool, file: Option<&str>) -> anyhow::Error {
    let to = back.map_or_else(|| "how it was before nami's first change".to_string(), |b| format!("change {b}"));
    anyhow::Error::new(Coded {
        code: Code::Failed,
        message: format!("{what} after change {after}, so nami went back to {to}{}", file.map(|f| format!("; {f} is as you wrote it")).unwrap_or_default()),
        hint: Some(match file {
            Some(_) => "Fix what failed (its log says why), then apply again. `nami apply --keep` keeps a change even when this happens.".to_string(),
            None => failed.first().map_or("Fix the change to its network.".to_string(), |u| format!("Its log, on the server: journalctl -u {u}")),
        }),
        reason: Some("went_back"),
        data: Some(serde_json::json!({ "failed": failed, "network_gone": network_gone, "change": after, "went_back_to": back })),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(a: &str, b: &str) -> (String, String) {
        (a.into(), b.into())
    }

    #[test]
    fn only_what_the_change_broke_counts() {
        let units = vec![s("a.service", "inactive"), s("b.service", "active"), s("c.service", "failed"), s("d.service", "inactive"), s("e.service", "inactive")];
        let now = vec![s("active", "running"), s("failed", "failed"), s("failed", "failed"), s("activating", "auto-restart"), s("inactive", "dead")];
        // c had failed before the change: not its doing. e ran once and finished (a oneshot).
        assert_eq!(broken(&units, &now), ["b.service", "d.service"]);
    }
}
