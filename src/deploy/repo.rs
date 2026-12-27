//! The config repo, read as git has it: a commit's own files, never the working tree's, so what's
//! deployed is what's committed. (git keeps the secrets of etc/ files sealed; a checkout doesn't.)
//! With `--dirty`, the working tree as git would commit it, through its filters all the same.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;

use anyhow::{anyhow, bail, ensure, Context, Result};

use super::{clean, host_ok, link_ok, path_ok, wire};
use crate::errors::{coded_hint, reasoned, Code};
use crate::machine::Git;

/// A file in the commit.
#[derive(Debug, Clone, PartialEq)]
struct Blob {
    path: String,
    sha: String,
    size: u64,
    kind: Kind,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    File,
    Program,
    Link,
}

/// A temporary folder of this person's alone, removed when dropped.
pub struct Scratch(PathBuf);

impl Scratch {
    pub fn new(parent: &Path, name: &str) -> Result<Scratch> {
        use std::os::unix::fs::DirBuilderExt;
        for n in 0..100u32 {
            let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.subsec_nanos()).unwrap_or(0);
            let dir = parent.join(format!("{name}-{}-{:x}", std::process::id(), nanos.wrapping_add(n)));
            match std::fs::DirBuilder::new().mode(0o700).create(&dir) {
                Ok(()) => return Ok(Scratch(dir.canonicalize()?)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e).with_context(|| format!("making {}", dir.display())),
            }
        }
        bail!("couldn't make a folder in {}", parent.display())
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = crate::store::remove_tree(&self.0);
    }
}

/// What `Repo::open` does with changes that aren't committed.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Uncommitted {
    Refuse,
    /// `--dirty`: the working tree, as git would commit it.
    Take,
    /// The commit all the same.
    Ignore,
}

pub struct Repo {
    pub top: PathBuf,
    git: Git,
    /// Its `origin`, without a password, or its folder's name.
    pub address: String,
    pub commit: String,
    pub dirty: bool,
    /// The commit's files, but the people's, in a scratch folder.
    files: Scratch,
    /// Links that lead out of the repo: not written there.
    outside: Vec<String>,
    /// The folders at its top with a system.nami.
    pub servers: Vec<String>,
}

/// What a server is sent.
pub struct Sent {
    /// The NAR's hash.
    pub tree: String,
    /// The NAR, compressed.
    pub data: Vec<u8>,
}

/// One server's files: which there are, and the sets its files list.
pub struct Server {
    pub name: String,
    /// Paths in the repo, files and links.
    files: BTreeSet<String>,
    /// Pinned repos' files, by the name nami keeps them under.
    layers: BTreeMap<String, PathBuf>,
    /// The sets its files list, by name: `web` for shared/web.nami and shared/web/system.nami.
    pub sets: BTreeSet<String>,
    /// nami.lock's place in the repo, whether it's there or not.
    pub lock: String,
    /// nami.lock's text, as the repo's files alone decide it: remote sets that weren't pinned are.
    pub lock_text: Option<String>,
    /// A remote set was pinned now.
    pub pinned_now: bool,
}

fn run(git: &Git, dir: &Path, env: &[(&str, &Path)], args: &[&str], input: Option<&[u8]>) -> Result<Vec<u8>> {
    let mut c = git.cmd(Some(dir));
    c.args(args).envs(env.iter().copied()).env("GIT_TERMINAL_PROMPT", "0").stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() }).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = c.spawn().context("running git")?;
    let writer = input.map(|i| {
        let (mut stdin, i) = (child.stdin.take().expect("piped"), i.to_vec());
        std::thread::spawn(move || {
            let _ = stdin.write_all(&i);
        })
    });
    let out = child.wait_with_output().context("running git")?;
    if let Some(w) = writer {
        let _ = w.join();
    }
    ensure!(out.status.success(), "git {}: {}", args.iter().find(|a| !a.starts_with('-')).unwrap_or(&""), clean(String::from_utf8_lossy(&out.stderr).trim().lines().next().unwrap_or("it failed")));
    Ok(out.stdout)
}

fn text(git: &Git, dir: &Path, args: &[&str]) -> Result<String> {
    Ok(String::from_utf8_lossy(&run(git, dir, &[], args, None)?).trim().to_string())
}

/// A repo's address without the name and password some have in them.
fn without_password(url: &str) -> String {
    let url = clean(url);
    match url.split_once("://") {
        Some((scheme, rest)) if scheme.starts_with("http") => {
            let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
            let host = host.rsplit('@').next().unwrap_or(host);
            format!("{scheme}://{host}/{path}")
        }
        _ => url,
    }
}

