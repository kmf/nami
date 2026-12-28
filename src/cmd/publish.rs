//! `nami package publish`: from a package file to a package in nami's list of community
//! packages, and `nami package status`: where it stands there.
//!
//! Everything that can be wrong is said before the question, and the question says everything
//! that leaves the computer. A package is tested by the daily run's own code
//! (community::test_folder), on its files as that run unpacks them.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{bail, ensure, Context, Result};
use serde_json::json;

use crate::community::failed::{self, Next, Published};
use crate::community::{self, CheckSandbox, Found, Recipe};
use crate::errors::{self, coded, coded_hint, Code};
use crate::index::Index;
use crate::machine::Git;
use crate::profile::Profiles;
use crate::recipe::fork as copies;
use crate::recipe::fork_github::{self as gh, Checkout, Gh, View};
use crate::recipe::publish::{self as read, Package, State};
use crate::store::Store;
use crate::{style, tell};

pub(crate) struct Asked {
    pub what: Option<String>,
    pub github: Option<String>,
    pub make_public: bool,
    pub dry_run: bool,
    pub json: bool,
    pub yes: bool,
}

/// The computer the daily run builds on.
const BUILT_ON: &str = "x86_64-linux";
/// How long it lets a build run (community-update.sh's NAMI_BUILD_TIMEOUT).
const TEST_TIME: std::time::Duration = std::time::Duration::from_secs(30 * 60);
const BLOCKED_HINT: &str = "If the reason is wrong or no longer true, write to the people who keep the list: https://github.com/shiolabs/nami/issues";

/// What the list blocks of the package at `path` in `repo` at `commit`.
fn blocked<'a>(list: &'a community::List, repo: &str, path: &str, commit: &str) -> Option<&'a crate::blocked::Blocked> {
    list.blocked.iter().find(|b| b.is(repo, path, commit))
}

/// The package, its repo or its owner, whichever is blocked.
fn said_blocked(b: &crate::blocked::Blocked, repo: &str, path: &str) -> String {
    match b.what.trim_matches('/').split('/').count() {
        1 => format!("everything from github.com/{}", repo.split('/').next().unwrap_or(repo)),
        2 => format!("github.com/{repo}"),
        _ => format!("github:{repo}/{path}"),
    }
}

fn because(b: &crate::blocked::Blocked) -> String {
    Some(failed::clean_line(&b.reason).trim_end_matches('.').to_string()).filter(|r| !r.is_empty()).unwrap_or_else(|| "the list gives no reason".into())
}

/// Your own packages/ folder: your setup's.
fn your_packages(root: &Path) -> PathBuf {
    let file = Store::open_direct_readonly(root).ok().and_then(|s| Profiles::personal(&s).ok()?.managed_config().ok().flatten()).unwrap_or_else(crate::cmd::files::personal_config);
    copies::packages_dir(&file)
}

/// The packages meant, and the repo they're in, when it's one on GitHub.
struct Place {
    dirs: Vec<PathBuf>,
    top: Option<PathBuf>,
    github: Option<(String, String)>,
}

fn place(git: &Git, root: &Path, what: Option<&str>) -> Result<Place> {
    let here = std::env::current_dir()?;
    let dirs = read::find(what, &here, read::top(git, &here)?.as_deref(), Some(&your_packages(root)))?;
    let top = read::top(git, &dirs[0])?;
    let github = top.as_ref().and_then(|t| read::github_of(git, t));
    Ok(Place { dirs, top, github })
}

/// Where a package goes, and what was read of it.
struct Going {
    /// owner/repo.
    full: String,
    view: Option<View>,
    /// Your checkout (the repo it's in), or nami's own of your repo (a copy). None: the repo is
    /// made after the yes.
    co: Option<Checkout>,
    copy: bool,
    packages: Vec<Package>,
    /// Commits of yours that are pushed with it.
    ahead: Vec<String>,
    files: BTreeMap<String, State>,
    /// Commits that become public with a private repo.
    history: Option<usize>,
}

pub(crate) fn publish(store: &Store, a: Asked) -> Result<()> {
    // Stdout is for the result, or the JSON; what a build prints isn't.
    errors::stdout_aside();
    let done = publish_said(store, &a);
    errors::stdout_back();
    crate::log::settle();
    let (value, text) = done?;
    if a.json {
        println!("{}", serde_json::to_string(&value)?);
    } else {
        print!("{text}");
    }
    Ok(())
}

