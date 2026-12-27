//! Which file of a release is for a computer, by its name alone: its system, processor and C
//! library, as release tools write them. What isn't a program's download (a checksum, a
//! signature, a distribution's package, source code) is never one. Two files that fit equally
//! well are an error, never a guess.

/// A kind of computer nami runs on, as nami.lock names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct System {
    pub mac: bool,
    pub arm: bool,
}

impl System {
    pub const ALL: [System; 4] = [System { mac: false, arm: false }, System { mac: false, arm: true }, System { mac: true, arm: true }, System { mac: true, arm: false }];

    pub fn here() -> System {
        System { mac: crate::index::MAC, arm: crate::arch::ARM }
    }

    /// `x86_64-linux`, `aarch64-darwin`.
    pub fn name(self) -> &'static str {
        match (self.mac, self.arm) {
            (false, false) => "x86_64-linux",
            (false, true) => "aarch64-linux",
            (true, true) => "aarch64-darwin",
            (true, false) => "x86_64-darwin",
        }
    }

    pub fn said(self) -> &'static str {
        match (self.mac, self.arm) {
            (false, false) => "Linux on x86_64",
            (false, true) => "Linux on ARM",
            (true, true) => "macOS on Apple silicon",
            (true, false) => "macOS on Intel",
        }
    }
}

/// How a download is packed, by the end of its name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Format {
    /// The program itself.
    Bare,
    /// One file, compressed: `tool.gz`.
    Single,
    Zip,
    Tar,
}

const TARS: [&str; 10] = [".tar.gz", ".tgz", ".tar.xz", ".txz", ".tar.zst", ".tzst", ".tar.bz2", ".tbz2", ".tbz", ".tar"];
const SINGLES: [&str; 4] = [".gz", ".xz", ".zst", ".bz2"];

/// The name without what says how it's packed, how that is, and how good a choice it is among
/// the same file packed otherwise.
fn packed(name: &str) -> (&str, Format, i32) {
    let ends = |e: &str| name.len() > e.len() && name.is_char_boundary(name.len() - e.len()) && name[name.len() - e.len()..].eq_ignore_ascii_case(e);
    let cut = |e: &str| &name[..name.len() - e.len()];
    if let Some((i, e)) = TARS.iter().enumerate().find(|(_, e)| ends(e)) {
        return (cut(e), Format::Tar, 40 - i as i32);
    }
    if ends(".zip") {
        return (cut(".zip"), Format::Zip, 20);
    }
    if let Some((i, e)) = SINGLES.iter().enumerate().find(|(_, e)| ends(e)) {
        return (cut(e), Format::Single, 15 - i as i32);
    }
    (name, Format::Bare, 10)
}

pub fn format(name: &str) -> Format {
    packed(name).1
}