/// `git ls-tree -r -l -z`'s lines.
fn parse_tree(data: &[u8]) -> Result<Vec<Blob>> {
    let mut out = Vec::new();
    for line in data.split(|b| *b == 0).filter(|l| !l.is_empty()) {
        let line = std::str::from_utf8(line).map_err(|_| anyhow!("a file in the repo has a name that isn't UTF-8: {}", clean(&String::from_utf8_lossy(line))))?;
        let (meta, path) = line.split_once('\t').context("git ls-tree said something else")?;
        let mut m = meta.split_whitespace();
        let (mode, kind, sha, size) = (m.next().unwrap_or_default(), m.next().unwrap_or_default(), m.next().unwrap_or_default(), m.next().unwrap_or_default());
        if kind != "blob" {
            continue; // a submodule: another repo's
        }
        ensure!(path_ok(path), "the repo has a file named {:?}, which nami deploy doesn't send", clean(path));
        let kind = match mode {
            "120000" => Kind::Link,
            "100755" => Kind::Program,
            _ => Kind::File,
        };
        out.push(Blob { path: path.to_string(), sha: sha.to_string(), size: size.parse().unwrap_or(0), kind });
    }
    Ok(out)
}

/// The people's part of a repo: their dotfiles, and each computer's folders of its people.
fn is_peoples(path: &str, people: &BTreeSet<String>) -> bool {
    let mut parts = path.split('/');
    let (first, second) = (parts.next().unwrap_or_default(), parts.next().unwrap_or_default());
    let more = parts.next().is_some();
    (first == crate::config::SHARED_DIR && second == crate::dotfiles::HOME && more) || (more && people.contains(&format!("{first}/{second}")))
}

/// Writes the blobs into `into`: files first, so nothing is written through a link.
fn write_out(git: &Git, top: &Path, env: &[(&str, &Path)], blobs: &[Blob], into: &Path) -> Result<Vec<String>> {
    let total: u64 = blobs.iter().map(|b| b.size).sum();
    ensure!(total <= wire::MAX_TREE, "the repo's files are {}: nami deploy reads at most {}", crate::tell::size(total), crate::tell::size(wire::MAX_TREE));
    let ask: String = blobs.iter().map(|b| format!("{}\n", b.sha)).collect();
    let data = run(git, top, env, &["cat-file", "--batch"], Some(ask.as_bytes()))?;
    let mut at = 0;
    let mut links = Vec::new();
    for b in blobs {
        let end = data[at..].iter().position(|c| *c == b'\n').context("git cat-file stopped early")? + at;
        let head = String::from_utf8_lossy(&data[at..end]).into_owned();
        let len: usize = head.strip_prefix(&format!("{} blob ", b.sha)).and_then(|l| l.parse().ok()).ok_or_else(|| anyhow!("git has no {} ({})", clean(&b.path), clean(&head)))?;
        let body = data.get(end + 1..end + 1 + len).context("git cat-file stopped early")?;
        at = end + 1 + len + 1;
        if b.kind == Kind::Link {
            let to = std::str::from_utf8(body).ok().filter(|t| link_ok(&b.path, t));
            links.push((b.path.clone(), to.map(String::from)));
            continue;
        }
        let dest = into.join(&b.path);
        std::fs::create_dir_all(dest.parent().unwrap_or(into))?;
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).custom_flags(libc::O_NOFOLLOW).open(&dest).with_context(|| format!("writing {}", b.path))?;
        f.write_all(body)?;
        f.set_permissions(std::fs::Permissions::from_mode(if b.kind == Kind::Program { 0o700 } else { 0o600 }))?;
    }
    let mut outside = Vec::new();
    for (path, to) in links {
        let Some(to) = to else {
            outside.push(path);
            continue;
        };
        let dest = into.join(&path);
        std::fs::create_dir_all(dest.parent().unwrap_or(into))?;
        std::os::unix::fs::symlink(to, &dest).with_context(|| format!("writing {path}"))?;
    }
    Ok(outside)
}

/// The config repo `dir` is in, else the one in ~/.config/nami.
fn find_top(git: &Git, dir: &Path) -> Result<PathBuf> {
    let top = |d: &Path| text(git, d, &["rev-parse", "--show-toplevel"]).ok().filter(|t| !t.is_empty()).map(PathBuf::from);
    let has_servers = |t: &Path| std::fs::read_dir(t).into_iter().flatten().flatten().any(|e| e.file_name() != crate::config::SHARED_DIR && crate::oldnames::is_file(&e.path().join(crate::config::SYSTEM_FILE)));
    let own = crate::config::user_file().parent().map(Path::to_path_buf);
    let here = top(dir);
    if let Some(t) = here.iter().cloned().chain(own.filter(|d| d.is_dir()).and_then(|d| top(&d))).find(|t| has_servers(t)) {
        return Ok(t);
    }
    Err(coded_hint(
        Code::NotFound,
        match here {
            Some(t) => format!("{} has no server: a folder named after it, with its system.nami", t.display()),
            None => "this isn't a git repository, and ~/.config/nami has none with a server in it".to_string(),
        },
        "Run nami deploy in your config repo. https://namios.dev/docs/nami/deploy says how one is laid out.",
    ))
}

