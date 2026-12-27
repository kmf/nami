//! Building on a Mac: a person's own packages (package.nami, `extends`), language registries'
//! tools, and the catalog's packages cache.nixos.org has no build of. Those are the unfree ones
//! (Hydra builds none; most are the maker's own download, unpacked and copied into place:
//! antigravity-cli, 1Password's CLI) and free ones Hydra doesn't build, compiled here. The
//! catalog gives their build definitions (index/in-container.sh), as x86_64 Linux's, and
//! they're built here, one step at a time, as on Linux (`Builder::build_closure`).
//!
//! Linux's builds see a /nix/store of their own (bubblewrap). macOS can't give a process a
//! file system of its own, so a step is built as Nix builds on a Mac: in the open, at the
//! paths it names. Not in /nix/store itself, which only root writes: in a folder of its own
//! with a name of the same length, /nix/b<4 hex digits>, so `/nix/store/<hash>-agy` becomes
//! `/nix/b1f3e/<hash>-agy` everywhere the step says it (its environment, its command, its
//! .attrs files). What it made is put back byte for byte (the names are the same length, so
//! nothing moves in a binary), a Mach-O file whose bytes changed is signed again (ad hoc, as
//! nixpkgs' own are, its entitlements kept), and it goes into the store as on Linux
//! (`Builder::finish_outputs`).
//!
//! Each step runs as `nobody`, never root, in sandbox-exec: it writes only to its folder and
//! /tmp (what it leaves there is deleted), reads nobody's home or other disks, has no network
//! but for a download whose result is checked against its hash (a fixed-output step), or this
//! Mac's own addresses where the definition asks for them (`__darwinAllowLocalNetworking`), and
//! opens no app. What macOS refused a step that failed is read from its log and said
//! ([`denials`]).

use super::*;
use std::os::unix::fs::MetadataExt;
use std::os::unix::process::CommandExt;

/// /nix/store's length: a step's folder must have it, so its paths keep their length.
const STORE_LEN: usize = STORE_DIR.len();

/// What a step may do besides writing to its folder.
#[derive(Debug, Default, Clone, PartialEq)]
struct Allowed {
    /// The network: a download, checked against its hash after.
    network: bool,
    /// This Mac's own addresses (127.0.0.1): tests that start a server.
    local_network: bool,
    /// What nixpkgs' definition adds to the profile itself (`__sandboxProfile`): the signed
    /// catalog's steps alone.
    rules: String,
}

impl Allowed {
    /// `nix_step`: one of the catalog's, not a job someone sent.
    fn of(job: &Job, fixed: bool, nix_step: bool) -> Allowed {
        let attrs: serde_json::Value = job.files.iter().find(|(n, _)| n == ".attrs.json").and_then(|(_, d)| serde_json::from_str(d).ok()).unwrap_or_default();
        let said = |k: &str| job.env.get(k).cloned().or_else(|| match &attrs[k] {
            serde_json::Value::String(s) => Some(s.clone()),
            serde_json::Value::Bool(true) => Some("1".into()),
            _ => None,
        });
        Allowed {
            network: fixed,
            local_network: said("__darwinAllowLocalNetworking").is_some_and(|v| v == "1" || v == "true"),
            // (One with a parameter only Nix gives would make the whole profile unreadable.)
            rules: said("__sandboxProfile").filter(|r| nix_step && !r.contains("(param ")).map(|r| r.trim().to_string()).unwrap_or_default(),
        }
    }
}