/// `name` without the end that says how it's packed.
pub fn unpacked_name(name: &str) -> &str {
    packed(name).0
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Word {
    /// How plain the word is: `macos` over `osx`, for the same file under two names.
    Linux,
    Mac(i32),
    OtherSystem,
    /// `x86_64`, and how plainly it's said (`64bit` is less so).
    X64(i32),
    Arm64,
    /// One file for a Mac's both processors.
    Universal,
    OtherProcessor,
    /// musl, or static: it needs no library of the computer's.
    Musl,
    Gnu,
    /// Said by most names, and saying nothing: `unknown`, `pc`, `bin`.
    Filler,
    Number,
    /// Never a program: `source`, `debug`, `checksums`.
    Never,
    Other,
}

/// A word of a name, and where it is in it.
type At = (Word, usize, usize);

fn word(w: &str) -> Word {
    match w {
        "linux" => Word::Linux,
        "macos" => Word::Mac(3),
        "darwin" => Word::Mac(2),
        "mac" | "apple" => Word::Mac(1),
        "osx" | "macosx" => Word::Mac(0),
        "windows" | "win" | "win32" | "win64" | "msvc" | "mingw" | "cygwin" | "freebsd" | "openbsd" | "netbsd" | "dragonfly" | "dragonflybsd" | "solaris" | "sunos" | "illumos" | "plan9" | "aix" | "android" | "androideabi" | "ios" | "wasm" | "wasm32" | "wasi" | "js" | "haiku" => Word::OtherSystem,
        "amd64" | "x64" => Word::X64(2),
        "64bit" | "x86_64" => Word::X64(if w == "64bit" { 1 } else { 2 }),
        "arm64" | "aarch64" | "armv8" | "arm64v8" => Word::Arm64,
        "universal" | "universal2" | "all" | "fat" => Word::Universal,
        "x86" | "i386" | "i486" | "i586" | "i686" | "386" | "32bit" | "x32" | "ia32" | "arm" | "armhf" | "armel" | "armv5" | "armv5te" | "armv6" | "armv6hf" | "armv6l" | "armv7" | "armv7l" | "armv7hf" | "ppc64" | "ppc64le" | "ppcle" | "powerpc" | "powerpc64" | "powerpc64le" | "s390x" | "s390" | "riscv64" | "riscv64gc" | "riscv64a23" | "riscv" | "mips" | "mipsle" | "mips64" | "mips64le" | "loong64" | "loongarch64" | "sparc64" => Word::OtherProcessor,
        "musl" | "static" | "alpine" => Word::Musl,
        "gnu" | "glibc" => Word::Gnu,
        "musleabi" | "musleabihf" | "gnueabi" | "gnueabihf" => Word::OtherProcessor,
        "unknown" | "pc" | "bin" | "binary" | "release" | "stable" | "os" | "bit" | "latest" => Word::Filler,
        "source" | "sources" | "src" | "vendor" | "vendored" | "debug" | "dbg" | "debuginfo" | "symbols" | "dsym" | "pdb" | "sbom" | "checksum" | "checksums" | "sha256sum" | "sha256sums" | "sha256" | "sha512" | "sha512sums" | "docs" | "licenses" | "attestation" | "provenance" | "signature" => Word::Never,
        _ if w.starts_with("glibc") && w[5..].bytes().all(|b| b.is_ascii_digit()) => Word::Gnu,
        _ if w.trim_start_matches('v').starts_with(|c: char| c.is_ascii_digit()) => Word::Number,
        _ => Word::Other,
    }
}

/// The words of `name`, in lower case, each with where it is in it: letters and digits between
/// anything else, but `x86_64` one word, and `linux64` two.
fn words(name: &str) -> Vec<At> {
    let lower = name.to_ascii_lowercase();
    let b = lower.as_bytes();
    let mut parts: Vec<(usize, usize)> = Vec::new();
    let mut at = 0;
    while at < b.len() {
        if !b[at].is_ascii_alphanumeric() {
            at += 1;
            continue;
        }
        let from = at;
        while at < b.len() && b[at].is_ascii_alphanumeric() {
            at += 1;
        }
        parts.push((from, at));
    }
    let mut out: Vec<At> = Vec::new();
    let mut i = 0;
    while i < parts.len() {
        let (from, to) = parts[i];
        let w = &lower[from..to];
        // Two words that are one name, with one character between.
        if let Some(&(f, t)) = parts.get(i + 1).filter(|(f, _)| *f == to + 1) {
            let joined = match (w, &lower[f..t]) {
                ("x86", "64") => Some(Word::X64(2)),
                ("aarch", "64") => Some(Word::Arm64),
                ("x86", "32") | ("ppcle" | "ppc" | "s390" | "riscv" | "mips", "64") => Some(Word::OtherProcessor),
                ("64", "bit") => Some(Word::X64(1)),
                ("32", "bit") => Some(Word::OtherProcessor),
                ("mac", "os") => Some(Word::Mac(3)),
                _ => None,
            };
            if let Some(j) = joined {
                out.push((j, from, t));
                i += 2;
                continue;
            }
        }
        i += 1;
        let known = word(w);
        if known != Word::Other {
            out.push((known, from, to));
            continue;
        }
        // `linux64`, `darwinarm64`, `macos13`.
        let fused = ["linux", "darwin", "macosx", "macos", "osx", "windows"].into_iter().find_map(|s| w.strip_prefix(s).map(|rest| (s, rest)));
        match fused {
            Some((s, rest)) => {
                let second = match rest {
                    "64" => Word::X64(1),
                    "32" => Word::OtherProcessor,
                    r => word(r),
                };
                if second == Word::Other {
                    out.push((Word::Other, from, to));
                } else {
                    out.push((word(s), from, from + s.len()));
                    out.push((second, from + s.len(), to));
                }
            }
            None => out.push((Word::Other, from, to)),
        }
    }
    out
}

/// What's left of an asset's name after the project's own name and the release's version.
fn less_project<'a>(stem: &'a str, project: &str, version: &str) -> (bool, std::borrow::Cow<'a, str>) {
    let own = stem.len() >= project.len() && stem.is_char_boundary(project.len()) && stem[..project.len()].eq_ignore_ascii_case(project) && !stem[project.len()..].starts_with(|c: char| c.is_ascii_alphanumeric());
    let rest = if own { &stem[project.len()..] } else { stem };
    if version.is_empty() || !rest.contains(version) {
        return (own, rest.into());
    }
    // (`_` for the version: its numbers are no processor's.)
    (own, rest.replacen(version, "_", 1).into())
}

