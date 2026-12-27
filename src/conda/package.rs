//! conda's archives made one folder that runs: each unpacked into the same prefix after what it
//! needs, in nami's build sandbox.
//!
//! - A conda package is built for a folder with a long name of its own, noted in its paths.json
//!   for each file that has it. That name is replaced by the store's: in text as it is, in a
//!   program or library within its string, the rest filled with NULs, so nothing moves.
//! - On Linux a program names a distribution's loader (/lib64/ld-linux-x86-64.so.2): it gets
//!   nixpkgs', so it runs with nixpkgs' glibc on every distribution, musl's too. Everything
//!   else it loads is conda's own, found by its rpath.
//! - On a Mac, what was changed is signed again, ad hoc (mac_build.rs).
//! - A `noarch` Python package goes into the environment's own site-packages, its commands made
//!   as conda makes them.
//! - Post-link scripts aren't run. An environment's activation scripts (`etc/conda/activate.d`)
//!   run once, here in the sandbox, and what they set goes into the programs' start.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{bail, ensure, Context, Result};
use serde_json::Value;

use super::System;
use crate::langs::{Cx, Job};

/// The folder conda-build's oldest packages were built for, when nothing says which.
const OLD_PLACEHOLDER: &str = "/opt/anaconda1anaconda2anaconda3";
/// The most of one `info/` file that's read.
const INFO_MAX: u64 = 256 << 20;

/// What nami reads of a package's own word on itself, its archive's `info/`.
#[derive(Debug, Default, Clone)]
pub struct Info {
    pub name: String,
    pub version: String,
    pub depends: Vec<String>,
    /// `noarch: python`: its modules go into the environment's site-packages.
    pub python: bool,
    /// For Python itself: where its modules are.
    pub site_packages: Option<String>,
    pub files: Vec<File>,
    /// Commands made for it: `black = black:patched_main`.
    pub entry_points: Vec<String>,
    pub summary: Option<String>,
    pub home: Option<String>,
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct File {
    pub path: String,
    /// The folder's name in it, and whether it's a program or library.
    pub prefix: Option<(String, bool)>,
}

impl Info {
    /// From an archive's `info/` files, by their names.
    fn of(files: &BTreeMap<String, Vec<u8>>) -> Result<Info> {
        let json = |n: &str| -> Result<Value> { files.get(n).map(|d| serde_json::from_slice(d).with_context(|| format!("reading its {n}"))).transpose().map(Option::unwrap_or_default) };
        let index = json("info/index.json")?;
        let s = |v: &Value, k: &str| v[k].as_str().map(str::trim).filter(|s| !s.is_empty()).map(String::from);
        let list = |v: &Value| v.as_array().into_iter().flatten().filter_map(|d| d.as_str().map(String::from)).collect::<Vec<_>>();
        let (link, about, paths) = (json("info/link.json")?, json("info/about.json")?, json("info/paths.json")?);
        let text = |n: &str| files.get(n).map(|d| String::from_utf8_lossy(d).into_owned()).unwrap_or_default();
        let mut out = Info {
            name: s(&index, "name").context("it has no name")?,
            version: s(&index, "version").unwrap_or_default(),
            depends: list(&index["depends"]),
            python: index["noarch"] == "python" || link["noarch"]["type"] == "python",
            site_packages: s(&index, "python_site_packages_path"),
            entry_points: list(&link["noarch"]["entry_points"]),
            summary: s(&about, "summary"),
            home: s(&about, "home").or_else(|| about["home"].as_array().and_then(|l| l.first()).and_then(|h| h.as_str()).map(String::from)),
            files: Vec::new(),
        };
        if let Some(l) = paths["paths"].as_array() {
            for p in l.iter().filter(|p| p["path_type"] != "directory") {
                let prefix = s(p, "prefix_placeholder").filter(|_| p["path_type"] != "softlink").map(|f| (f, p["file_mode"] == "binary"));
                out.files.push(File { path: s(p, "_path").context("a file with no name")?, prefix });
            }
        } else {
            // (From before paths.json: a list, and which of them have the folder's name.)
            let mut has: BTreeMap<String, (String, bool)> = BTreeMap::new();
            for l in text("info/has_prefix").lines().filter(|l| !l.trim().is_empty()) {
                let w: Vec<&str> = l.splitn(3, ' ').map(|w| w.trim().trim_matches('"')).collect();
                match w.as_slice() {
                    [folder, mode, path] if ["text", "binary"].contains(mode) => has.insert(path.to_string(), (folder.to_string(), *mode == "binary")),
                    _ => has.insert(l.trim().trim_matches('"').to_string(), (OLD_PLACEHOLDER.into(), false)),
                };
            }
            out.files = text("info/files").lines().map(str::trim).filter(|l| !l.is_empty()).map(|p| File { path: p.to_string(), prefix: has.get(p).cloned() }).collect();
        }
        for f in &out.files {
            ensure!(path_ok(&f.path), "{:?} isn't a place in a folder", f.path);
            ensure!(f.prefix.as_ref().is_none_or(|(p, _)| p.starts_with('/') && p.len() < 4096 && p.bytes().all(|b| b.is_ascii_alphanumeric() || b"/_-.+".contains(&b))), "{:?} isn't the name of a folder", f.prefix);
        }
        ensure!(out.site_packages.as_deref().is_none_or(path_ok), "{:?} isn't a place in a folder", out.site_packages);
        Ok(out)
    }

