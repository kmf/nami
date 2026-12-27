//! A release's download, made a package in the store: unpacked, its programs found and linked
//! in `bin`, its manual pages and shells' completions where shells look. On Linux, programs
//! linked against a distribution's libraries are patched to nixpkgs' (as a cask's are:
//! casks/on_linux.rs), so they run the same on every distribution. Nothing of it runs.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{bail, ensure, Context, Result};

use super::assets::{self, Format, System};
use crate::langs::{Cx, Job};

/// The most one compressed program unpacks to.
const PROGRAM_MAX: u64 = 4 << 30;

/// A program that needs musl's loader and libraries, which nixpkgs' catalog has no C++ library
/// for: the same release's file for glibc is taken instead.
#[derive(Debug)]
pub struct NeedsMusl(pub String);

impl std::fmt::Display for NeedsMusl {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{} is linked against musl's libraries, which nami has none of", self.0)
    }
}
impl std::error::Error for NeedsMusl {}

/// What a file is, by its first bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Kind {
    /// A program for this kind of computer.
    Program,
    /// The same, that loads musl's libraries as it starts.
    MuslProgram,
    /// A program for another: which.
    Other(&'static str),
    Script,
    Neither,
}

fn u16_at(d: &[u8], at: usize) -> u16 {
    d.get(at..at + 2).map_or(0, |b| u16::from_le_bytes([b[0], b[1]]))
}

fn u32_at(d: &[u8], at: usize, big: bool) -> u32 {
    d.get(at..at + 4).map_or(0, |b| if big { u32::from_be_bytes(b.try_into().unwrap()) } else { u32::from_le_bytes(b.try_into().unwrap()) })
}

fn u64_at(d: &[u8], at: usize) -> u64 {
    d.get(at..at + 8).map_or(0, |b| u64::from_le_bytes(b.try_into().unwrap()))
}

/// The loader a 64-bit ELF program names (its PT_INTERP). None: it needs none.
fn loader(d: &[u8]) -> Option<String> {
    let (at, size, count) = (u64_at(d, 0x20) as usize, u16_at(d, 0x36) as usize, u16_at(d, 0x38) as usize);
    (0..count).map(|i| at.saturating_add(i * size)).find(|h| u32_at(d, *h, false) == 3).and_then(|h| {
        let from = u64_at(d, h + 8) as usize;
        let len = (u64_at(d, h + 32) as usize).min(4096);
        Some(String::from_utf8_lossy(d.get(from..from.checked_add(len)?)?).trim_end_matches('\0').to_string())
    })
}

fn kind(name: &str, d: &[u8], system: System) -> Kind {
    if d.starts_with(b"#!") {
        return Kind::Script;
    }
    if d.starts_with(b"\x7fELF") {
        // A program or a library, not an object file; a library by its name.
        if ![2, 3].contains(&u16_at(d, 0x10)) || name.ends_with(".so") || name.contains(".so.") || name.ends_with(".node") {
            return Kind::Neither;
        }
        let machine = u16_at(d, 0x12);
        if system.mac {
            return Kind::Other("Linux");
        }
        if d.get(4) != Some(&2) || machine != if system.arm { 183 } else { 62 } {
            return Kind::Other(match machine {
                62 => "x86_64",
                183 => "64-bit ARM",
                40 => "32-bit ARM",
                3 => "32-bit x86",
                243 => "RISC-V",
                _ => "another processor",
            });
        }
        let loader = loader(d);
        if loader.is_none() && u64_at(d, 0x18) == 0 {
            return Kind::Neither;
        }
        return if loader.is_some_and(|l| l.contains("ld-musl")) { Kind::MuslProgram } else { Kind::Program };
    }
    // Mach-O: one processor's, or several in one file.
    let cpus: Vec<u32> = match d.get(..4) {
        Some([0xcf, 0xfa, 0xed, 0xfe]) if u32_at(d, 12, false) == 2 => vec![u32_at(d, 4, false)],
        Some([0xca, 0xfe, 0xba, 0xbe]) if u32_at(d, 4, true) < 32 => (0..u32_at(d, 4, true) as usize).map(|i| u32_at(d, 8 + i * 20, true)).collect(),
        _ => Vec::new(),
    };
    if cpus.is_empty() {
        return if d.starts_with(b"MZ") { Kind::Other("Windows") } else { Kind::Neither };
    }
    match (system.mac, cpus.contains(&if system.arm { 0x0100000c } else { 0x01000007 })) {
        (true, true) => Kind::Program,
        (true, false) => Kind::Other(if system.arm { "Intel Macs" } else { "Apple silicon" }),
        (false, _) => Kind::Other("macOS"),
    }
}

