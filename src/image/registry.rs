//! Sends an image to a registry: the OCI distribution protocol, with the sign-in that `docker login`
//! or `podman login` keeps on this computer. nami keeps none, and says none.

use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;

use anyhow::{anyhow, bail, ensure, Context, Result};
use base64::Engine;
use serde_json::Value;

use super::oci::{Blob, Made, MANIFEST};
use crate::net::{Agent, AgentBuilder, Error, Request, Response};

/// `ghcr.io/ada/shop:1.2`, taken apart.
#[derive(Debug, Clone, PartialEq)]
pub struct Name {
    pub host: String,
    pub path: String,
    pub tag: String,
}

impl Name {
    /// As Docker reads one: without a host it's Docker Hub's, without a tag `latest`.
    pub fn parse(text: &str) -> Result<Name> {
        let wrong = |why: &str| anyhow!("{text:?} isn't an image's name: {why} (ghcr.io/ada/shop:1.2)");
        ensure!(!text.contains("://"), wrong("it has no https:// in front"));
        ensure!(!text.contains('@'), wrong("a digest is what comes out, not what's asked for"));
        let (host, rest) = match text.split_once('/') {
            Some((h, r)) if h.contains(['.', ':']) || h == "localhost" => (h.to_string(), r),
            _ => ("docker.io".to_string(), text),
        };
        let (path, tag) = rest.rsplit_once(':').unwrap_or((rest, "latest"));
        let path = if host == "docker.io" && !path.contains('/') { format!("library/{path}") } else { path.to_string() };
        let part = |p: &str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b)) && p.as_bytes()[0].is_ascii_alphanumeric();
        ensure!(path.split('/').all(part), wrong("its parts are lowercase letters, digits, `.`, `_` and `-`"));
        ensure!(!tag.is_empty() && tag.len() <= 128 && tag.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)) && !tag.starts_with(['.', '-']), wrong("a tag is letters, digits, `.`, `_` and `-`"));
        ensure!(host.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '['), wrong("the registry's address isn't one"));
        ensure!(host.bytes().all(|b| b.is_ascii_alphanumeric() || b".:-[]".contains(&b)), wrong("the registry's address isn't one"));
        Ok(Name { host, path, tag: tag.to_string() })
    }

    /// `docker.io/library/shop:1.2` for `shop:1.2`.
    pub fn whole(text: &str) -> String {
        Name::parse(text).map_or_else(|_| text.to_string(), |n| format!("{}/{}:{}", n.host, n.path, n.tag))
    }

    /// On this computer, where no certificate is needed.
    fn here(&self) -> bool {
        let host = self.host.rsplit_once(':').filter(|(_, p)| p.bytes().all(|b| b.is_ascii_digit())).map_or(self.host.as_str(), |(h, _)| h);
        ["localhost", "127.0.0.1", "[::1]"].contains(&host)
    }

    fn server(&self) -> String {
        match (self.host.as_str(), self.here()) {
            ("docker.io", _) => "https://registry-1.docker.io".into(),
            (h, true) => format!("http://{h}"),
            (h, false) => format!("https://{h}"),
        }
    }
}

/// Someone's sign-in at a registry. Without Debug: it's never printed.
#[derive(Clone, PartialEq)]
enum Login {
    Password(String, String),
    /// Docker's identity token, for the registry's token service.
    Token(String),
}

