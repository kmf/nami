//! Where `npm install -g` puts things with nixpkgs' Node.js. npm's default is the folder node is in,
//! which is in the store: read-only, and in some versions without the `lib` npm looks in, so that
//! even `npm -g ls` failed. nami puts a script in front of npm and npx, in its profiles and in a
//! project's environment. It has npm read a global npmrc whose prefix is `~/.local` (root's:
//! `/usr/local`, so that `sudo npm` writes in nobody's home). That's npm's lowest place but one: a
//! prefix in ~/.npmrc, npm_config_prefix and --prefix come before it. No variable is set for the
//! whole shell, so another node (nvm's, Homebrew's, the distribution's) keeps its own prefix.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use anyhow::Result;

use crate::store::Store;

pub const PROGRAMS: [&str; 2] = ["npm", "npx"];
/// Beside the scripts' folder in a profile, in it in a project.
const NPMRC: &str = ".npmrc-global";
const NPMRC_TEXT: &str = "; Made by nami: where npm install -g puts things. ~/.npmrc comes before this file.\nprefix=${NAMI_NPM_PREFIX}\n";

/// The file a store path leads to, links followed, as the store names it.
fn end_of(store: &Store, logical: &str) -> Option<String> {
    let mut cur = logical.to_string();
    for _ in 0..16 {
        let phys = store.phys(&cur);
        let meta = fs::symlink_metadata(&phys).ok()?;
        if !meta.file_type().is_symlink() {
            return meta.is_file().then_some(cur);
        }
        let target = fs::read_link(&phys).ok()?.to_string_lossy().into_owned();
        cur = if target.starts_with('/') { target } else { crate::profile::normalize(&format!("{}/{target}", cur.rsplit_once('/')?.0)) };
    }
    None
}

/// Whether `logical`, a program `name` in the store, is npm's own.
fn is_npms(store: &Store, logical: &str, name: &str) -> bool {
    logical.starts_with(crate::store::STORE_DIR) && end_of(store, logical).is_some_and(|f| f.ends_with(&format!("/lib/node_modules/npm/bin/{name}-cli.js")))
}

fn quoted(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// The script in front of `real`. In a build of `nami bundle` or `nami image`, for a home that
/// can't be written to, and where the person chose a prefix or a global npmrc, npm runs unchanged.
fn script(real: &str, npmrc: &Path) -> String {
    format!(
        r#"#!/bin/sh
# Made by nami: npm install -g puts things in ~/.local (root's in /usr/local), as nami's store is read-only.
if [ -z "${{NPM_CONFIG_PREFIX-}}${{npm_config_prefix-}}${{NPM_CONFIG_GLOBALCONFIG-}}${{npm_config_globalconfig-}}${{PREFIX-}}${{NAMI_BUNDLE_DIR-}}" ]; then
  if [ "$(id -u 2>/dev/null)" = 0 ]; then p=/usr/local; else p=${{HOME:+$HOME/.local}}; fi
  if [ -n "$p" ] && {{ [ -d "$p/lib" ] || mkdir -p "$p/lib" 2>/dev/null; }}; then
    export NAMI_NPM_PREFIX="$p" NPM_CONFIG_GLOBALCONFIG={npmrc}
  fi
fi
exec {real} "$@"
"#,
        npmrc = quoted(&npmrc.display().to_string()),
        real = quoted(real)
    )
}

fn put(at: &Path, text: &str, mode: u32) -> Result<()> {
    let new = at.with_file_name(format!("{}.new-{}", at.file_name().unwrap_or_default().to_string_lossy(), std::process::id()));
    let _ = fs::remove_file(&new);
    fs::write(&new, text)?;
    fs::set_permissions(&new, fs::Permissions::from_mode(mode))?;
    Ok(fs::rename(&new, at)?)
}

/// In a profile's `tree`, which will be at `place`: its links to npm and npx become the scripts.
/// A tree that has them already stays as it is.
pub fn in_tree(store: &Store, tree: &Path, place: &Path) -> Result<()> {
    let bin = tree.join("bin");
    if !bin.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        return Ok(());
    }
    for name in PROGRAMS {
        let at = bin.join(name);
        let Ok(real) = fs::read_link(&at).map(|t| t.to_string_lossy().into_owned()) else { continue };
        if is_npms(store, &real, name) {
            put(&tree.join(NPMRC), NPMRC_TEXT, 0o444)?;
            put(&at, &script(&real, &place.join(NPMRC)), 0o555)?;
        }
    }
    Ok(())
}

