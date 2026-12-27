//! A server over ssh: the computer's own ssh program, which reads the person's ~/.ssh/config and
//! asks their agent for keys. nami keeps none, and turns no check of ssh's off. One connection a
//! server, shared by what's run on it (ControlMaster), its socket in a folder of this run's alone.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};

use super::repo::Scratch;
use super::{clean, wire};

/// Until a server that doesn't answer is given up.
const CONNECT: u32 = 10;

/// ssh, as this run starts it.
pub struct Ssh {
    config: Option<PathBuf>,
    sockets: Scratch,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Failure {
    /// ssh got no connection, or lost it: why.
    Unreachable(String),
    /// It took longer than it may, and what it said last.
    TimedOut(Duration, String),
    /// What it ran failed: its exit code and what it said last.
    Failed(i32, String),
}

impl Failure {
    pub fn said(&self) -> String {
        match self {
            Failure::Unreachable(why) => why.clone(),
            Failure::TimedOut(d, last) => format!("no answer in {}{}", crate::tell::duration(*d), if last.is_empty() { String::new() } else { format!("; it said last: {last}") }),
            Failure::Failed(code, why) => if why.is_empty() { format!("exit code {code}") } else { why.clone() },
        }
    }

    /// What to do about it, where that's known.
    pub fn hint(&self, host: &str) -> Option<String> {
        let Failure::Unreachable(why) = self else { return None };
        let w = why.to_lowercase();
        Some(if w.contains("host key verification failed") || w.contains("host key is known") {
            format!("Connect once by hand to check its key: ssh {host}")
        } else if w.contains("permission denied") {
            format!("nami deploy never asks for a password. ssh needs a key {host} accepts, in ssh-agent if it has a passphrase: ssh -o BatchMode=yes {host} true")
        } else if w.contains("could not resolve") || w.contains("name or service not known") {
            format!("Its address goes in ~/.ssh/config: Host {host}, HostName <address>")
        } else {
            format!("ssh {host} says more.")
        })
    }
}

/// ssh's own words for why it got nowhere, from its stderr.
fn why(stderr: &str) -> String {
    let lines: Vec<String> = stderr.lines().map(|l| clean(l).trim().to_string()).filter(|l| !l.is_empty()).collect();
    let telling = |l: &&String| {
        let l = l.to_lowercase();
        ["permission denied", "verification failed", "could not resolve", "connection refused", "timed out", "no route", "connection closed", "connection reset", "unreachable", "bad configuration", "too many authentication"].iter().any(|w| l.contains(w))
    };
    lines.iter().rev().find(telling).or(lines.last()).cloned().unwrap_or_else(|| "ssh couldn't connect".into())
}

impl Ssh {
    pub fn new(config: Option<PathBuf>) -> Result<Ssh> {
        // A socket's path may be 104 characters on a Mac, whose own temporary folder has a long one.
        let parent = Path::new("/tmp");
        let sockets = Scratch::new(if parent.is_dir() { parent } else { Path::new("/var/tmp") }, "nami-ssh")?;
        let config = config.map(|c| std::path::absolute(&c)).transpose()?;
        if let Some(c) = &config {
            anyhow::ensure!(c.is_file(), "{}: there's no such file", c.display());
        }
        Ok(Ssh { config, sockets })
    }

    /// `ssh <host> <remote>`. `fresh`: a connection of its own, as someone would make now.
    fn command(&self, host: &str, remote: &str, fresh: bool) -> Command {
        debug_assert!(super::host_ok(host));
        let mut c = Command::new("ssh");
        if let Some(f) = &self.config {
            c.arg("-F").arg(f);
        }
        for o in ["BatchMode=yes", &format!("ConnectTimeout={CONNECT}"), "ServerAliveInterval=5", "ServerAliveCountMax=3", "ForwardAgent=no", "ForwardX11=no", "ClearAllForwardings=yes", "PermitLocalCommand=no", "RemoteCommand=none", "RequestTTY=no", "LogLevel=ERROR"] {
            c.args(["-o", o]);
        }
        if fresh {
            c.args(["-o", "ControlMaster=no", "-o", "ControlPath=none"]);
        } else {
            c.args(["-o", "ControlMaster=auto", "-o", "ControlPersist=60", "-o"]).arg(format!("ControlPath={}", self.socket(host).display()));
        }
        // (`--`: nothing after it is an option, whatever it's called.)
        c.args(["--", host, remote]);
        c
    }

    fn socket(&self, host: &str) -> PathBuf {
        self.sockets.path().join(&crate::catalog::sha256_hex(host.as_bytes())[..12])
    }

    /// Runs `remote`, a line of plain words, on `host`, with `input` on its stdin. Its stdout.
    pub fn run(&self, host: &str, remote: &str, input: &[u8], limit: Duration, fresh: bool) -> Result<String, Failure> {
        self.start(host, remote, input, limit, fresh).unwrap_or_else(|e| Err(Failure::Unreachable(format!("{e:#}"))))
    }