impl Builder<'_> {
    pub(super) fn sandbox_mac(&self, job: &Job, outputs: &BTreeMap<String, String>, fixed: Option<(&str, &str)>, nix_outputs: bool) -> Result<()> {
        ensure!(crate::sys::euid() == 0, "{}: a Mac builds through nami's daemon, as root, which runs the build as nobody", job.name);
        let nobody = crate::sys::account_by_name("nobody").ok_or_else(|| anyhow!("this Mac has no user nobody to build as"))?;
        let closure = self.store.closure(&job.inputs)?;
        let first = outputs.values().next().cloned().unwrap_or_default();
        crate::say!("building {} -> {first}", job.name);

        let top = step_folder()?;
        let alias = top.display().to_string();
        let started = std::time::SystemTime::now();
        let result = self.build_in(job, outputs, fixed, nix_outputs, &closure, &top, &alias, &nobody);
        clear_tmp(Path::new("/private/tmp"), &nobody, started);
        if result.is_err() && self.keep_failed {
            crate::say!("build folder kept at {}", top.display());
        } else {
            let _ = remove_tree(&top);
        }
        result?;
        if self.checking.load(std::sync::atomic::Ordering::Relaxed) {
            crate::say!("{} comes out the same", job.name);
            return Ok(());
        }
        crate::say!("built {}", outputs.values().cloned().collect::<Vec<_>>().join(" "));
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn build_in(&self, job: &Job, outputs: &BTreeMap<String, String>, fixed: Option<(&str, &str)>, nix_outputs: bool, closure: &std::collections::BTreeSet<String>, top: &Path, alias: &str, nobody: &crate::sys::Account) -> Result<()> {
        let build_dir = top.join("build");
        fs::create_dir(&build_dir)?;
        let allowed = Allowed::of(job, fixed.is_some(), nix_outputs);
        let mut renames = renames(outputs, alias, &build_dir.display().to_string());
        renames.extend(helpers(&job.inputs, |p| self.store.phys(p), top, alias)?);
        let mut job = job.clone();
        // nami's own builds name /build within a script too (build_kinds.rs, a package's tests).
        let value = |v: &str| if nix_outputs { renamed_env(v, &renames) } else { renamed_all(v, &renames) };
        for (name, data) in &job.files {
            ensure!(!name.is_empty() && !name.contains('/') && name != "." && name != "..", "bad file name {name:?}");
            fs::write(build_dir.join(name), if nix_outputs { renamed(data, &renames) } else { renamed_all(data, &renames) })?;
        }
        job.env = job.env.iter().map(|(k, v)| (k.clone(), value(v))).collect();
        job.command = job.command.iter().map(|c| value(c)).collect();
        // nixpkgs' compiler drops a -L or -rpath, and refuses a library, that's neither in
        // /nix/store nor in a temporary folder (cc-wrapper's badPath): the outputs, in this step's
        // folder, are, by the one of those variables hardly anything else reads.
        job.env.insert("TEMPDIR".into(), alias.to_string());
        // nami's own builds (a package file's, one from PyPI, npm, Go) get their outputs made, as
        // on Linux; the catalog's make them themselves.
        if !nix_outputs {
            for path in outputs.values() {
                fs::create_dir(top.join(base_name(path)))?;
            }
        }
        chown_tree(top, nobody.uid, nobody.gid)?;

        // Both of its names: /nix is a link on a Mac (mac_store.rs), and the sandbox may match
        // a file by either.
        let real_top = fs::canonicalize(top)?;
        let tag = format!("nami-{}", base_name(alias));
        let mut cmd = Command::new("/usr/bin/sandbox-exec");
        cmd.arg("-p").arg(profile(&[top, &real_top], &allowed, &tag)).args(&job.command);
        cmd.env_clear().envs(&job.env).current_dir(&build_dir).uid(nobody.uid).gid(nobody.gid).process_group(0);

        let log_path = crate::layout::cache(&self.store.var_dir()).join("logs").join(format!("{}.log", base_name(outputs.values().next().map(String::as_str).unwrap_or("build"))));
        fs::create_dir_all(log_path.parent().unwrap())?;
        let limit = build_timeout()?;
        let started = std::time::Instant::now();
        let (status, tail, timed_out) = run_logged(cmd, &log_path, limit)?;
        let mut tmp_outs = BTreeMap::new();
        for (o, path) in outputs {
            tmp_outs.insert(o.clone(), top.join(base_name(path)));
        }
        let produced = if nix_outputs {
            tmp_outs.values().all(|t| t.symlink_metadata().is_ok())
        } else {
            tmp_outs.values().any(|t| t.read_dir().map(|mut d| d.next().is_some()).unwrap_or(false))
        };
        if !(status.success() && produced) {
            if let Some(said) = fs::read_to_string(build_dir.join(FAILED_TESTS)).ok().filter(|t| !status.success() && !t.trim().is_empty()) {
                bail!("{} built, but doesn't pass its test, so it isn't kept: {}\nfull log: {}", job.name, said.trim_end(), log_path.display());
            }
            let explained = (!status.success() && !timed_out).then(|| tail_of(&log_path, 4 << 20)).flatten().and_then(|log| crate::build_errors::explain(self.store, self.index, &log));
            for line in explained.as_ref().map_or(&tail, |e| &e.lines) {
                crate::say!("  | {line}");
            }
            // What macOS refused it, which its own log seldom says ("Operation not permitted").
            let refused = denials(&tag, started.elapsed());
            if !refused.is_empty() {
                crate::say!("macOS's sandbox refused it:");
                for r in &refused {
                    crate::say!("  | {r}");
                    let _ = fs::OpenOptions::new().append(true).open(&log_path).and_then(|mut f| writeln!(f, "sandbox: {r}"));
                }
            }
            if timed_out {
                bail!("{} took longer than {}, so nami stopped it (NAMI_BUILD_TIMEOUT gives a build longer, like 6h); full log: {}", job.name, limit_said(limit), log_path.display());
            }
            if status.success() {
                bail!("{} built, but made no {} (full log: {})", job.name, outputs.keys().cloned().collect::<Vec<_>>().join(", "), log_path.display());
            }
            if let Some(e) = explained {
                bail!("{} didn't build: {}\nfull log: {}", job.name, e.problems.join("\n  and "), log_path.display());
            }
            bail!("{} didn't build ({status}); full log: {}", job.name, log_path.display());
        }
        // What it made, as it'll be in the store: its paths back, signed again where that
        // changed a program, and root's.
        let mut links = Links::within(top)?;
        for t in tmp_outs.values() {
            put_back(t, alias, &mut links)?;
        }
        for t in tmp_outs.values() {
            chown_tree(t, 0, 0)?;
        }
        self.finish_outputs(&job, outputs, closure, &tmp_outs, fixed)
    }
}

/// /nix/b<4 hex digits>, new, root's: as long as /nix/store.
fn step_folder() -> Result<PathBuf> {
    let parent = Path::new(STORE_DIR).parent().unwrap_or(Path::new("/nix"));
    let now = std::time::SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    for i in 0..256u32 {
        let d = Sha256::digest(format!("{now} {} {i}", std::process::id()));
        let p = parent.join(format!("b{:02x}{:02x}", d[0], d[1]));
        debug_assert_eq!(p.display().to_string().len(), STORE_LEN);
        match fs::create_dir(&p) {
            Ok(()) => {
                fs::set_permissions(&p, fs::Permissions::from_mode(0o755))?;
                return Ok(p);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e).with_context(|| format!("making {}", p.display())),
        }
    }
    bail!("no free folder for a build in {}", parent.display())
}

