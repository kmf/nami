//! A font cask whose download is a folder of a GitHub repo's branch (`url "….git", branch:,
//! only_path:`): Google's fonts, Powerline's, Material's icons. It has no version and no checksum.
//!
//! nami asks GitHub which commit the branch is at (git's own refs over HTTPS), and downloads only
//! the fonts the cask names, at that commit. nami.lock has the commit and each file's address and
//! sha256, so the same lock gets the same files on another computer, and refuses others. `nami
//! upgrade` moves the cask to the branch's newest commit when a font changed; the daily update
//! doesn't look.

use super::*;
use crate::lock::Download;

pub const RAW: &str = "https://raw.githubusercontent.com/";

#[derive(Debug, Clone, PartialEq)]
pub struct Source {
    /// `google/fonts`
    pub repo: String,
    pub branch: String,
    /// The folder with the fonts.
    pub path: String,
}

/// The fonts nami.lock has: their commit, folder and files.
#[derive(Debug, Clone, PartialEq)]
pub struct Pin {
    pub commit: String,
    repo: String,
    path: String,
    files: Vec<Download>,
}

/// The source a cask's url and url_specs name. None: a plain download. Err: a repo nami doesn't
/// read a cask from.
pub fn source(name: &str, url: &str, specs: Option<&Value>) -> std::result::Result<Option<Source>, String> {
    let Some(specs) = specs.and_then(Value::as_object).filter(|s| s.get("branch").is_some_and(|b| !b.is_null())) else { return Ok(None) };
    let get = |k: &str| specs.get(k).and_then(Value::as_str);
    if let Some(k) = specs.iter().filter(|(_, v)| !v.is_null()).map(|(k, _)| k.as_str()).find(|k| !["branch", "only_path", "verified", "using"].contains(k)).or_else(|| get("using").filter(|u| u.trim_start_matches(':') != "git")) {
        return Err(format!("{name}'s download is a git repo with what nami doesn't ask with ({k})"));
    }
    let part = |s: &str| !s.is_empty() && !s.starts_with('.') && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b));
    let repo = url.strip_prefix("https://github.com/").map(|r| r.trim_end_matches('/')).map(|r| r.strip_suffix(".git").unwrap_or(r)).filter(|r| r.split('/').count() == 2 && r.split('/').all(part));
    let Some(repo) = repo else { return Err(format!("{name}'s download is a branch of a git repo that isn't on GitHub ({url}), which nami doesn't download")) };
    let branch = get("branch").filter(|b| !b.is_empty() && !b.contains(|c: char| c.is_whitespace() || c.is_control()));
    let (Some(branch), Some(path)) = (branch, get("only_path").filter(|p| inside(p))) else {
        return Err(format!("{name}'s download is a whole git repo, which nami doesn't download"));
    };
    Ok(Some(Source { repo: repo.to_string(), branch: branch.to_string(), path: path.trim_matches('/').to_string() }))
}

/// A plan with such a source: fonts, by their names alone, and nothing else.
pub fn check(plan: &Plan) -> std::result::Result<(), String> {
    let only = plan.apps.is_empty() && plan.links.is_empty() && plan.suites.is_empty() && plan.programs.is_empty() && plan.shares.is_empty() && plan.pkgs.is_empty() && plan.flights.is_empty() && plan.own.is_empty() && plan.linux == on_linux::Parts::default();
    if !only || plan.fonts.is_empty() || plan.nested.is_some() || plan.fonts.iter().any(|f| f.contains('/')) {
        return Err(format!("nami can't install {} yet: its download is a branch of a git repo, which nami downloads only for fonts", plan.name));
    }
    Ok(())
}

/// nami.lock keeps one commit of a cask: a tap's has its tap's.
pub fn only_homebrews(plan: &Plan) -> Result<()> {
    ensure!(tap::parse(&plan.token).is_none(), "{} is a tap's cask whose download is a branch of a git repo, which nami downloads only for Homebrew's own", plan.name);
    Ok(())
}

fn encoded(path: &str) -> String {
    path.split('/').map(crate::recipe::upstream::url_encode).collect::<Vec<_>>().join("/")
}

fn address(repo: &str, commit: &str, path: &str, file: &str) -> String {
    format!("{RAW}{repo}/{commit}/{}", encoded(&format!("{path}/{file}")))
}

