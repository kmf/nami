//! What GitHub, GitLab and a Forgejo server say of a repository's releases: the newest, one by
//! its version, all of them; and what each file's sha256 is, by whom.
//!
//! No token is used or read. GitHub's newest release is found by where /releases/latest leads,
//! which its limit on API lookups doesn't count; its API says a release's files, and when the
//! limit is reached, the release's own page does.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io::Read;

use anyhow::{anyhow, bail, ensure, Context, Result};
use serde_json::Value;

use super::{Address, Forge};

/// A page as it's answered: its status, where redirects led, its text.
#[derive(Debug, Clone, Default)]
pub struct Page {
    pub status: u16,
    pub url: String,
    pub text: String,
    /// When a limit on lookups ends, in seconds since 1970, if the answer says.
    pub again_at: Option<u64>,
}

/// How a page is asked for: the network, or a test's answers. `true`: only where it leads.
pub type Get<'a> = &'a dyn Fn(&str, bool) -> Result<Page>;

/// The most a page may be: a repository's releases with their notes run to megabytes.
const PAGE_MAX: u64 = 64 << 20;

/// No answer at all: no network, or the server is down.
#[derive(Debug)]
pub struct Unreachable(String);

impl std::fmt::Display for Unreachable {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Unreachable {}

/// The forge's limit on lookups is reached.
#[derive(Debug)]
pub struct Limited(String);

impl std::fmt::Display for Limited {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Limited {}

/// Why a lookup couldn't be made at all, when that's all it was.
pub fn not_reached(e: &anyhow::Error) -> Option<String> {
    e.downcast_ref::<Unreachable>().map(|u| u.0.clone()).or_else(|| e.downcast_ref::<Limited>().map(|l| l.0.clone()))
}

/// Asked over the network.
pub fn fetch(url: &str, only_where: bool) -> Result<Page> {
    let agent = crate::net::AgentBuilder::new().timeout_connect(std::time::Duration::from_secs(15)).timeout_read(std::time::Duration::from_secs(60)).user_agent(concat!("nami/", env!("CARGO_PKG_VERSION"))).build();
    let mut tries = 0;
    loop {
        let mut req = if only_where { agent.head(url) } else { agent.get(url) };
        if url.starts_with("https://api.github.com/") {
            req = req.set("Accept", "application/vnd.github+json");
        }
        let (r, status) = match req.call() {
            Ok(r) => {
                let s = r.status();
                (r, s)
            }
            Err(crate::net::Error::Status(s, r)) => (r, s),
            Err(crate::net::Error::Transport(t)) => {
                if tries < 2 {
                    tries += 1;
                    std::thread::sleep(std::time::Duration::from_secs(tries));
                    continue;
                }
                return Err(Unreachable(format!("couldn't reach {}: {}", host(url), t.kind())).into());
            }
        };
        let again_at = r.header("x-ratelimit-reset").or_else(|| r.header("ratelimit-reset")).and_then(|v| v.parse().ok());
        let spent = r.header("x-ratelimit-remaining") == Some("0");
        let at = r.get_url().to_string();
        ensure!(at.starts_with("https://"), "{url} leads to {at}, which isn't HTTPS");
        let mut data = Vec::new();
        if !only_where {
            r.into_reader().take(PAGE_MAX + 1).read_to_end(&mut data).map_err(|e| Unreachable(format!("{} stopped answering: {e}", host(url))))?;
            ensure!(data.len() as u64 <= PAGE_MAX, "{url} is larger than nami reads");
        }
        // (GitHub says 403 for a limit that's spent, and for a repository it blocked.)
        let status = if status == 403 && spent { 429 } else { status };
        return Ok(Page { status, url: at, text: String::from_utf8_lossy(&data).into_owned(), again_at });
    }
}

fn host(url: &str) -> &str {
    url.split("://").nth(1).unwrap_or(url).split('/').next().unwrap_or_default()
}

/// A page's text; None when there's no such thing.
fn text(get: Get, url: &str) -> Result<Option<Page>> {
    let p = get(url, false)?;
    match p.status {
        200..=299 => Ok(Some(p)),
        404 | 410 => Ok(None),
        429 => Err(limited(host(url), p.again_at, now()).into()),
        s => bail!("{} answered {s} for {url}", host(url)),
    }
}

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn limited(host: &str, again_at: Option<u64>, now: u64) -> Limited {
    let when = again_at.filter(|a| *a > now).map(|a| format!("; it ends in {} min", (a - now).div_ceil(60))).unwrap_or_default();
    let what = if host == "api.github.com" { "GitHub's limit of 60 API lookups an hour from one address is reached".to_string() } else { format!("{host}'s limit on lookups is reached") };
    Limited(format!("{what}{when}"))
}

fn json(get: Get, url: &str) -> Result<Option<Value>> {
    let Some(p) = text(get, url)? else { return Ok(None) };
    Ok(Some(serde_json::from_str(&p.text).with_context(|| format!("{} didn't answer with JSON for {url}", host(url)))?))
}

/// A file of a release.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct File {
    pub name: String,
    pub url: String,
    /// The sha256 GitHub worked out when the file was uploaded.
    pub sha256: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Release {
    pub tag: String,
    pub prerelease: bool,
    /// The day it was published: `2026-12-27`.
    pub date: String,
    pub files: Vec<File>,
}

impl Release {
    pub fn version(&self) -> &str {
        crate::foreign::update::tag_version(&self.tag)
    }
}

/// Whether a version says it's a prerelease: `1.0-rc.1`, `2.0.0-beta2`. (GitLab doesn't say
/// which releases are.)
pub fn is_prerelease(version: &str) -> bool {
    version
        .to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphabetic())
        .any(|w| ["alpha", "beta", "rc", "pre", "prerelease", "preview", "dev", "nightly", "canary", "snapshot"].contains(&w))
}

fn is_hex256(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn valid_tag(t: &str) -> bool {
    !t.is_empty() && t.len() <= 255 && !t.split('/').any(|p| p.is_empty() || p == "." || p == "..") && t.bytes().all(|b| b.is_ascii_alphanumeric() || b"+-._/@~".contains(&b))
}

fn valid_file(n: &str) -> bool {
    !n.is_empty() && n.len() <= 200 && !n.starts_with('.') && n.bytes().all(|b| b.is_ascii_alphanumeric() || b"+-._@~=,".contains(&b))
}

/// `a/b` as one part of an address.
fn encoded(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

fn encoded_path(s: &str) -> String {
    s.split('/').map(encoded).collect::<Vec<_>>().join("/")
}

fn github_api() -> String {
    std::env::var("NAMI_GITHUB_API").unwrap_or_else(|_| "https://api.github.com".into())
}

/// A repository's releases, asked one way for each forge.
pub struct Releases<'a> {
    pub get: Get<'a>,
    pub of: &'a Address,
}

impl Releases<'_> {
    fn api(&self) -> String {
        match self.of.forge {
            Forge::Github => format!("{}/repos/{}", github_api(), self.of.repo),
            Forge::Gitlab => format!("https://{}/api/v4/projects/{}", self.of.host, encoded(&self.of.repo)),
            Forge::Forgejo => format!("https://{}/api/v1/repos/{}", self.of.host, self.of.repo),
        }
    }

    fn missing(&self) -> anyhow::Error {
        anyhow!("{} has no release{}", self.of.web(), if self.of.forge == Forge::Github { ", or isn't a public repository" } else { "" })
    }

    fn read(&self, v: &Value) -> Option<Release> {
        let s = |k: &str| v[k].as_str().unwrap_or_default().to_string();
        let tag = s("tag_name");
        if tag.is_empty() || v["draft"].as_bool() == Some(true) || v["upcoming_release"].as_bool() == Some(true) {
            return None;
        }
        let day = |k: &str| s(k).chars().take(10).collect::<String>();
        let mut r = Release { tag, ..Default::default() };
        if self.of.forge == Forge::Gitlab {
            r.date = day("released_at");
            r.prerelease = is_prerelease(r.version());
            for l in v["assets"]["links"].as_array().into_iter().flatten() {
                let url = l["direct_asset_url"].as_str().or(l["url"].as_str()).unwrap_or_default();
                // (A link's name may be words; its address ends in the file's.)
                let last = crate::recipe::upstream::url_decode(url.split(['?', '#']).next().unwrap_or(url).rsplit('/').next().unwrap_or_default());
                let named = l["name"].as_str().unwrap_or_default();
                let name = if valid_file(named) && named.contains(['.', '-', '_']) { named.to_string() } else { last };
                r.files.push(File { name, url: url.to_string(), sha256: None });
            }
        } else {
            r.date = day("published_at");
            r.prerelease = v["prerelease"].as_bool().unwrap_or(false);
            for a in v["assets"].as_array().into_iter().flatten() {
                r.files.push(File {
                    name: a["name"].as_str().unwrap_or_default().to_string(),
                    url: a["browser_download_url"].as_str().unwrap_or_default().to_string(),
                    // Only GitHub's: worked out by GitHub, not said by who made the release.
                    sha256: a["digest"].as_str().filter(|_| self.of.forge == Forge::Github).and_then(|d| d.strip_prefix("sha256:")).filter(|d| is_hex256(d)).map(str::to_lowercase),
                });
            }
        }
        r.files.retain(|f| valid_file(&f.name) && self.ours(&f.url));
        Some(r)
    }

    /// Whether a file is downloaded from the forge itself, over HTTPS.
    fn ours(&self, url: &str) -> bool {
        let at = format!("https://{}/", self.of.host);
        url.starts_with(&at) && !url.contains("..") && (self.of.forge != Forge::Github || url.contains("/releases/download/"))
    }

    /// The newest release's tag. GitHub: the one its repository marks as latest, never a
    /// prerelease; found without its API.
    pub fn newest_tag(&self) -> Result<String> {
        match self.of.forge {
            Forge::Github => {
                let url = format!("https://github.com/{}/releases/latest", self.of.repo);
                let p = (self.get)(&url, true)?;
                match p.status {
                    200..=299 => {}
                    404 | 410 => return Err(self.missing()),
                    429 => return Err(limited("github.com", p.again_at, now()).into()),
                    s => bail!("github.com answered {s} for {url}"),
                }
                let tag = p.url.split_once("/releases/tag/").map(|(_, t)| crate::recipe::upstream::url_decode(t.split(['?', '#']).next().unwrap_or(t)));
                match tag {
                    Some(t) => Ok(t),
                    // (It leads to the list of releases: none, or prereleases alone.)
                    None => bail!("{} has no release that isn't a prerelease", self.of.web()),
                }
            }
            _ => Ok(self.newest()?.tag),
        }
    }

    pub fn newest(&self) -> Result<Release> {
        match self.of.forge {
            Forge::Github => {
                let tag = self.newest_tag()?;
                self.at(&tag)?.with_context(|| format!("{} has no release {tag}", self.of.web()))
            }
            Forge::Forgejo => json(self.get, &format!("{}/releases/latest", self.api()))?.and_then(|v| self.read(&v)).ok_or_else(|| self.missing()),
            Forge::Gitlab => {
                let all = self.all()?;
                ensure!(!all.is_empty(), "{}", self.missing());
                all.into_iter().find(|r| !r.prerelease).with_context(|| format!("{} has no release that isn't a prerelease", self.of.web()))
            }
        }
    }

    /// The release at `tag`.
    pub fn at(&self, tag: &str) -> Result<Option<Release>> {
        ensure!(valid_tag(tag), "{}: nami can't use a release's tag {tag:?}", self.of.web());
        let url = match self.of.forge {
            Forge::Gitlab => format!("{}/releases/{}", self.api(), encoded(tag)),
            _ => format!("{}/releases/tags/{}", self.api(), encoded_path(tag)),
        };
        match json(self.get, &url) {
            Ok(v) => Ok(v.and_then(|v| self.read(&v))),
            Err(e) if self.of.forge == Forge::Github && e.is::<Limited>() => match self.page(tag)? {
                Some(r) => Ok(Some(r)),
                None => Err(e),
            },
            Err(e) => Err(e),
        }
    }

    /// GitHub's page of a release's files, which has their sha256 too: for when its API's limit
    /// is reached. None when the page isn't as it was.
    fn page(&self, tag: &str) -> Result<Option<Release>> {
        let Some(p) = text(self.get, &format!("https://github.com/{}/releases/expanded_assets/{}", self.of.repo, encoded_path(tag)))? else { return Ok(None) };
        let mut r = Release { tag: tag.to_string(), prerelease: is_prerelease(crate::foreign::update::tag_version(tag)), ..Default::default() };
        r.files = page_files(&p.text).into_iter().filter(|f| valid_file(&f.name) && self.ours(&f.url)).collect();
        Ok(Some(r).filter(|r| !r.files.is_empty()))
    }

    /// A GitHub repository's tags, as git itself asks for them.
    fn tags(&self) -> Result<Vec<String>> {
        let p = text(self.get, &format!("https://github.com/{}.git/info/refs?service=git-upload-pack", self.of.repo))?.unwrap_or_default();
        Ok(tags_in(&p.text))
    }

    /// Its releases, newest first: the last 300 at most.
    pub fn all(&self) -> Result<Vec<Release>> {
        let mut out: Vec<Release> = Vec::new();
        let each = if self.of.forge == Forge::Forgejo { 50 } else { 100 };
        for page in 1..=300 / each {
            let size = if self.of.forge == Forge::Forgejo { "limit" } else { "per_page" };
            let Some(v) = json(self.get, &format!("{}/releases?{size}={each}&page={page}", self.api()))? else {
                if page == 1 {
                    return Err(self.missing());
                }
                break;
            };
            let list = v.as_array().with_context(|| format!("{} didn't answer with a list of releases", self.of.host))?;
            out.extend(list.iter().filter_map(|r| self.read(r)));
            if list.len() < each {
                break;
            }
        }
        Ok(out)
    }

    /// The newest release whose version `want` matches, by its parts: 1.50 is 1.50.2, never
    /// 1.500. A prerelease only by its whole version.
    pub fn matching(&self, want: &str) -> Result<Release> {
        let all = match self.all() {
            Ok(a) => a,
            // On GitHub's limit: the repository's tags, as git lists them, newest first; a tag
            // is a release when there's a page of its files.
            Err(e) if self.of.forge == Forge::Github && e.is::<Limited>() => {
                let mut left: Vec<Release> = self.tags()?.into_iter().map(|tag| Release { prerelease: is_prerelease(crate::foreign::update::tag_version(&tag)), tag, ..Default::default() }).collect();
                for _ in 0..5 {
                    let Some(tag) = pick(&left, want).map(|r| r.tag.clone()) else { break };
                    if let Some(r) = self.page(&tag)? {
                        return Ok(r);
                    }
                    left.retain(|r| r.tag != tag);
                }
                return Err(e);
            }
            Err(e) => return Err(e),
        };
        pick(&all, want).cloned().ok_or_else(|| {
            let has: Vec<&str> = all.iter().filter(|r| !r.prerelease).take(5).map(Release::version).collect();
            anyhow!("{} has no release {want}{}", self.of.web(), if has.is_empty() { String::new() } else { format!(" (its newest are {})", has.join(", ")) })
        })
    }

    /// The repository itself: its description, homepage, licence.
    pub fn repository(&self) -> Result<Option<Value>> {
        json(self.get, &self.api())
    }
}

fn pick<'r>(all: &'r [Release], want: &str) -> Option<&'r Release> {
    let want = want.trim_start_matches('v');
    all.iter()
        .filter(|r| if r.prerelease { r.version() == want } else { crate::index::version_matches(r.version(), want) })
        // (The first of two of one version: they're newest first.)
        .rev()
        .max_by(|a, b| crate::recipe::version_cmp(a.version(), b.version()))
}