/// `data` without the compression its first bytes say, a program's most at most.
fn decompressed(data: &[u8], bzip2: &dyn Fn() -> Result<PathBuf>) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    match data {
        [0x1f, 0x8b, ..] => flate2::read::MultiGzDecoder::new(data).take(PROGRAM_MAX + 1).read_to_end(&mut out)?,
        [0xfd, b'7', b'z', b'X', b'Z', 0, ..] => liblzma::read::XzDecoder::new_multi_decoder(data).take(PROGRAM_MAX + 1).read_to_end(&mut out)?,
        [0x28, 0xb5, 0x2f, 0xfd, ..] => zstd::stream::read::Decoder::new(data)?.take(PROGRAM_MAX + 1).read_to_end(&mut out)?,
        [b'B', b'Z', b'h', ..] => {
            let mut child = Command::new(bzip2()?.join("bin/bzip2")).arg("-dc").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().context("running bzip2")?;
            let mut stdin = child.stdin.take().expect("piped");
            let n = std::thread::scope(|s| {
                s.spawn(move || std::io::Write::write_all(&mut stdin, data));
                child.stdout.take().expect("piped").take(PROGRAM_MAX + 1).read_to_end(&mut out)
            })?;
            ensure!(child.wait()?.success(), "bzip2 couldn't unpack it");
            n
        }
        _ => bail!("it isn't compressed as its name says"),
    };
    ensure!(out.len() as u64 <= PROGRAM_MAX, "it unpacks to more than {} GB", PROGRAM_MAX >> 30);
    Ok(out)
}

/// The download `data`, called `name`, laid out in `top`: an archive less its one top folder,
/// or the one program it is.
fn lay_out(name: &str, data: &[u8], plain: &dyn Fn(&str) -> String, top: &Path, bzip2: &dyn Fn() -> Result<PathBuf>) -> Result<()> {
    fs::create_dir_all(top)?;
    let format = assets::format(name);
    // (Its own bzip2: the computer may have none.)
    let bz = data.starts_with(b"BZh");
    match format {
        Format::Tar if bz => crate::archive::unpack_bytes(&decompressed(data, bzip2)?, top, true),
        Format::Tar | Format::Zip => crate::archive::unpack_bytes(data, top, true),
        Format::Single | Format::Bare => {
            let program = if format == Format::Single { decompressed(data, bzip2)? } else { data.to_vec() };
            let to = plain(assets::unpacked_name(name));
            ensure!(!to.is_empty() && !to.starts_with('.') && !to.contains('/'), "{name}: no name for its program");
            fs::write(top.join(to), program)?;
            Ok(())
        }
    }
}

/// The files of `top`, by their paths in it. Links aside.
fn each_file(top: &Path) -> Result<Vec<String>> {
    let mut out = Vec::new();
    let mut stack = vec![top.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in fs::read_dir(&d)?.flatten() {
            let t = e.file_type()?;
            if t.is_dir() {
                stack.push(e.path());
            } else if t.is_file() && let Ok(rel) = e.path().strip_prefix(top) {
                out.push(rel.to_string_lossy().into_owned());
            }
        }
    }
    out.sort();
    Ok(out)
}

/// What's in a download that a package has: each program (the name it's run by, its path),
/// and manual pages and completions with their places.
#[derive(Debug, Default, PartialEq)]
struct Found {
    programs: Vec<(String, String)>,
    share: Vec<(String, String)>,
    /// Whether any of its programs is a script, whose first line names a program.
    script: bool,
    /// Whether any names a loader, which is a distribution's.
    loads: bool,
}