/// (repo, commit, folder, file) of a file's address.
fn read_address(url: &str) -> Option<(String, String, String, String)> {
    let mut parts = url.strip_prefix(RAW)?.splitn(4, '/');
    let (owner, repo, commit, rest) = (parts.next()?, parts.next()?, parts.next()?, crate::recipe::upstream::url_decode(parts.next()?));
    let (path, file) = rest.rsplit_once('/')?;
    (tap::is_commit(commit) && inside(path) && inside(file) && !file.starts_with('.')).then(|| (format!("{owner}/{repo}"), commit.to_string(), path.to_string(), file.to_string()))
}

/// What nami.lock pins `names` (the cask, as the file lists it) at.
pub fn pinned(old: &crate::lock::Lock, names: &[&String]) -> Option<Pin> {
    names.iter().find_map(|n| {
        let commit = old.packages.get(*n)?.rev.clone()?;
        let files: Vec<Download> = old.downloads.get(*n)?.iter().filter(|d| d.url.starts_with(RAW)).cloned().collect();
        let (repo, _, path, _) = read_address(&files.first()?.url)?;
        files.iter().all(|d| read_address(&d.url).is_some_and(|(r, c, p, _)| (&r, &c, &p) == (&repo, &commit, &path))).then_some(Pin { commit, repo, path, files })
    })
}

impl Pin {
    /// The cask's definition with the pinned fonts, whatever Homebrew's lists by now.
    pub fn apply(&self, v: &Value) -> Value {
        let mut v = v.clone();
        let fonts: Vec<Value> = self.files.iter().filter_map(|d| Some(serde_json::json!({ "font": [read_address(&d.url)?.3] }))).collect();
        if let Some(o) = v.as_object_mut() {
            // (The branch isn't asked for: the commit is known.)
            let branch = o.get("url_specs").and_then(|s| s.get("branch")).and_then(Value::as_str).unwrap_or("main").to_string();
            o.insert("url".into(), format!("https://github.com/{}.git", self.repo).into());
            o.insert("url_specs".into(), serde_json::json!({ "branch": branch, "only_path": self.path }));
            o.insert("sha256".into(), "no_check".into());
            o.insert("artifacts".into(), Value::Array(fonts));
            o.remove("variations");
        }
        v
    }

    fn sha256(&self, url: &str) -> Option<&str> {
        self.files.iter().find(|d| d.url == url).map(|d| d.sha256.as_str())
    }
}

/// The commit `s`'s branch is at now.
fn newest(s: &Source) -> Result<String> {
    let url = format!("https://github.com/{}.git/info/refs?service=git-upload-pack", s.repo);
    let answer = http().get(&url).call().map_err(|e| anyhow::anyhow!("asking github.com for {}'s branches: {e}", s.repo))?;
    let mut data = Vec::new();
    answer.into_reader().take(32 << 20).read_to_end(&mut data)?;
    crate::aur::vcs::pick(&crate::aur::vcs::refs_of(&data), &crate::aur::vcs::GitRef::Branch(s.branch.clone())).with_context(|| format!("github.com/{} has no branch {}", s.repo, s.branch))
}

/// The plan's fonts, each a file in `dest`: at the pin's commit with its sha256, else at the
/// branch's newest. The commit, and what nami.lock keeps.
pub fn fetch(plan: &Plan, dest: &Path, pin: Option<&Pin>) -> Result<(String, Vec<Download>)> {
    let s = plan.git.as_ref().context("not a cask from a git repo")?;
    let commit = match pin {
        Some(p) => p.commit.clone(),
        None => newest(s)?,
    };
    fetch_at(plan, s, &commit, dest, pin)
}

fn fetch_at(plan: &Plan, s: &Source, commit: &str, dest: &Path, pin: Option<&Pin>) -> Result<(String, Vec<Download>)> {
    std::fs::create_dir_all(dest)?;
    let mut out = Vec::new();
    for f in &plan.fonts {
        let url = address(&s.repo, commit, &s.path, f);
        let want = match pin {
            Some(p) => Some(p.sha256(&url).with_context(|| format!("nami.lock has no checksum of {url}"))?.to_string()),
            None => None,
        };
        let at = dest.join(f);
        // (Shown, and said in an error, as one file of the cask.)
        let one = Plan { name: format!("{}'s {f}", plan.name), version: format!("at {}", &commit[..12]), url: url.clone(), sha256: want, git: None, ..Plan::default() };
        let (_, sha256) = download(&one, &at)?;
        out.push(Download { url, sha256 });
    }
    Ok((commit.to_string(), out))
}