fn publish_said(store: &Store, a: &Asked) -> Result<(serde_json::Value, String)> {
    let git = Git::get(store.root())?;
    let place = place(&git, store.root(), a.what.as_deref())?;
    let index = Index::load(store)?;
    let go = going(store, git, a, &place)?;
    let digest = read::digest(&go.packages);
    let published = failed::published(store);
    if let Ok(p) = &published {
        // (Blocked at some commits only: a new one isn't.)
        if let Some((q, b)) = go.packages.iter().find_map(|q| blocked(&p.list, &go.full, &q.path, "").map(|b| (q, b))) {
            return Err(coded_hint(Code::Denied, format!("{} is blocked by the community list: {}. It would not be listed, and nami would not install it. Nothing was published", said_blocked(b, &go.full, &q.path), because(b)), BLOCKED_HINT));
        }
    }
    for p in &go.packages {
        read::same_from_its_folder(p, |n| Ok(index.get(n).is_ok()))?;
    }

    // The daily run's test, on the files as it unpacks them.
    let work = store.cache_dir().join("publish").join(std::process::id().to_string());
    let unpacked = read::unpack(work, go.co.as_ref(), &go.packages)?;
    let listed: Vec<String> = community::folders(&unpacked.0).into_iter().take(community::MOST_IN_A_REPO).collect();
    if let Some(p) = go.packages.iter().find(|p| !listed.contains(&p.path)) {
        return Err(coded_hint(Code::Denied, format!("nami's list takes the first {} packages of a repo, by name, and {} is not among them. Nothing was published", community::MOST_IN_A_REPO, p.name), "Publish it from another repo: --github=<repo>"));
    }
    // What a package builds from stays in its repo, as in the daily run.
    crate::build::from_repo(&unpacked.0);
    let mut warnings = Vec::new();
    let mut tested = Vec::new();
    for p in &go.packages {
        tested.push(test(store, &index, &go, &unpacked.0, p, &mut warnings)?);
    }
    warn(&go, &index, published.as_ref().ok(), &mut warnings);

    let topic = !go.view.as_ref().is_some_and(|v| v.has_topic(read::TOPICS));
    let public = go.view.as_ref().is_none_or(View::public);
    let change = go.files.values().any(|s| *s != State::Unchanged);
    let names = tell::and_list(&go.packages.iter().map(|p| p.name.clone()).collect::<Vec<_>>());
    let mut value = json!({
        "published": false,
        "dry_run": a.dry_run,
        "repo": go.full,
        "new_repo": go.view.is_none(),
        "made_public": false,
        "topic": read::TOPICS[0],
        "license": go.view.as_ref().and_then(View::license),
        "files": go.files.iter().map(|(f, s)| json!({ "path": f, "state": s })).collect::<Vec<_>>(),
        "commits": go.ahead,
        "warnings": warnings,
        "packages": tested.iter().map(|(r, _)| json!({
            "name": r.name, "version": r.version, "address": r.address, "tested": r.tested, "effects": r.effects, "effect_tags": r.effect_tags, "page": page(&r.repo, &r.name),
        })).collect::<Vec<_>>(),
    });
    let nothing = !change && go.ahead.is_empty() && !topic && public;
    if nothing {
        let commit = go.co.as_ref().and_then(|c| c.git(&["rev-parse", "HEAD"]).ok()).map(|c| c.trim().to_string()).unwrap_or_default();
        value["commit"] = json!(commit);
        value["list"] = list_json(published.as_ref().ok());
        let mut out = format!("Nothing to publish: github.com/{} has {names} as it is here, at commit {}.\n", go.full, short(&commit));
        for (r, _) in &tested {
            let s = Status::of(&go.full, &r.path, published.as_ref().ok(), go.view.as_ref(), Some(&commit));
            out += &s.said(published.as_ref().ok(), style::out());
        }
        return Ok((value, out));
    }

    let me = author(store, &go)?;
    let shown = preview(&go, &tested, &warnings, topic, public, &me, if a.dry_run && !a.json { style::out() } else { style::err() });
    if a.dry_run {
        if a.json {
            eprint!("{shown}");
            return Ok((value, String::new()));
        }
        return Ok((value, format!("{shown}Dry run: nothing was published.\n")));
    }
    eprint!("{shown}");
    approve(a, &names, &go.full, &value)?;
    ensure!(read::digest(&go.packages) == digest, coded_hint(Code::Conflict, "the package's files changed while nami asked. Nothing was published", "Run it again"));

    let (commit, made) = push(store, &go, &tested, topic, public)?;
    value["published"] = json!(true);
    value["commit"] = json!(commit);
    value["new_repo"] = json!(made);
    value["made_public"] = json!(!public);
    value["list"] = list_json(published.as_ref().ok());
    let o = style::out();
    let mut out = o.line(&format!("✓ Published {names} · github.com/{} at commit {}", go.full, short(&commit))) + "\n";
    let it = if go.packages.len() == 1 { format!("{names} is") } else { format!("{names} are") };
    match &published {
        Ok(p) => out += &format!("  {}\n  {it} listed by the first run that passes {}.\n", failed::next_said(&p.list.made, tell::now()), if go.packages.len() == 1 { "it" } else { "them" }),
        Err(e) => out += &format!("  nami's list can't be read now ({}), so when the next one comes is not known.\n", failed::clean_line(&format!("{e:#}"))),
    }
    for (r, _) in &tested {
        out += &format!("  Its page, once listed: {}\n", page(&r.repo, &r.name));
    }
    out += &format!("  {}\n", o.dim(&format!("`nami package status {}` says where it stands.", tested[0].0.address)));
    Ok((value, out))
}

