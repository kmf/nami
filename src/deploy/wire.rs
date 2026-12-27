//! What `nami deploy` and a server's `nami deploy-server` say to each other: one JSON request on
//! the server's stdin (then, for `receive`, the files), and one line of JSON back, marked, as a
//! login's own messages may come before it.

use std::collections::BTreeMap;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Changes when an older nami on a server couldn't be deployed to by a newer one here.
pub const PROTOCOL: u32 = 1;

/// Before each answer.
pub const MARK: &str = "nami-deploy ";

/// The most a server's answer may be, and the files sent to one.
pub const MAX_ANSWER: u64 = 64 << 20;
pub const MAX_TREE: u64 = 512 << 20;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Hello {
    pub protocol: u32,
    pub nami: String,
    /// `x86_64-linux`.
    pub system: String,
    /// On namiOS, system.nami is the whole system.
    pub nami_os: bool,
    pub systemd: bool,
    /// A deploy that's being made now: who makes it.
    #[serde(default)]
    pub busy: Option<String>,
}

/// Which sent files, and which folder of them is the server's.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Tree {
    pub tree: String,
    pub server: String,
    /// The agent that deploys, for the server's agents.nami.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// The files have changes that aren't committed.
    #[serde(default)]
    pub dirty: bool,
    /// With `lock`: the newest catalog first (`--upgrade`).
    #[serde(default)]
    pub refresh: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Planned {
    /// None: `incomplete` says what nami.lock lacks.
    pub plan: Option<crate::plan::Plan>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incomplete: Option<String>,
    /// What system.nami has that this server leaves out.
    #[serde(default)]
    pub notes: Vec<String>,
    /// What the server's agents.nami doesn't let the agent do, and which file says so.
    #[serde(default)]
    pub agent_refused: Vec<String>,
    #[serde(default)]
    pub agent_rules: String,
    /// The files are those already there, and the change in use is their deploy's.
    #[serde(default)]
    pub in_use: bool,
}

/// Each nami.lock (by its path in the repo) as it is once it lacks nothing.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Locked {
    pub locks: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Apply {
    pub tree: String,
    pub plan_hash: String,
    pub origin: super::Origin,
    pub by: crate::agents::By,
    /// How long the server waits to be reached again, once it's made the change.
    pub contact_seconds: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Wait {
    pub id: String,
    /// Answer when it's no longer in this phase, or after `seconds`.
    #[serde(default)]
    pub from: Option<Phase>,
    #[serde(default)]
    pub seconds: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Applying,
    /// Made: it goes back unless it's reached over a new connection.
    Waiting,
    Deployed,
    /// Nothing was changed.
    Failed,
    WentBack,
    /// It failed, and couldn't go back all the way.
    Stuck,
}

impl Phase {
    pub fn is_final(self) -> bool {
        matches!(self, Phase::Deployed | Phase::Failed | Phase::WentBack | Phase::Stuck)
    }
}

/// A deploy on a server, as it stands.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct State {
    pub id: String,
    pub phase: Phase,
    /// The change in use before, and the one made. None: none.
    pub before: Option<u64>,
    pub change: Option<u64>,
    /// For `Waiting`: how long until it goes back.
    #[serde(default)]
    pub seconds_left: u64,
    /// As `--json` says an error.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<Value>,
}

/// `nami deploy status`, of one server.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Status {
    pub nami: String,
    pub system: String,
    pub change: Option<u64>,
    /// The deploy made last, and the change it made.
    pub deployed: Option<Deployed>,
    /// What differs from it now, a line each.
    pub drift: Vec<String>,
    /// systemd's failed units.
    pub failed_units: Vec<String>,
    #[serde(default)]
    pub busy: Option<String>,
}

/// The server's record of the deploy it has: `current.json`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Deployed {
    pub origin: super::Origin,
    pub by: crate::agents::By,
    pub at: u64,
    pub change: Option<u64>,
    /// Each file it put in the computer's config folder, by its sha256.
    #[serde(default)]
    pub files: BTreeMap<String, String>,
}

/// An error a server answered with, as `--json` says one.
#[derive(Debug, Clone)]
pub struct Refused(pub Value);

impl Refused {
    pub fn message(&self) -> String {
        self.0["message"].as_str().unwrap_or("it failed without saying why").to_string()
    }

    pub fn hint(&self) -> Option<String> {
        self.0["hint"].as_str().map(String::from)
    }

    pub fn reason(&self) -> &str {
        self.0["reason"].as_str().unwrap_or_default()
    }
}

/// The marked line in what a server said, read; everything in it made safe to print.
pub fn answer<T: serde::de::DeserializeOwned>(stdout: &str) -> Result<std::result::Result<T, Refused>> {
    let line = stdout.lines().rev().find_map(|l| l.trim().strip_prefix(MARK)).context("it gave no answer")?;
    let mut v: Value = serde_json::from_str(line).context("its answer doesn't read")?;
    super::clean_value(&mut v);
    if let Some(e) = v.get("error") {
        return Ok(Err(Refused(e.clone())));
    }
    Ok(Ok(serde_json::from_value(v["ok"].take()).context("its answer isn't one this nami knows")?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_is_found_among_a_logins_messages() {
        let said = "Welcome to web1!\n\u{1b}[2Jnami-deploy x\nnami-deploy {\"ok\":{\"protocol\":1,\"nami\":\"0.42.0\",\"system\":\"x86_64-linux\",\"nami_os\":false,\"systemd\":true}}\n";
        let h: Hello = answer(said).unwrap().unwrap();
        assert_eq!((h.protocol, h.nami.as_str(), h.busy), (1, "0.42.0", None));
        let e = answer::<Hello>("nami-deploy {\"error\":{\"message\":\"no\\u001b[31m\",\"reason\":\"plan_changed\"}}").unwrap().unwrap_err();
        assert_eq!((e.message().as_str(), e.reason()), ("no[31m", "plan_changed"));
        assert!(answer::<Hello>("Welcome\n").is_err() && answer::<Hello>("nami-deploy {").is_err());
    }
}