impl Repo {
    pub fn open(root: &Path, dir: &Path, uncommitted: Uncommitted) -> Result<Repo> {
        let git = Git::get(root)?;
        let top = find_top(&git, dir)?;
        let commit = text(&git, &top, &["rev-parse", "--verify", "HEAD^{commit}"]).map_err(|_| anyhow!("{} has no commit yet: commit its files first", top.display()))?;
        let changed = run(&git, &top, &[], &["status", "--porcelain", "-z", "--untracked-files=all", "--no-renames"], None)?;
        let changed: Vec<String> = changed.split(|b| *b == 0).filter(|l| l.len() > 3).map(|l| clean(&String::from_utf8_lossy(&l[3..]))).collect();
        if !changed.is_empty() && uncommitted == Uncommitted::Refuse {
            let shown = changed.iter().take(5).cloned().collect::<Vec<_>>().join(", ");
            let more = if changed.len() > 5 { format!(" and {} more", changed.len() - 5) } else { String::new() };
            return Err(reasoned(
                Code::Conflict,
                "uncommitted",
                format!("{} has changes that aren't committed: {shown}{more}; nothing was changed", top.display()),
                "Commit them, then deploy again. `--dirty` deploys the files as they are, and the servers' history says so.",
                serde_json::json!({ "files": changed }),
            ));
        }
        let address = text(&git, &top, &["config", "--get", "remote.origin.url"]).ok().filter(|u| !u.is_empty()).map(|u| without_password(&u)).unwrap_or_else(|| top.file_name().map(|n| clean(&n.to_string_lossy())).unwrap_or_default());
        let files = Scratch::new(&std::env::temp_dir(), "nami-deploy")?;
        let mut repo = Repo { git, address, commit, dirty: !changed.is_empty() && uncommitted == Uncommitted::Take, files, outside: Vec::new(), servers: Vec::new(), top };
        repo.read()?;
        Ok(repo)
    }

    /// The files again, as they are now: after nami.lock was written, with `--dirty`.
    pub fn read_again(&mut self) -> Result<()> {
        self.files = Scratch::new(&std::env::temp_dir(), "nami-deploy")?;
        self.dirty = true;
        self.read()
    }

    fn read(&mut self) -> Result<()> {
        let extra = Scratch::new(&std::env::temp_dir(), "nami-deploy-git")?;
        let (index, objects, theirs);
        let mut env: Vec<(&str, &Path)> = Vec::new();
        let tree = if self.dirty {
            // An index and objects of our own: the repo's stay as they are.
            (index, objects) = (extra.path().join("index"), extra.path().join("objects"));
            std::fs::create_dir(&objects)?;
            theirs = self.top.join(text(&self.git, &self.top, &["rev-parse", "--git-path", "objects"])?);
            let real = self.top.join(text(&self.git, &self.top, &["rev-parse", "--git-path", "index"])?);
            if real.is_file() {
                std::fs::copy(&real, &index)?;
            }
            env.extend([("GIT_INDEX_FILE", index.as_path()), ("GIT_OBJECT_DIRECTORY", objects.as_path()), ("GIT_ALTERNATE_OBJECT_DIRECTORIES", theirs.as_path())]);
            run(&self.git, &self.top, &env, &["add", "--all"], None)?;
            String::from_utf8_lossy(&run(&self.git, &self.top, &env, &["write-tree"], None)?).trim().to_string()
        } else {
            self.commit.clone()
        };
        let mut blobs = parse_tree(&run(&self.git, &self.top, &env, &["ls-tree", "-r", "-l", "-z", "--full-tree", &tree], None)?)?;
        // <computer>/<login>/ with a user.nami is a person's.
        let named = |b: &Blob, name: &str| b.path.rsplit('/').next().is_some_and(|n| crate::oldnames::is_named(n, name));
        let people: BTreeSet<String> = blobs.iter().filter(|b| b.path.split('/').count() == 3 && named(b, crate::config::USER_FILE)).filter_map(|b| b.path.rsplit_once('/').map(|(d, _)| d.to_string())).collect();
        blobs.retain(|b| !is_peoples(&b.path, &people));
        self.outside = write_out(&self.git, &self.top, &env, &blobs, self.files.path())?;
        let mut servers: Vec<String> = blobs.iter().filter(|b| b.path.split('/').count() == 2 && named(b, crate::config::SYSTEM_FILE)).filter_map(|b| b.path.split_once('/').map(|(d, _)| d.to_string())).filter(|d| d != crate::config::SHARED_DIR && !d.starts_with('.')).collect();
        servers.sort();
        servers.dedup();
        self.servers = servers;
        Ok(())
    }