/// The packages' repo, looked at; refused when something in it can't be published.
fn going(store: &Store, git: Git, a: &Asked, place: &Place) -> Result<Going> {
    // In the repo it's in, when that's on GitHub; else a copy, in yours.
    let own = place.github.as_ref().filter(|_| a.github.is_none());
    let mut packages = Vec::new();
    for dir in &place.dirs {
        let rel = place.top.as_ref().and_then(|t| dir.strip_prefix(t).ok()).map(|p| p.to_string_lossy().into_owned());
        let name = dir.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let path = match (own, rel) {
            (Some((owner, repo)), Some(rel)) => {
                let listed = rel.strip_prefix("examples/").unwrap_or(&rel).strip_prefix("packages/").is_some_and(|n| !n.contains('/'));
                ensure!(listed, coded_hint(Code::InvalidArgs, format!("nami's list reads packages/<name>/ in a repo, and this one is {}/ in github.com/{owner}/{repo}", if rel.is_empty() { "." } else { &rel }), format!("Move it (git mv {rel} packages/{name}), or publish a copy in another repo of yours with --github")));
                rel
            }
            _ => format!("{}/{name}", crate::config::PACKAGES_DIR),
        };
        let p = read::package(&git, dir, place.top.is_some(), path)?;
        read::refuse(&p)?;
        packages.push(p);
    }
    packages.sort_by(|a, b| a.path.cmp(&b.path));
    packages.dedup_by(|a, b| a.path == b.path);

    let hub = Gh::logged_in_for("publishing a package")?;
    let copy = own.is_none();
    let (owner, repo) = match own {
        Some(o) => o.clone(),
        None => gh::repo_for(a.github.as_deref().unwrap_or_default(), &hub.login()?)?,
    };
    let given = format!("{owner}/{repo}");
    let view = hub.view(&given)?;
    // (As GitHub writes it: the list has that name.)
    let full = view.as_ref().map(|v| v.name_with_owner.clone()).filter(|n| !n.is_empty()).unwrap_or(given);
    let (owner, repo) = full.split_once('/').map(|(o, r)| (o.to_string(), r.to_string())).context("which repo?")?;
    let no = |m: String, h: &str| Err(coded_hint(Code::Denied, format!("{m}. Nothing was published"), h));
    let mut private = false;
    if let Some(v) = &view {
        if v.is_archived {
            return no(format!("github.com/{full} is archived, and nami's list leaves archived repos out"), "Unarchive it in its settings on GitHub, or publish a copy in another repo with --github=<repo>");
        }
        if !v.may_push() {
            return no(format!("your GitHub login may not push to github.com/{full}"), "Publish a copy in your own repo with --github");
        }
        if !v.has_topic(read::TOPICS) && !v.may_add_topics() {
            return no(format!("github.com/{full} doesn't have the topic {}, by which nami's list finds it, and your GitHub login may not add it", read::TOPICS[0]), "Ask an administrator of the repo to add the topic");
        }
        private = !v.public();
        if private && !a.make_public {
            return no(format!("github.com/{full} is private, and nami's list takes only public repos"), "Publish a copy in a public repo of yours (--github, or --github=<repo>), or make this one public with its whole history (--make-public)");
        }
        if private && !v.may(&["ADMIN"]) {
            return no(format!("your GitHub login may not make github.com/{full} public"), "Ask an administrator of the repo, or publish a copy in your own with --github");
        }
        read::size(v.disk_usage, &packages)?;
    } else {
        ensure!(copy, coded_hint(Code::NotFound, format!("GitHub has no github.com/{full} that your login can see, though it's this checkout's origin. Nothing was published"), "Publish a copy in a repo of yours with --github"));
        read::size(0, &packages)?;
    }

    let branch = view.as_ref().and_then(View::branch).map(String::from);
    let mut ahead = Vec::new();
    let mut files = BTreeMap::new();
    let co = if copy {
        let co = view.as_ref().map(|_| gh::open_existing(&hub, &store.cache_dir(), &owner, &repo)).transpose()?;
        for p in &packages {
            let states = read::copy_states(co.as_ref().map(|c| c.dir.as_path()), p);
            if let Some(co) = co.as_ref().filter(|c| !c.empty() && states.values().any(|s| *s != State::Unchanged))
                && let Some(last) = read::changed_there(co, p)?
            {
                return Err(coded_hint(Code::Conflict, format!("{} was changed on github.com/{full} ({last}), and this copy would undo that. Nothing was published", p.path), format!("Work in the repo itself: gh repo clone {full}, make your changes in its {}, then run nami package publish there", p.path)));
            }
            files.extend(states);
        }
        co
    } else {
        let co = Checkout::yours(&hub, git, place.top.clone().context("which repo?")?, &owner, &repo);
        let stands = read::standing(&co, branch.as_deref(), &packages)?;
        for p in &packages {
            files.extend(read::states(&co, stands.theirs.as_deref(), p)?);
        }
        ahead = stands.ahead;
        Some(co)
    };
    let history = match &co {
        Some(co) if private => Some(read::history(co)?),
        _ => None,
    };
    Ok(Going { full, view, co, copy, packages, ahead, files, history })
}