    /// A file's place in the environment: a `noarch` Python package's modules are the
    /// environment's Python's, its scripts in `bin`.
    fn place(&self, path: &str, site_packages: &str) -> String {
        match (self.python, path.strip_prefix("site-packages/"), path.strip_prefix("python-scripts/")) {
            (true, Some(r), _) => format!("{site_packages}/{r}"),
            (true, _, Some(r)) => format!("bin/{r}"),
            _ => path.to_string(),
        }
    }

    /// Its commands with their module and function: `("black", "black", "patched_main")`.
    fn commands(&self) -> Result<Vec<(String, String, String)>> {
        let word = |s: &str, more: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || more.as_bytes().contains(&b));
        self.entry_points
            .iter()
            .map(|e| {
                let (name, at) = e.split_once('=').with_context(|| format!("{e:?} isn't a command"))?;
                let (module, function) = at.split_once(':').with_context(|| format!("{e:?} isn't a command"))?;
                let (name, module, function) = (name.trim(), module.trim(), function.split('[').next().unwrap_or_default().trim());
                ensure!(word(name, "-.") && !name.starts_with(['-', '.']) && word(module, ".") && word(function, "."), "{e:?} isn't a command");
                Ok((name.to_string(), module.to_string(), function.to_string()))
            })
            .collect()
    }

    /// Its own programs, by name.
    pub fn programs(&self) -> Vec<String> {
        let mut out: Vec<String> = self.files.iter().filter_map(|f| self.place(&f.path, "").strip_prefix("bin/").filter(|n| !n.contains('/') && !n.starts_with('.')).map(String::from)).collect();
        out.extend(self.commands().unwrap_or_default().into_iter().map(|(n, _, _)| n));
        // (Compiled halves of Python scripts, Windows' names.)
        out.retain(|n| !n.ends_with(".pyc") && !n.ends_with(".bat") && !n.ends_with(".exe"));
        out.sort();
        out.dedup();
        out
    }

    /// Its script that conda runs as it's installed, if it has one.
    fn post_link(&self) -> bool {
        self.files.iter().any(|f| {
            let n = f.path.strip_prefix("bin/.").or(f.path.strip_prefix("Scripts/.")).unwrap_or_default();
            n == format!("{}-post-link.sh", self.name) || n == format!("{}-pre-link.sh", self.name)
        })
    }
}

fn path_ok(p: &str) -> bool {
    !p.is_empty() && !p.starts_with('/') && !p.contains(['\n', '\t', '\0']) && !p.split('/').any(|c| c.is_empty() || c == "." || c == "..")
}

/// Of an archive's files, those nami reads.
fn take_info(e: &crate::deb::Entry, r: &mut dyn Read, out: &mut BTreeMap<String, Vec<u8>>) -> Result<()> {
    if ["info/index.json", "info/paths.json", "info/link.json", "info/about.json", "info/has_prefix", "info/files"].contains(&e.path.as_str()) {
        let mut d = Vec::new();
        r.take(INFO_MAX).read_to_end(&mut d)?;
        out.insert(e.path.clone(), d);
    }
    Ok(())
}

/// A .conda's `info-*.tar.zst`.
fn unpack_info(data: impl Read) -> Result<BTreeMap<String, Vec<u8>>> {
    let mut out = BTreeMap::new();
    crate::deb::each_entry(zstd::stream::read::Decoder::new(data)?, |e, r| take_info(e, r, &mut out))?;
    Ok(out)
}

/// The `info/` files of the archive `data`: a .conda, or a .tar.bz2 from before.
fn info_files(name: &str, data: &[u8], bzip2: &dyn Fn() -> Result<std::path::PathBuf>) -> Result<BTreeMap<String, Vec<u8>>> {
    let mut out = BTreeMap::new();
    if name.ends_with(".conda") {
        crate::archive::each_in_zip(data, &mut |e, r| {
            if e.path.starts_with("info-") && e.path.ends_with(".tar.zst") {
                out = unpack_info(r)?;
            }
            Ok(())
        })?;
    } else {
        let mut child = Command::new(bzip2()?.join("bin/bzip2")).arg("-dc").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().context("running bzip2")?;
        let mut stdin = child.stdin.take().expect("piped");
        std::thread::scope(|s| {
            s.spawn(move || std::io::Write::write_all(&mut stdin, data));
            let mut unpacked = child.stdout.take().expect("piped");
            crate::deb::each_entry(&mut unpacked, |e, r| take_info(e, r, &mut out))?;
            // (A tar ends before its padding does: bzip2 isn't left with no one to write to.)
            std::io::copy(&mut unpacked, &mut std::io::sink()).map(drop).context("reading bzip2's end")
        })?;
        ensure!(child.wait()?.success(), "bzip2 couldn't unpack it");
    }
    Ok(out)
}

pub fn read(name: &str, data: &[u8], bzip2: &dyn Fn() -> Result<std::path::PathBuf>) -> Result<Info> {
    info_files(name, data, bzip2).and_then(|f| Info::of(&f)).with_context(|| format!("reading {name}"))
}