/// Whether a name with no archive's end is a program itself: no `.txt`, `.deb` or `.sig`, but
/// `sops-v3.13.3.linux.amd64`, whose last part says a processor.
fn bare_program(stem: &str) -> bool {
    match stem.rsplit_once('.') {
        None => true,
        Some((_, last)) => !last.is_empty() && words(last).iter().all(|(w, ..)| !matches!(w, Word::Other | Word::Never | Word::Filler)),
    }
}

/// How well a file fits, best first: the more of these are higher, in this order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Fit {
    /// Fewer words that say it's something else of the project's (`-server`, `-baseline`).
    plain: i32,
    processor: i32,
    libc: i32,
    /// Fewer numbers besides the version (`macos10.10`, `gnu-2-17`).
    numbers: i32,
    system: i32,
    format: i32,
}

/// How `name` fits `system`; None when it isn't for it. `any`: no file of the release says a
/// system at all, so one that's the project's name alone will do.
fn fit(name: &str, project: &str, version: &str, system: System, musl: bool, any: bool) -> Option<Fit> {
    let (stem, format, order) = packed(name);
    if format == Format::Bare && !bare_program(stem) {
        return None;
    }
    let (own, rest) = less_project(stem, project, version);
    let words = words(&rest);
    let (mut os, mut processor, mut libc) = (None, None, 1);
    let (mut extra, mut numbers) = (0, 0);
    let mut last = None;
    for (w, from, to) in words {
        match w {
            Word::Never | Word::OtherSystem | Word::OtherProcessor => return None,
            Word::Linux if system.mac => return None,
            Word::Linux => os = Some(0),
            Word::Mac(_) if !system.mac => return None,
            Word::Mac(n) => os = Some(os.unwrap_or(0).max(n)),
            Word::X64(n) if !system.arm => processor = Some(1 + n),
            Word::Arm64 if system.arm => processor = Some(3),
            Word::X64(_) | Word::Arm64 => return None,
            Word::Universal => processor = Some(processor.unwrap_or(1)),
            Word::Musl if system.mac || !musl => return None,
            Word::Musl => libc = 2,
            Word::Gnu => libc = libc.min(0),
            Word::Filler => {}
            // `amd64v3`, `x86_64_v3`: only newer processors run it.
            Word::Number if matches!(last, Some(Word::X64(_))) && ["v2", "v3", "v4"].contains(&&rest[from..to]) => extra += 1,
            Word::Number => numbers += 1,
            Word::Other if ["amd64v2", "amd64v3", "amd64v4"].contains(&&rest[from..to]) => return None,
            Word::Other if rest[from..to].eq_ignore_ascii_case("amd64v1") && !system.arm => processor = Some(3),
            Word::Other => extra += 1,
        }
        last = Some(w);
    }
    // One that names no system: only where none does, and then only the project's own file.
    if os.is_none() && !(any && own && extra == 0) {
        return None;
    }
    let processor = match processor {
        Some(p) => p,
        // Without a processor: a Mac's may be for both, Linux's is x86_64. (Its contents say.)
        None if system.mac || !system.arm => 0,
        None => return None,
    };
    Some(Fit { plain: -extra, processor, libc, numbers: -numbers, system: os.unwrap_or(0), format: order })
}

/// A file of a release, as it's chosen among: its name, and its sha256 where that's known.
pub type Asset<'a> = (&'a str, Option<&'a str>);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Miss {
    /// No file is for this system.
    None,
    /// These fit equally well.
    Several(Vec<String>),
}