/// One package, tested as the daily run does; its entry in the list, and what it does in words.
fn test(store: &Store, index: &Index, go: &Going, root: &Path, p: &Package, warnings: &mut Vec<String>) -> Result<(Recipe, String)> {
    let dir = root.join(&p.path);
    let shown = community::read_folder(&dir).unwrap_or_default();
    ensure!(
        !shown.builds || shown.systems.is_empty() || shown.systems.iter().any(|s| s == BUILT_ON),
        coded_hint(Code::Denied, format!("{} has no source for {BUILT_ON}, where nami's list builds packages, so it would not be listed. Nothing was published", p.name), format!("Add one under `source`: {BUILT_ON}"))
    );
    let checks = community::has_checks_to_run(&dir, &shown);
    // (A Mac has no such sandbox, and some computers don't allow it.)
    let can = !checks || (!crate::index::MAC && CheckSandbox::new(store, index, &[])?.works());
    if !can {
        warnings.push(format!("{}'s checks did not run: this computer can't run the sandbox they need. The daily run runs them.", p.name));
    }
    if shown.builds && crate::index::SYSTEM != BUILT_ON {
        warnings.push(format!("{} was built on {} here. The daily run builds it on {BUILT_ON}.", p.name, crate::index::SYSTEM));
    }
    for f in p.files.iter().filter(|f| p.dir.join(f).is_symlink()) {
        warnings.push(format!("{}/{f} is a link: the daily run leaves links out, so it was tested without it.", p.path));
    }
    let builder = crate::build::Builder::new(store, index);
    let start = std::time::Instant::now();
    let mut t = community::test_folder(&dir, Some(index), Some(&builder), can);
    if start.elapsed() > TEST_TIME {
        warnings.push(format!("{} took {} min to build and check here. The daily run ends a build after {} min.", p.name, start.elapsed().as_secs() / 60, TEST_TIME.as_secs() / 60));
    }
    let found = Found { repo: go.full.clone(), commit: String::new(), committed: String::new(), stars: 0, license: go.view.as_ref().and_then(|v| v.license().map(String::from)), description: None, dir: None };
    let r = community::entry(&found, &p.path, root, &mut t, Some(index));
    if let Some(why) = &t.failed {
        let step = failed::step_of(why);
        let mut said = format!("{} would not be listed: {}. Nothing was published", p.name, failed::step_said(step));
        // (A build printed its last lines already.)
        if step != "build" {
            said += &format!("\n  {}", t.output.join("\n  "));
        } else {
            said += &format!("\n  {}", why.trim_start_matches("doesn't build: "));
        }
        return Err(errors::reasoned(Code::Failed, "test_failed", said, "Fix it, then run it again", json!({ "package": p.name, "step": step, "output": t.output })));
    }
    let shown = community::local::shown(store, index, root, &p.path, &r)?;
    if let Some(b) = &shown.blocked {
        return Err(coded_hint(Code::Denied, format!("{}: it lists a package nami does not install: {b}. Nothing was published", p.name), "Take it out of its packages"));
    }
    Ok((r, community::local::effects_said(&shown, style::err())))
}

fn warn(go: &Going, index: &Index, published: Option<&Published>, warnings: &mut Vec<String>) {
    if go.view.as_ref().and_then(View::license).is_none() {
        warnings.push(format!("github.com/{} has no licence that GitHub recognises. Without one, nobody else has the right to copy or change your package files. A LICENSE file at the top of the repo gives it one.", go.full));
    }
    for p in &go.packages {
        if index.get(&p.name).is_ok() {
            warnings.push(format!("nixpkgs has a package named {} too. `nami install {}` installs that one; yours installs by its address.", p.name, p.name));
        }
        let others: Vec<String> = published.iter().flat_map(|l| &l.list.recipes).filter(|r| r.listed() && r.name == p.name && !r.repo.eq_ignore_ascii_case(&go.full)).map(|r| r.repo.clone()).collect();
        if !others.is_empty() {
            let more = others.len().saturating_sub(3);
            warnings.push(format!("Another community package is named {} too: {}{}.", p.name, others.iter().take(3).cloned().collect::<Vec<_>>().join(", "), if more > 0 { format!(" and {more} more") } else { String::new() }));
        }
    }
}

/// The name and address its commits have, which are public with them.
fn author(store: &Store, go: &Going) -> Result<String> {
    let ident = match &go.co {
        Some(co) => co.git(&["var", "GIT_AUTHOR_IDENT"]),
        None => Git::get(store.root()).and_then(|g| {
            let o = g.cmd(None).args(["var", "GIT_AUTHOR_IDENT"]).output()?;
            ensure!(o.status.success(), "no name");
            Ok(String::from_utf8_lossy(&o.stdout).into_owned())
        }),
    };
    let ident = ident.map_err(|_| coded_hint(Code::Failed, "git needs your name and email for the commit. Nothing was published", "git config --global user.name \"Ada Lovelace\", and git config --global user.email ada@example.com"))?;
    Ok(ident.rfind('>').map_or(ident.trim(), |i| &ident[..=i]).to_string())
}

/// Everything that becomes public, and what the packages do.
fn preview(go: &Going, tested: &[(Recipe, String)], warnings: &[String], topic: bool, public: bool, me: &str, p: style::Paint) -> String {
    let what = match &go.view {
        None => " (a new public repo)",
        Some(_) if !public => " (private now)",
        _ => "",
    };
    let mut out = format!("{}\n", p.bold(&format!("Becomes public on github.com/{}{what}", go.full)));
    if let Some(n) = go.history {
        out += &format!("  the whole repo: {} on every branch, its issues and its pull requests\n", tell::count(n, "commit", "commits"));
    }
    let wide = go.files.keys().map(|f| f.chars().count()).max().unwrap_or(0);
    for (f, s) in go.files.iter().filter(|(_, s)| **s != State::Unchanged) {
        out += &format!("  {f:<wide$}  {}\n", match s { State::New => "new", State::Changed => "changed", State::Removed => "removed", State::Unchanged => "" });
    }
    let same = go.files.values().filter(|s| **s == State::Unchanged).count();
    if same > 0 {
        out += &format!("  {}\n", p.dim(&format!("{} there already", tell::count(same, "file is", "files are"))));
    }
    if go.view.is_none() {
        out += &format!("  {:<wide$}  new\n", "README.md");
    }
    for c in &go.ahead {
        out += &format!("  your commit {}\n", failed::clean_line(c));
    }
    out += &format!("  author   {me}\n");
    out += &format!("  licence  {}\n", go.view.as_ref().and_then(View::license).unwrap_or("none"));
    if topic {
        out += &format!("  topic    {}, by which nami's list finds the repo\n", read::TOPICS[0]);
    }
    for (r, effects) in tested {
        let how: Vec<&str> = r.tested.iter().map(|t| match t.as_str() { "parses" => "it reads", "builds" => "it builds", _ => "its checks pass" }).collect();
        out += &format!("{} {}\n{effects}", p.bold(&r.name), p.dim(&format!("{}· {}", if r.version.is_empty() { String::new() } else { format!("{} ", r.version) }, how.join(", "))));
    }
    for w in warnings {
        out += &p.line(&format!("warning: {w}"));
        out.push('\n');
    }
    out
}