/// nixpkgs' scripts that take a path only in /nix/store, which is written in them: a step's
/// outputs are in its folder. The step gets a copy of each that takes both, in the folder under
/// the same name, so what names it is put back like an output's. What's returned is renamed.
fn helpers(inputs: &[String], phys: impl Fn(&str) -> PathBuf, top: &Path, alias: &str) -> Result<Vec<(String, String)>> {
    // The script, and each piece of it with what it becomes.
    const SCRIPTS: [(&str, &[(&str, &str)]); 2] = [
        ("remove-references-to", &[("s|^/nix/store/", "s|^/nix/[a-z0-9]*/")]),
        ("nuke-refs", &[(r"m|^\Q/nix/store\E/", "m|^/nix/[a-z0-9]+/"), (r"s|\Q/nix/store\E/", "s|(/nix/(?:store|b[0-9a-f]{4}))/"), ("|/nix/store/eeee", r"|\$1/eeee")]),
    ];
    let mut out = Vec::new();
    for input in inputs {
        let base = base_name(input);
        let Some((name, changes)) = SCRIPTS.iter().find(|(n, _)| base.get(33..) == Some(*n)) else { continue };
        let Ok(mut text) = fs::read_to_string(phys(input).join("bin").join(name)) else { continue };
        // (Another version of it, with none of them: as it is.)
        if !changes.iter().all(|(from, _)| text.contains(from)) {
            continue;
        }
        for (from, to) in *changes {
            text = text.replace(from, to);
        }
        let bin = top.join(base).join("bin");
        fs::create_dir_all(&bin)?;
        fs::write(bin.join(name), text)?;
        fs::set_permissions(bin.join(name), fs::Permissions::from_mode(0o755))?;
        out.push((input.clone(), format!("{alias}/{base}")));
    }
    Ok(out)
}

/// What a step's paths become: each output's /nix/store path its own folder's, and Linux's
/// /build (nix_env) the folder it's built in.
fn renames(outputs: &BTreeMap<String, String>, alias: &str, build_dir: &str) -> Vec<(String, String)> {
    let mut r: Vec<(String, String)> = outputs.values().map(|p| (p.clone(), format!("{alias}{}", &p[STORE_LEN..]))).collect();
    r.push(("/build".to_string(), build_dir.to_string()));
    r
}

/// A file's text with each output's path renamed (Linux's /build isn't in the files the
/// catalog's steps get, but for NIX_ATTRS_*'s values, which are the environment's).
fn renamed(text: &str, renames: &[(String, String)]) -> String {
    let mut t = text.to_string();
    for (from, to) in renames.iter().filter(|(f, _)| f != "/build") {
        t = t.replace(from.as_str(), to);
    }
    t
}

/// A value of the environment or the command: the outputs' paths renamed, and /build (whole,
/// or at its start: /build/.attrs.json) the step's own folder.
fn renamed_env(v: &str, renames: &[(String, String)]) -> String {
    let mut t = renamed(v, renames);
    if let Some((_, dir)) = renames.iter().find(|(f, _)| f == "/build") {
        if t == "/build" {
            t = dir.clone();
        } else if let Some(rest) = t.strip_prefix("/build/") {
            t = format!("{dir}/{rest}");
        }
    }
    t
}

/// nami's own builds name /build within a script as well (`cp /build/.go-bin/* "$out/bin/"`):
/// it's renamed wherever a path starts, never within one (`src/build/x`, `$PWD/build`).
fn renamed_all(v: &str, renames: &[(String, String)]) -> String {
    let t = renamed(v, renames);
    let Some((from, dir)) = renames.iter().find(|(f, _)| f == "/build") else { return t };
    let in_name = |c: char| c.is_alphanumeric() || "._-+~*?}])$/\\".contains(c);
    let mut out = String::with_capacity(t.len());
    let mut at = 0;
    while let Some(i) = t[at..].find(from.as_str()).map(|i| i + at) {
        let mut before = t[..i].chars().rev();
        let starts = match before.next() {
            None => true,
            // A quote that closes a word (`"$src"/build`) goes on with it; one that opens doesn't.
            Some('"' | '\'') => before.next().is_none_or(|c| !in_name(c)),
            Some(c) => !in_name(c),
        };
        let ends = t[i + from.len()..].chars().next().is_none_or(|c| c == '/' || !(c.is_alphanumeric() || "._-+".contains(c)));
        out += &t[at..i];
        out += if starts && ends { dir } else { from };
        at = i + from.len();
    }
    out + &t[at..]
}

/// The names each file in a step's folder has there, for files with more than one (hard links:
/// git's programs, a compiler's `c++` and `g++`).
struct Links {
    /// (device, inode) -> how many names it has in the folder.
    names: HashMap<(u64, u64), u64>,
    /// A file written anew -> the first of its names, which the others are linked to again, and
    /// how many of those are left. (Then it's forgotten: its number may be another file's next.)
    renewed: HashMap<(u64, u64), (PathBuf, u64)>,
}

impl Links {
    fn within(top: &Path) -> Result<Links> {
        let mut names = HashMap::new();
        walk(top, &mut |_, meta| {
            if !meta.is_dir() && meta.nlink() > 1 {
                *names.entry((meta.dev(), meta.ino())).or_insert(0) += 1;
            }
            Ok(())
        })?;
        Ok(Links { names, renewed: HashMap::new() })
    }
}