    /// Text that names the scratch folder, with the repo's own paths in it instead.
    pub fn said(&self, t: &str) -> String {
        t.replace(&format!("{}/", self.files.path().display()), "").replace(&self.files.path().display().to_string(), &self.address)
    }

    fn problem(&self, e: anyhow::Error) -> anyhow::Error {
        coded_hint(Code::InvalidFile, self.said(&format!("{e:#}")), "`nami check <folder>` checks a server's files.")
    }

    /// One server's files, read here as nami reads them there. `update`: remote sets move to their newest commits.
    pub fn server(&self, name: &str, update: bool) -> Result<Server> {
        ensure!(host_ok(name), "{:?} can't be a server: its folder's name is its ssh host, of letters, digits, `.`, `-` and `_`", clean(name));
        let top = self.files.path();
        self.no_link_out(Path::new(name))?;
        let file = crate::oldnames::find_in(&top.join(name), crate::config::SYSTEM_FILE);
        let raw = std::fs::read_to_string(&file).with_context(|| self.said(&file.display().to_string()))?;
        let errors: Vec<String> = crate::config::check_tier(&raw, &top.join(name), None, crate::config::Tier::System)
            .into_iter()
            .filter(|d| d.severity == crate::config::Severity::Error)
            .map(|d| format!("{}:{}: {}{}", self.said(&file.display().to_string()), d.line, self.said(&d.message), d.hint.map(|h| format!(" ({h})")).unwrap_or_default()))
            .collect();
        if !errors.is_empty() {
            return Err(coded_hint(Code::InvalidFile, errors.join("\n"), format!("`nami check {name}/{}` lists them.", crate::config::SYSTEM_FILE)));
        }
        let lock_file = crate::lock::path_for(&file);
        let before = std::fs::read_to_string(&lock_file).ok();
        // As the server reads it, not this computer: by its name, and on either processor, which isn't
        // known yet. (An `on arm` block may list a set of its own.)
        let (mut used, mut sources, mut folders) = (Vec::new(), Vec::new(), Vec::new());
        for processor in ["x86", "arm"] {
            let server = crate::lang::Facts { system: "linux", processor, host: Some(name.to_string()) };
            crate::layers::set_mode(if update { crate::layers::Mode::Update } else { crate::layers::Mode::Pin });
            let (loaded, theirs) = crate::config::as_if_on(&server, || crate::flat::recorded(|| crate::config::load_with_layers(&raw, &file.display().to_string(), &top.join(name))));
            crate::layers::set_mode(crate::layers::Mode::Pin);
            used.extend(loaded.map_err(|e| self.problem(e))?.1);
            sources.extend(theirs);
            folders.extend(crate::config::as_if_on(&server, || crate::config::used(&file)).map_err(|e| self.problem(e))?.folders);
        }
        let layers: BTreeMap<String, PathBuf> = used.iter().filter_map(|u| Some((u.root.file_name()?.to_string_lossy().into_owned(), u.root.clone()))).collect();
        let mut wanted: BTreeSet<PathBuf> = BTreeSet::new();
        let mut sets = BTreeSet::new();
        let inside = |p: &Path, what: &str| -> Result<PathBuf> {
            p.strip_prefix(top).map(Path::to_path_buf).map_err(|_| coded_hint(Code::InvalidFile, format!("{name}: {what} is outside of the repo, so it isn't sent"), "Move it into the repo, or pin its own repo: `from`/`packages` with github:owner/repo/file.nami."))
        };
        for f in &folders {
            if layers.values().any(|r| r.canonicalize().is_ok_and(|r| f.starts_with(r))) {
                continue;
            }
            wanted.insert(inside(f, &f.display().to_string())?);
        }
        for s in sources.iter().filter(|s| s.name.starts_with('/')) {
            let at = Path::new(&s.name);
            let Ok(rel) = at.strip_prefix(top) else { continue };
            if rel.starts_with(name) {
                // (Its own file.)
            } else if at.file_name().is_some_and(|n| crate::oldnames::is_named(n, crate::config::SYSTEM_FILE)) {
                sets.extend(rel.parent().and_then(Path::file_name).map(|n| n.to_string_lossy().into_owned()));
            } else {
                sets.extend(rel.file_name().and_then(|n| n.to_str()).and_then(crate::oldnames::strip_extension).map(String::from));
            }
            // What its `files` copy from: a path relative to the file, which may be in no folder above.
            for src in s.own.get("files").and_then(serde_yaml::Value::as_mapping).into_iter().flatten().filter_map(|(_, v)| v.get("source")?.as_str()) {
                let from = at.parent().unwrap_or(top).join(src);
                let real = from.canonicalize().map_err(|_| coded_hint(Code::InvalidFile, format!("{}: source {src:?} isn't in the repo", rel.display()), "A link that leads out of the repo isn't sent."))?;
                wanted.insert(inside(&real, src)?);
            }
        }
        sets.remove(crate::config::SHARED_DIR);
        sets.remove("package");
        let mut files = BTreeSet::new();
        for w in &wanted {
            self.no_link_out(w)?;
            list(top, w, &mut files)?;
        }
        let lock = self.said(&lock_file.display().to_string());
        let lock_text = std::fs::read_to_string(&lock_file).ok();
        files.remove(&lock);
        Ok(Server { name: name.to_string(), files, layers, sets, lock, pinned_now: lock_text != before, lock_text })
    }