/// The same from a .conda's last bytes alone (`size`: the whole's), which its `info/` is nearly
/// always in: a zip's list of files is at its end, and says where each is.
pub fn read_end(name: &str, end: &[u8], size: u64) -> Result<Info> {
    let at = |o: usize, n: usize| -> Result<usize> { Ok(end.get(o..o.saturating_add(n)).context("cut short")?.iter().rev().fold(0, |x, b| (x << 8) | usize::from(*b))) };
    let start = usize::try_from(size)?.checked_sub(end.len()).context("it's longer than it should be")?;
    let last = end.windows(4).rposition(|w| w == b"PK\x05\x06").context("not a zip file")?;
    let mut o = at(last + 16, 4)?.checked_sub(start).context("its list of files is further up")?;
    while let Some(e) = crate::archive::zip_entry(end, o)? {
        if e.name.starts_with("info-") {
            ensure!(e.method == 0, "its info is compressed twice");
            let l = e.local.checked_sub(start).context("its info is further up")?;
            let from = l.saturating_add(30 + at(l.saturating_add(26), 2)? + at(l.saturating_add(28), 2)?);
            return unpack_info(end.get(from..from.saturating_add(e.size)).context("cut short")?).and_then(|f| Info::of(&f)).with_context(|| format!("reading {name}"));
        }
        o = e.next;
    }
    bail!("{name} has no info")
}

// ---------- the environment ----------

/// What the build does, worked out from the packages' own word.
#[derive(Debug, Default, PartialEq)]
pub struct Plan {
    /// A line for each archive: its number, its kind, where its Python's modules go.
    pub archives: Vec<Vec<String>>,
    /// For each: the files with the folder's name in them.
    pub prefixed: Vec<Vec<Vec<String>>>,
    /// Commands to make: name, module, function.
    pub commands: Vec<Vec<String>>,
    /// Linked into the profile: programs by name, and manual pages and completions with their places.
    pub programs: Vec<String>,
    pub share: Vec<Vec<String>>,
    /// Whether another package's programs are in the environment too: then it's in the programs' PATH.
    pub others: bool,
    pub notes: Vec<String>,
}

/// `wanted`'s environment, of these packages, each after what it needs.
pub fn plan(wanted: &str, infos: &[Info]) -> Result<Plan> {
    let python = infos.iter().find(|i| i.name == "python");
    let site_packages = python.map(|p| p.site_packages.clone().unwrap_or_else(|| format!("lib/python{}/site-packages", p.version.split('.').take(2).collect::<Vec<_>>().join("."))));
    let mut out = Plan::default();
    for (n, i) in infos.iter().enumerate() {
        ensure!(!i.python || site_packages.is_some(), "{} needs a Python, and none of the packages is one", i.name);
        let sp = site_packages.as_deref().unwrap_or_default();
        out.archives.push(vec![n.to_string(), if i.python { sp.to_string() } else { "-".into() }]);
        out.prefixed.push(i.files.iter().filter_map(|f| f.prefix.as_ref().map(|(p, binary)| vec![if *binary { "binary" } else { "text" }.to_string(), p.clone(), i.place(&f.path, sp)])).collect());
        for (name, module, function) in i.commands()? {
            out.commands.push(vec![name, module, function]);
        }
        if i.post_link() {
            out.notes.push(format!("{} has a script that conda runs after an install (post-link): nami doesn't run it", i.name));
        }
        if i.files.iter().any(|f| f.path.starts_with("etc/conda/env_vars.d/")) {
            out.notes.push(format!("{} sets environment variables in a way nami doesn't read (etc/conda/env_vars.d)", i.name));
        }
    }
    let main = infos.iter().find(|i| i.name == wanted).with_context(|| format!("{wanted} isn't among its packages"))?;
    // A package of nothing but needs (jupyter): the programs of those.
    let of: Vec<&Info> = if main.files.is_empty() && main.entry_points.is_empty() {
        let needs: BTreeSet<String> = main.depends.iter().filter_map(|d| super::version::Spec::parse(d)).map(|s| s.name).collect();
        infos.iter().filter(|i| needs.contains(&i.name) && i.name != "python").collect()
    } else {
        vec![main]
    };
    let mut programs: BTreeSet<String> = of.iter().flat_map(|i| i.programs()).collect();
    ensure!(!programs.is_empty(), "{}", no_programs(wanted));
    out.others = infos.iter().any(|i| i.programs().iter().any(|p| !programs.contains(p)));
    let names: Vec<&str> = programs.iter().map(String::as_str).collect();
    let mut taken = BTreeSet::new();
    for f in of.iter().flat_map(|i| &i.files) {
        if let Some(to) = shared(&f.path, &names).filter(|t| taken.insert(t.clone())) {
            out.share.push(vec![f.path.clone(), to]);
        }
    }
    out.programs = std::mem::take(&mut programs).into_iter().collect();
    Ok(out)
}

pub fn no_programs(name: &str) -> String {
    format!("conda:{name} has no programs: it's a library or data")
}

/// Where a manual page or a shell's completions go in the profile.
fn shared(path: &str, programs: &[&str]) -> Option<String> {
    let name = path.rsplit('/').next()?;
    if let Some(rest) = path.strip_prefix("share/man/").or(path.strip_prefix("man/")) {
        // (The programs' and files' pages, not a library's functions.)
        return (rest.split('/').count() == 2 && ["man1/", "man5/", "man7/", "man8/"].iter().any(|s| rest.starts_with(s))).then(|| format!("share/man/{rest}"));
    }
    for dir in ["share/zsh/site-functions/", "share/fish/vendor_completions.d/", "share/bash-completion/completions/"] {
        if path.strip_prefix(dir).is_some_and(|r| !r.contains('/')) {
            return Some(path.to_string());
        }
    }
    if path.strip_prefix("etc/bash_completion.d/").is_some_and(|r| !r.contains('/')) {
        // (bash-completion finds one by its program's name.)
        let stem = name.split('.').next().unwrap_or(name).trim_end_matches("-completion");
        return programs.contains(&stem).then(|| format!("share/bash-completion/completions/{stem}"));
    }
    None
}