/// The output's paths back: `alias` (the step's folder) to /nix/store, in every file and
/// link; a Mach-O file that changed is signed again, ad hoc.
fn put_back(path: &Path, alias: &str, links: &mut Links) -> Result<()> {
    let from = format!("{alias}/");
    let to = format!("{STORE_DIR}/");
    debug_assert_eq!(from.len(), to.len());
    walk(path, &mut |p, meta| {
        let id = (meta.dev(), meta.ino());
        // (By what it was: its last name has it alone, once the others are linked to the new file.)
        if let Some((first, left)) = links.renewed.get_mut(&id).filter(|_| !meta.is_dir()) {
            fs::remove_file(p)?;
            fs::hard_link(&*first, p).with_context(|| format!("linking {} again", p.display()))?;
            *left -= 1;
            if *left == 0 {
                links.renewed.remove(&id);
            }
            return Ok(());
        }
        if !meta.is_dir() && meta.nlink() > 1 {
            // A name outside the step's folder (a hard link to a file of root's) would be changed
            // with it: canonicalize's modes, root's ownership.
            ensure!(links.names.get(&id).is_some_and(|n| *n >= meta.nlink()), "{} has another name outside the build, which a package can't hold", p.display());
        }
        if meta.file_type().is_symlink() {
            let target = fs::read_link(p)?;
            let t = target.as_os_str().as_encoded_bytes();
            if let Some(new) = replaced(t, from.as_bytes(), to.as_bytes()) {
                fs::remove_file(p)?;
                std::os::unix::fs::symlink(unsafe { std::ffi::OsStr::from_encoded_bytes_unchecked(&new) }, p)?;
            }
        } else if meta.is_file() {
            let data = fs::read(p)?;
            if let Some(new) = replaced(&data, from.as_bytes(), to.as_bytes()) {
                // A new file in its place, never the same one written over: macOS remembers the
                // signature of a program that has run (the build's own tests), and kills it when
                // its bytes no longer match.
                let mut name = std::ffi::OsString::from(".nami-");
                name.push(p.file_name().unwrap_or_default());
                // (A name as long as names get has no room for more.)
                let tmp = p.with_file_name(if name.len() > 255 { format!(".nami-{}", meta.ino()).into() } else { name });
                let mut f = fs::OpenOptions::new().write(true).create_new(true).open(&tmp)?;
                f.write_all(&new)?;
                f.set_permissions(fs::Permissions::from_mode(meta.permissions().mode() & 0o777 | 0o200))?;
                drop(f);
                fs::rename(&tmp, p)?;
                if needs_signing(&new) {
                    sign_again(p)?;
                }
                fs::set_permissions(p, fs::Permissions::from_mode(meta.permissions().mode() & 0o777))?;
                if meta.nlink() > 1 {
                    links.renewed.insert(id, (p.to_path_buf(), meta.nlink() - 1));
                }
            }
        }
        Ok(())
    })
}

/// `data` with every `from` made `to` (the same length), or None when it has none.
fn replaced(data: &[u8], from: &[u8], to: &[u8]) -> Option<Vec<u8>> {
    let mut out: Option<Vec<u8>> = None;
    let mut i = 0;
    while i + from.len() <= data.len() {
        if &data[i..i + from.len()] == from {
            let o = out.get_or_insert_with(|| data.to_vec());
            o[i..i + from.len()].copy_from_slice(to);
            i += from.len();
        } else {
            i += 1;
        }
    }
    out
}

/// A Mach-O program or library: one architecture's, or a universal one (whose header
/// a Java class file shares: theirs has a version where a universal one counts its parts).
fn is_mach_o(data: &[u8]) -> bool {
    let Some(head) = data.get(..8) else { return false };
    let magic = u32::from_be_bytes([head[0], head[1], head[2], head[3]]);
    match magic {
        0xfeedface | 0xfeedfacf | 0xcefaedfe | 0xcffaedfe => true,
        0xcafebabe => u32::from_be_bytes([head[4], head[5], head[6], head[7]]) < 32,
        _ => false,
    }
}

/// Whether a Mach-O file whose bytes changed has to be signed again: a program or a library
/// that was signed, or is for Apple silicon, which runs only signed code. An object file or a
/// .dSYM isn't run, and codesign refuses it; Intel's linker leaves programs unsigned.
fn needs_signing(data: &[u8]) -> bool {
    if !is_mach_o(data) {
        return false;
    }
    let be = |at: usize| data.get(at..at + 4).map(|b| u32::from_be_bytes(b.try_into().unwrap()));
    let le = |at: usize| data.get(at..at + 4).map(|b| u32::from_le_bytes(b.try_into().unwrap()));
    // A universal one: by its first architecture.
    let start = if be(0) == Some(0xcafebabe) { be(16).unwrap_or(0) as usize } else { 0 };
    let head = match le(start) {
        Some(0xfeedfacf) => 32,
        Some(0xfeedface) => 28,
        _ => return false,
    };
    // MH_EXECUTE, MH_DYLIB, MH_DYLINKER, MH_BUNDLE.
    if !matches!(le(start + 12), Some(2 | 6 | 7 | 8)) {
        return false;
    }
    const ARM64: u32 = 0x0100_000c;
    const LC_CODE_SIGNATURE: u32 = 0x1d;
    if le(start + 4) == Some(ARM64) {
        return true;
    }
    let mut at = start + head;
    for _ in 0..le(start + 16).unwrap_or(0) {
        let (Some(cmd), Some(size)) = (le(at), le(at + 4)) else { return false };
        if cmd == LC_CODE_SIGNATURE {
            return true;
        }
        at += (size as usize).max(8);
    }
    false
}

/// Signed again, ad hoc, as nixpkgs signs its own, with what its signature said kept: the
/// entitlements a program has (qemu's to use Apple's hypervisor), its flags.
fn sign_again(p: &Path) -> Result<()> {
    let sign = |keep: bool| {
        let mut cmd = Command::new("/usr/bin/codesign");
        cmd.args(["--force", "--sign", "-"]);
        if keep {
            cmd.arg("--preserve-metadata=entitlements,flags,runtime");
        }
        cmd.arg(p).output().context("running codesign")
    };
    let out = sign(true)?;
    if out.status.success() {
        return Ok(());
    }
    // A signature it can't read has nothing to keep.
    let out = sign(false)?;
    ensure!(out.status.success(), "couldn't sign {} again: {}", p.display(), String::from_utf8_lossy(&out.stderr).trim());
    Ok(())
}