/// The command as typed, for a person to run; `yes`: said yes to.
fn again(yes: bool) -> String {
    let args = std::env::args().skip(1).filter(|a| a != "--json" && a != "--yes" && a != "-y");
    let mut out: Vec<String> = std::iter::once("nami".to_string()).chain(args.map(|a| crate::fixes::shell_word(&a))).collect();
    out.extend(yes.then(|| "--yes".to_string()));
    out.join(" ")
}

fn approve(a: &Asked, names: &str, full: &str, value: &serde_json::Value) -> Result<()> {
    let question = format!("Publish {names} on github.com/{full}, for everyone?");
    // An agent's --yes isn't a person's: what's public can't be taken back.
    if let Some(agent) = crate::agents::agent() {
        return Err(errors::reasoned(
            Code::NeedsPerson,
            "agent_not_allowed",
            format!("{agent} may not do this without a person: publish {names} on github.com/{full}. Nothing was published"),
            format!("Show the person what becomes public (above), and ask them to run it themselves: {}", again(false)),
            json!({ "publish": value, "fix": { "description": "Ask the person to run it in their terminal", "ask": format!("nami is ready to publish {names} on github.com/{full}, for everyone. Will you run `{}`?", again(false)) } }),
        ));
    }
    if a.yes {
        return Ok(());
    }
    if a.json || !errors::may_ask() {
        return Err(errors::reasoned(
            Code::NeedsInput,
            "needs_approval",
            format!("{} Nobody to answer (no terminal, --json, or NAMI_NONINTERACTIVE is set). Nothing was published", question),
            format!("Read what becomes public above, then: {}", again(true)),
            json!({ "publish": value, "fix": { "description": format!("Publish {names}, after reading what becomes public (on stderr)"), "command": again(true) } }),
        ));
    }
    eprint!("{question} [y/N] ");
    std::io::stderr().flush()?;
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    ensure!(matches!(line.trim().to_lowercase().as_str(), "y" | "yes"), coded(Code::Denied, "nothing was published"));
    Ok(())
}

/// Commits, pushes, adds the topic, and last makes a private repo public. The commit, and whether
/// the repo was made for it.
fn push(store: &Store, go: &Going, tested: &[(Recipe, String)], topic: bool, public: bool) -> Result<(String, bool)> {
    let hub = Gh::logged_in_for("publishing a package")?;
    let made = go.view.is_none();
    let new;
    let co = match &go.co {
        Some(co) => co,
        None => {
            let (owner, repo) = go.full.split_once('/').context("which repo?")?;
            new = gh::make(&hub, &store.cache_dir(), owner, repo)?;
            &new
        }
    };
    let changed = go.files.values().any(|s| *s != State::Unchanged);
    let uncommitted = if go.copy { changed } else { !co.git(&[&["status", "--porcelain", "--untracked-files=all", "--"][..], &go.packages.iter().map(|p| p.path.as_str()).collect::<Vec<_>>()].concat())?.trim().is_empty() };
    let commit = (|| -> Result<String> {
        if uncommitted {
            let mut paths: Vec<&str> = go.packages.iter().map(|p| p.path.as_str()).collect();
            if go.copy {
                for p in &go.packages {
                    read::copy_into(&co.dir, p)?;
                }
                if !co.dir.join("README.md").exists() && co.empty() {
                    let (owner, repo) = go.full.split_once('/').context("which repo?")?;
                    std::fs::write(co.dir.join("README.md"), gh::readme(owner, repo))?;
                    paths.push("README.md");
                }
            }
            let what: Vec<String> = tested.iter().map(|(r, _)| format!("{} {}", r.name, r.version).trim().to_string()).collect();
            co.commit(&paths, &format!("Publish {}", tell::and_list(&what)), go.copy)?;
        }
        if uncommitted || !go.ahead.is_empty() {
            return co.push();
        }
        Ok(co.git(&["rev-parse", "HEAD"])?.trim().to_string())
    })()
    .map_err(|e| {
        if go.copy {
            // The checkout is nami's own: the next run clones it again.
            let _ = std::fs::remove_dir_all(&co.dir);
        }
        let so_far = if made { format!("github.com/{} was made, and has no package yet", go.full) } else { "Nothing was published".into() };
        e.context(format!("{so_far}. Run it again to go on"))
    })?;
    let after = |e: anyhow::Error, what: &str| e.context(format!("github.com/{} has the package, at commit {}, but {what}. Run it again to go on", go.full, short(&commit)));
    if topic {
        hub.add_topic(&go.full, read::TOPICS[0]).map_err(|e| after(e, &format!("not the topic {}, by which nami's list finds it", read::TOPICS[0])))?;
    }
    if !public {
        hub.make_public(&go.full).map_err(|e| after(e, "it is private still"))?;
    }
    Ok((commit, made))
}