    fn no_link_out(&self, folder: &Path) -> Result<()> {
        match self.outside.iter().find(|l| Path::new(l).starts_with(folder)) {
            Some(l) => Err(coded_hint(Code::InvalidFile, format!("{l} is a link that leads out of the repo, so it isn't sent"), "Put the file itself in the repo.")),
            None => Ok(()),
        }
    }

    /// The NAR a server is sent: `repo/` with its files, and `layers/`. `locks`: nami.lock files
    /// as they're to be there.
    pub fn send(&self, server: &Server, locks: &BTreeMap<String, String>) -> Result<Sent> {
        let dir = Scratch::new(&std::env::temp_dir(), "nami-deploy-send")?;
        let top = dir.path().join("tree");
        std::fs::create_dir_all(top.join("repo"))?;
        std::fs::create_dir_all(top.join("layers"))?;
        for rel in &server.files {
            let (from, to) = (self.files.path().join(rel), top.join("repo").join(rel));
            std::fs::create_dir_all(to.parent().unwrap_or(&top))?;
            copy_one(&from, &to)?;
        }
        let own = server.lock_text.as_ref().map(|t| (server.lock.clone(), t.clone()));
        for (rel, text) in own.iter().map(|(a, b)| (a, b)).chain(locks) {
            ensure!(path_ok(rel), "{rel:?} isn't a path in the repo");
            let to = top.join("repo").join(rel);
            let _ = std::fs::remove_file(&to);
            std::fs::create_dir_all(to.parent().unwrap_or(&top))?;
            std::fs::write(&to, text)?;
        }
        for (name, root) in &server.layers {
            let mut files = BTreeSet::new();
            list(root, Path::new(""), &mut files)?;
            for rel in files {
                let to = top.join("layers").join(name).join(&rel);
                std::fs::create_dir_all(to.parent().unwrap_or(&top))?;
                copy_one(&root.join(&rel), &to)?;
            }
        }
        let mut nar = Vec::new();
        crate::nar::dump(&top, &mut nar)?;
        ensure!(nar.len() as u64 <= wire::MAX_TREE, "{}'s files are {}: nami deploy sends at most {}", server.name, crate::tell::size(nar.len() as u64), crate::tell::size(wire::MAX_TREE));
        Ok(Sent { tree: tree_id(&nar), data: zstd::encode_all(&nar[..], 6)? })
    }

    /// Where a nami.lock a server completed goes: its own, or that of a package folder it was sent.
    pub fn lock_place(&self, server: &Server, rel: &str) -> Result<PathBuf> {
        let folder = rel.rsplit_once('/').map(|(d, _)| d).unwrap_or_default();
        let known = rel == server.lock || server.files.iter().any(|f| f.rsplit_once('/').is_some_and(|(d, n)| d == folder && crate::oldnames::is_named(n, crate::build::RECIPE_FILE)));
        ensure!(path_ok(rel) && known && rel.ends_with("/nami.lock"), "{} answered with a lock for {:?}, which it wasn't sent", server.name, clean(rel));
        let place = self.top.join(rel);
        let real = place.parent().and_then(|p| p.canonicalize().ok()).context("its folder isn't in the working tree")?;
        ensure!(real.starts_with(self.top.canonicalize()?), "{rel} is outside of the repo");
        Ok(place)
    }

    /// How many commits `commit` is behind this one; None when it isn't one of its.
    pub fn behind(&self, commit: &str) -> Option<usize> {
        if commit.len() != 40 || !commit.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        run(&self.git, &self.top, &[], &["merge-base", "--is-ancestor", commit, &self.commit], None).ok()?;
        text(&self.git, &self.top, &["rev-list", "--count", &format!("{commit}..{}", self.commit)]).ok()?.parse().ok()
    }
}