/// Where Podman and Docker keep them, in the order they're looked in.
fn login_files(env: impl Fn(&str) -> Option<String>) -> Vec<PathBuf> {
    let env = |k: &str| env(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    let home = env("HOME");
    let config = env("XDG_CONFIG_HOME").or_else(|| home.as_ref().map(|h| h.join(".config")));
    [
        env("REGISTRY_AUTH_FILE"),
        env("DOCKER_CONFIG").map(|d| d.join("config.json")),
        env("XDG_RUNTIME_DIR").map(|d| d.join("containers/auth.json")),
        config.map(|c| c.join("containers/auth.json")),
        home.map(|h| h.join(".docker/config.json")),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// The sign-in one of `files` has for `name`: its own path's, one above it, or its host's.
fn login(name: &Name, files: &[PathBuf]) -> Result<Option<Login>> {
    for f in files {
        let Ok(data) = std::fs::read(f) else { continue };
        // (Not the parser's own words: they can quote the file.)
        let v: Value = serde_json::from_slice(&data).map_err(|_| anyhow!("{} isn't JSON", f.display()))?;
        if let Some(l) = login_in(name, &v).with_context(|| format!("reading the sign-in for {} in {}", name.host, f.display()))? {
            return Ok(Some(l));
        }
    }
    Ok(None)
}

fn login_in(name: &Name, v: &Value) -> Result<Option<Login>> {
    let mut keys: Vec<String> = Vec::new();
    let whole = format!("{}/{}", name.host, name.path);
    keys.extend(std::iter::successors(Some(whole.as_str()), |k| k.rsplit_once('/').map(|(a, _)| a)).map(String::from));
    keys.push(format!("https://{}", name.host));
    if name.host == "docker.io" {
        keys.extend(["https://index.docker.io/v1/", "index.docker.io", "registry-1.docker.io"].map(String::from));
    }
    for k in &keys {
        if let Some(helper) = v["credHelpers"][k].as_str()
            && let Some(l) = ask_helper(helper, k)? {
                return Ok(Some(l));
            }
    }
    for k in &keys {
        let a = &v["auths"][k];
        if let Some(t) = a["identitytoken"].as_str().filter(|t| !t.is_empty()) {
            return Ok(Some(Login::Token(t.into())));
        }
        if let Some(t) = a["auth"].as_str().filter(|t| !t.is_empty()) {
            let plain = base64::engine::general_purpose::STANDARD.decode(t).ok().and_then(|b| String::from_utf8(b).ok());
            let (user, password) = plain.as_deref().and_then(|p| p.split_once(':')).context("its `auth` isn't a name and a password")?;
            return Ok(Some(Login::Password(user.into(), password.trim_end_matches('\0').into())));
        }
    }
    if let Some(helper) = v["credsStore"].as_str() {
        for k in &keys {
            if let Some(l) = ask_helper(helper, k)? {
                return Ok(Some(l));
            }
        }
    }
    Ok(None)
}

/// `docker-credential-<helper> get`, as Docker asks one.
fn ask_helper(helper: &str, server: &str) -> Result<Option<Login>> {
    ensure!(!helper.is_empty() && helper.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)), "{helper:?} isn't a credential helper's name");
    let program = format!("docker-credential-{helper}");
    let mut child = Command::new(&program).arg("get").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().with_context(|| format!("starting {program}"))?;
    // (One that doesn't read it has closed it.)
    let _ = crate::pipe::Stdin::of(&mut child).write_all(server.as_bytes());
    let out = child.wait_with_output()?;
    if !out.status.success() {
        return Ok(None); // It has none for this one.
    }
    let v: Value = serde_json::from_slice(&out.stdout).map_err(|_| anyhow!("{program} didn't answer with JSON"))?;
    let (user, secret) = (v["Username"].as_str().unwrap_or_default(), v["Secret"].as_str().unwrap_or_default());
    Ok(match (user, secret) {
        (_, "") => None,
        ("<token>", s) => Some(Login::Token(s.into())),
        (u, s) => Some(Login::Password(u.into(), s.into())),
    })
}

/// `Bearer realm="https://...",service="...",scope="..."`.
fn challenge(header: &str) -> Option<(String, Vec<(String, String)>)> {
    let (kind, rest) = header.trim().split_once(' ')?;
    let mut out = Vec::new();
    let mut rest = rest.trim();
    while let Some((key, after)) = rest.split_once('=') {
        let (value, more) = match after.strip_prefix('"') {
            Some(q) => q.split_once('"')?,
            None => after.split_once(',').unwrap_or((after, "")),
        };
        out.push((key.trim().to_ascii_lowercase(), value.to_string()));
        rest = more.trim_start_matches([',', ' ']);
    }
    Some((kind.to_ascii_lowercase(), out))
}

struct Registry {
    name: Name,
    http: Agent,
    files: Vec<PathBuf>,
    /// The Authorization header, once the registry has asked for one.
    says: Mutex<Option<String>>,
}

pub struct Sent {
    pub blobs: usize,
    pub bytes: u64,
    /// Those the registry had.
    pub had: usize,
}

/// Every blob the registry doesn't have, then the manifests, then the tag.
pub fn push(name: &Name, made: &Made) -> Result<Sent> {
    push_as(name, made, login_files(|k| std::env::var(k).ok()))
}

fn push_as(name: &Name, made: &Made, files: Vec<PathBuf>) -> Result<Sent> {
    let r = Registry { name: name.clone(), http: AgentBuilder::new().build(), files, says: Mutex::new(None) };
    r.sign_in()?;
    let blobs: Vec<Blob> = made.images.iter().flat_map(|i| i.blobs()).map(|b| (b.digest.clone(), b.clone())).collect::<std::collections::BTreeMap<_, _>>().into_values().collect();
    let (next, sent, bytes, had) = (AtomicUsize::new(0), AtomicUsize::new(0), AtomicU64::new(0), AtomicUsize::new(0));
    let failed: Mutex<Option<anyhow::Error>> = Mutex::new(None);
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| {
                while let Some(b) = blobs.get(next.fetch_add(1, Ordering::Relaxed)) {
                    if failed.lock().unwrap().is_some() {
                        return;
                    }
                    // (Once more for a connection that broke.)
                    match r.blob(b, &made.file(&b.digest)).or_else(|_| r.blob(b, &made.file(&b.digest))) {
                        Ok(true) => {
                            bytes.fetch_add(b.size, Ordering::Relaxed);
                            sent.fetch_add(1, Ordering::Relaxed);
                        }
                        Ok(false) => {
                            had.fetch_add(1, Ordering::Relaxed);
                        }
                        Err(e) => {
                            failed.lock().unwrap().get_or_insert(e);
                        }
                    }
                    crate::log::status(&format!("Pushing to {}: {} of {} layers", name.host, sent.load(Ordering::Relaxed) + had.load(Ordering::Relaxed), blobs.len()));
                }
            });
        }
    });
    if let Some(e) = failed.into_inner().unwrap() {
        return Err(e);
    }
    if made.media_type != MANIFEST {
        let mut done = BTreeSet::new();
        for i in made.images.iter().filter(|i| done.insert(&i.manifest.digest)) {
            r.manifest(&i.manifest.digest, MANIFEST, &made.file(&i.manifest.digest))?;
        }
    }
    r.manifest(&name.tag, made.media_type, &made.file(&made.top.digest))?;
    Ok(Sent { blobs: sent.into_inner(), bytes: bytes.into_inner(), had: had.into_inner() })
}