fn short(commit: &str) -> &str {
    commit.get(..12).unwrap_or(commit)
}

fn page(repo: &str, name: &str) -> String {
    format!("{}/packages/community/{repo}/{name}", crate::site::PUBLIC)
}

/// The list's date for scripts, and when the next is due: null when its date doesn't tell.
fn list_json(p: Option<&Published>) -> serde_json::Value {
    let Some(p) = p else { return serde_json::Value::Null };
    let next = failed::next(&p.list.made, tell::now());
    json!({
        "made": p.list.made,
        "next": match next { Next::About(t) => Some(crate::image::oci::time(t)), _ => None },
        "late": matches!(next, Next::Late(_)),
    })
}

// ---- nami package status ----

/// Where one package stands.
#[derive(serde::Serialize)]
struct Status {
    package: String,
    repo: String,
    path: String,
    address: String,
    /// `listed`, `failed`, `blocked`, or `not-listed`.
    status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    version: Option<String>,
    /// The commit the list tested.
    #[serde(skip_serializing_if = "Option::is_none")]
    commit: Option<String>,
    /// The newest one on GitHub, when that could be read.
    #[serde(skip_serializing_if = "Option::is_none")]
    newest_commit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    page: Option<String>,
    /// What failed: `read`, `build` or `checks`.
    #[serde(skip_serializing_if = "Option::is_none")]
    step: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    output: Vec<String>,
    /// The next list may change it: there's something the last one didn't test.
    waiting: bool,
}

impl Status {
    /// `view`: the repo as GitHub has it, when that's known.
    fn of(repo: &str, path: &str, p: Option<&Published>, view: Option<&View>, newest: Option<&str>) -> Status {
        let r = p.and_then(|p| p.list.recipes.iter().find(|r| r.repo.eq_ignore_ascii_case(repo) && r.path == path));
        let repo = r.map_or(repo, |r| &r.repo).to_string();
        let name = path.rsplit('/').next().unwrap_or(path).to_string();
        let mut s = Status {
            address: format!("github:{repo}/{path}"),
            package: name.clone(),
            path: path.into(),
            status: "not-listed",
            version: None,
            commit: r.map(|r| r.commit.clone()),
            newest_commit: newest.map(String::from),
            page: None,
            step: None,
            reason: None,
            output: Vec::new(),
            waiting: false,
            repo,
        };
        s.waiting = s.newest_commit.is_some() && s.newest_commit != s.commit;
        // At its newest commit, when that's known: one blocked at others only may be listed again.
        if let Some(b) = p.and_then(|p| blocked(&p.list, &s.repo, path, newest.unwrap_or_default())) {
            s.status = "blocked";
            s.reason = Some(because(b));
            s.commit = newest.filter(|_| !b.commits.is_empty()).map(String::from);
            s.waiting = false;
            return s;
        }
        match r {
            Some(r) if r.status == community::UNTESTED => {
                s.commit = None;
                s.reason = Some(format!("The last run had no time or room to test commit {}", short(&r.commit)));
                s.waiting = true;
            }
            Some(r) if r.listed() => {
                s.status = "listed";
                s.version = Some(failed::clean_line(&r.version)).filter(|v| !v.is_empty());
                s.page = Some(page(&s.repo, &name));
            }
            Some(r) => {
                let why = r.reason.as_deref().unwrap_or_default();
                let f = p.and_then(|p| p.failures.as_ref()).and_then(|f| f.find(&r.repo, &r.path, &r.commit));
                s.status = "failed";
                s.step = Some(f.map_or(failed::step_of(why).to_string(), |f| failed::clean_line(&f.step)));
                s.reason = Some(failed::clean_line(failed::without_log(why)));
                s.output = f.map(|f| failed::clean(&f.output.join("\n"))).unwrap_or_default();
            }
            None => {
                let made = p.map(|p| p.list.made.as_str()).unwrap_or_default();
                let (why, waiting) = match view {
                    Some(v) if !v.public() => (Some(format!("github.com/{} is private, and the list takes only public repos", s.repo)), false),
                    Some(v) if v.is_archived => (Some(format!("github.com/{} is archived, and the list leaves archived repos out", s.repo)), false),
                    Some(v) if v.disk_usage > read::MAX_KB => (Some(format!("github.com/{} has {} MB, and the list takes repos up to {} MB", s.repo, v.disk_usage / 1000, read::MAX_KB / 1000)), false),
                    Some(v) if !v.has_topic(read::TOPICS) => (Some(format!("github.com/{} doesn't have the topic {}, by which the list finds it: `nami package publish` adds it", s.repo, read::TOPICS[0])), false),
                    // (Both are `YYYY-MM-DDTHH:MM:SSZ`, which sorts as text.)
                    Some(v) if v.pushed_at.as_deref().is_some_and(|t| !made.is_empty() && t < made) => (Some(format!("github.com/{} was last pushed to on {}, before this list was made: the topic was added after it, or the run couldn't read the repo", s.repo, failed::date_said(v.pushed_at.as_deref().unwrap_or_default()))), true),
                    Some(v) if v.pushed_at.is_some() => (Some(format!("github.com/{} was last pushed to on {}, after this list was made", s.repo, failed::date_said(v.pushed_at.as_deref().unwrap_or_default()))), true),
                    _ => (None, s.newest_commit.is_some()),
                };
                (s.reason, s.waiting) = (why, waiting);
            }
        }
        s
    }