fn dir_of(rel: &str) -> &str {
    rel.rsplit_once('/').map_or("", |(d, _)| d)
}

fn leaf(rel: &str) -> &str {
    rel.rsplit('/').next().unwrap_or(rel)
}

/// The start of a file: all `kind` looks at but a loader's name, which is read whole.
fn read_kind(top: &Path, rel: &str, system: System) -> Result<Kind> {
    let at = top.join(rel);
    let mut head = [0u8; 4];
    let n = fs::File::open(&at)?.read(&mut head)?;
    if n < 2 || !(head.starts_with(b"#!") || head.starts_with(b"MZ") || head == *b"\x7fELF" || head == [0xcf, 0xfa, 0xed, 0xfe] || head == [0xca, 0xfe, 0xba, 0xbe]) {
        return Ok(Kind::Neither);
    }
    Ok(kind(leaf(rel), &fs::read(&at)?, system))
}

fn find(top: &Path, what: &str, project: &str, plain: &dyn Fn(&str) -> String, system: System) -> Result<Found> {
    let files = each_file(top)?;
    let (mut programs, mut scripts, mut musl, mut others): (Vec<&String>, Vec<&String>, Vec<&String>, BTreeSet<&str>) = Default::default();
    for rel in &files {
        match read_kind(top, rel, system)? {
            Kind::Program => programs.push(rel),
            Kind::MuslProgram => musl.push(rel),
            Kind::Other(o) => drop(others.insert(o)),
            Kind::Script => scripts.push(rel),
            Kind::Neither => {}
        }
    }
    // Where its programs are: its `bin` nearest the top, else the folder nearest the top with one.
    let nearest = |l: &[&String]| -> Option<String> {
        l.iter().map(|r| dir_of(r)).min_by_key(|d| (leaf(d) != "bin", d.split('/').filter(|p| !p.is_empty()).count(), d.to_string())).map(String::from)
    };
    let in_dir = |l: &[&String], d: &str| -> Vec<String> { l.iter().filter(|r| dir_of(r) == d).map(|r| r.to_string()).collect() };
    let all: Vec<&String> = programs.iter().chain(&musl).copied().collect();
    let mut found = Found::default();
    let mut chosen = match nearest(&all) {
        Some(d) => {
            let mut l = in_dir(&all, &d);
            // Scripts beside them in a `bin`; at the top one's an installer as often as not.
            if leaf(&d) == "bin" {
                let s = in_dir(&scripts, &d);
                found.script = !s.is_empty();
                l.extend(s);
            }
            if let Some(m) = l.iter().find(|r| musl.iter().any(|m| *m == *r)) {
                return Err(NeedsMusl(format!("{what}'s {}", leaf(m))).into());
            }
            if !system.mac {
                found.loads = l.iter().any(|r| fs::read(top.join(r)).is_ok_and(|d| d.starts_with(b"\x7fELF") && loader(&d).is_some()));
            }
            // A link in its `bin` to a program elsewhere in it (Node.js's npm).
            if leaf(&d) == "bin" {
                let inside = fs::canonicalize(top)?;
                for e in fs::read_dir(top.join(&d))?.flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_symlink())) {
                    if fs::canonicalize(e.path()).is_ok_and(|to| to.is_file() && to.starts_with(&inside)) {
                        l.push(format!("{d}/{}", e.file_name().to_string_lossy()));
                        found.script = true;
                    }
                }
            }
            l
        }
        None => {
            let bins: Vec<&String> = scripts.iter().filter(|r| leaf(dir_of(r)) == "bin").copied().collect();
            found.script = true;
            match nearest(&bins) {
                Some(d) => in_dir(&bins, &d),
                None => scripts.iter().filter(|r| !r.contains('/') && leaf(r).split('.').next().is_some_and(|n| n.eq_ignore_ascii_case(project))).map(|r| r.to_string()).collect(),
            }
        }
    };
    if chosen.is_empty() {
        if others.is_empty() {
            bail!("{what} has no program in it");
        }
        bail!("{what} has programs for {} alone, not for {}", others.into_iter().collect::<Vec<_>>().join(" and "), system.said());
    }
    chosen.sort();
    for rel in chosen {
        let name = plain(leaf(&rel));
        ensure!(!name.is_empty() && !name.starts_with('.'), "{what}: {rel} is a program with no name nami can use");
        if !found.programs.iter().any(|(n, _)| *n == name) {
            found.programs.push((name, rel));
        }
    }
    let names: Vec<&str> = found.programs.iter().map(|(n, _)| n.as_str()).collect();
    let mut taken: BTreeSet<String> = BTreeSet::new();
    let mut share = Vec::new();
    for rel in &files {
        if let Some(to) = shared(rel, &names, &|| fs::File::open(top.join(rel)).and_then(|f| { let mut s = Vec::new(); f.take(256).read_to_end(&mut s)?; Ok(String::from_utf8_lossy(&s).into_owned()) }).unwrap_or_default())
            && taken.insert(to.clone())
        {
            share.push((rel.clone(), to));
        }
    }
    found.share = share;
    Ok(found)
}