/// The folder's name replaced in the files listed at `list` (`mode\tfolder\tpath` a line), each
/// read and written once. In a binary, what's shorter by the new name is filled with NULs at the
/// end of its string, as conda does.
const RELOCATE: &str = r#"function literal(s,  i, c, o) {
  o = ""
  for (i = 1; i <= length(s); i++) { c = substr(s, i, 1); o = o (c ~ /[A-Za-z0-9_\/]/ ? c : "[" c "]") }
  return o
}
function nuls(n,  o) { o = ""; while (n-- > 0) o = o "\0"; return o }
BEGIN {
  FS = "\t"
  while ((getline line < list) > 0) {
    split(line, f, "\t")
    mode = f[1]; from = f[2]; path = prefix "/" f[3]
    less = length(from) - length(prefix)
    if (mode == "binary" && less < 0) { print path ": built for a folder with a name of " length(from) " characters, and nami's has " length(prefix) > "/dev/stderr"; exit 1 }
    RS = literal(from); n = 0; out = ""; owed = 0; found = 0
    while ((getline part < path) > 0) {
      if (n++ && mode == "binary" && owed) {
        at = index(part, "\0")
        if (at) { part = substr(part, 1, at - 1) nuls(owed) substr(part, at); owed = 0 }
      }
      pieces[n] = part
      if (RT != "") { pieces[n] = pieces[n] prefix; found++; if (mode == "binary") owed += less }
    }
    close(path)
    RS = "\n"
    if (found) {
      printf "" > path
      for (i = 1; i <= n; i++) printf "%s", pieces[i] > path
      printf "%s", nuls(owed) > path
      close(path)
    }
    delete pieces
  }
}
"#;

/// The environment, made: the archives unpacked, their folder's name replaced, commands made,
/// and in $out/bin what the profile gets.
const SCRIPT: &str = r##"prefix=$out/opt/$NAMI_ENV
mkdir -p "$prefix/bin" "$out/bin"
cd "$NIX_BUILD_TOP"
while IFS=$'\t' read -r n modules archive; do
  [ -n "$n" ] || continue
  names=()
  if [ "$modules" != - ]; then
    mkdir -p "$prefix/$modules"
    names=(--transform "s,^\(\./\)\?site-packages/,$modules/,S" --transform 's,^\(\./\)\?python-scripts/,bin/,S')
  fi
  case $archive in
    *.conda)
      unzip -q -o "$archive" 'pkg-*.tar.zst' -d "zip$n"
      zstd -dc --long=31 "zip$n"/pkg-*.tar.zst | tar -x --no-same-owner "${names[@]}" -C "$prefix"
      rm -rf "zip$n" ;;
    *) bzip2 -dc "$archive" | tar -x --no-same-owner --anchored --exclude='info/*' --exclude='./info/*' "${names[@]}" -C "$prefix" ;;
  esac
  chmod -R u+w "$prefix"
  LC_ALL=C gawk -b -v prefix="$prefix" -v list=".prefixed-$n" -f .relocate.awk
  # An Apple silicon Mac runs only signed code, and what's changed isn't any more.
  if [ -n "${NAMI_SIGN:-}" ]; then
    while IFS=$'\t' read -r mode from path; do
      [ "$mode" = binary ] && [ -f "$prefix/$path" ] && [ ! -L "$prefix/$path" ] || continue
      ! /usr/bin/codesign --display "$prefix/$path" 2> /dev/null || /usr/bin/codesign --force --sign - --preserve-metadata=entitlements "$prefix/$path"
    done < ".prefixed-$n"
  fi
done < .archives

while IFS=$'\t' read -r name module function; do
  [ -n "$name" ] || continue
  printf '%s\n' "#!$prefix/bin/python" 'import re' 'import sys' '' "from $module import ${function%%.*}" '' "if __name__ == '__main__':" "    sys.argv[0] = re.sub(r'(-script\\.pyw?|\\.exe)?\$', '', sys.argv[0])" "    sys.exit($function())" > "$prefix/bin/$name"
  chmod +x "$prefix/bin/$name"
done < .commands

if [ -n "${NAMI_LOADER:-}" ]; then
  loader=$(cat "$NIX_CC/nix-support/dynamic-linker")
  while IFS= read -r -d "" f; do
    head=
    { LC_ALL=C IFS= read -r -n 4 head < "$f"; } 2>/dev/null || true
    [ "$head" = $'\x7fELF' ] || continue
    had=$(patchelf --print-interpreter "$f" 2>/dev/null) || continue
    case $had in "$NAMI_LOADER") patchelf --set-interpreter "$loader" "$f" ;; esac
  done < <(find "$prefix" -type f -perm /111 -print0)
  # A script's `#!/bin/bash` or `#!/usr/bin/env perl`: the environment's own, else nixpkgs' bash.
  HOST_PATH="$prefix/bin:${HOST_PATH:-}" patchShebangs --host "$prefix/bin" > /dev/null
fi