    fn said(&self, p: Option<&Published>, paint: style::Paint) -> String {
        let made = p.map(|p| p.list.made.as_str()).unwrap_or_default();
        let next = || match p {
            Some(_) => failed::next_said(made, tell::now()),
            None => "nami's list can't be read now, so when the next one comes is not known.".into(),
        };
        let at = short(self.commit.as_deref().unwrap_or_default());
        let mut out = String::new();
        let mut line = |l: String| out += &format!("  {l}\n");
        let first = match self.status {
            "listed" => {
                line(self.page.clone().unwrap_or_default());
                format!("{}{}: listed, tested at commit {at}", self.package, self.version.as_deref().map(|v| format!(" {v}")).unwrap_or_default())
            }
            "failed" => {
                let step = self.step.as_deref().unwrap_or_default();
                if self.output.is_empty() {
                    line(self.reason.clone().unwrap_or_default());
                }
                self.output.iter().for_each(|l| line(format!("| {l}")));
                if !self.waiting {
                    line("It is tested again when the repo has a new commit.".into());
                }
                format!("{}: not listed. At commit {at}, {}", self.package, failed::step_said(step))
            }
            "blocked" => {
                line(format!("{}.", self.reason.as_deref().unwrap_or_default()));
                line(BLOCKED_HINT.to_string() + ".");
                format!("{}: blocked by the community list{}. It is not listed, and nami does not install it", self.package, if at.is_empty() { String::new() } else { format!(" at commit {at}") })
            }
            _ => {
                match &self.reason {
                    Some(r) => line(format!("{r}.")),
                    None => line(format!("The list has nothing from {} in github.com/{}.", self.path, self.repo)),
                }
                if self.waiting || self.reason.is_none() {
                    line(next());
                }
                format!("{}: not listed", self.package)
            }
        };
        if let Some(n) = self.newest_commit.as_deref().filter(|_| self.waiting && self.status != "not-listed") {
            line(format!("The newest commit, {}, is not tested yet. {}", short(n), next()));
        }
        paint.bold(&first) + "\n" + &out
    }
}