/// Where a manual page or a shell's completions go, by the file's name: `rg.1`, `_rg`,
/// `rg.bash`, `complete/rg.fish`. Only of one of its programs.
fn shared(rel: &str, programs: &[&str], start: &dyn Fn() -> String) -> Option<String> {
    let name = leaf(rel);
    let of = |n: &str| programs.contains(&n);
    let page = name.strip_suffix(".gz").unwrap_or(name);
    if let Some((stem, section)) = page.rsplit_once('.')
        && section.len() == 1
        && section.as_bytes()[0].is_ascii_digit()
        && section != "0"
        // (`gh-pr-create.1` is gh's.)
        && programs.iter().any(|p| stem == *p || stem.strip_prefix(p).is_some_and(|r| r.starts_with(['-', '_'])))
    {
        return Some(format!("share/man/man{section}/{name}"));
    }
    let folder = dir_of(rel).to_ascii_lowercase();
    if let Some(p) = name.strip_prefix('_').filter(|p| of(p.strip_suffix(".zsh").unwrap_or(p))) {
        return start().contains("#compdef").then(|| format!("share/zsh/site-functions/_{}", p.strip_suffix(".zsh").unwrap_or(p)));
    }
    let (stem, ext) = name.rsplit_once('.')?;
    match ext {
        "fish" if of(stem) => Some(format!("share/fish/vendor_completions.d/{stem}.fish")),
        "bash" | "bash-completion" if of(stem) => Some(format!("share/bash-completion/completions/{stem}")),
        "zsh" if of(stem) && folder.contains("complet") => start().contains("#compdef").then(|| format!("share/zsh/site-functions/_{stem}")),
        _ => None,
    }
}