    fn start(&self, host: &str, remote: &str, input: &[u8], limit: Duration, fresh: bool) -> Result<Result<String, Failure>> {
        // stderr to a file: the shared connection's process keeps it open after this command ends.
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let err = self.sockets.path().join(format!("err-{}", N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
        let mut child = self
            .command(host, remote, fresh)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(std::fs::File::create(&err)?)
            .spawn()
            .context("running ssh: is OpenSSH's client installed?")?;
        feed(&mut child, input.to_vec());
        let (send, out) = std::sync::mpsc::channel();
        let stdout = child.stdout.take().context("piped")?;
        std::thread::spawn(move || {
            let mut data = Vec::new();
            let _ = stdout.take(wire::MAX_ANSWER).read_to_end(&mut data);
            let _ = send.send(data);
        });
        let status = wait(&mut child, limit)?;
        let said = String::from_utf8_lossy(&std::fs::read(&err).unwrap_or_default()).chars().take(1 << 20).collect::<String>();
        let _ = std::fs::remove_file(&err);
        let last = || said.lines().rev().map(|l| clean(l).trim().to_string()).find(|l| !l.is_empty()).unwrap_or_default();
        let Some(status) = status else { return Ok(Err(Failure::TimedOut(limit, last()))) };
        let data = out.recv_timeout(Duration::from_secs(10)).unwrap_or_default();
        Ok(match status.code() {
            Some(0) => Ok(String::from_utf8_lossy(&data).into_owned()),
            Some(255) | None => Err(Failure::Unreachable(why(&said))),
            // (Its answer, an error too, is the marked line; else what it said last.)
            Some(_) if String::from_utf8_lossy(&data).lines().any(|l| l.trim().starts_with(wire::MARK)) => Ok(String::from_utf8_lossy(&data).into_owned()),
            Some(code) => Err(Failure::Failed(code, last())),
        })
    }

    /// Ends the shared connections.
    fn close(&self) {
        for e in std::fs::read_dir(self.sockets.path()).into_iter().flatten().flatten().filter(|e| !e.file_name().to_string_lossy().starts_with("err-")) {
            let mut c = Command::new("ssh");
            if let Some(f) = &self.config {
                c.arg("-F").arg(f);
            }
            let child = c.args(["-O", "exit", "-o"]).arg(format!("ControlPath={}", e.path().display())).args(["--", "nami"]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
            if let Ok(mut child) = child {
                let _ = wait(&mut child, Duration::from_secs(3));
            }
        }
    }

    /// Ends the shared connection to `host`: the next command makes a new one.
    pub fn forget(&self, host: &str) {
        let _ = std::fs::remove_file(self.socket(host));
    }
}

impl Drop for Ssh {
    fn drop(&mut self) {
        self.close();
    }
}

/// Writes `input` to a command, on a thread of its own. One that ended without reading it (ssh got no
/// connection) says so by its exit.
pub fn feed(child: &mut std::process::Child, input: Vec<u8>) -> std::thread::JoinHandle<()> {
    let mut stdin = crate::pipe::Stdin::of(child);
    std::thread::spawn(move || {
        let _ = stdin.write_all(&input);
    })
}

/// The child's end, or None once `limit` is over and it's been stopped.
fn wait(child: &mut Child, limit: Duration) -> Result<Option<std::process::ExitStatus>> {
    let start = Instant::now();
    loop {
        if let Some(s) = child.try_wait()? {
            return Ok(Some(s));
        }
        if start.elapsed() >= limit {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(if start.elapsed() < Duration::from_secs(1) { 10 } else { 50 }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(fresh: bool, config: Option<&str>) -> Vec<String> {
        // (Its folder as a deploy has it: a Mac's own temporary one is too long for a socket.)
        let mut ssh = Ssh::new(None).unwrap();
        ssh.config = config.map(PathBuf::from);
        ssh.command("web1", "sh", fresh).get_args().map(|a| a.to_string_lossy().into_owned()).collect()
    }

    #[test]
    fn ssh_is_run_without_asking_or_trusting_more() {
        let a = args(false, Some("/x/config"));
        assert_eq!(&a[..2], ["-F", "/x/config"]);
        assert_eq!(&a[a.len() - 3..], ["--", "web1", "sh"], "the host is never read as an option");
        for o in ["BatchMode=yes", "ForwardAgent=no", "ClearAllForwardings=yes", "PermitLocalCommand=no"] {
            assert!(a.iter().any(|x| x == o), "{o}");
        }
        assert!(!a.iter().any(|x| x.contains("StrictHostKeyChecking") || x.contains("UserKnownHostsFile") || x.contains("Password")), "ssh's own checks stay as the person has them: {a:?}");
        let socket = a.iter().find(|x| x.starts_with("ControlPath=")).unwrap();
        assert!(socket.len() < 100, "a socket's path is short: {socket}");
        let f = args(true, None);
        assert!(f.iter().any(|x| x == "ControlPath=none") && !f.iter().any(|x| x == "ControlMaster=auto"));
    }

    #[test]
    fn why_ssh_got_nowhere_is_one_line() {
        assert_eq!(why("** WARNING: x\nroot@web1: Permission denied (publickey).\r\n"), "root@web1: Permission denied (publickey).");
        assert_eq!(why("No ED25519 host key is known for web1 and you have requested strict checking.\r\nHost key verification failed.\r\n"), "Host key verification failed.");
        assert_eq!(why(""), "ssh couldn't connect");
        assert!(Failure::Unreachable("Host key verification failed.".into()).hint("web1").unwrap().contains("ssh web1"));
    }

    #[test]
    fn a_command_that_hangs_is_stopped() {
        let mut c = Command::new("sleep").arg("30").spawn().unwrap();
        let start = Instant::now();
        assert!(wait(&mut c, Duration::from_millis(200)).unwrap().is_none());
        assert!(start.elapsed() < Duration::from_secs(5));
    }
}