pub(crate) fn status(root: &Path, name: Option<&str>, json: bool) -> Result<()> {
    let store = Store::open_to_look(root)?;
    let git = Git::get(root)?;
    // gh, when it's here and logged in: without it, only the list is asked.
    let hub = Gh::logged_in().ok();
    let published = failed::published(&store).context("reading nami's list of community packages")?;
    let mut asked: Vec<(String, String)> = Vec::new();
    let by_name = |n: &str| -> Result<Vec<(String, String)>> {
        let login = hub.as_ref().and_then(|h| h.login().ok());
        let all: Vec<&Recipe> = published.list.recipes.iter().filter(|r| r.name == n).collect();
        let yours: Vec<&Recipe> = all.iter().filter(|r| login.as_deref().is_some_and(|l| r.repo.split('/').next().is_some_and(|o| o.eq_ignore_ascii_case(l)))).copied().collect();
        let path = format!("{}/{n}", crate::config::PACKAGES_DIR);
        Ok(match (yours.is_empty(), login) {
            (false, _) => yours,
            // Yours, not in the list: where publish puts it.
            (true, Some(l)) if hub.as_ref().is_some_and(|h| h.repo_exists(&format!("{l}/{}", gh::DEFAULT_REPO))) => return Ok(vec![(format!("{l}/{}", gh::DEFAULT_REPO), path)]),
            _ => all,
        }
        .iter()
        .map(|r| (r.repo.clone(), r.path.clone()))
        .collect())
    };
    if let Some(a) = name.filter(|n| n.starts_with("github:")) {
        ensure!(community::is_recipe_address(a), coded(Code::InvalidArgs, format!("{a}: a community package is written github:owner/repo/packages/<name>")));
        asked.extend(community::repo_and_path(a));
    } else {
        match place(&git, root, name) {
            Ok(p) => {
                for d in &p.dirs {
                    let n = d.file_name().unwrap_or_default().to_string_lossy().into_owned();
                    let rel = p.top.as_ref().and_then(|t| d.strip_prefix(t).ok()).map(|r| r.to_string_lossy().into_owned());
                    match (&p.github, rel) {
                        // (A private repo's package may be published as a copy.)
                        (Some((o, r)), Some(rel)) if hub.as_ref().and_then(|h| h.view(&format!("{o}/{r}")).ok().flatten()).is_none_or(|v| v.public()) => asked.push((format!("{o}/{r}"), rel)),
                        _ => asked.extend(by_name(&n)?),
                    }
                }
            }
            Err(e) => match name {
                Some(n) if errors::classify(&e).0 == Code::NotFound => asked.extend(by_name(n)?),
                _ => return Err(e),
            },
        }
    }
    if asked.is_empty() {
        let what = name.map_or("this package".to_string(), |n| n.to_string());
        return Err(coded_hint(Code::NotFound, format!("{what}: not in nami's list of community packages, made on {}, and not published from here", failed::date_said(&published.list.made)), "`nami package publish` publishes it. Name one in a repo as github:owner/repo/packages/<name>"));
    }
    let mut all = Vec::new();
    for (repo, path) in &asked {
        let view = match &hub {
            Some(h) => match h.view(repo) {
                Ok(Some(v)) => Some(v),
                Ok(None) => bail!(coded(Code::NotFound, format!("GitHub has no github.com/{repo} that your login can see"))),
                Err(e) => {
                    eprintln!("{}", style::err().dim(&format!("{e:#}")));
                    None
                }
            },
            None => None,
        };
        let newest = gh::newest_commit(&git, hub.as_ref(), repo);
        all.push(Status::of(repo, path, Some(&published), view.as_ref(), newest.as_deref()));
    }
    if json {
        println!("{}", json!({ "list": list_json(Some(&published)), "packages": all }));
    } else {
        for s in &all {
            print!("{}", s.said(Some(&published), style::out()));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::community::failed::{Failure, Failures};
    use crate::community::List;

    fn published(made: &str) -> Published {
        let r = |name: &str, reason: Option<&str>| Recipe { name: name.into(), version: "1.0".into(), repo: "ada/tools".into(), path: format!("packages/{name}"), commit: "a".repeat(40), status: if reason.is_some() { "failed" } else { "listed" }.into(), reason: reason.map(String::from), ..Default::default() };
        let list = List { format: 1, made: made.into(), blocked: Vec::new(), recipes: vec![r("good", None), r("bad", Some("doesn't build: build failed (exit status: 2); full log: /x/y.log"))] };
        let failures = Failures { format: 1, made: made.into(), failures: vec![Failure { repo: "ada/tools".into(), package: "bad".into(), path: "packages/bad".into(), commit: "a".repeat(40), step: "build".into(), output: vec!["no zlib.h\u{1b}[31m".into()] }] };
        Published { list, failures: Some(failures) }
    }

    fn say(p: &Published, path: &str, view: Option<&View>, newest: Option<&str>) -> String {
        Status::of("Ada/tools", path, Some(p), view, newest).said(Some(p), style::Paint(false))
    }

    #[test]
    fn blocked_and_not_tested_yet() {
        let mut p = published("2026-12-01T03:41:00Z");
        let (a, b) = ("a".repeat(40), "b".repeat(40));
        p.list.recipes[0].status = community::UNTESTED.into();
        let s = say(&p, "packages/good", None, Some(&a));
        assert!(s.starts_with("good: not listed\n  The last run had no time or room to test commit aaaaaaaaaaaa.\n  The list is made once a day"), "{s}");
        let block = |what: &str, commits: Vec<String>| vec![crate::blocked::Blocked { what: what.into(), commits, reason: "It reads ~/.ssh\u{1b}[31m.".into() }];
        for (what, said) in [("ada", "everything from github.com/ada"), ("ada/tools", "github.com/ada/tools"), ("ada/tools/packages/bad", "github:ada/tools/packages/bad")] {
            p.list.blocked = block(what, Vec::new());
            let s = say(&p, "packages/bad", None, Some(&a));
            assert!(s.starts_with("bad: blocked by the community list. It is not listed, and nami does not install it\n  It reads ~/.ssh.\n"), "{s}");
            assert_eq!(said_blocked(&p.list.blocked[0], "ada/tools", "packages/bad"), said);
        }
        // Only at a commit: a newer one isn't.
        p.list.blocked = block("ada/tools", vec![a.clone()]);
        assert!(say(&p, "packages/bad", None, Some(&a)).starts_with("bad: blocked by the community list at commit aaaaaaaaaaaa."));
        assert!(say(&p, "packages/bad", None, Some(&b)).contains("The newest commit, bbbbbbbbbbbb, is not tested yet"));
    }

    #[test]
    fn listed_failed_and_not_listed() {
        let mut p = published("2026-12-01T03:41:00Z");
        let (a, b) = ("a".repeat(40), "b".repeat(40));
        assert_eq!(say(&p, "packages/good", None, Some(&a)), "good 1.0: listed, tested at commit aaaaaaaaaaaa\n  https://namios.dev/packages/community/ada/tools/good\n");
        assert!(say(&p, "packages/good", None, Some(&b)).contains("The newest commit, bbbbbbbbbbbb, is not tested yet. The list is made once a day, last on 2026-12-01 03:41 UTC"));
        assert_eq!(say(&p, "packages/bad", None, Some(&a)), "bad: not listed. At commit aaaaaaaaaaaa, the build failed\n  | no zlib.h\n  It is tested again when the repo has a new commit.\n");
        // Before there was a file of failures: the list's own reason, without the runner's path.
        p.failures = None;
        assert!(say(&p, "packages/bad", None, None).contains("doesn't build: build failed (exit status: 2)\n"));
        let view = |topic: bool, pushed: &str| -> View { serde_json::from_value(json!({ "visibility": "PUBLIC", "repositoryTopics": if topic { json!([{ "name": "nami-packages" }]) } else { json!(null) }, "pushedAt": pushed })).unwrap() };
        assert!(say(&p, "packages/new", Some(&view(false, "2026-12-02T00:00:00Z")), None).contains("doesn't have the topic nami-packages"));
        assert!(say(&p, "packages/new", Some(&view(true, "2026-12-02T00:00:00Z")), None).contains("after this list was made"));
        assert!(say(&p, "packages/new", Some(&view(true, "2026-11-30T00:00:00Z")), None).contains("before this list was made"));
        assert!(say(&p, "packages/new", None, None).starts_with("new: not listed\n  The list has nothing from packages/new"));
    }
}