/// For a project: the folder with the scripts, first on its PATH, when its packages have npm.
pub fn for_project(store: &Store, dir: &Path, paths: &[String]) -> Option<PathBuf> {
    let found: Vec<(&str, String)> = PROGRAMS.into_iter().filter_map(|n| paths.iter().map(|p| format!("{p}/bin/{n}")).find(|l| store.phys(l).exists()).filter(|l| is_npms(store, l, n)).map(|l| (n, l))).collect();
    if found.is_empty() {
        return None;
    }
    let at = store.cache_dir().join("plates").join(crate::project::key(dir)).join("npm");
    let make = || -> Result<()> {
        fs::create_dir_all(&at)?;
        for n in PROGRAMS.into_iter().filter(|n| !found.iter().any(|(f, _)| f == n)) {
            let _ = fs::remove_file(at.join(n));
        }
        put(&at.join(NPMRC), NPMRC_TEXT, 0o444)?;
        for (n, real) in &found {
            put(&at.join(n), &script(real, &at.join(NPMRC)), 0o555)?;
        }
        Ok(())
    };
    // (A cache that can't be written: npm as it is.)
    make().ok().map(|()| at)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    /// nixpkgs' split packages: nodejs links to nodejs-slim's npm output; and another `npm`.
    fn store(name: &str) -> (PathBuf, Store) {
        let root = std::env::temp_dir().join(format!("nami-npm-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let s = |p: &str| root.join("nix/store").join(p);
        for d in ["a-node-npm/lib/node_modules/npm/bin", "a-node-npm/bin", "b-nodejs/bin", "c-other/bin"] {
            fs::create_dir_all(s(d)).unwrap();
        }
        for n in PROGRAMS {
            let cli = s(&format!("a-node-npm/lib/node_modules/npm/bin/{n}-cli.js"));
            fs::write(&cli, "#!/bin/sh\necho \"$NAMI_NPM_PREFIX|$NPM_CONFIG_GLOBALCONFIG|$*\"\n").unwrap();
            fs::set_permissions(&cli, fs::Permissions::from_mode(0o755)).unwrap();
            symlink(format!("../lib/node_modules/npm/bin/{n}-cli.js"), s(&format!("a-node-npm/bin/{n}"))).unwrap();
            symlink(format!("/nix/store/a-node-npm/bin/{n}"), s(&format!("b-nodejs/bin/{n}"))).unwrap();
        }
        fs::write(s("c-other/bin/npm"), "#!/bin/sh\n").unwrap();
        let store = Store::open_direct_readonly(&root).unwrap();
        (root, store)
    }

    #[test]
    fn npms_links_become_scripts_and_others_stay() {
        let (root, store) = store("tree");
        let tree = root.join("tree");
        fs::create_dir_all(tree.join("bin")).unwrap();
        for (n, to) in [("npm", "b-nodejs/bin/npm"), ("npx", "b-nodejs/bin/npx"), ("node", "b-nodejs/bin/node")] {
            symlink(format!("/nix/store/{to}"), tree.join("bin").join(n)).unwrap();
        }
        let place = Path::new("/nami/profiles/x-1");
        in_tree(&store, &tree, place).unwrap();
        let text = fs::read_to_string(tree.join("bin/npm")).unwrap();
        assert!(text.contains("exec '/nix/store/b-nodejs/bin/npm' \"$@\"") && text.contains("NPM_CONFIG_GLOBALCONFIG='/nami/profiles/x-1/.npmrc-global'"), "{text}");
        assert!(tree.join("bin/node").symlink_metadata().unwrap().file_type().is_symlink());
        assert!(fs::read_to_string(tree.join(NPMRC)).unwrap().contains("prefix=${NAMI_NPM_PREFIX}"));
        in_tree(&store, &tree, Path::new("/other")).unwrap();
        assert_eq!(fs::read_to_string(tree.join("bin/npm")).unwrap(), text, "done once");
        // Another package's npm is left alone.
        fs::remove_file(tree.join("bin/npm")).unwrap();
        symlink("/nix/store/c-other/bin/npm", tree.join("bin/npm")).unwrap();
        in_tree(&store, &tree, place).unwrap();
        assert!(tree.join("bin/npm").symlink_metadata().unwrap().file_type().is_symlink());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_choice_of_ones_own_comes_first() {
        let (root, _) = store("script");
        let real = root.join("nix/store/a-node-npm/bin/npm");
        let at = root.join("npm");
        put(&at, &script(&real.display().to_string(), Path::new("/x/rc")), 0o755).unwrap();
        let home = root.join("home");
        fs::create_dir_all(&home).unwrap();
        let run = |vars: &[(&str, &str)]| {
            let mut c = std::process::Command::new(&at);
            for k in ["PREFIX", "NAMI_BUNDLE_DIR", "NAMI_NPM_PREFIX", "NPM_CONFIG_PREFIX", "npm_config_prefix", "NPM_CONFIG_GLOBALCONFIG", "npm_config_globalconfig"] {
                c.env_remove(k);
            }
            String::from_utf8(c.args(["-g", "a b"]).env("HOME", &home).envs(vars.iter().copied()).output().unwrap().stdout).unwrap().trim().to_string()
        };
        // (Where the tests run as root, root's place; it's made only for a person here.)
        if !crate::profile::is_root() {
            assert_eq!(run(&[]), format!("{}|/x/rc|-g a b", home.join(".local").display()));
            assert!(home.join(".local/lib").is_dir());
        }
        for own in ["PREFIX", "NPM_CONFIG_PREFIX", "npm_config_prefix", "NAMI_BUNDLE_DIR"] {
            assert_eq!(run(&[(own, "/mine")]), "||-g a b", "{own}");
        }
        assert_eq!(run(&[("NPM_CONFIG_GLOBALCONFIG", "/mine/rc")]), "|/mine/rc|-g a b");
        if !crate::profile::is_root() {
            assert_eq!(run(&[("HOME", "/dev/null")]), "||-g a b", "a home that isn't a folder");
        }
        fs::remove_dir_all(&root).unwrap();
    }
}