pub fn tree_id(nar: &[u8]) -> String {
    crate::catalog::sha256_hex(nar)
}

/// A file or a link, as it is.
fn copy_one(from: &Path, to: &Path) -> Result<()> {
    if from.symlink_metadata()?.is_symlink() {
        std::os::unix::fs::symlink(std::fs::read_link(from)?, to)?;
    } else {
        std::fs::copy(from, to)?;
    }
    Ok(())
}

/// The files and links in `top`/`rel`, by their path in `top`. A link that leads out of `top` is refused.
fn list(top: &Path, rel: &Path, out: &mut BTreeSet<String>) -> Result<()> {
    let at = top.join(rel);
    let meta = at.symlink_metadata().with_context(|| format!("{}: not in the repo", rel.display()))?;
    let name = rel.to_str().map(String::from).ok_or_else(|| anyhow!("{}: a name that isn't UTF-8", rel.display()))?;
    if meta.is_dir() {
        let mut names: Vec<_> = std::fs::read_dir(&at)?.flatten().map(|e| e.file_name()).collect();
        names.sort();
        for n in names.into_iter().filter(|n| n != ".git") {
            list(top, &rel.join(n), out)?;
        }
        return Ok(());
    }
    ensure!(path_ok(&name), "{:?} isn't a name nami deploy sends", clean(&name));
    if meta.is_symlink() {
        let to = std::fs::read_link(&at)?;
        ensure!(to.to_str().is_some_and(|t| link_ok(&name, t)), "{name} is a link that leads out of the repo, so it isn't sent");
    } else {
        ensure!(meta.is_file(), "{name} isn't a file");
    }
    out.insert(name);
    Ok(())
}