/// The tags in git's list of a repository's references.
fn tags_in(refs: &str) -> Vec<String> {
    refs.lines().filter_map(|l| l.split_once(" refs/tags/")).map(|(_, t)| t.split('\0').next().unwrap_or(t).to_string()).filter(|t| !t.ends_with("^{}") && valid_tag(t)).collect()
}

/// The files GitHub's page of a release lists, each with the sha256 after it.
fn page_files(html: &str) -> Vec<File> {
    let mut out: Vec<File> = Vec::new();
    for part in html.split("<a href=\"").skip(1) {
        let Some((href, rest)) = part.split_once('"') else { continue };
        if !href.contains("/releases/download/") {
            continue;
        }
        let href = href.replace("&amp;", "&");
        let name = crate::recipe::upstream::url_decode(href.rsplit('/').next().unwrap_or_default());
        let sha256 = rest.split_once("value=\"sha256:").and_then(|(_, v)| v.get(..64)).filter(|h| is_hex256(h)).map(str::to_lowercase);
        out.push(File { name, url: format!("https://github.com{href}"), sha256 });
    }
    out
}

/// The sha256 of files by a release's own checksum files, each read once.
pub struct Checksums<'a> {
    get: Get<'a>,
    files: Vec<File>,
    read: RefCell<BTreeMap<String, String>>,
}