# Python's compiled modules hold their source's time, which the store has none of: made again, held
# to nothing. (Some of a package's files may be for another Python: those stay uncompiled.)
if [ -x "$prefix/bin/python" ] && [ -n "$NAMI_MODULES" ]; then
  HOME=$NIX_BUILD_TOP "$prefix/bin/python" -I -m compileall -q -f -j "${NIX_BUILD_CORES:-1}" --invalidation-mode unchecked-hash "$prefix/$(dirname "$NAMI_MODULES")" > /dev/null 2>&1 || true
fi

# What an environment's activation sets, found out once: the variables that are others after it.
: > .start
if ls "$prefix"/etc/conda/activate.d/*.sh > /dev/null 2>&1; then
  cat > .activate.sh <<'EOF'
set +eu
for f in "$CONDA_PREFIX"/etc/conda/activate.d/*.sh; do . "$f" > /dev/null; done
unset f
env -0 | LC_ALL=C sort -z
EOF
  had=(HOME=/nami-had-HOME CONDA_PREFIX="$prefix" CONDA_DEFAULT_ENV="$NAMI_ENV" CONDA_SHLVL=1 PATH="$prefix/bin:$PATH")
  for v in XDG_DATA_DIRS XDG_CONFIG_DIRS LD_LIBRARY_PATH DYLD_LIBRARY_PATH MANPATH PKG_CONFIG_PATH PYTHONPATH; do had+=("$v=/nami-had-$v"); done
  env -i "${had[@]}" "$BASH" -c 'env -0 | LC_ALL=C sort -z' > .before
  env -i "${had[@]}" "$BASH" .activate.sh > .after 2> .said || { cat .said >&2; exit 1; }
  LC_ALL=C comm -z -13 .before .after | while IFS= read -r -d "" kv; do
    k=${kv%%=*} v=${kv#*=}
    case $k in _|SHLVL|PWD|OLDPWD|PS1|CONDA_*|*CONDA_BACKUP*|BASH_FUNC*|*[!A-Za-z0-9_]*) continue ;; esac
    if [ "$k" = PATH ]; then v=${v/"$PATH"//nami-had-PATH}; fi
    v=${v//\'/\'\\\'\'}
    # (What the variable had is the person's own; with nothing in it, no empty folder in a list.)
    for h in PATH XDG_DATA_DIRS XDG_CONFIG_DIRS LD_LIBRARY_PATH DYLD_LIBRARY_PATH MANPATH PKG_CONFIG_PATH PYTHONPATH; do
      case $h in
        XDG_DATA_DIRS) d=":-/usr/local/share:/usr/share" ;;
        XDG_CONFIG_DIRS) d=":-/etc/xdg" ;;
        *) d= ;;
      esac
      if [ -n "$d" ]; then
        v=${v//\/nami-had-$h/"'\"\${$h$d}\"'"}
      else
        v=${v//:\/nami-had-$h/"'\"\${$h:+:\$$h}\"'"}
        v=${v//\/nami-had-$h:/"'\"\${$h:+\$$h:}\"'"}
        v=${v//\/nami-had-$h/"'\"\${$h-}\"'"}
      fi
    done
    v=${v//\/nami-had-HOME/"'\"\$HOME\"'"}
    printf "export %s='%s'\n" "$k" "$v" >> .start
  done
fi
if ! grep -q '^export PATH=' .start && [ -n "$NAMI_OTHERS" ]; then
  printf "export PATH='%s/bin'\"\${PATH:+:\$PATH}\"\n" "$prefix" >> .start
fi

while IFS= read -r name; do
  [ -n "$name" ] || continue
  [ -x "$prefix/bin/$name" ] && [ ! -d "$prefix/bin/$name" ] || continue
  if [ -s .start ]; then
    { echo "#!$NAMI_SH"; cat .start; printf 'exec "%s" "$@"\n' "$prefix/bin/$name"; } > "$out/bin/$name"
    chmod +x "$out/bin/$name"
  else
    ln -s "../opt/$NAMI_ENV/bin/$name" "$out/bin/$name"
  fi
done < .programs
while IFS=$'\t' read -r from to; do
  [ -n "$from" ] && [ -e "$prefix/$from" ] || continue
  mkdir -p "$out/$(dirname "$to")"
  ln -s "$prefix/$from" "$out/$to"
done < .share
"##;

/// The environment of these archives (store paths, each after what it needs): its store path.
pub fn build(cx: &Cx, name: &str, version: &str, archives: &[String]) -> Result<String> {
    let store = cx.store;
    let what = format!("conda:{name}");
    let mut infos = Vec::new();
    for a in archives {
        let file = crate::store::base_name(a).get(33..).unwrap_or_default().to_string();
        let data = fs::read(store.phys(a)).with_context(|| format!("reading {a}"))?;
        infos.push(read(&file, &data, &|| cx.tool("bzip2"))?);
    }
    let here = super::virtuals(Some(cx.index), System::here(), true);
    for i in &infos {
        for d in i.depends.iter().filter(|d| d.starts_with("__")) {
            let Some(s) = super::version::Spec::parse(d) else { continue };
            let have = here.iter().find(|v| v.name == s.name);
            if !have.and_then(|v| super::version::Version::parse(&v.version).map(|x| s.fits(&x, &v.build))).unwrap_or(false) {
                bail!("{what}: {} {} needs {}, and this computer has {}", i.name, i.version, d.trim_start_matches('_'), have.map_or("none".to_string(), |v| v.version.clone()));
            }
        }
    }
    let p = plan(name, &infos)?;
    for n in &p.notes {
        crate::say!("{what}: {n}");
    }
    let env = format!("conda-{}", crate::build::sanitize(name));
    let mut job = Job::new(&env, version, SCRIPT);
    job.tools = vec!["unzip".into(), "zstd".into()];
    job.strip = false;
    job.inputs = archives.to_vec();
    job.files = vec![
        (".relocate.awk".into(), RELOCATE.into()),
        (".archives".into(), crate::langs::lines(&p.archives.iter().zip(archives).map(|(l, a)| [l.clone(), vec![a.clone()]].concat()).collect::<Vec<_>>())),
        (".commands".into(), crate::langs::lines(&p.commands)),
        (".programs".into(), p.programs.iter().map(|n| format!("{n}\n")).collect()),
        (".share".into(), crate::langs::lines(&p.share)),
    ];
    for (n, l) in p.prefixed.iter().enumerate() {
        job.files.push((format!(".prefixed-{n}"), crate::langs::lines(l)));
    }
    let modules = infos.iter().find(|i| i.name == "python").map(|i| i.site_packages.clone().unwrap_or_else(|| format!("lib/python{}/site-packages", i.version.split('.').take(2).collect::<Vec<_>>().join("."))));
    job.env.insert("NAMI_ENV".into(), env.clone());
    job.env.insert("NAMI_MODULES".into(), modules.unwrap_or_default());
    job.env.insert("NAMI_OTHERS".into(), if p.others { "1" } else { "" }.into());
    // (stdenv's own fixing up is for what it built: it would shorten rpaths and strip.)
    job.env.insert("dontFixup".into(), "1".into());
    if crate::index::MAC {
        job.env.insert("NAMI_SH".into(), "/bin/sh".into());
        job.env.insert("NAMI_SIGN".into(), "1".into());
    } else {
        let bash = cx.program_path("bash")?;
        job.env.insert("NAMI_SH".into(), format!("{bash}/bin/bash"));
        job.env.insert("NAMI_LOADER".into(), if crate::arch::ARM { "/lib/ld-linux-aarch64.so.1" } else { "/lib64/ld-linux-x86-64.so.2" }.into());
        job.libs = vec!["bash".into()];
    }
    let path = job.run(cx).with_context(|| format!("{what} wasn't installed"))?;
    if !crate::index::MAC {
        check(&store.phys(&path), &env, &p.programs).with_context(|| format!("{what} wasn't installed"))?;
    }
    Ok(path)
}

/// Every library its programs load as they start is there: in the environment, or glibc's.
fn check(path: &Path, env: &str, programs: &[String]) -> Result<()> {
    let prefix = path.join("opt").join(env);
    let mut missing: BTreeMap<String, String> = BTreeMap::new();
    let mut seen: BTreeSet<std::path::PathBuf> = BTreeSet::new();
    for p in programs {
        // (By its real place: `$ORIGIN` is that.)
        let Ok(at) = fs::canonicalize(prefix.join("bin").join(p)) else { continue };
        let mut stack = vec![(at, Vec::<std::path::PathBuf>::new())];
        while let Some((at, above)) = stack.pop() {
            if !at.starts_with(path) || !seen.insert(at.clone()) {
                continue;
            }
            let mut head = [0u8; 4];
            if fs::File::open(&at).and_then(|mut f| f.read_exact(&mut head)).is_err() || head != *b"\x7fELF" {
                continue;
            }
            let Some(l) = crate::elf::linking(&fs::read(&at)?) else { continue };
            let origin = at.parent().map(|p| p.display().to_string()).unwrap_or_default();
            let of = |r: &Option<String>| r.iter().flat_map(|r| r.split(':')).filter(|d| !d.is_empty()).map(|d| std::path::PathBuf::from(d.replace("${ORIGIN}", &origin).replace("$ORIGIN", &origin))).collect::<Vec<_>>();
            // An rpath holds for what's loaded from there on too; a runpath for its own file.
            let (mut dirs, own) = (above.clone(), of(&l.runpath));
            if own.is_empty() {
                dirs.extend(of(&l.rpath));
            }
            for n in &l.needed {
                match own.iter().chain(&dirs).map(|d| d.join(n)).find(|f| f.exists()).and_then(|f| fs::canonicalize(f).ok()) {
                    Some(f) => stack.push((f, dirs.clone())),
                    None if crate::prefetch::is_glibc(n) => {}
                    None => drop(missing.entry(n.clone()).or_insert_with(|| at.strip_prefix(&prefix).unwrap_or(&at).display().to_string())),
                }
            }
        }
    }
    let said: Vec<String> = missing.iter().map(|(l, f)| format!("{l} (needed by {f})")).collect();
    ensure!(said.is_empty(), "{} can't be found among its packages", crate::tell::and_list(&said));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archive::tests::zip;
    use crate::deb::tests::tar;

    fn files(l: &[(&str, &str)]) -> BTreeMap<String, Vec<u8>> {
        l.iter().map(|(n, d)| (format!("info/{n}"), d.as_bytes().to_vec())).collect()
    }

    fn info(l: &[(&str, &str)]) -> Info {
        Info::of(&files(l)).unwrap()
    }

    /// `black`, a noarch Python tool, as conda-forge has it, shortened.
    fn black() -> Info {
        info(&[
            ("index.json", r#"{"name": "black", "version": "25.1.0", "noarch": "python", "depends": ["click >=8.0.0", "python >=3.10"], "license": "MIT"}"#),
            ("link.json", r#"{"noarch": {"entry_points": ["black = black:patched_main", "blackd = blackd:patched_main [d]"], "type": "python"}, "package_metadata_version": 1}"#),
            ("about.json", r#"{"summary": "The uncompromising code formatter.", "home": ["https://github.com/psf/black"]}"#),
            ("paths.json", r#"{"paths": [{"_path": "site-packages/black/__init__.py", "path_type": "hardlink"}, {"_path": "python-scripts/black-primer", "path_type": "hardlink", "file_mode": "text", "prefix_placeholder": "/home/conda/env_placehold"}]}"#),
        ])
    }

    fn python() -> Info {
        info(&[
            ("index.json", r#"{"name": "python", "version": "3.13.1", "python_site_packages_path": "lib/python3.13/site-packages"}"#),
            ("paths.json", r#"{"paths": [{"_path": "bin/python3.13", "path_type": "hardlink", "file_mode": "binary", "prefix_placeholder": "/home/conda/env_placehold"}, {"_path": "bin/python", "path_type": "softlink"}, {"_path": "bin/2to3.pyc", "path_type": "hardlink"}]}"#),
        ])
    }

    #[test]
    fn a_packages_own_word() {
        let b = black();
        assert!(b.python && b.home.as_deref() == Some("https://github.com/psf/black") && b.summary.is_some());
        assert_eq!(b.programs(), ["black", "black-primer", "blackd"]);
        assert_eq!(python().programs(), ["python", "python3.13"]);
        // From before paths.json.
        let old = info(&[("index.json", r#"{"name": "xz", "version": "5"}"#), ("files", "bin/xz\nlib/pkgconfig/lzma.pc\nbin/lzdiff\n"), ("has_prefix", "/opt/x_placehold binary bin/xz\n\"lib/pkgconfig/lzma.pc\"\n")]);
        assert_eq!(old.files[0].prefix, Some(("/opt/x_placehold".into(), true)));
        assert_eq!(old.files[1].prefix, Some((OLD_PLACEHOLDER.into(), false)));
        assert_eq!(old.files[2].prefix, None);
        for bad in [
            r#"{"paths": [{"_path": "../x"}]}"#,
            r#"{"paths": [{"_path": "/etc/x"}]}"#,
            r#"{"paths": [{"_path": "a\tb"}]}"#,
            r#"{"paths": [{"_path": "a", "path_type": "hardlink", "prefix_placeholder": "/x\n/y"}]}"#,
        ] {
            assert!(Info::of(&files(&[("index.json", r#"{"name": "x"}"#), ("paths.json", bad)])).is_err(), "{bad}");
        }
        let evil = info(&[("index.json", r#"{"name": "x", "noarch": "python"}"#), ("link.json", r#"{"noarch": {"entry_points": ["../x = os:system"]}}"#)]);
        assert!(evil.commands().is_err());
    }

    #[test]
    fn an_archive_of_each_kind_and_its_end() {
        let index = br#"{"name": "tool", "version": "1.0"}"#;
        let t = tar(&[("info/index.json", b'0', index, 0o644), ("info/files", b'0', b"bin/tool\n", 0o644), ("info/recipe/meta.yaml", b'0', b"x", 0o644)]);
        let z = |d: &[u8]| zstd::encode_all(d, 1).unwrap();
        let conda = zip(&[("metadata.json", b"{}"), ("pkg-tool-1.0-0.tar.zst", &z(&[0u8; 4096])), ("info-tool-1.0-0.tar.zst", &z(&t))]);
        let i = read("tool-1.0-0.conda", &conda, &|| bail!("none")).unwrap();
        assert_eq!((i.name.as_str(), i.programs()), ("tool", vec!["tool".to_string()]));
        assert!(read("tool-1.0-0.conda", b"PK", &|| bail!("none")).is_err());
        // The end alone, of a .conda as conda writes it: its parts stored, not compressed again.
        let (body, size) = stored(&[("metadata.json", b"{}"), ("pkg-tool-1.0-0.tar.zst", &[7u8; 9000]), ("info-tool-1.0-0.tar.zst", &z(&t))]);
        assert_eq!(read_end("tool-1.0-0.conda", &body[4000..], size).unwrap().name, "tool");
        assert_eq!(read("tool-1.0-0.conda", &body, &|| bail!("none")).unwrap().name, "tool");
        for cut in (4000..body.len()).step_by(7) {
            let _ = read_end("tool-1.0-0.conda", &body[cut..], size);
            let _ = read_end("tool-1.0-0.conda", &body[..cut], size);
        }
    }

    fn stored(files: &[(&str, &[u8])]) -> (Vec<u8>, u64) {
        let (mut body, mut dir) = (Vec::new(), Vec::new());
        for (n, d) in files {
            let (at, len, nlen) = ((body.len() as u32).to_le_bytes(), (d.len() as u64).to_le_bytes(), (n.len() as u16).to_le_bytes());
            // (Its sizes in the zip64 part, whatever they are.)
            let part = [[1, 0, 16, 0].as_slice(), &len, &len].concat();
            body.extend([b"PK\x03\x04".as_slice(), &[45, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0], &[0xff; 8], &nlen, &[20, 0], n.as_bytes(), &part, d].concat());
            dir.extend([b"PK\x01\x02".as_slice(), &[45, 3, 45, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0], &[0xff; 8], &nlen, &[20, 0], &[0; 10], &at, n.as_bytes(), &part].concat());
        }
        let at = (body.len() as u32).to_le_bytes();
        let n = (files.len() as u16).to_le_bytes();
        let len = (dir.len() as u32).to_le_bytes();
        body.extend(dir);
        body.extend([b"PK\x05\x06".as_slice(), &[0; 4], &n, &n, &len, &at, &[0, 0]].concat());
        let size = body.len() as u64;
        (body, size)
    }

    #[test]
    fn what_the_build_does() {
        let click = info(&[("index.json", r#"{"name": "click", "version": "8", "noarch": "python"}"#), ("paths.json", r#"{"paths": [{"_path": "site-packages/click/__init__.py", "path_type": "hardlink"}]}"#)]);
        let p = plan("black", &[python(), click.clone(), black()]).unwrap();
        assert_eq!(p.archives, [["0", "-"], ["1", "lib/python3.13/site-packages"], ["2", "lib/python3.13/site-packages"]]);
        assert_eq!(p.prefixed[0], [["binary", "/home/conda/env_placehold", "bin/python3.13"]]);
        assert_eq!(p.prefixed[2], [["text", "/home/conda/env_placehold", "bin/black-primer"]]);
        assert_eq!(p.commands[0], ["black", "black", "patched_main"]);
        assert_eq!((p.programs.as_slice(), p.others), (&["black".to_string(), "black-primer".into(), "blackd".into()][..], true));
        assert!(plan("black", &[click.clone(), black()]).is_err(), "no Python");
        let e = plan("click", &[python(), click]).unwrap_err().to_string();
        assert_eq!(e, "conda:click has no programs: it's a library or data");
        // A package of needs alone has their programs.
        let set = info(&[("index.json", r#"{"name": "set", "version": "1", "depends": ["black", "python"]}"#)]);
        assert_eq!(plan("set", &[python(), black(), set]).unwrap().programs, ["black", "black-primer", "blackd"]);
        // A post-link script is said, not run.
        let p = plan("tool", &[info(&[("index.json", r#"{"name": "tool", "version": "1"}"#), ("files", "bin/tool\nbin/.tool-post-link.sh\nshare/man/man1/tool.1\nshare/man/man3/tool.3\nshare/zsh/site-functions/_tool\netc/bash_completion.d/tool.sh")])]).unwrap();
        assert_eq!((p.programs.len(), p.others, p.notes.len()), (1, false, 1));
        assert_eq!(p.share.iter().map(|s| s[1].as_str()).collect::<Vec<_>>(), ["share/man/man1/tool.1", "share/zsh/site-functions/_tool", "share/bash-completion/completions/tool"]);
    }

    /// The very program the build runs, on files made here.
    #[test]
    fn a_folders_name_replaced() {
        if Command::new("gawk").arg("--version").output().is_err() {
            eprintln!("no gawk here: not tried");
            return;
        }
        let dir = std::env::temp_dir().join(format!("nami-conda-relocate-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("p")).unwrap();
        let old = format!("/home/conda/feedstock_root/{}", "placehold_".repeat(20));
        let prefix = dir.join("p").display().to_string();
        let write = |n: &str, d: &[u8]| fs::write(dir.join("p").join(n), d).unwrap();
        let bin = [b"\x7fELF\0\x01\xff\n".as_slice(), old.as_bytes(), b"/lib:", old.as_bytes(), b"/lib64\0next\0\0", old.as_bytes(), b"\0", old.as_bytes(), b"/etc"].concat();
        write("bin", &bin);
        write("text", format!("#!{old}/bin/python\nx = '{old}'\n").as_bytes());
        write("none", b"nothing\0of it\n");
        fs::write(dir.join("a.awk"), RELOCATE).unwrap();
        let run = |list: &str, prefix: &str| {
            fs::write(dir.join("list"), list).unwrap();
            Command::new("gawk").env("LC_ALL", "C").args(["-b", "-v", &format!("prefix={prefix}"), "-v"]).arg(format!("list={}", dir.join("list").display())).arg("-f").arg(dir.join("a.awk")).output().unwrap()
        };
        let list = format!("binary\t{old}\tbin\ntext\t{old}\ttext\nbinary\t{old}\tnone\ntext\t{old}\tgone\n");
        let out = run(&list, &prefix);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        let got = fs::read(dir.join("p/bin")).unwrap();
        assert_eq!(got.len(), bin.len(), "nothing moves in a binary");
        let less = old.len() - prefix.len();
        let want = [b"\x7fELF\0\x01\xff\n".as_slice(), prefix.as_bytes(), b"/lib:", prefix.as_bytes(), b"/lib64", &vec![0; 2 * less], b"\0next\0\0", prefix.as_bytes(), &vec![0; less], b"\0", prefix.as_bytes(), b"/etc", &vec![0; less]].concat();
        assert!(got == want, "{}", String::from_utf8_lossy(&got));
        assert_eq!(fs::read_to_string(dir.join("p/text")).unwrap(), format!("#!{prefix}/bin/python\nx = '{prefix}'\n"));
        assert_eq!(fs::read(dir.join("p/none")).unwrap(), b"nothing\0of it\n");
        assert!(run(&list, &prefix).status.success(), "again changes nothing");
        assert_eq!(fs::read(dir.join("p/bin")).unwrap(), got);
        // A folder's name longer than the one it was built for doesn't fit a binary.
        write("bin", b"/short\0");
        assert!(!run("binary\t/short\tbin\n", &prefix).status.success());
        fs::remove_dir_all(&dir).unwrap();
    }
}