fn q(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// An Apple silicon Mac runs only signed code. A linker signs what it makes; a program built
/// for a Mac elsewhere may have no signature, and gets one here, ad hoc (it says who made it to
/// no one).
fn sign(top: &Path, programs: &[(String, String)]) -> Result<()> {
    if !(crate::index::MAC && crate::arch::ARM) {
        return Ok(());
    }
    for (name, rel) in programs {
        let at = top.join(rel);
        let codesign = |args: &[&str]| Command::new("/usr/bin/codesign").args(args).arg(&at).stdin(Stdio::null()).output().context("running codesign");
        let shown = codesign(&["--display"])?;
        if !shown.status.success() && String::from_utf8_lossy(&shown.stderr).contains("not signed at all") {
            let out = codesign(&["--force", "--sign", "-"])?;
            ensure!(out.status.success(), "couldn't sign {name}: {}", String::from_utf8_lossy(&out.stderr).trim());
            crate::say!("{name} has no signature, which macOS needs: signed here, ad hoc");
        }
    }
    Ok(())
}

/// The package of the download at `file` (called `asset`): its store path. `what`: as it's said,
/// `github:sharkdp/bat`.
pub fn build(cx: &Cx, what: &str, project: &str, version: &str, asset: &str, file: &Path) -> Result<String> {
    let plain = |n: &str| assets::plain_name(n, project, version);
    build_from(cx, what, project, version, asset, &|top| {
        let data = fs::read(file).with_context(|| format!("reading {}", file.display()))?;
        lay_out(asset, &data, &plain, top, &|| cx.tool("bzip2")).with_context(|| format!("unpacking {asset}"))
    })
}

/// The same of files that `lay` puts in the folder it's given (a Swift package's artifact bundle:
/// langs/swift.rs).
pub fn build_from(cx: &Cx, what: &str, project: &str, version: &str, asset: &str, lay: &dyn Fn(&Path) -> Result<()>) -> Result<String> {
    let store = cx.store;
    let work = crate::langs::Scratch::new("release")?;
    let tree = work.path().join("tree");
    // (By its whole address: two repositories of one name are two folders in a profile.)
    let own = crate::build::sanitize(&what.replace([':', '/'], "-"));
    let top = tree.join("opt").join(&own);
    let plain = |n: &str| assets::plain_name(n, project, version);
    lay(&top)?;
    let system = System::here();
    let found = find(&top, asset, project, &plain, system)?;
    for (_, rel) in &found.programs {
        fs::set_permissions(top.join(rel), fs::Permissions::from_mode(0o755))?;
    }
    sign(&top, &found.programs)?;
    let link = |at: &str, rel: &str| -> Result<()> {
        let to = tree.join(at);
        let up = "../".repeat(at.matches('/').count());
        fs::create_dir_all(to.parent().expect("in the tree"))?;
        std::os::unix::fs::symlink(format!("{up}opt/{own}/{rel}"), &to).with_context(|| format!("linking {at}"))
    };
    for (name, rel) in &found.programs {
        link(&format!("bin/{name}"), rel)?;
    }
    for (rel, to) in &found.share {
        link(to, rel)?;
    }
    let mut elves = crate::prefetch::Elves::default();
    if !system.mac {
        for rel in each_file(&top)? {
            let at = top.join(&rel);
            let mut head = [0u8; 4];
            if fs::File::open(&at).and_then(|mut f| f.read_exact(&mut head)).is_ok() && head == *b"\x7fELF" {
                elves.add(&rel, &fs::read(&at)?);
            }
        }
    }
    let name = format!("{}-{}", crate::build::sanitize(project), crate::build::sanitize(version));
    // A static program needs nothing of any distribution's: it's installed as it is.
    let linked = elves.any && (found.loads || !elves.needed.is_empty());
    if system.mac || !(linked || found.script) {
        return store.add_path(&tree, &name);
    }
    patched(cx, what, project, version, &tree, &top, found.script)
}

/// The tree with its programs patched to nixpkgs' loader and libraries, and its scripts' first
/// lines to its shells, in nami's build sandbox.
fn patched(cx: &Cx, what: &str, own: &str, version: &str, tree: &Path, top: &Path, script: bool) -> Result<String> {
    use crate::casks::on_linux::{lib_path, libraries, AUTO_PATCHELF};
    let store = cx.store;
    let mut libs = libraries(store, cx.index, what, top)?;
    if script {
        libs.push("bash".into());
    }
    let mut env = BTreeMap::new();
    let paths: Vec<String> = libs.iter().filter_map(|a| lib_path(cx.index, a)).collect();
    if !paths.is_empty() {
        store.realise(&paths)?;
        let dirs = crate::dlopen::lib_dirs(store, &paths)?;
        let icu: Vec<String> = libs.iter().filter(|a| *a == "icu").filter_map(|a| lib_path(cx.index, a)).collect();
        crate::dlopen::add(&mut env, &crate::dlopen::folders(store, top, &icu, &dirs)?);
    }
    let files = store.add_path(tree, &format!("{}-{}-files", crate::build::sanitize(own), crate::build::sanitize(version)))?;
    env.insert("files".into(), files.clone());
    env.insert("dontWrapQtApps".into(), "1".into());
    let mut job = Job::new(own, version, &format!("{AUTO_PATCHELF}mkdir -p \"$out\"\ncp -R --no-preserve=ownership \"$files\"/. \"$out\"/\nchmod -R u+w \"$out\"\n# {}\n", q(what)));
    job.libs = libs;
    job.inputs = vec![files];
    job.env = env;
    job.autopatch = true;
    job.strip = false; // a program may carry its code after its own end (Bun's, Deno's)
    let path = job.run(cx).with_context(|| format!("making {what}'s programs run with nixpkgs' libraries"))?;
    let at_start = crate::aur::make::loaded_by_programs(&store.phys(&path))?;
    let missing: Vec<String> = crate::prefetch::unresolved(store, &path)?.into_iter().filter(|(_, f)| at_start.is_empty() || at_start.contains(f)).map(|(l, f)| format!("{l} (needed by {f})")).collect();
    ensure!(missing.is_empty(), "{what} can't run here: {} can't be found", crate::tell::and_list(&missing));
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINUX: System = System { mac: false, arm: false };
    const M: System = System { mac: true, arm: true };

    /// An ELF header with one program header: its loader, or none.
    fn elf(machine: u16, loader: Option<&str>) -> Vec<u8> {
        let mut d = vec![0u8; 0x40 + 56];
        d[..6].copy_from_slice(b"\x7fELF\x02\x01");
        d[0x10] = 3;
        d[0x12..0x14].copy_from_slice(&machine.to_le_bytes());
        d[0x18] = 1;
        d[0x20] = 0x40;
        d[0x36] = 56;
        if let Some(l) = loader {
            d[0x38] = 1;
            d[0x40] = 3;
            let at = d.len() as u64;
            d[0x48..0x50].copy_from_slice(&at.to_le_bytes());
            d[0x60..0x68].copy_from_slice(&(l.len() as u64 + 1).to_le_bytes());
            d.extend(l.as_bytes());
            d.push(0);
        }
        d
    }

    fn mach_o(cpu: u32) -> Vec<u8> {
        let mut d = vec![0u8; 32];
        d[..4].copy_from_slice(&[0xcf, 0xfa, 0xed, 0xfe]);
        d[4..8].copy_from_slice(&cpu.to_le_bytes());
        d[12] = 2;
        d
    }

    fn tree(name: &str, files: &[(&str, Vec<u8>)]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("nami-release-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        for (rel, data) in files {
            let at = dir.join(rel);
            fs::create_dir_all(at.parent().unwrap()).unwrap();
            fs::write(at, data).unwrap();
        }
        dir
    }

    fn found(name: &str, project: &str, files: &[(&str, Vec<u8>)], system: System) -> Result<Found> {
        let dir = tree(name, files);
        let r = find(&dir, "x.tar.gz", project, &|n| assets::plain_name(n, project, "1.0"), system);
        fs::remove_dir_all(&dir).unwrap();
        r
    }

    #[test]
    fn what_a_file_is() {
        assert_eq!(kind("x", &elf(62, None), LINUX), Kind::Program);
        assert_eq!(kind("x", &elf(62, Some("/lib64/ld-linux-x86-64.so.2")), LINUX), Kind::Program);
        assert_eq!(kind("x", &elf(62, Some("/lib/ld-musl-x86_64.so.1")), LINUX), Kind::MuslProgram);
        assert_eq!(kind("x", &elf(183, None), LINUX), Kind::Other("64-bit ARM"));
        assert_eq!(kind("libx.so.1", &elf(62, None), LINUX), Kind::Neither);
        assert_eq!(kind("x", &elf(62, None), M), Kind::Other("Linux"));
        assert_eq!(kind("x", &mach_o(0x0100000c), M), Kind::Program);
        assert_eq!(kind("x", &mach_o(0x01000007), M), Kind::Other("Intel Macs"));
        assert_eq!(kind("x", &mach_o(0x0100000c), LINUX), Kind::Other("macOS"));
        assert_eq!(kind("x", b"#!/bin/sh\n", LINUX), Kind::Script);
        // A header cut short is no program, and no panic.
        for n in 0..elf(62, Some("/lib/ld-musl-x86_64.so.1")).len() {
            kind("x", &elf(62, Some("/lib/ld-musl-x86_64.so.1"))[..n], LINUX);
        }
    }

    #[test]
    fn programs_pages_and_completions() {
        let s = |t: &str| t.as_bytes().to_vec();
        let f = found("rg", "ripgrep", &[("rg", elf(62, None)), ("doc/rg.1", s(".TH")), ("complete/_rg", s("#compdef rg\n")), ("complete/rg.bash", s("x")), ("complete/rg.fish", s("x")), ("complete/_rg.ps1", s("x")), ("README.md", s("x")), ("install.sh", s("#!/bin/sh\n"))], LINUX).unwrap();
        assert_eq!(f.programs, [("rg".to_string(), "rg".to_string())], "not the installer beside it");
        assert!(!f.script);
        assert_eq!(
            f.share,
            [
                ("complete/_rg", "share/zsh/site-functions/_rg"),
                ("complete/rg.bash", "share/bash-completion/completions/rg"),
                ("complete/rg.fish", "share/fish/vendor_completions.d/rg.fish"),
                ("doc/rg.1", "share/man/man1/rg.1"),
            ]
            .map(|(a, b)| (a.to_string(), b.to_string()))
        );
        // `bin` before anything else, with its scripts; a library of its own is no program.
        let f = found("bin", "tool", &[("bin/tool", elf(62, None)), ("bin/tool-helper", s("#!/bin/sh\n")), ("lib/libtool.so.1", elf(62, None)), ("libexec/inner", elf(62, None)), ("share/man/man1/tool-run.1", s(".TH"))], LINUX).unwrap();
        assert_eq!(f.programs.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(), ["tool", "tool-helper"]);
        assert!(f.script);
        assert_eq!(f.share[0].1, "share/man/man1/tool-run.1");
        // Several at the top are all its own; one named for its system isn't run by that.
        let f = found("two", "age", &[("age", elf(62, None)), ("age-keygen", elf(62, None))], LINUX).unwrap();
        assert_eq!(f.programs.len(), 2);
        let f = found("yq", "yq", &[("yq_linux_amd64", elf(62, None)), ("yq.1", s(".TH"))], LINUX).unwrap();
        assert_eq!((f.programs[0].0.as_str(), f.share.len()), ("yq", 1));
    }

    #[test]
    fn what_isnt_for_here_is_said() {
        let e = found("arm", "x", &[("x", elf(183, None))], LINUX).unwrap_err().to_string();
        assert_eq!(e, "x.tar.gz has programs for 64-bit ARM alone, not for Linux on x86_64");
        let e = found("none", "x", &[("README", b"hi".to_vec())], LINUX).unwrap_err().to_string();
        assert_eq!(e, "x.tar.gz has no program in it");
        let e = found("musl", "x", &[("x", elf(62, Some("/lib/ld-musl-x86_64.so.1")))], LINUX).unwrap_err();
        assert!(e.is::<NeedsMusl>());
    }

    #[test]
    fn an_archive_never_leaves_its_folder() {
        // `../evil` in a tar, by hand: a header with that name, then its byte.
        let mut h = vec![0u8; 512];
        h[..7].copy_from_slice(b"../evil");
        h[100..107].copy_from_slice(b"0000644");
        h[124..135].copy_from_slice(b"00000000001");
        h[156] = b'0';
        h[257..262].copy_from_slice(b"ustar");
        h[148..156].fill(b' ');
        let sum: u32 = h.iter().map(|b| u32::from(*b)).sum();
        h[148..155].copy_from_slice(format!("{sum:06o}\0").as_bytes());
        let mut tar = h;
        tar.push(b'x');
        tar.resize(512 * 5, 0);
        let dir = std::env::temp_dir().join(format!("nami-release-evil-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let r = lay_out("evil.tar", &tar, &|n| n.to_string(), &dir.join("in"), &|| bail!("no bzip2"));
        assert!(!dir.join("evil").exists(), "{r:?}");
        let _ = fs::remove_dir_all(&dir);
        // A compressed program isn't written by a path of its own either.
        let gz = { let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast()); std::io::Write::write_all(&mut e, b"x").unwrap(); e.finish().unwrap() };
        assert!(lay_out("x.gz", &gz, &|_| "../x".to_string(), &dir.join("in"), &|| bail!("no bzip2")).is_err());
        let _ = fs::remove_dir_all(&dir);
    }
}