/// For `nami upgrade`: whether the branch's newest commit has other fonts than the pinned. The
/// commit moves nearly every day in a repo of every font: alone, that's no change.
pub fn changed(token: &str, pin: &Pin) -> Result<bool> {
    let here = Platform::here();
    let plan = plan(&Cask::read(&page(token)?, &here)?, &here).map_err(anyhow::Error::msg)?;
    // (Not from a branch any more: Homebrew's cask has another download now.)
    let Some(s) = &plan.git else { return Ok(true) };
    let commit = newest(s)?;
    if (&s.repo, &s.path, &commit) == (&pin.repo, &pin.path, &pin.commit) && same_files(&plan, pin) {
        return Ok(false);
    }
    if !same_files(&plan, pin) {
        return Ok(true);
    }
    let dir = work_dir()?.join(format!("{}-{}", store_name(token, "newest"), std::process::id()));
    let got = fetch_at(&plan, s, &commit, &dir, None);
    let _ = crate::store::remove_tree(&dir);
    Ok(sums(&got?.1) != sums(&pin.files))
}

fn sums(files: &[Download]) -> std::collections::BTreeSet<(String, String)> {
    files.iter().filter_map(|d| Some((read_address(&d.url)?.3, d.sha256.clone()))).collect()
}

fn same_files(plan: &Plan, pin: &Pin) -> bool {
    let have: std::collections::BTreeSet<String> = pin.files.iter().filter_map(|d| Some(read_address(&d.url)?.3)).collect();
    plan.fonts.iter().cloned().collect::<std::collections::BTreeSet<_>>() == have
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAC: Platform = Platform { arm: true, macos: (15, 1), linux: false };
    const LINUX: Platform = Platform { arm: false, macos: (0, 0), linux: true };
    const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

    /// A cask as formulae.brew.sh has it.
    fn cask(url: &str, specs: Value, artifacts: Value) -> Value {
        serde_json::json!({ "token": "font-afacad", "name": ["Afacad"], "version": "latest", "sha256": "no_check", "url": url, "url_specs": specs, "artifacts": artifacts, "depends_on": {}, "supported_platforms": ["arm64_sequoia", "x86_64_linux", "arm64_linux"], "variations": {} })
    }

    fn fonts() -> Value {
        serde_json::json!([{ "font": ["Afacad-Italic[wght].ttf"], "target": "/$HOME/Library/Fonts/Afacad-Italic[wght].ttf" }, { "font": ["Afacad[wght].ttf"] }, { "zap": [] }])
    }

    fn planned(v: &Value, here: &Platform) -> std::result::Result<Plan, String> {
        plan(&Cask::read(v, here).unwrap(), here)
    }

    #[test]
    fn a_folder_of_a_branch_is_planned() {
        let v = cask("https://github.com/google/fonts.git", serde_json::json!({ "branch": "main", "only_path": "ofl/afacad" }), fonts());
        for here in [MAC, LINUX] {
            let p = planned(&v, &here).unwrap();
            assert_eq!(p.git, Some(Source { repo: "google/fonts".into(), branch: "main".into(), path: "ofl/afacad".into() }));
            assert_eq!(p.fonts, ["Afacad-Italic[wght].ttf", "Afacad[wght].ttf"]);
        }
        let google = "https://github.com/google/fonts.git";
        let refused = |url: &str, specs: Value, artifacts: Value| planned(&cask(url, specs, artifacts), &MAC).unwrap_err();
        assert!(refused("https://gitlab.com/a/b.git", serde_json::json!({ "branch": "main", "only_path": "x" }), fonts()).contains("isn't on GitHub"));
        assert!(refused("https://github.com/a/b/../c.git", serde_json::json!({ "branch": "main", "only_path": "x" }), fonts()).contains("isn't on GitHub"));
        assert!(refused(google, serde_json::json!({ "branch": "main" }), fonts()).contains("whole git repo"));
        assert!(refused(google, serde_json::json!({ "branch": "main", "only_path": "../x" }), fonts()).contains("whole git repo"));
        assert!(refused(google, serde_json::json!({ "branch": "main", "only_path": "x", "revision": "1" }), fonts()).contains("(revision)"));
        for other in [serde_json::json!([{ "app": ["X.app"] }]), serde_json::json!([{ "font": ["x.ttf"] }, { "binary": ["x"] }]), serde_json::json!([{ "font": ["a/x.ttf"] }])] {
            assert!(refused(google, serde_json::json!({ "branch": "main", "only_path": "x" }), other).contains("only for fonts"));
        }
        // Without a branch, a font still needs a checksum.
        assert!(refused("https://example.org/x.zip", serde_json::json!({}), fonts()).contains("has no checksum"));
    }

    #[test]
    fn nami_lock_pins_the_commit_and_each_file() {
        let url = address("google/fonts", COMMIT, "ofl/afacad", "Afacad-Italic[wdth,wght].ttf");
        assert_eq!(url, format!("{RAW}google/fonts/{COMMIT}/ofl/afacad/Afacad-Italic%5Bwdth%2Cwght%5D.ttf"));
        assert_eq!(read_address(&url).unwrap(), ("google/fonts".into(), COMMIT.into(), "ofl/afacad".into(), "Afacad-Italic[wdth,wght].ttf".into()));
        assert!(read_address(&format!("{RAW}google/fonts/{COMMIT}/ofl/..%2F..%2Fx.ttf")).is_none());
        assert!(read_address(&format!("{RAW}google/fonts/main/ofl/x.ttf")).is_none());
        let name = "cask:font-afacad".to_string();
        let mut lock = crate::lock::Lock::default();
        lock.packages.insert(name.clone(), crate::lock::Locked { name: "cask:font-afacad-latest".into(), rev: Some(COMMIT.into()), paths: vec![], inputs: vec![] });
        assert!(pinned(&lock, &[&name]).is_none());
        let files = vec![Download { url: url.clone(), sha256: "a".repeat(64) }, Download { url: "cask:font-afacad@latest".into(), sha256: "b".repeat(64) }];
        lock.downloads.insert(name.clone(), files);
        let needs = crate::keep::needs(&lock, None);
        assert!(matches!(&needs[..], [(_, crate::keep::Need::File(d))] if d.url == url), "its files alone: {needs:?}");
        let pin = pinned(&lock, &[&name]).unwrap();
        assert_eq!((pin.commit.as_str(), pin.files.len(), pin.sha256(&url)), (COMMIT, 1, Some("a".repeat(64).as_str())));
        // Homebrew's cask with other fonts, or another download, by now: the lock's are planned.
        let p = planned(&pin.apply(&cask("https://example.org/x.zip", serde_json::json!({}), fonts())), &MAC).unwrap();
        assert_eq!((p.fonts, p.git.unwrap().path), (vec!["Afacad-Italic[wdth,wght].ttf".to_string()], "ofl/afacad".to_string()));
        lock.packages.get_mut(&name).unwrap().rev = Some("f".repeat(40));
        assert!(pinned(&lock, &[&name]).is_none(), "a commit that isn't the files'");
    }

    /// From GitHub: `cargo test git_fonts -- --ignored`.
    #[test]
    #[ignore]
    fn googles_fonts_from_github() {
        for token in ["font-im-fell-english", "font-afacad"] {
            let v = page(token).unwrap();
            let p = planned(&v, &LINUX).unwrap();
            let d = std::env::temp_dir().join(format!("nami-git-fonts-{token}-{}", std::process::id()));
            let (commit, files) = fetch(&p, &d, None).unwrap();
            assert!(tap::is_commit(&commit) && files.len() == p.fonts.len());
            for f in &p.fonts {
                assert_eq!(std::fs::read(d.join(f)).unwrap()[..4], [0, 1, 0, 0], "{f} is a TrueType font");
            }
            std::fs::remove_dir_all(&d).unwrap();
            let s = p.git.clone().unwrap();
            let mut pin = Pin { commit: commit.clone(), repo: s.repo, path: s.path, files };
            assert_eq!(fetch(&p, &d, Some(&pin)).unwrap().0, commit);
            assert!(!changed(token, &pin).unwrap());
            pin.files[0].sha256 = "0".repeat(64);
            assert!(fetch(&p, &d, Some(&pin)).unwrap_err().to_string().contains("isn't what nami.lock says"));
            std::fs::remove_dir_all(&d).unwrap();
        }
    }
}