/// The programs and libraries in the copy at `to` of the store's `from` that aren't the same as
/// there (replace.rs writes paths over), signed again.
pub(crate) fn sign_changed(from: &Path, to: &Path) -> Result<()> {
    walk(to, &mut |p, meta| {
        if meta.is_file() {
            let data = fs::read(p)?;
            let was = from.join(p.strip_prefix(to).unwrap_or(p));
            // (A path that is one file: joined with nothing.)
            let was = if p == to { from.to_path_buf() } else { was };
            if needs_signing(&data) && fs::read(was)? != data {
                sign_again(p)?;
            }
        }
        Ok(())
    })
}

/// What a step left in /tmp goes: what's nobody's and was made since the step started, deleted
/// as nobody, so nothing it left there (a link, say) leads root anywhere.
fn clear_tmp(tmp: &Path, nobody: &crate::sys::Account, started: std::time::SystemTime) {
    let since = started.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    let left: Vec<PathBuf> = fs::read_dir(tmp).into_iter().flatten().flatten().filter(|e| e.metadata().is_ok_and(|m| m.uid() == nobody.uid && m.ctime() >= since)).map(|e| e.path()).collect();
    for some in left.chunks(200) {
        let _ = Command::new("/bin/rm").arg("-rf").arg("--").args(some).uid(nobody.uid).gid(nobody.gid).current_dir("/").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
    }
}