/// The file of a release that's for `system`. `project`: the repository's name. `musl`:
/// whether one linked against musl will do.
pub fn choose(assets: &[Asset], project: &str, version: &str, system: System, musl: bool) -> Result<usize, Miss> {
    let says_a_system = |name: &str| words(&less_project(packed(name).0, project, version).1).iter().any(|(w, ..)| matches!(w, Word::Linux | Word::Mac(_) | Word::OtherSystem));
    let any = !assets.iter().any(|(n, _)| says_a_system(n));
    let mut fits: Vec<(Fit, usize)> = assets.iter().enumerate().filter_map(|(i, (n, _))| Some((fit(n, project, version, system, musl, any)?, i))).collect();
    fits.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    let Some(&(best, first)) = fits.first() else { return Err(Miss::None) };
    let same: Vec<usize> = fits.iter().take_while(|(f, _)| *f == best).map(|(_, i)| *i).collect();
    // (One file under two names is no choice.)
    if same.len() > 1 && !(assets[first].1.is_some() && same.iter().all(|i| assets[*i].1 == assets[first].1)) {
        return Err(Miss::Several(same.iter().map(|i| assets[*i].0.to_string()).collect()));
    }
    Ok(first)
}

/// The release's files that may be a program's for some computer: what an error lists.
pub fn programs<'a>(assets: &[Asset<'a>]) -> Vec<&'a str> {
    assets
        .iter()
        .map(|(n, _)| *n)
        .filter(|n| {
            let (stem, format, _) = packed(n);
            (format != Format::Bare || bare_program(stem)) && !words(stem).iter().any(|(w, ..)| *w == Word::Never)
        })
        .collect()
}