impl<'a> Checksums<'a> {
    pub fn new(get: Get<'a>, release: &Release) -> Self {
        Checksums { get, files: release.files.clone(), read: Default::default() }
    }

    /// The sha256 of `name`, and the file of the release that says it.
    pub fn of(&self, name: &str) -> Result<Option<(String, String)>> {
        let own = |f: &File| [".sha256", ".sha256sum", ".sha256.txt"].iter().any(|e| f.name.strip_suffix(e) == Some(name));
        let lists = |f: &File| {
            let n = f.name.to_ascii_lowercase();
            let signed = [".asc", ".sig", ".pem", ".sigstore", ".json", ".minisig", ".gpg", ".gpgsig", ".cert", ".crt", ".bundle"].iter().any(|e| n.ends_with(e));
            !signed && (n.contains("sha256") || n.contains("checksum")) && !n.contains("sha512") && !own(f)
        };
        for (f, only) in self.files.iter().filter(|f| own(f)).map(|f| (f, true)).chain(self.files.iter().filter(|f| lists(f)).map(|f| (f, false))) {
            let known = self.read.borrow().get(&f.name).cloned();
            let said = match known {
                Some(t) => t,
                None => {
                    let t = text(self.get, &f.url)?.map(|p| p.text).unwrap_or_default();
                    self.read.borrow_mut().insert(f.name.clone(), t.clone());
                    t
                }
            };
            if let Some(sha) = checksum_in(&said, name, only) {
                return Ok(Some((sha, f.name.clone())));
            }
        }
        Ok(None)
    }
}