impl Registry {
    fn at(&self, rest: &str) -> String {
        format!("{}/v2/{}/{rest}", self.name.server(), self.name.path)
    }

    /// What the registry says at its door is how to sign in there.
    fn sign_in(&self) -> Result<()> {
        match self.http.get(&format!("{}/v2/", self.name.server())).call() {
            Ok(_) => Ok(()),
            Err(Error::Status(401, r)) => self.answer(r.header("www-authenticate").unwrap_or_default()),
            Err(e) => Err(self.wrong(e, "asking the registry")),
        }
    }

    fn answer(&self, asked: &str) -> Result<()> {
        let host = &self.name.host;
        let (kind, said) = challenge(asked).with_context(|| format!("{host} wants a sign-in of a kind nami doesn't know"))?;
        let login = login(&self.name, &self.files)?;
        let basic = |u: &str, p: &str| format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("{u}:{p}")));
        let header = match (kind.as_str(), &login) {
            ("basic", Some(Login::Password(u, p))) => basic(u, p),
            ("basic", _) => bail!("{}", self.no_login()),
            ("bearer", login) => {
                let get = |k: &str| said.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
                let realm = get("realm").with_context(|| format!("{host} names no place to sign in"))?;
                ensure!(realm.starts_with("https://") || (self.name.here() && realm.starts_with("http://")), "{host} asks for the password at an address without TLS ({realm}): not sent");
                let scope = format!("repository:{}:pull,push", self.name.path);
                let enc = |s: &str| crate::index::url_encode(s).replace('+', "%2B");
                let answer = match login {
                    Some(Login::Token(t)) => {
                        let form = format!("grant_type=refresh_token&service={}&client_id=nami&scope={}&refresh_token={}", enc(get("service").unwrap_or_default()), enc(&scope), enc(t));
                        self.http.post(realm).set("content-type", "application/x-www-form-urlencoded").send_string(&form)
                    }
                    _ => {
                        let join = if realm.contains('?') { '&' } else { '?' };
                        let url = format!("{realm}{join}service={}&scope={}", enc(get("service").unwrap_or_default()), enc(&scope));
                        let mut req = self.http.get(&url);
                        if let Some(Login::Password(u, p)) = login {
                            req = req.set("authorization", &basic(u, p));
                        }
                        req.call()
                    }
                };
                let answer = match answer {
                    Ok(r) => r.into_string()?,
                    Err(Error::Status(401 | 403, _)) if login.is_none() => bail!("{}", self.no_login()),
                    Err(Error::Status(s @ (401 | 403), _)) => bail!("{host} doesn't take the sign-in this computer has for it ({s}): `docker login {host}` or `podman login {host}` makes a new one"),
                    Err(e) => return Err(anyhow!("signing in at {host}: {e}")),
                };
                let v: Value = serde_json::from_str(&answer).map_err(|_| anyhow!("{host}'s token service didn't answer with JSON"))?;
                let token = v["token"].as_str().or(v["access_token"].as_str()).with_context(|| format!("{host}'s token service gave no token"))?;
                format!("Bearer {token}")
            }
            _ => bail!("{host} wants a sign-in of a kind nami doesn't know ({kind})"),
        };
        *self.says.lock().unwrap() = Some(header);
        Ok(())
    }

    fn no_login(&self) -> String {
        format!("{0} wants a sign-in, and this computer has none for it: `docker login {0}` or `podman login {0}` first", self.name.host)
    }

    /// A request, sent once more after signing in again when the registry no longer takes the token
    /// (they last minutes). The sign-in goes to the registry's own address alone.
    fn send(&self, req: &dyn Fn() -> Result<(Request, Option<std::fs::File>)>, own: bool) -> Result<Result<Response, Error>> {
        let go = || -> Result<Result<Response, Error>> {
            let (mut r, body) = req()?;
            if let Some(h) = self.says.lock().unwrap().as_ref().filter(|_| own) {
                r = r.set("authorization", h);
            }
            Ok(match body {
                Some(f) => r.send_file(&f),
                None => r.call(),
            })
        };
        match go()? {
            Err(Error::Status(401, r)) if own => {
                self.answer(r.header("www-authenticate").unwrap_or_default())?;
                go()
            }
            other => Ok(other),
        }
    }

    /// True: sent. False: it was there.
    fn blob(&self, b: &Blob, file: &Path) -> Result<bool> {
        let at = self.at(&format!("blobs/{}", b.digest));
        match self.send(&|| Ok((self.http.head(&at), None)), true)? {
            Ok(_) => return Ok(false),
            Err(Error::Status(404, _)) => {}
            Err(e) => return Err(self.wrong(e, "asking for a layer")),
        }
        let at = self.at("blobs/uploads/");
        let started = self.send(&|| Ok((self.http.post(&at).set("content-length", "0"), None)), true)?.map_err(|e| self.wrong(e, "starting an upload"))?;
        let to = started.header("location").with_context(|| format!("{} gave no address to upload to", self.name.host))?;
        let to = if to.starts_with('/') { format!("{}{to}", self.name.server()) } else { to.to_string() };
        let own = to.starts_with(&format!("{}/", self.name.server()));
        ensure!(own || to.starts_with("https://"), "{} wants a layer sent to an address without TLS ({to}): not sent", self.name.host);
        let to = format!("{to}{}digest={}", if to.contains('?') { '&' } else { '?' }, b.digest);
        self.send(&|| Ok((self.http.put(&to).set("content-type", "application/octet-stream"), Some(std::fs::File::open(file)?))), own)?.map_err(|e| self.wrong(e, "sending a layer"))?;
        Ok(true)
    }

    fn manifest(&self, reference: &str, media_type: &str, file: &Path) -> Result<()> {
        let at = self.at(&format!("manifests/{reference}"));
        self.send(&|| Ok((self.http.put(&at).set("content-type", media_type), Some(std::fs::File::open(file)?))), true)?.map_err(|e| self.wrong(e, "sending the manifest"))?;
        Ok(())
    }

    /// The registry's own words with it, where it has some.
    fn wrong(&self, e: Error, doing: &str) -> anyhow::Error {
        let host = &self.name.host;
        match e {
            Error::Status(status, r) => {
                let mut said = String::new();
                let _ = r.into_reader().take(16 << 10).read_to_string(&mut said);
                let words = serde_json::from_str::<Value>(&said).ok().and_then(|v| v["errors"][0]["message"].as_str().map(String::from)).filter(|m| !m.is_empty());
                let hint = match status {
                    401 | 403 if self.says.lock().unwrap().is_none() => format!(". {}", self.no_login()),
                    401 | 403 => format!(". Your sign-in there may not write to {}", self.name.path),
                    _ => String::new(),
                };
                anyhow!("{doing}: {host} answered {status}{}{hint}", words.map(|w| format!(" ({w})")).unwrap_or_default())
            }
            e => anyhow!("{doing}: {e}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        let n = |t: &str| Name::parse(t).map(|n| (n.host, n.path, n.tag)).map_err(|e| e.to_string());
        let is = |a: &str, b: &str, c: &str| Ok((a.to_string(), b.to_string(), c.to_string()));
        assert_eq!(n("ghcr.io/ada/shop:1.2"), is("ghcr.io", "ada/shop", "1.2"));
        assert_eq!(n("shop"), is("docker.io", "library/shop", "latest"));
        assert_eq!(n("ada/shop:x"), is("docker.io", "ada/shop", "x"));
        assert_eq!(n("localhost:5000/shop"), is("localhost:5000", "shop", "latest"));
        for bad in ["https://ghcr.io/ada/shop", "Shop", "ghcr.io/", "shop:", "a b", "shop@sha256:00", "../x", "ghcr.io/a//b"] {
            assert!(n(bad).is_err(), "{bad}");
        }
        assert_eq!(Name::parse("localhost:5000/shop").unwrap().server(), "http://localhost:5000");
        assert_eq!(Name::parse("127.0.0.1:5000/shop").unwrap().server(), "http://127.0.0.1:5000");
        assert_eq!(Name::parse("localhost.evil.com/shop").unwrap().server(), "https://localhost.evil.com");
        assert_eq!(Name::parse("ada/shop").unwrap().server(), "https://registry-1.docker.io");
    }

    #[test]
    fn sign_ins() {
        let auth = |s: &str| base64::engine::general_purpose::STANDARD.encode(s);
        let v = serde_json::json!({ "auths": {
            "ghcr.io": { "auth": auth("ada:one") },
            "ghcr.io/work": { "auth": auth("ada-at-work:two:2") },
            "https://index.docker.io/v1/": { "identitytoken": "three" },
            "quay.io": {},
        } });
        let of = |name: &str| login_in(&Name::parse(name).unwrap(), &v).unwrap();
        let is = |u: &str, p: &str| Some(Login::Password(u.into(), p.into()));
        assert!(of("ghcr.io/ada/shop") == is("ada", "one"));
        assert!(of("ghcr.io/work/shop") == is("ada-at-work", "two:2"));
        assert!(of("ada/shop") == Some(Login::Token("three".into())));
        assert!(of("quay.io/ada/shop").is_none());
        // What's wrong in a file is said without what's in it.
        let bad = serde_json::json!({ "auths": { "ghcr.io": { "auth": auth("secretword") } } });
        let e = login_in(&Name::parse("ghcr.io/a/b").unwrap(), &bad).err().unwrap();
        assert!(!format!("{e:#}").contains("secretword") && !format!("{e:#}").contains(&auth("secretword")));
        let files = login_files(|k| (k == "HOME").then(|| "/home/ada".to_string()));
        assert_eq!(files, ["/home/ada/.config/containers/auth.json", "/home/ada/.docker/config.json"].map(PathBuf::from));
    }

    /// A registry that gives a token for ada's password, good for four requests, and keeps what it's sent.
    fn stand_in(have: Vec<String>) -> (u16, std::sync::Arc<Mutex<Vec<(String, Vec<u8>)>>>) {
        use std::io::{BufRead, BufReader};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let kept = std::sync::Arc::new(Mutex::new(Vec::new()));
        let sent = kept.clone();
        let good_for = std::sync::Arc::new(AtomicUsize::new(0));
        std::thread::spawn(move || {
            for s in listener.incoming() {
                let (sent, have, good_for) = (sent.clone(), have.clone(), good_for.clone());
                std::thread::spawn(move || {
                    let mut s = s.unwrap();
                    let mut r = BufReader::new(s.try_clone().unwrap());
                    loop {
                        let mut head = Vec::new();
                        loop {
                            let mut l = String::new();
                            if r.read_line(&mut l).unwrap_or(0) == 0 {
                                return;
                            }
                            if l.trim().is_empty() {
                                break;
                            }
                            head.push(l.trim().to_string());
                        }
                        let of = |k: &str| head[1..].iter().find_map(|l| l.split_once(": ").filter(|(n, _)| n.eq_ignore_ascii_case(k)).map(|(_, v)| v.to_string())).unwrap_or_default();
                        let mut body = vec![0; of("content-length").parse().unwrap_or(0)];
                        r.read_exact(&mut body).unwrap();
                        let (method, path) = head[0].trim_end_matches(" HTTP/1.1").split_once(' ').unwrap();
                        let ada = format!("Basic {}", base64::engine::general_purpose::STANDARD.encode("ada:right"));
                        let (status, more, text) = if path.starts_with("/token") {
                            assert!(path.contains("scope=repository%3Aada%2Fshop%3Apull%2Cpush"), "{path}");
                            good_for.store(4, Ordering::SeqCst);
                            if of("authorization") == ada { (200, String::new(), r#"{"token":"t"}"#) } else { (401, String::new(), "{}") }
                        } else if of("authorization") != "Bearer t" || good_for.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1)).is_err() {
                            (401, format!("WWW-Authenticate: Bearer realm=\"http://127.0.0.1:{port}/token\",service=\"x\"\r\n"), "{}")
                        } else {
                            match method {
                                "HEAD" => (if have.iter().any(|h| path.ends_with(h.as_str())) { 200 } else { 404 }, String::new(), ""),
                                "POST" => (202, "Location: /v2/ada/shop/blobs/uploads/1?state=x\r\n".to_string(), ""),
                                "PUT" => {
                                    sent.lock().unwrap().push((path.to_string(), body));
                                    (201, String::new(), "")
                                }
                                _ => (200, String::new(), "{}"),
                            }
                        };
                        let length = if method == "HEAD" { 0 } else { text.len() };
                        write!(s, "HTTP/1.1 {status} x\r\n{more}Content-Length: {length}\r\n\r\n{text}").unwrap();
                    }
                });
            }
        });
        (port, kept)
    }

    #[test]
    fn a_push_signs_in_again_and_sends_only_what_is_missing() {
        use super::super::contents::{base, Contents, Item, USER};
        let dir = std::env::temp_dir().join(format!("nami-image-push-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let c = Contents { name: "shop".into(), version: None, system: "x86_64-linux", packages: Vec::new(), base: base(USER, "/x"), app: vec![Item::text("app/x", "x".into())], user: USER, environment: Default::default(), entry: vec!["/app/x".into()], dir: "/app", labels: Default::default(), made: 1 };
        let made = super::super::oci::write(&[c], "shop:1", &dir).unwrap();
        let there = made.images[0].layers[0].blob.digest.clone();
        let (port, kept) = stand_in(vec![there.clone()]);
        let name = Name::parse(&format!("127.0.0.1:{port}/ada/shop:1")).unwrap();
        let file = dir.join("config.json");
        let login = |password: &str| std::fs::write(&file, serde_json::json!({ "auths": { name.host.clone(): { "auth": base64::engine::general_purpose::STANDARD.encode(format!("ada:{password}")) } } }).to_string()).unwrap();
        // No sign-in, and a wrong one: said, without the password.
        let e = push_as(&name, &made, Vec::new()).err().unwrap().to_string();
        assert!(e.contains("this computer has none for it") && e.contains("podman login"), "{e}");
        login("wrongword");
        let e = format!("{:#}", push_as(&name, &made, vec![file.clone()]).err().unwrap());
        assert!(e.contains("doesn't take the sign-in") && !e.contains("wrongword"), "{e}");
        login("right");
        let sent = push_as(&name, &made, vec![file]).unwrap();
        assert_eq!((sent.blobs, sent.had), (2, 1));
        let kept = kept.lock().unwrap();
        assert!(kept.iter().all(|(p, _)| !p.contains(&there)));
        for (path, body) in kept.iter().filter(|(p, _)| p.contains("/blobs/")) {
            assert!(path.contains("?state=x&digest=") && path.ends_with(&crate::catalog::sha256_hex(body)), "{path}");
        }
        let (path, body) = kept.last().unwrap();
        assert!(path == "/v2/ada/shop/manifests/1" && *body == std::fs::read(made.file(&made.top.digest)).unwrap());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn challenges() {
        let (kind, said) = challenge(r#"Bearer realm="https://auth.docker.io/token",service="registry.docker.io",scope="repository:a/b:pull,push""#).unwrap();
        assert_eq!(kind, "bearer");
        assert_eq!(said[0], ("realm".to_string(), "https://auth.docker.io/token".to_string()));
        assert_eq!(said[2].1, "repository:a/b:pull,push");
        assert_eq!(challenge("Basic realm=x").unwrap(), ("basic".to_string(), vec![("realm".to_string(), "x".to_string())]));
        assert!(challenge("").is_none());
    }
}