/// The servers `targets` name, in their order: a folder's name, or a shared set's, for each
/// server whose files list it. None named: all of them but this computer.
pub fn choose(all: &[Server], targets: &[String], here: Option<&str>) -> Result<Vec<String>> {
    if targets.is_empty() {
        let mut out: Vec<String> = all.iter().map(|s| s.name.clone()).collect();
        if let Some(h) = here.filter(|h| out.iter().any(|n| n == h)) {
            crate::say!("{h} is this computer: `nami apply --system` applies its file, so it's left out here");
            out.retain(|n| n != h);
        }
        return Ok(out);
    }
    let mut out: Vec<String> = Vec::new();
    for t in targets {
        if all.iter().any(|s| s.name == *t) {
            let also = all.iter().filter(|s| s.sets.contains(t)).count();
            if also > 0 {
                crate::say!("{t} is a server, and also a set {} list: the server alone is meant", crate::tell::count(also, "server's files", "servers' files"));
            }
            out.push(t.clone());
            continue;
        }
        let of_set: Vec<String> = all.iter().filter(|s| s.sets.contains(t)).map(|s| s.name.clone()).collect();
        if of_set.is_empty() {
            let servers: Vec<String> = all.iter().map(|s| s.name.clone()).collect();
            let sets: BTreeSet<String> = all.iter().flat_map(|s| s.sets.iter().cloned()).collect();
            let sets = if sets.is_empty() { String::new() } else { format!("; the sets they list: {}", sets.into_iter().collect::<Vec<_>>().join(", ")) };
            return Err(coded_hint(Code::NotFound, format!("{} is no server in the repo, nor a set one lists; nothing was changed", clean(t)), format!("The servers: {}{sets}.", if servers.is_empty() { "none".into() } else { servers.join(", ") })));
        }
        out.extend(of_set);
    }
    let mut seen = BTreeSet::new();
    out.retain(|n| seen.insert(n.clone()));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(dir: &Path, args: &[&str]) -> String {
        let o = std::process::Command::new("git").arg("-C").arg(dir).args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false", "-c", "init.defaultBranch=main", "-c", "protocol.file.allow=always"]).args(args).output().unwrap();
        assert!(o.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8_lossy(&o.stdout).trim().to_string()
    }

    /// Three servers: web1 and web2 list shared/web.nami, db1 a set in a folder.
    fn a_repo(name: &str) -> (Scratch, PathBuf) {
        let s = Scratch::new(&std::env::temp_dir(), &format!("nami-deploy-test-{name}")).unwrap();
        let d = s.path().join("nami-config");
        let put = |rel: &str, t: &str| {
            let f = d.join(rel);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, t).unwrap();
        };
        put("shared/system.nami", "from nixpkgs import htop\n\nsystem {\n\tpackages {\n\t\thtop\n\t}\n}\n");
        put("shared/web.nami", "from nixpkgs import caddy\n\nsetup web {\n\tpackages {\n\t\t./system.nami\n\t\tcaddy\n\t}\n\tfiles {\n\t\t/etc/web/logo.txt {\n\t\t\tsource \"../assets/logo.txt\"\n\t\t}\n\t}\n}\n");
        put("shared/db/system.nami", "system {\n\tpackages {\n\t\t../system.nami\n\t}\n}\n");
        put("shared/home/.gitconfig", "[user]\n");
        put("assets/logo.txt", "logo\n");
        put("unused/other.txt", "x\n");
        for (n, set) in [("web1", "../shared/web.nami"), ("web2", "../shared/web.nami"), ("db1", "../shared/db/system.nami")] {
            put(&format!("{n}/system.nami"), &format!("system {n} {{\n\tpackages {{\n\t\t{set}\n\t}}\n}}\n"));
        }
        put("web1/ada/user.nami", "user ada {\n}\n");
        put("web1/ada/home/.netrc", "secret\n");
        put("web1/etc/motd", "hello\n");
        git(&d, &["init", "-q"]);
        git(&d, &["remote", "add", "origin", "https://ada:token@git.example.org/ada/nami-config.git"]);
        git(&d, &["add", "-A"]);
        git(&d, &["commit", "-qm", "servers"]);
        (s, d)
    }

    fn all(r: &Repo) -> Vec<Server> {
        r.servers.iter().map(|n| r.server(n, false).unwrap()).collect()
    }

    #[test]
    fn a_server_is_sent_what_its_files_need() {
        let (_s, d) = a_repo("files");
        let r = Repo::open(Path::new("/"), &d.join("web1"), Uncommitted::Refuse).unwrap();
        assert_eq!(r.servers, ["db1", "web1", "web2"]);
        assert_eq!(r.address, "https://git.example.org/ada/nami-config.git", "no password in the servers' history");
        assert!(!r.dirty && r.commit.len() == 40);
        let web1 = r.server("web1", false).unwrap();
        let files: Vec<&str> = web1.files.iter().map(String::as_str).collect();
        assert!(files.contains(&"web1/system.nami") && files.contains(&"web1/etc/motd") && files.contains(&"shared/web.nami") && files.contains(&"assets/logo.txt"), "{files:?}");
        assert!(!files.iter().any(|f| f.contains("ada") || f.contains("home") || f.starts_with("web2") || f.starts_with("unused")), "{files:?}");
        assert_eq!(web1.lock, "web1/nami.lock");
        // The same files have the same name, and a lock is part of them.
        let (a, b) = (r.send(&web1, &BTreeMap::new()).unwrap(), r.send(&web1, &BTreeMap::new()).unwrap());
        assert_eq!(a.tree, b.tree);
        let locked = BTreeMap::from([("web1/nami.lock".to_string(), "{}".to_string())]);
        assert_ne!(r.send(&web1, &locked).unwrap().tree, a.tree);
        assert!(r.lock_place(&web1, "web1/nami.lock").is_ok());
        for bad in ["web2/nami.lock", "../nami.lock", "/etc/nami.lock", "web1/system.nami", "web1/etc/nami.lock", ".git/nami.lock"] {
            assert!(r.lock_place(&web1, bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_set_names_the_servers_that_list_it() {
        let (_s, d) = a_repo("sets");
        let r = Repo::open(Path::new("/"), &d, Uncommitted::Refuse).unwrap();
        let all = all(&r);
        let pick = |t: &[&str], here: Option<&str>| choose(&all, &t.iter().map(|s| s.to_string()).collect::<Vec<_>>(), here).map_err(|e| format!("{e:#}"));
        assert_eq!(pick(&["web"], None).unwrap(), ["web1", "web2"]);
        assert_eq!(pick(&["db"], None).unwrap(), ["db1"]);
        assert_eq!(pick(&["web2", "web"], None).unwrap(), ["web2", "web1"], "in the order given, each once");
        assert_eq!(pick(&[], None).unwrap(), ["db1", "web1", "web2"]);
        assert_eq!(pick(&[], Some("web2")).unwrap(), ["db1", "web1"], "not the computer it runs on");
        assert!(pick(&["wbe"], None).unwrap_err().contains("wbe is no server"));
    }

    /// What an `on` block for ARM, or for the server by its name, lists is sent, wherever this runs.
    #[test]
    fn what_other_kinds_of_servers_need_is_sent() {
        let (_s, d) = a_repo("on");
        std::fs::create_dir_all(d.join("only")).unwrap();
        for f in ["arm", "x86", "host", "other", "mac"] {
            std::fs::write(d.join(format!("only/{f}.txt")), "x\n").unwrap();
        }
        let block = |on: &str, f: &str| format!("\ton {on} {{\n\t\tfiles {{\n\t\t\t/etc/{f} {{\n\t\t\t\tsource \"../only/{f}.txt\"\n\t\t\t}}\n\t\t}}\n\t}}\n");
        std::fs::write(d.join("web1/system.nami"), format!("system web1 {{\n{}{}{}{}{}}}\n", block("arm", "arm"), block("x86", "x86"), block("host web1", "host"), block("host web2", "other"), block("macos", "mac"))).unwrap();
        git(&d, &["add", "-A"]);
        git(&d, &["commit", "-qm", "on"]);
        let r = Repo::open(Path::new("/"), &d, Uncommitted::Refuse).unwrap();
        let sent: Vec<String> = r.server("web1", false).unwrap().files.into_iter().filter(|f| f.starts_with("only/")).collect();
        assert_eq!(sent, ["only/arm.txt", "only/host.txt", "only/x86.txt"]);
    }

    #[test]
    fn what_isnt_committed_is_refused_or_said() {
        let (_s, d) = a_repo("dirty");
        std::fs::write(d.join("web1/etc/motd"), "changed\n").unwrap();
        std::fs::write(d.join("new.txt"), "x").unwrap();
        let e = Repo::open(Path::new("/"), &d, Uncommitted::Refuse).err().unwrap();
        let v = crate::errors::json_of(&e);
        assert_eq!((v["error"]["code"].as_str(), v["error"]["reason"].as_str()), (Some("conflict"), Some("uncommitted")));
        assert_eq!(v["error"]["files"], serde_json::json!(["web1/etc/motd", "new.txt"]));
        let status = git(&d, &["status", "--porcelain"]);
        let r = Repo::open(Path::new("/"), &d, Uncommitted::Take).unwrap();
        assert!(r.dirty);
        assert_eq!(std::fs::read_to_string(r.files.path().join("web1/etc/motd")).unwrap(), "changed\n");
        assert_eq!(git(&d, &["status", "--porcelain"]), status, "the repo's own index is as it was");
    }

    /// A repo from someone else can't have files of this computer sent to a server.
    #[test]
    fn nothing_outside_the_repo_is_sent() {
        let (s, d) = a_repo("outside");
        std::fs::create_dir_all(s.path().join("private")).unwrap();
        std::fs::write(s.path().join("private/system.nami"), "system {\n}\n").unwrap();
        std::fs::write(s.path().join("private/id_ed25519"), "key\n").unwrap();
        let private = s.path().join("private");
        let commit = |what: &str| {
            git(&d, &["add", "-A"]);
            git(&d, &["commit", "-qm", what]);
            let r = Repo::open(Path::new("/"), &d, Uncommitted::Refuse).unwrap();
            format!("{:#}", r.server("web1", false).and_then(|w| r.send(&w, &BTreeMap::new()).map(|_| ())).unwrap_err())
        };
        // A set by a path that leads out.
        std::fs::write(d.join("web1/system.nami"), format!("system web1 {{\n\tpackages {{\n\t\t{}/system.nami\n\t}}\n}}\n", private.display())).unwrap();
        let e = commit("a set outside");
        assert!(e.contains("outside of the repo"), "{e}");
        // A link that leads out, in a folder that's sent.
        std::fs::write(d.join("web1/system.nami"), "system web1 {\n\tfiles {\n\t\t/etc/x {\n\t\t\tsource \"./key\"\n\t\t}\n\t}\n}\n").unwrap();
        std::os::unix::fs::symlink(private.join("id_ed25519"), d.join("web1/key")).unwrap();
        let e = commit("a link outside");
        assert!(e.contains("web1/key is a link that leads out of the repo"), "{e}");
    }

    #[test]
    fn git_trees_with_paths_that_lead_out_are_refused() {
        let line = |mode: &str, path: &str| format!("{mode} blob {} 3\t{path}\0", "a".repeat(40)).into_bytes();
        assert_eq!(parse_tree(&line("100755", "web1/x")).unwrap()[0].kind, Kind::Program);
        for bad in ["../../.ssh/authorized_keys", "a/../../b", ".git/hooks/pre-commit", "a\u{1b}[2J"] {
            assert!(parse_tree(&line("100644", bad)).is_err(), "{bad}");
        }
        assert!(parse_tree(format!("160000 commit {} -\tsub\0", "a".repeat(40)).as_bytes()).unwrap().is_empty(), "a submodule isn't sent");
    }

    #[test]
    fn a_password_in_the_address_isnt_kept() {
        assert_eq!(without_password("https://ada:tok@h.example/a/b.git"), "https://h.example/a/b.git");
        assert_eq!(without_password("https://h.example/a/b.git"), "https://h.example/a/b.git");
        assert_eq!(without_password("git@github.com:ada/b.git"), "git@github.com:ada/b.git");
    }
}
