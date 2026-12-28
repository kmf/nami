//! `nami package fork --github` and `nami package publish`: your own GitHub repo. GitHub's `gh` command says
//! who you are and makes the repo; git clones it, commits the copy under your own git name and
//! pushes it, with gh's credentials. Everything goes through those two commands.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{anyhow, bail, ensure, Context, Result};

/// The repo `--github` makes or adds to, when it names none.
pub const DEFAULT_REPO: &str = "nami-packages";

/// GitHub's gh command, logged in.
pub struct Gh {
    bin: PathBuf,
}

fn on_path(name: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).map(|d| d.join(name)).find(|p| p.is_file())
}

impl Gh {
    /// gh, when it's here and logged in; else what to run, and nothing done.
    pub fn logged_in() -> Result<Gh> {
        Gh::logged_in_for("a copy on GitHub")
    }

    pub fn logged_in_for(what: &str) -> Result<Gh> {
        let Some(bin) = on_path("gh") else {
            bail!("{what} needs GitHub's gh command, logged in: run `nami try gh`, then `gh auth login` and this command again in its shell. Nothing was changed.");
        };
        let ok = Command::new(&bin).args(["auth", "status"]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success());
        ensure!(ok, "gh isn't logged in to GitHub: run `gh auth login`, then this command again. Nothing was changed.");
        Ok(Gh { bin })
    }

    fn run(&self, args: &[&str]) -> Result<String> {
        let out = Command::new(&self.bin).args(args).stdin(Stdio::null()).output().context("running gh")?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            bail!("gh {}: {}", args.first().copied().unwrap_or_default(), err.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("failed").trim());
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    /// Your GitHub login.
    pub fn login(&self) -> Result<String> {
        let l = self.run(&["api", "user", "--jq", ".login"])?;
        ensure!(crate::gitref::name_ok(&l), "gh gave no GitHub login ({l:?})");
        Ok(l)
    }

    pub fn repo_exists(&self, full: &str) -> bool {
        self.run(&["repo", "view", full, "--json", "name"]).is_ok()
    }

    /// A new public repo.
    pub fn create(&self, full: &str) -> Result<()> {
        self.run(&["repo", "create", full, "--public", "--description", "Packages for nami"]).map(|_| ())
    }

    /// The repo as GitHub has it; None: there's none (or none you can see).
    pub fn view(&self, full: &str) -> Result<Option<View>> {
        match self.run(&["repo", "view", full, "--json", "nameWithOwner,visibility,isArchived,diskUsage,licenseInfo,repositoryTopics,defaultBranchRef,viewerPermission,pushedAt"]) {
            Ok(v) => Ok(Some(serde_json::from_str(&v).context("reading what gh says of the repo")?)),
            Err(e) if e.to_string().contains("Could not resolve to a Repository") => Ok(None),
            Err(e) => Err(e.context(format!("looking at github.com/{full}"))),
        }
    }

    pub fn add_topic(&self, full: &str, topic: &str) -> Result<()> {
        self.run(&["repo", "edit", full, "--add-topic", topic]).map(|_| ())
    }

    pub fn make_public(&self, full: &str) -> Result<()> {
        self.run(&["api", "-X", "PATCH", &format!("repos/{full}"), "-F", "private=false"]).map(|_| ())
    }

    /// git's credential helper: gh's login, for the push.
    fn helper(&self) -> String {
        format!("!'{}' auth git-credential", self.bin.display().to_string().replace('\'', r"'\''"))
    }
}

/// What GitHub says of a repo.
#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct View {
    pub name_with_owner: String,
    pub visibility: String,
    pub is_archived: bool,
    /// In KB.
    pub disk_usage: u64,
    license_info: Option<Named>,
    repository_topics: Option<Vec<Named>>,
    default_branch_ref: Option<Named>,
    pub viewer_permission: Option<String>,
    pub pushed_at: Option<String>,
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(default)]
struct Named {
    name: String,
}

impl View {
    pub fn public(&self) -> bool {
        self.visibility.eq_ignore_ascii_case("public")
    }

    pub fn license(&self) -> Option<&str> {
        self.license_info.as_ref().map(|l| l.name.as_str()).filter(|n| !n.is_empty() && *n != "Other")
    }

    pub fn has_topic(&self, topics: &[&str]) -> bool {
        self.repository_topics.iter().flatten().any(|t| topics.contains(&t.name.as_str()))
    }

    /// None: a repo without commits.
    pub fn branch(&self) -> Option<&str> {
        self.default_branch_ref.as_ref().map(|b| b.name.as_str()).filter(|n| !n.is_empty())
    }