/// What the sandbox refused a step, from macOS's log, each said once: `clang file-write-create
/// /private/var/x`. The profile's rules end their messages with `tag`.
fn denials(tag: &str, ran: Duration) -> Vec<String> {
    // (Asking takes longer the further back it looks: the last ten minutes at most, and it's given
    // half a minute.)
    let last = format!("{}s", ran.as_secs().clamp(5, 600) + 5);
    let out = Command::new("/usr/bin/log").args(["show", "--style", "compact", "--last", &last, "--predicate", &format!("eventMessage CONTAINS \"{tag}\"")]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn();
    let Ok(mut child) = out else { return Vec::new() };
    let Some(mut pipe) = child.stdout.take() else { return Vec::new() };
    let reader = std::thread::spawn(move || {
        let mut text = Vec::new();
        let _ = pipe.read_to_end(&mut text);
        text
    });
    let started = std::time::Instant::now();
    while matches!(child.try_wait(), Ok(None)) {
        if started.elapsed() > Duration::from_secs(30) {
            let _ = child.kill();
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    denied(&String::from_utf8_lossy(&reader.join().unwrap_or_default()))
}

/// `... Sandbox: clang(4242) deny(1) file-write-create /private/var/x` as said.
fn denied(log: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for l in log.lines() {
        let Some((who, what)) = l.split_once(" deny(") else { continue };
        let Some((_, what)) = what.split_once(") ") else { continue };
        let program = who.rsplit(' ').next().unwrap_or_default().split('(').next().unwrap_or_default();
        let said = format!("{program} {}", what.trim());
        if !out.contains(&said) && out.len() < 12 {
            out.push(said);
        }
    }
    out
}

fn chown_tree(path: &Path, uid: u32, gid: u32) -> Result<()> {
    walk(path, &mut |p, _| {
        std::os::unix::fs::lchown(p, Some(uid), Some(gid)).with_context(|| format!("giving {} to {uid}", p.display()))
    })
}

/// sandbox-exec's profile for a step: writes only to its folder and /tmp (nixpkgs' builds have
/// one: Linux's sandbox a private one, Nix's on a Mac this one); nothing read in anyone's home
/// or on other disks; the network only for a download (checked against its hash after), or this
/// Mac's own addresses for a definition that asks; no app opened, no launchd job, no sudo. The
/// rest of macOS as it is: a step uses its programs (/usr/bin/xcrun, the SDK) as Nix's own
/// builds on a Mac do. `tag` ends the message macOS logs of what it refuses ([`denials`]).
///
/// The last rule that fits decides. /bin/ps is setuid, which no sandboxed process may start:
/// it's let out of it, as Bazel's sandbox does (nobody's ps only lists processes).
fn profile(top: &[&Path], allowed: &Allowed, tag: &str) -> String {
    let q = |p: &Path| format!("(subpath \"{}\")", p.display().to_string().replace('\\', "\\\\").replace('"', "\\\""));
    let top = top.iter().map(|p| q(p)).collect::<Vec<_>>().join(" ");
    let said = format!("(with message \"{tag}\")");
    let mut net = String::new();
    if !allowed.network {
        // (Sockets that are files, in the step's folder, aren't the network.)
        net += &format!("(deny network* {said})\n(allow network-outbound network-inbound network-bind {top} (subpath \"/private/tmp\"))\n");
        if allowed.local_network {
            net += "(allow network-bind network-inbound (local ip \"localhost:*\"))\n(allow network-outbound (remote ip \"localhost:*\"))\n";
        }
    }
    let rules = if allowed.rules.is_empty() { String::new() } else { format!("{}\n", allowed.rules) };
    format!(
        "(version 1)
(allow default)
(allow process-exec (with no-sandbox) (literal \"/bin/ps\"))
{net}(deny file-write* {said})
(allow file-write* {top} (literal \"/dev/null\") (literal \"/dev/zero\") (literal \"/dev/tty\") (literal \"/dev/ptmx\") (literal \"/dev/dtracehelper\") (regex #\"^/dev/fd/\") (regex #\"^/dev/ttys[0-9]+$\"))
(allow file-write* (literal \"/tmp\") (subpath \"/private/tmp\"))
(deny file-read* (subpath \"/Users\") (subpath \"/Volumes\") (subpath \"/private/var/root\") {said})
(allow file-read* {top})
(allow file-read-metadata)
{rules}(deny process-exec (literal \"/usr/bin/sudo\") (literal \"/bin/launchctl\") (literal \"/usr/bin/open\") (literal \"/usr/bin/osascript\") {said})
(deny mach-lookup (global-name \"com.apple.coreservices.launchservicesd\") (global-name \"com.apple.coreservices.appleevents\"))
(deny appleevent-send)
",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_steps_paths_keep_their_length() {
        let outputs: BTreeMap<String, String> = [("out".to_string(), format!("{STORE_DIR}/0123456789abcdfghijklmnpqrsvwxyz-agy-1.2"))].into();
        let r = renames(&outputs, "/nix/b1f3e", "/nix/b1f3e/build");
        assert_eq!(r[0].1, "/nix/b1f3e/0123456789abcdfghijklmnpqrsvwxyz-agy-1.2");
        assert_eq!(r[0].0.len(), r[0].1.len());
        // The environment: an output's path anywhere in a value, /build whole or at its start.
        assert_eq!(renamed_env(&format!("{STORE_DIR}/0123456789abcdfghijklmnpqrsvwxyz-agy-1.2/bin"), &r), "/nix/b1f3e/0123456789abcdfghijklmnpqrsvwxyz-agy-1.2/bin");
        assert_eq!(renamed_env("/build", &r), "/nix/b1f3e/build");
        assert_eq!(renamed_env("/build/.attrs.json", &r), "/nix/b1f3e/build/.attrs.json");
        assert_eq!(renamed_env("/builder.sh", &r), "/builder.sh");
        assert_eq!(renamed_env("x /build", &r), "x /build");
        // .attrs.json: the outputs' paths, never /build.
        let attrs = format!("{{\"outputs\":{{\"out\":\"{STORE_DIR}/0123456789abcdfghijklmnpqrsvwxyz-agy-1.2\"}},\"d\":\"/build\"}}");
        assert_eq!(renamed(&attrs, &r), "{\"outputs\":{\"out\":\"/nix/b1f3e/0123456789abcdfghijklmnpqrsvwxyz-agy-1.2\"},\"d\":\"/build\"}");
    }

    /// nami's own scripts say /build anywhere: Go's and npm's phases, a package's tests.
    #[test]
    fn build_within_a_script() {
        let r = renames(&BTreeMap::new(), "/nix/b1f3e", "/nix/b1f3e/build");
        for (said, want) in [
            ("GOBIN=/build/.go-bin go install", "GOBIN=/nix/b1f3e/build/.go-bin go install"),
            ("cp /build/.go-bin/* \"$out/bin/\"", "cp /nix/b1f3e/build/.go-bin/* \"$out/bin/\""),
            ("node -e 'require(\"/build/.pack.json\")'", "node -e 'require(\"/nix/b1f3e/build/.pack.json\")'"),
            ("mkdir -p /build/.tests && cd /build/.tests", "mkdir -p /nix/b1f3e/build/.tests && cd /nix/b1f3e/build/.tests"),
            ("export PATH='/x/bin:/build/bin'\ncd /build", "export PATH='/x/bin:/nix/b1f3e/build/bin'\ncd /nix/b1f3e/build"),
        ] {
            assert_eq!(renamed_all(said, &r), want);
        }
        for kept in ["cd source/build", "$PWD/build", "${dir}/build/x", "\"$src\"/build", "'a b'/build", "./build", "../build", "*/build/*", "/builder", "/build-x", "/opt/build"] {
            assert_eq!(renamed_all(kept, &r), kept);
        }
    }

    #[test]
    fn what_a_step_may_do() {
        let job = |env: &[(&str, &str)], attrs: Option<&str>| Job {
            name: "x".into(), outputs: vec!["out".into()], command: vec![],
            env: env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            files: attrs.map(|a| (".attrs.json".to_string(), a.to_string())).into_iter().collect(), inputs: vec![],
        };
        assert_eq!(Allowed::of(&job(&[("__darwinAllowLocalNetworking", "")], None), false, true), Allowed::default());
        assert!(Allowed::of(&job(&[("__darwinAllowLocalNetworking", "1")], None), false, false).local_network);
        let attrs = r#"{"__darwinAllowLocalNetworking":true,"__sandboxProfile":"(allow file-read* (subpath \"/private/var/db\"))"}"#;
        let a = Allowed::of(&job(&[], Some(attrs)), false, true);
        assert!(a.local_network && !a.network && a.rules == "(allow file-read* (subpath \"/private/var/db\"))");
        // A job someone sent adds no rules of its own, and one Nix's parameters are in isn't read.
        assert_eq!(Allowed::of(&job(&[], Some(attrs)), false, false).rules, "");
        assert_eq!(Allowed::of(&job(&[("__sandboxProfile", "(allow file* (subpath (param \"X\")))")], None), true, true), Allowed { network: true, ..Default::default() });
    }

    #[test]
    fn nixpkgs_scripts_take_a_steps_paths() {
        let dir = std::env::temp_dir().join(format!("nami-mac-helpers-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let (h, own) = ("0123456789abcdfghijklmnpqrsvwxyz", "zyxwvsrqpnmlkjihgfdcba9876543210");
        let script = |name: &str, text: &str| {
            let base = format!("{h}-{name}");
            fs::create_dir_all(dir.join("store").join(&base).join("bin")).unwrap();
            fs::write(dir.join("store").join(&base).join("bin").join(name), text).unwrap();
            format!("{STORE_DIR}/{base}")
        };
        // As nixpkgs has them (what signs a program again left out).
        let remove = script("remove-references-to", "#!/bin/sh -e\nwhile getopts t: o; do\n  storeId=$(echo \"$OPTARG\" | sed -n \"s|^/nix/store/\\\\([a-z0-9]\\{32\\}\\\\)-.*|\\1|p\")\n  [ -n \"$storeId\" ] || { echo \"-t argument must be a Nix store path\"; exit 1; }\ndone\nshift $(($OPTIND-1))\nsed \"s|$storeId|eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee|g\" \"$1\"\n");
        let nuke = script("nuke-refs", "m|^\\Q/nix/store\\E/([a-z0-9]{32})-.*|\ns|\\Q/nix/store\\E/$excludes[a-z0-9]{32}-|/nix/store/eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee-|g\n");
        let other = script("jq", "/nix/store/");
        let top = dir.join("b1f3e");
        let phys = |p: &str| dir.join("store").join(base_name(p));
        let r = helpers(&[remove.clone(), nuke.clone(), other], phys, &top, "/nix/b1f3e").unwrap();
        assert_eq!(r, [(remove, format!("/nix/b1f3e/{h}-remove-references-to")), (nuke, format!("/nix/b1f3e/{h}-nuke-refs"))]);
        fs::write(dir.join("file"), format!("a /nix/b1f3e/{own}-jq-dev/include b")).unwrap();
        for path in [format!("/nix/b1f3e/{own}-jq-dev"), format!("/nix/store/{own}-jq-dev")] {
            let out = Command::new("sh").arg(top.join(format!("{h}-remove-references-to/bin/remove-references-to"))).args(["-t", &path]).arg(dir.join("file")).output().unwrap();
            assert_eq!(String::from_utf8_lossy(&out.stdout), "a /nix/b1f3e/eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee-jq-dev/include b", "{path}: {out:?}");
        }
        let nuke = fs::read_to_string(top.join(format!("{h}-nuke-refs/bin/nuke-refs"))).unwrap();
        assert_eq!(nuke, "m|^/nix/[a-z0-9]+/([a-z0-9]{32})-.*|\ns|(/nix/(?:store|b[0-9a-f]{4}))/$excludes[a-z0-9]{32}-|\\$1/eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee-|g\n");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn what_was_made_gets_its_paths_back() {
        assert_eq!(replaced(b"a /nix/b1f3e/x and /nix/b1f3e/y", b"/nix/b1f3e/", b"/nix/store/").unwrap(), b"a /nix/store/x and /nix/store/y");
        assert!(replaced(b"nothing here", b"/nix/b1f3e/", b"/nix/store/").is_none());
        let top = std::env::temp_dir().join(format!("nami-mac-build-{}", std::process::id()));
        let _ = fs::remove_dir_all(&top);
        let dir = top.join("out");
        fs::create_dir_all(dir.join("bin")).unwrap();
        fs::write(dir.join("bin/x"), "#!/nix/b1f3e/abc-bash/bin/bash\n").unwrap();
        fs::set_permissions(dir.join("bin/x"), fs::Permissions::from_mode(0o555)).unwrap();
        std::os::unix::fs::symlink("/nix/b1f3e/abc-lib/lib/libz.dylib", dir.join("bin/l")).unwrap();
        fs::write(dir.join("bin/y"), "untouched").unwrap();
        // Hard links within the build: git's programs. One file after, too.
        fs::hard_link(dir.join("bin/x"), dir.join("bin/x2")).unwrap();
        fs::hard_link(dir.join("bin/x"), dir.join("x3")).unwrap();
        fs::hard_link(dir.join("bin/y"), dir.join("bin/y2")).unwrap();
        put_back(&dir, "/nix/b1f3e", &mut Links::within(&top).unwrap()).unwrap();
        for x in ["bin/x", "bin/x2", "x3"] {
            assert_eq!(fs::read_to_string(dir.join(x)).unwrap(), "#!/nix/store/abc-bash/bin/bash\n", "{x}");
            assert_eq!(dir.join(x).metadata().unwrap().ino(), dir.join("bin/x").metadata().unwrap().ino());
        }
        assert_eq!(dir.join("bin/x").metadata().unwrap().nlink(), 3);
        assert_eq!(dir.join("bin/x").metadata().unwrap().mode() & 0o777, 0o555);
        assert_eq!(fs::read_link(dir.join("bin/l")).unwrap(), Path::new("/nix/store/abc-lib/lib/libz.dylib"));
        assert_eq!(fs::read_to_string(dir.join("bin/y2")).unwrap(), "untouched");
        assert_eq!(fs::read_dir(dir.join("bin")).unwrap().count(), 5, "nothing of nami's left in it");
        // One to a file outside the step's folder: refused, never changed.
        let theirs = top.with_extension("theirs");
        fs::write(&theirs, "root's /nix/b1f3e/x").unwrap();
        fs::hard_link(&theirs, dir.join("bin/z")).unwrap();
        assert!(put_back(&dir, "/nix/b1f3e", &mut Links::within(&top).unwrap()).is_err());
        assert_eq!(fs::read_to_string(&theirs).unwrap(), "root's /nix/b1f3e/x");
        fs::remove_file(&theirs).unwrap();
        fs::remove_dir_all(&top).unwrap();
    }

    /// A program or library is signed again; an object file, a .dSYM or Intel's unsigned aren't.
    #[test]
    fn what_is_signed_again() {
        let mach = |cpu: u32, kind: u32, commands: &[u32]| {
            let mut d: Vec<u8> = [0xfeedfacfu32, cpu, 0, kind, commands.len() as u32, 0, 0, 0].iter().flat_map(|w| w.to_le_bytes()).collect();
            for c in commands {
                d.extend([*c, 16, 0, 0].iter().flat_map(|w| w.to_le_bytes()));
            }
            d
        };
        let (arm, intel) = (0x0100_000c, 0x0100_0007);
        assert!(needs_signing(&mach(arm, 2, &[])) && needs_signing(&mach(arm, 6, &[0x19])) && needs_signing(&mach(arm, 8, &[])));
        assert!(!needs_signing(&mach(arm, 1, &[])) && !needs_signing(&mach(arm, 10, &[])));
        assert!(!needs_signing(&mach(intel, 2, &[0x19, 0x2])) && needs_signing(&mach(intel, 2, &[0x19, 0x1d])));
        // A universal one, by its first part (at 48).
        let mut fat: Vec<u8> = [0xcafebabeu32, 1, intel, 3, 48, 100, 0, 0, 0, 0, 0, 0].iter().flat_map(|w| w.to_be_bytes()).collect();
        fat.extend(mach(intel, 6, &[0x1d]));
        assert!(needs_signing(&fat));
        assert!(!needs_signing(b"#!/bin/sh\n") && !needs_signing(&[0xcf, 0xfa, 0xed, 0xfe]));
    }

    #[test]
    fn what_the_sandbox_refused_is_said_once() {
        let log = "Timestamp               Ty Process[PID:TID]\n2026-12-01 10:00:00.1 E  kernel[0:1a2b] (Sandbox) Sandbox: clang(4242) deny(1) file-write-create /private/var/x\nnami-b1f3e\n2026-12-01 10:00:00.2 E  kernel[0:1a2b] (Sandbox) Sandbox: clang(4243) deny(1) file-write-create /private/var/x\n2026-12-01 10:00:00.3 E  kernel[0:1a2b] (Sandbox) Sandbox: python3.14(7) deny(1) network-outbound 1.1.1.1:53\n";
        assert_eq!(denied(log), ["clang file-write-create /private/var/x", "python3.14 network-outbound 1.1.1.1:53"]);
        assert!(denied("").is_empty());
    }

    #[test]
    fn mach_o_is_told_from_a_java_class() {
        assert!(is_mach_o(&[0xcf, 0xfa, 0xed, 0xfe, 0x0c, 0, 0, 1]));
        assert!(is_mach_o(&[0xca, 0xfe, 0xba, 0xbe, 0, 0, 0, 2]));
        assert!(!is_mach_o(&[0xca, 0xfe, 0xba, 0xbe, 0, 0, 0, 61]));
        assert!(!is_mach_o(b"#!/bin/sh\n"));
        assert!(!is_mach_o(b"abc"));
    }

    #[test]
    fn the_steps_sandbox() {
        let tops = [Path::new("/nix/b1f3e"), Path::new("/System/Volumes/Data/nami/nix/b1f3e")];
        let p = profile(&tops, &Allowed::default(), "nami-b1f3e");
        assert!(p.contains("(deny network* (with message \"nami-b1f3e\"))") && !p.contains("localhost"));
        assert!(p.contains("(deny file-write* (with message \"nami-b1f3e\"))\n(allow file-write* (subpath \"/nix/b1f3e\") (subpath \"/System/Volumes/Data/nami/nix/b1f3e\")"));
        assert!(p.contains("(deny file-read* (subpath \"/Users\")") && p.contains("/usr/bin/sudo"));
        assert!(p.contains("(allow file-write* (literal \"/tmp\") (subpath \"/private/tmp\"))"));
        // Its own rules come before what no step may do, whatever they say.
        let p = profile(&tops, &Allowed { local_network: true, rules: "(allow mach-lookup (global-name \"x\"))".into(), ..Default::default() }, "t");
        assert!(p.contains("(allow network-outbound (remote ip \"localhost:*\"))"));
        assert!(p.find("(global-name \"x\")").unwrap() < p.find("(deny process-exec").unwrap());
        // A download has the network.
        assert!(!profile(&[Path::new("/x")], &Allowed { network: true, ..Default::default() }, "t").contains("network"));
    }

    /// On a Mac: macOS reads the profile, in each of its forms, and it does what it says.
    #[cfg(target_os = "macos")]
    #[test]
    fn macos_takes_the_profile() {
        let top = fs::canonicalize(std::env::temp_dir()).unwrap().join(format!("nami-profile-{}", std::process::id()));
        fs::create_dir_all(&top).unwrap();
        let run = |allowed: &Allowed, script: &str| {
            let o = Command::new("/usr/bin/sandbox-exec").arg("-p").arg(profile(&[&top], allowed, "nami-test")).args(["/bin/sh", "-c", script]).current_dir(&top).output().unwrap();
            (o.status.success(), format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)))
        };
        let local = Allowed { local_network: true, rules: "(allow file-read* (subpath \"/private/var/db/timezone\"))".into(), ..Default::default() };
        for a in [Allowed::default(), local.clone(), Allowed { network: true, ..Default::default() }] {
            let (ok, said) = run(&a, "echo x > in && /bin/ps -p $$ >/dev/null && echo x > /dev/null");
            assert!(ok, "{a:?}: {said}");
        }
        assert!(!run(&Allowed::default(), "echo x > /private/var/tmp/nami-refused").0, "writes outside its folder");
        let tcp = "/usr/bin/perl -MIO::Socket::INET -e 'my $s = IO::Socket::INET->new(Listen => 1, LocalAddr => \"127.0.0.1\") or die \"listen: $!\"; IO::Socket::INET->new(PeerAddr => \"127.0.0.1\", PeerPort => $s->sockport) or die \"connect: $!\"'";
        assert!(!run(&Allowed::default(), tcp).0, "a server, with no local network");
        let (ok, said) = run(&local, tcp);
        assert!(ok, "a server on 127.0.0.1: {said}");
        let unix = "/usr/bin/perl -MIO::Socket::UNIX -e 'my $s = IO::Socket::UNIX->new(Local => \"s\", Listen => 1) or die \"listen: $!\"; IO::Socket::UNIX->new(Peer => \"s\") or die \"connect: $!\"'";
        let (ok, said) = run(&Allowed::default(), unix);
        assert!(ok, "a socket in its folder: {said}");
        fs::remove_dir_all(&top).unwrap();
    }
}