/// A program's name without the system, processor and version around it: `yq_linux_amd64` is
/// yq, `shfmt_v3.15.0_linux_amd64` shfmt. One that says none of those is as it is.
pub fn plain_name(name: &str, project: &str, version: &str) -> String {
    let says = |w: &Word| matches!(w, Word::Linux | Word::Mac(_) | Word::X64(_) | Word::Arm64 | Word::Universal | Word::Musl | Word::Gnu);
    // Its own name first: `x86_64-linux-tool` isn't one, `rust-analyzer-x86_64-...` is.
    let (own, _) = less_project(name, project, "");
    let from = if own { project.len() } else { 0 };
    let version_at = (!version.is_empty()).then(|| name[from..].find(version).map(|i| from + i)).flatten();
    let all: Vec<At> = words(&name[from..]).into_iter().map(|(w, a, b)| (w, a + from, b + from)).collect();
    if !all.iter().any(|(w, ..)| says(w)) {
        return name.to_string();
    }
    let kept: Vec<&At> = all.iter().filter(|(w, a, _)| *w == Word::Other && version_at.is_none_or(|v| *a < v || *a >= v + version.len())).collect();
    let (start, end) = match (own, kept.first(), kept.last()) {
        (true, None, _) => (0, from),
        (true, _, Some((_, _, b))) => (0, *b),
        (_, Some((_, a, _)), Some((_, _, b))) => (*a, *b),
        _ => return project.to_string(),
    };
    // (A word of the system's between two of its own: only what's before it.)
    let end = all.iter().filter(|(w, a, _)| says(w) && *a > start && *a < end).map(|(_, a, _)| *a).min().unwrap_or(end);
    name[start..end].trim_matches(['-', '_', '.', ' ']).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The files of real releases, as GitHub listed them on 2026-12-27.
    fn recorded() -> serde_json::Map<String, serde_json::Value> {
        let file = format!("{}/tests/fixtures/releases/assets.json", env!("CARGO_MANIFEST_DIR"));
        serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap()
    }

    fn chosen(v: &serde_json::Value, repo: &str, system: System, musl: bool) -> Result<String, Miss> {
        let names: Vec<&str> = v["assets"].as_array().unwrap().iter().map(|a| a.as_str().unwrap()).collect();
        let assets: Vec<Asset> = names.iter().map(|n| (*n, None)).collect();
        let version = crate::foreign::update::tag_version(v["tag"].as_str().unwrap());
        choose(&assets, repo.rsplit('/').next().unwrap(), version, system, musl).map(|i| names[i].to_string())
    }

    /// Each release's file for x86_64 and ARM Linux, Apple silicon and Intel Macs.
    #[test]
    fn real_releases() {
        let all = recorded();
        let file = format!("{}/tests/fixtures/releases/chosen.tsv", env!("CARGO_MANIFEST_DIR"));
        let want = std::fs::read_to_string(file).unwrap();
        let mut wrong = Vec::new();
        let mut seen = 0;
        for line in want.lines().filter(|l| !l.is_empty() && !l.starts_with('#')) {
            let f: Vec<&str> = line.split('\t').collect();
            let v = all.get(f[0]).unwrap_or_else(|| panic!("{}: not recorded", f[0]));
            seen += 1;
            for (system, want) in System::ALL.into_iter().zip(&f[1..]) {
                let got = match chosen(v, f[0], system, true) {
                    Ok(n) => n,
                    Err(Miss::None) => "-".into(),
                    Err(Miss::Several(l)) => format!("several: {}", l.join(" ")),
                };
                if got != *want {
                    wrong.push(format!("{} for {}: {got}, not {want}", f[0], system.name()));
                }
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
        assert_eq!(seen, all.len(), "every recorded release has its line");
        assert!(seen >= 40);
    }

    #[test]
    fn without_musl_the_next_best() {
        let all = recorded();
        let linux = System::ALL[0];
        assert_eq!(chosen(&all["oven-sh/bun"], "oven-sh/bun", linux, false).unwrap(), "bun-linux-x64.zip");
        assert_eq!(chosen(&all["sharkdp/bat"], "sharkdp/bat", linux, false).unwrap(), "bat-v0.27.0-x86_64-unknown-linux-gnu.tar.gz");
        assert_eq!(chosen(&all["jj-vcs/jj"], "jj-vcs/jj", linux, false), Err(Miss::None));
    }

    #[test]
    fn a_tie_is_no_choice() {
        let linux = System::ALL[0];
        let two = [("tool-red-linux-amd64.tar.gz", None), ("tool-blue-linux-amd64.tar.gz", None)];
        assert_eq!(choose(&two, "tool", "1.0", linux, true), Err(Miss::Several(vec![two[0].0.into(), two[1].0.into()])));
        // One file under two names is one.
        let same = [("tool-red-linux-amd64.tar.gz", Some("aa")), ("tool-blue-linux-amd64.tar.gz", Some("aa"))];
        assert_eq!(choose(&same, "tool", "1.0", linux, true), Ok(0));
        // And without a system in any name, only the project's own.
        assert_eq!(choose(&[("tool", None), ("tool-arm64", None), ("tool.sha256", None), ("notes.txt", None)], "tool", "1.0", linux, true), Ok(0));
        assert_eq!(choose(&[("other", None), ("tool-extra", None)], "tool", "1.0", linux, true), Err(Miss::None));
        assert_eq!(choose(&[("tool-1.0.deb", None), ("tool-1.0-1.x86_64.rpm", None), ("tool_linux_amd64.tar.gz.sig", None), ("tool_linux_amd64.apk", None), ("tool-linux.msi", None), ("tool_linux_amd64.sbom.json", None)], "tool", "1.0", linux, true), Err(Miss::None));
        // Only a processor nami can't count on, or another one.
        assert_eq!(choose(&[("tool-linux-amd64v3.tar.gz", None), ("tool-linux-armv7.tar.gz", None)], "tool", "1.0", linux, true), Err(Miss::None));
    }

    #[test]
    fn programs_by_their_plain_names() {
        for (name, project, version, want) in [
            ("yq_linux_amd64", "yq", "4.55.1", "yq"),
            ("shfmt_v3.15.0_linux_amd64", "sh", "3.15.0", "shfmt"),
            ("sops-v3.13.3.linux.amd64", "sops", "3.13.3", "sops"),
            ("direnv.linux-amd64", "direnv", "2.38.2", "direnv"),
            ("jq-linux64", "jq", "1.8.2", "jq"),
            ("rust-analyzer-x86_64-unknown-linux-musl", "rust-analyzer", "2026-12-21", "rust-analyzer"),
            ("restic_0.20.0_linux_amd64", "restic", "0.20.0", "restic"),
            ("k0sctl-linux-x64", "k0sctl", "0.20.0", "k0sctl"),
            ("x86_64-linux-tool", "repo", "1.0", "tool"),
            ("linux-amd64", "repo", "1.0", "repo"),
            ("tool-server-linux-amd64", "tool", "1.0", "tool-server"),
            ("age-keygen", "age", "1.4.0", "age-keygen"),
            ("lua-language-server", "lua-language-server", "3.19.4", "lua-language-server"),
            ("protoc", "protobuf", "37.1", "protoc"),
        ] {
            assert_eq!(plain_name(name, project, version), want, "{name}");
        }
    }
}