    pub fn may(&self, which: &[&str]) -> bool {
        self.viewer_permission.as_deref().is_some_and(|p| which.contains(&p))
    }

    pub fn may_push(&self) -> bool {
        self.may(&["ADMIN", "MAINTAIN", "WRITE"])
    }

    pub fn may_add_topics(&self) -> bool {
        self.may(&["ADMIN", "MAINTAIN"])
    }
}

/// `--github[=<repo>]`'s repo: owner/repo, your login's when it names only the repo.
pub fn repo_for(given: &str, login: &str) -> Result<(String, String)> {
    let given = given.trim().trim_end_matches(".git");
    let (owner, repo) = match given.split_once('/') {
        Some((o, r)) => (o.to_string(), r.to_string()),
        None if given.is_empty() => (login.to_string(), DEFAULT_REPO.to_string()),
        None => (login.to_string(), given.to_string()),
    };
    ensure!(crate::gitref::name_ok(&owner) && crate::gitref::name_ok(&repo), "{given:?}: write the repo as <name> or <owner>/<name>");
    Ok((owner, repo))
}

/// A checkout of your repo, kept in nami's cache between runs (`forks/<owner>-<repo>`).
pub struct Checkout {
    pub dir: PathBuf,
    pub owner: String,
    pub repo: String,
    git: crate::machine::Git,
    helper: String,
}

impl Checkout {
    /// Your own checkout of the repo, at `dir`.
    pub fn yours(gh: &Gh, git: crate::machine::Git, dir: PathBuf, owner: &str, repo: &str) -> Checkout {
        Checkout { dir, owner: owner.into(), repo: repo.into(), git, helper: gh.helper() }
    }

    pub fn git(&self, args: &[&str]) -> Result<String> {
        git_in(&self.git, Some(&self.dir), &self.helper, args)
    }

    /// git in this checkout, to run as a program.
    pub fn command(&self) -> Command {
        self.git.cmd(Some(&self.dir))
    }

    /// Files changed and not committed, by their paths in the repo.
    pub fn changed(&self) -> Result<Vec<String>> {
        Ok(self.git(&["status", "--porcelain", "--untracked-files=all"])?.lines().filter_map(|l| l.get(3..)).map(|p| p.trim_matches('"').to_string()).collect())
    }

    /// Has it any commits?
    pub fn empty(&self) -> bool {
        self.git(&["rev-parse", "--verify", "-q", "HEAD"]).is_err()
    }

    /// As on GitHub now: what's committed there, nothing else.
    pub fn reset(&self) -> Result<()> {
        if self.empty() {
            return Ok(());
        }
        self.git(&["fetch", "--quiet", "origin"])?;
        self.git(&["reset", "--quiet", "--hard", "@{upstream}"])?;
        self.git(&["clean", "-qfd"]).map(|_| ())
    }

    /// Commits `paths` under your git name, pushes it, and returns the commit.
    pub fn commit_and_push(&self, paths: &[&str], message: &str) -> Result<String> {
        self.commit(paths, message, false)?;
        self.push()
    }

    /// Commits `paths` under your git name (`all`: those .gitignore names too).
    pub fn commit(&self, paths: &[&str], message: &str, all: bool) -> Result<()> {
        if self.empty() {
            // A new repo's first branch.
            self.git(&["symbolic-ref", "HEAD", "refs/heads/main"])?;
        }
        let mut add = vec!["add", "-A"];
        add.extend(all.then_some("-f"));
        add.push("--");
        add.extend_from_slice(paths);
        self.git(&add)?;
        self.git(&["commit", "--quiet", "-m", message]).map_err(|e| {
            if e.to_string().contains("identity") || e.to_string().contains("email") {
                anyhow!("{e}: git needs your name and email for the commit (`git config --global user.name \"Ada Lovelace\"`, `git config --global user.email ada@example.com`)")
            } else {
                e
            }
        })?;
        Ok(())
    }

    /// Pushes what's committed, and returns the commit.
    pub fn push(&self) -> Result<String> {
        self.git(&["push", "--quiet", "-u", "origin", "HEAD"]).map_err(|e| anyhow!("pushing to github.com/{}/{}: {e}", self.owner, self.repo))?;
        Ok(self.git(&["rev-parse", "HEAD"])?.trim().to_string())
    }
}