/// `name`'s sha256 in a checksum file: `<hex>  name`, `SHA256 (name) = <hex>`; or, in a file
/// for that name alone (`only`), the one it has.
fn checksum_in(text: &str, name: &str, only: bool) -> Option<String> {
    let mut found: Vec<String> = Vec::new();
    let mut alone: Vec<String> = Vec::new();
    for line in text.lines() {
        let mut words = line.split_whitespace();
        let hash = |w: &str| Some(w.trim_start_matches("sha256:").to_ascii_lowercase()).filter(|w| is_hex256(w));
        if let Some(rest) = line.trim().strip_prefix("SHA256 (") {
            if let Some((n, h)) = rest.split_once(") = ") && n.rsplit('/').next() == Some(name) {
                found.extend(hash(h.trim()));
            }
            continue;
        }
        let Some(h) = words.next().and_then(hash) else { continue };
        match words.next() {
            Some(n) if n.trim_start_matches('*').rsplit('/').next() == Some(name) => found.push(h),
            None => alone.push(h),
            _ => {}
        }
    }
    found.dedup();
    if found.is_empty() && only {
        found = alone;
    }
    // (Two that differ say nothing.)
    if let [one] = &found[..] { Some(one.clone()) } else { None }
}

/// Repositories whose names or descriptions have the word, the most starred first.
pub fn search(get: Get, forge: Forge, q: &str, limit: usize) -> Result<Vec<Value>> {
    let q = encoded(q.trim());
    let v = match forge {
        Forge::Github => json(get, &format!("{}/search/repositories?q={q}&sort=stars&per_page={limit}", github_api()))?.map(|v| v["items"].clone()),
        Forge::Gitlab => json(get, &format!("https://gitlab.com/api/v4/projects?search={q}&order_by=star_count&per_page={limit}"))?,
        Forge::Forgejo => json(get, &format!("https://codeberg.org/api/v1/repos/search?q={q}&sort=stars&order=desc&limit={limit}"))?.map(|v| v["data"].clone()),
    };
    Ok(v.and_then(|v| v.as_array().cloned()).unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(status: u16, url: &str, text: &str) -> Result<Page> {
        Ok(Page { status, url: url.into(), text: text.into(), again_at: None })
    }

    fn of(entry: &str) -> Address {
        super::super::parse(entry).unwrap()
    }

    const RELEASE: &str = r#"{"tag_name": "v0.27.0", "draft": false, "prerelease": false, "published_at": "2026-12-02T10:00:00Z", "assets": [
        {"name": "bat.tar.gz", "browser_download_url": "https://github.com/sharkdp/bat/releases/download/v0.27.0/bat.tar.gz", "digest": "sha256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"},
        {"name": "old.tar.gz", "browser_download_url": "https://github.com/sharkdp/bat/releases/download/v0.27.0/old.tar.gz", "digest": null},
        {"name": "elsewhere.tar.gz", "browser_download_url": "https://example.org/elsewhere.tar.gz"},
        {"name": "../x", "browser_download_url": "https://github.com/sharkdp/bat/releases/download/v0.27.0/x"}]}"#;

    #[test]
    fn githubs_newest_by_where_latest_leads() {
        let asked = RefCell::new(Vec::new());
        let get = |url: &str, only: bool| {
            asked.borrow_mut().push((url.to_string(), only));
            if only { page(200, "https://github.com/sharkdp/bat/releases/tag/v0.27.0", "") } else { page(200, url, RELEASE) }
        };
        let a = of("github:sharkdp/bat");
        let r = Releases { get: &get, of: &a }.newest().unwrap();
        assert_eq!((r.tag.as_str(), r.version(), r.date.as_str()), ("v0.27.0", "0.27.0", "2026-12-02"));
        assert_eq!(r.files.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["bat.tar.gz", "old.tar.gz"], "from elsewhere, or by a path: left out");
        assert_eq!(r.files[0].sha256.as_deref(), Some("a".repeat(64).as_str()));
        assert_eq!(asked.into_inner(), [("https://github.com/sharkdp/bat/releases/latest".to_string(), true), ("https://api.github.com/repos/sharkdp/bat/releases/tags/v0.27.0".into(), false)]);
        // Only prereleases: it leads to the list.
        let none = |_: &str, _: bool| page(200, "https://github.com/sharkdp/bat/releases", "");
        assert!(Releases { get: &none, of: &a }.newest_tag().unwrap_err().to_string().contains("no release that isn't a prerelease"));
        let gone = |u: &str, _: bool| page(404, u, "");
        assert!(Releases { get: &gone, of: &a }.newest_tag().unwrap_err().to_string().contains("github.com/sharkdp/bat has no release, or isn't a public repository"));
    }

    #[test]
    fn on_githubs_limit_the_releases_page() {
        let html = std::fs::read_to_string(format!("{}/tests/fixtures/releases/github-page.html", env!("CARGO_MANIFEST_DIR"))).unwrap();
        let a = of("github:sharkdp/bat");
        let get = |url: &str, _: bool| {
            if url.contains("expanded_assets") { page(200, url, &html) } else { Ok(Page { status: 429, url: url.into(), ..Default::default() }) }
        };
        let r = Releases { get: &get, of: &a }.at("v0.27.0").unwrap().unwrap();
        let f = r.files.iter().find(|f| f.name == "bat-v0.27.0-x86_64-unknown-linux-musl.tar.gz").unwrap();
        assert_eq!(f.url, "https://github.com/sharkdp/bat/releases/download/v0.27.0/bat-v0.27.0-x86_64-unknown-linux-musl.tar.gz");
        assert_eq!(f.sha256.as_deref(), Some("350b244087c555d316f82c3c2ee45e3273b4dac2530890be892452eb8aa3d22c"));
        assert!(r.files.iter().all(|f| f.sha256.is_some()));
        // A version by git's list of tags: the newest that has a release.
        let refs = "001e# service=git-upload-pack\n0000015b0aa HEAD\0multi_ack\n003fbbb refs/heads/master\n003ecc refs/tags/v0.27.0\n0041dd refs/tags/v0.27.0^{}\n003eee refs/tags/v0.27.1\n003fff refs/tags/v0.28.0-rc.1\n0000";
        assert_eq!(tags_in(refs), ["v0.27.0", "v0.27.1", "v0.28.0-rc.1"]);
        let tagged = |url: &str, _: bool| {
            if url.ends_with("/info/refs?service=git-upload-pack") {
                page(200, url, refs)
            } else if url.ends_with("expanded_assets/v0.27.0") {
                page(200, url, &html)
            } else if url.contains("expanded_assets") {
                page(404, url, "")
            } else {
                Ok(Page { status: 429, url: url.into(), ..Default::default() })
            }
        };
        assert_eq!(Releases { get: &tagged, of: &a }.matching("0.27").unwrap().tag, "v0.27.0");
        assert!(Releases { get: &tagged, of: &a }.matching("9").unwrap_err().is::<Limited>());
        // No page either: the limit is what's said.
        let none = |url: &str, _: bool| if url.contains("expanded_assets") { page(404, url, "") } else { Ok(Page { status: 429, url: url.into(), ..Default::default() }) };
        let e = Releases { get: &none, of: &a }.at("v0.27.0").unwrap_err();
        assert!(not_reached(&e).unwrap().contains("GitHub's limit of 60 API lookups an hour"), "{e}");
        assert_eq!(limited("api.github.com", Some(1000 + 61), 1000).0, "GitHub's limit of 60 API lookups an hour from one address is reached; it ends in 2 min");
    }

    #[test]
    fn a_version_picks_the_newest_that_matches() {
        let r = |tag: &str, prerelease: bool| Release { tag: tag.into(), prerelease, ..Default::default() };
        let all = [r("v2.0.0-rc.1", true), r("v1.50.2", false), r("v1.9.0", false), r("v1.50.10", false), r("v1.500.0", false)];
        assert_eq!(pick(&all, "1.50").unwrap().tag, "v1.50.10");
        assert_eq!(pick(&all, "1").unwrap().tag, "v1.500.0");
        assert_eq!(pick(&all, "v1.9.0").unwrap().tag, "v1.9.0");
        assert_eq!(pick(&all, "2"), None, "never a prerelease by a part of its version");
        assert_eq!(pick(&all, "2.0.0-rc.1").unwrap().tag, "v2.0.0-rc.1");
        assert!(is_prerelease("1.0-rc.1") && is_prerelease("2.0.0-beta2") && is_prerelease("1.0rc1") && !is_prerelease("1.0.0") && !is_prerelease("2026-12-21"));
    }

    #[test]
    fn gitlab_and_forgejo() {
        let list = r#"[{"tag_name": "v2.0.0-rc1", "released_at": "2026-12-20T00:00:00Z", "assets": {"links": []}},
            {"tag_name": "v3.0.0", "upcoming_release": true, "assets": {"links": []}},
            {"tag_name": "v1.50.0", "released_at": "2026-12-01T00:00:00Z", "assets": {"links": [
                {"name": "glab_1.50.0_linux_amd64.tar.gz", "url": "https://gitlab.com/api/v4/x", "direct_asset_url": "https://gitlab.com/gitlab-org/cli/-/releases/v1.50.0/downloads/glab_1.50.0_linux_amd64.tar.gz"},
                {"name": "Linux on ARM", "url": "https://gitlab.com/gitlab-org/cli/-/releases/v1.50.0/downloads/glab_1.50.0_linux_arm64.tar.gz"},
                {"name": "mirror.tar.gz", "url": "https://example.org/mirror.tar.gz"}]}}]"#;
        let get = |url: &str, _: bool| {
            assert_eq!(url, "https://gitlab.com/api/v4/projects/gitlab-org%2Fcli/releases?per_page=100&page=1");
            page(200, url, list)
        };
        let a = of("gitlab:gitlab-org/cli");
        let r = Releases { get: &get, of: &a }.newest().unwrap();
        assert_eq!(r.tag, "v1.50.0", "no prerelease, by its version, and none that's to come");
        assert_eq!(r.files.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["glab_1.50.0_linux_amd64.tar.gz", "glab_1.50.0_linux_arm64.tar.gz"]);
        assert!(r.files[0].url.contains("/downloads/"));
        let a = of("forgejo:codeberg.org/mergiraf/mergiraf");
        let get = |url: &str, _: bool| {
            assert_eq!(url, "https://codeberg.org/api/v1/repos/mergiraf/mergiraf/releases/latest");
            page(200, url, r#"{"tag_name": "v0.20.0", "published_at": "2026-09-26T13:41:30+02:00", "assets": [{"name": "mergiraf.tar.gz", "digest": "sha256:aa", "browser_download_url": "https://codeberg.org/mergiraf/mergiraf/releases/download/v0.20.0/mergiraf.tar.gz"}]}"#)
        };
        let r = Releases { get: &get, of: &a }.newest().unwrap();
        assert_eq!((r.version(), r.files.len(), r.files[0].sha256.as_deref()), ("0.20.0", 1, None));
    }

    #[test]
    fn checksum_files() {
        let (a, b) = ("a".repeat(64), "b".repeat(64));
        let list = format!("{a}  tool_linux_amd64.tar.gz\n{b} *dist/tool_darwin_arm64.tar.gz\n");
        assert_eq!(checksum_in(&list, "tool_linux_amd64.tar.gz", false), Some(a.clone()));
        assert_eq!(checksum_in(&list, "tool_darwin_arm64.tar.gz", false), Some(b.clone()));
        assert_eq!(checksum_in(&list, "tool", false), None);
        assert_eq!(checksum_in(&format!("SHA256 (tool.zip) = {a}\nSHA512 (tool.zip) = {b}{b}\n"), "tool.zip", false), Some(a.clone()));
        assert_eq!(checksum_in(&format!("{a}\n"), "tool.zip", true), Some(a.clone()));
        assert_eq!(checksum_in(&format!("{a}\n"), "tool.zip", false), None);
        assert_eq!(checksum_in(&format!("{a}  tool.zip\n{b}  tool.zip\n"), "tool.zip", false), None, "two that differ");
        assert_eq!(checksum_in(&format!("{}  tool.zip\n", "c".repeat(128)), "tool.zip", true), None, "a sha512");
        // Which file of the release says it, and each is read once.
        let f = |n: &str| File { name: n.into(), url: format!("https://x/{n}"), sha256: None };
        let r = Release { files: vec![f("tool.zip"), f("SHA512SUMS"), f("SHA256SUMS.asc"), f("SHA256SUMS"), f("tool2.zip")], ..Default::default() };
        let asked = RefCell::new(0);
        let get = |url: &str, _: bool| {
            assert_eq!(url, "https://x/SHA256SUMS");
            *asked.borrow_mut() += 1;
            page(200, url, &format!("{a}  tool.zip\n{b}  tool2.zip\n"))
        };
        let c = Checksums::new(&get, &r);
        assert_eq!(c.of("tool.zip").unwrap(), Some((a.clone(), "SHA256SUMS".into())));
        assert_eq!(c.of("tool2.zip").unwrap(), Some((b.clone(), "SHA256SUMS".into())));
        assert_eq!(c.of("tool3.zip").unwrap(), None);
        assert_eq!(*asked.borrow(), 1);
    }
}