fn git_in(git: &crate::machine::Git, dir: Option<&Path>, helper: &str, args: &[&str]) -> Result<String> {
    let out = git
        .cmd(dir)
        .args(["-c", "credential.helper=", "-c", &format!("credential.helper={helper}")])
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .output()
        .context("running git")?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let why = err.lines().find(|l| l.starts_with("fatal: ") || l.starts_with("error: ")).or_else(|| err.lines().rev().find(|l| !l.trim().is_empty())).unwrap_or("git failed");
        bail!("{}", why.trim().trim_start_matches("fatal: ").trim_start_matches("error: "));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Your repo in `cache`, cloned the first time and fetched after.
pub fn checkout(gh: &Gh, cache: &Path, owner: &str, repo: &str) -> Result<Checkout> {
    let root = PathBuf::from(std::env::var_os("NAMI_ROOT").unwrap_or_else(|| "/".into()));
    let git = crate::machine::Git::get(&root)?;
    let dir = checkout_dir(cache, owner, repo);
    let helper = gh.helper();
    if !dir.join(".git").is_dir() {
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.parent().unwrap())?;
        let url = format!("https://github.com/{owner}/{repo}.git");
        git_in(&git, None, &helper, &["clone", "--quiet", "--", &url, &dir.display().to_string()]).with_context(|| format!("cloning {url}"))?;
    }
    Ok(Checkout { dir, owner: owner.into(), repo: repo.into(), git, helper })
}

/// The README a new repo gets.
pub fn readme(owner: &str, repo: &str) -> String {
    format!(
        "# Packages for nami\n\n\
         Each folder under `packages/` is a package for [nami](https://namios.dev): its\n\
         `package.nami`, and the commands that check it in `checks.nami`.\n\n\
         Install one:\n\n\
         ```sh\n\
         nami install github:{owner}/{repo}/packages/<name>\n\
         ```\n\n\
         A package copied with `nami package fork` names the package it came from on its\n\
         `forked-from:` line.\n"
    )
}

/// Makes the repo when there's none, and checks it out as on GitHub now.
pub fn open_repo(gh: &Gh, cache: &Path, owner: &str, repo: &str) -> Result<(Checkout, bool)> {
    let made = !gh.repo_exists(&format!("{owner}/{repo}"));
    let c = if made { make(gh, cache, owner, repo)? } else { open_existing(gh, cache, owner, repo)? };
    Ok((c, made))
}

/// A new public repo, checked out.
pub fn make(gh: &Gh, cache: &Path, owner: &str, repo: &str) -> Result<Checkout> {
    let full = format!("{owner}/{repo}");
    gh.create(&full).with_context(|| format!("making github.com/{full}"))?;
    // (A checkout of one of that name, gone since, isn't this one's.)
    let _ = std::fs::remove_dir_all(checkout_dir(cache, owner, repo));
    checkout(gh, cache, owner, repo)
}

/// The commit the repo's default branch is at; None: it can't be read.
pub fn newest_commit(git: &crate::machine::Git, gh: Option<&Gh>, full: &str) -> Option<String> {
    let helper = gh.map(Gh::helper).unwrap_or_default();
    let said = git_in(git, None, &helper, &["ls-remote", "--", &format!("https://github.com/{full}.git"), "HEAD"]).ok()?;
    said.split_whitespace().next().map(String::from)
}

fn checkout_dir(cache: &Path, owner: &str, repo: &str) -> PathBuf {
    cache.join("forks").join(format!("{owner}-{repo}"))
}

/// A repo that's there, checked out as on GitHub now.
pub fn open_existing(gh: &Gh, cache: &Path, owner: &str, repo: &str) -> Result<Checkout> {
    let c = checkout(gh, cache, owner, repo)?;
    let changed = c.changed()?;
    ensure!(changed.is_empty(), "{} has changes not pushed yet ({}): push or remove them first", c.dir.display(), changed.join(", "));
    c.reset()?;
    Ok(c)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_repo_named_or_yours() {
        assert_eq!(repo_for("", "ada").unwrap(), ("ada".into(), "nami-packages".into()));
        assert_eq!(repo_for("tools", "ada").unwrap(), ("ada".into(), "tools".into()));
        assert_eq!(repo_for("shiolabs/pkgs.git", "ada").unwrap(), ("shiolabs".into(), "pkgs".into()));
        assert!(repo_for("a/b/c", "ada").is_err());
        assert!(repo_for("../x", "ada").is_err());
    }

    #[test]
    fn the_readme_says_how_to_install() {
        assert!(readme("ada", "nami-packages").contains("nami install github:ada/nami-packages/packages/<name>"));
    }
}
