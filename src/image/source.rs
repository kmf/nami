//! The project's own files for an image: which of its folder go in, and what never does.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result};

use super::contents::Item;
use crate::bundle::project::APP;

/// A project's folder: the files git tracks, or all but those .gitignore names where it's no
/// repository.
pub struct Source {
    pub dir: PathBuf,
    /// Whether they're the ones git tracks.
    pub tracked: bool,
    /// Paths in it, in order.
    pub files: Vec<String>,
    /// What was left out, and why.
    pub left_out: Vec<(String, &'static str)>,
    /// Files git neither tracks nor ignores.
    pub untracked: Vec<String>,
    pub commit: Option<Commit>,
    /// Tracked files that aren't as the commit has them.
    pub changed: Vec<String>,
}

/// What the files are, when they're exactly a commit's.
#[derive(Debug, Clone, PartialEq)]
pub struct Commit {
    pub id: String,
    /// Its time, in seconds.
    pub time: u64,
    /// The repository's address on the web, from its `origin`.
    pub url: Option<String>,
}

fn git(dir: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let o = Command::new("git").arg("-C").arg(dir).args(args).stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
    o.status.success().then_some(o.stdout)
}

fn lines(out: Vec<u8>) -> Vec<String> {
    out.split(|b| *b == 0).filter(|l| !l.is_empty()).map(|l| String::from_utf8_lossy(l).into_owned()).collect()
}

impl Source {
    pub fn of(dir: &Path) -> Source {
        // Told by git where the folder is in a repository that has files of it.
        let tracked = git(dir, &["ls-files", "-z", "--recurse-submodules"]).or_else(|| git(dir, &["ls-files", "-z"])).map(lines).filter(|l| !l.is_empty());
        let is_tracked = tracked.is_some();
        let (all, untracked, commit) = match tracked {
            Some(l) => {
                let more = git(dir, &["ls-files", "-z", "--others", "--exclude-standard"]).map(lines).unwrap_or_default();
                (l, more, commit(dir))
            }
            None => (crate::globs::files(dir, "**", false), Vec::new(), None),
        };
        let mut s = Source { dir: dir.into(), tracked: is_tracked, files: Vec::new(), left_out: Vec::new(), changed: if is_tracked { changed(dir) } else { Vec::new() }, untracked: untracked.into_iter().filter(|f| !is_namis(f) && !is_an_image(&dir.join(f))).collect(), commit };
        for f in all {
            let at = dir.join(&f);
            // (Deleted but not yet committed so, or a submodule's folder.)
            let Ok(m) = at.symlink_metadata() else { continue };
            if m.is_dir() || is_namis(&f) || is_an_image(&at) {
                continue;
            }
            match secret(&f, &at) {
                Some(why) => s.left_out.push((f, why)),
                None => s.files.push(f),
            }
        }
        s.files.sort();
        s.files.dedup();
        s
    }

    /// A copy to build in, `to`: its files alone, each with its time, so Cargo compiles only what
    /// changed.
    pub fn copy_to(&self, to: &Path) -> Result<()> {
        if to.exists() {
            fs::remove_dir_all(to).with_context(|| format!("clearing {}", to.display()))?;
        }
        fs::create_dir_all(to)?;
        for f in &self.files {
            let (from, at) = (self.dir.join(f), to.join(f));
            fs::create_dir_all(at.parent().unwrap_or(to))?;
            let m = from.symlink_metadata()?;
            if m.file_type().is_symlink() {
                std::os::unix::fs::symlink(fs::read_link(&from)?, &at)?;
                continue;
            }
            fs::copy(&from, &at).with_context(|| format!("copying {f}"))?;
            fs::set_permissions(&at, fs::Permissions::from_mode(if m.permissions().mode() & 0o100 != 0 { 0o755 } else { 0o644 }))?;
            fs::File::options().write(true).open(&at)?.set_modified(m.modified()?)?;
        }
        Ok(())
    }

    pub fn items(&self) -> Result<Vec<Item>> {
        self.files.iter().map(|f| item(&self.dir, f)).collect()
    }
}

/// `file` of `dir`, at the same place in the app's folder.
pub fn item(dir: &Path, file: &str) -> Result<Item> {
    Item::of(format!("{}/{file}", APP.trim_start_matches('/')), dir.join(file))
}

/// Everything in `tree`, for the app's folder.
pub fn tree(tree: &Path) -> Result<Vec<Item>> {
    fn walk(top: &Path, below: &str, out: &mut Vec<Item>) -> Result<()> {
        let dir = top.join(below);
        for e in fs::read_dir(&dir).with_context(|| format!("reading {}", dir.display()))? {
            let e = e?;
            let name = e.file_name().to_string_lossy().into_owned();
            let path = if below.is_empty() { name } else { format!("{below}/{name}") };
            if e.file_type()?.is_dir() {
                walk(top, &path, out)?;
            } else {
                out.push(item(top, &path)?);
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    walk(tree, "", &mut out)?;
    out.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(out)
}

/// (Nothing outside the folder is in the image. A file git doesn't track isn't either.)
fn changed(dir: &Path) -> Vec<String> {
    git(dir, &["diff", "--name-only", "-z", "--relative", "HEAD", "--", "."]).map(lines).unwrap_or_default()
}

fn commit(dir: &Path) -> Option<Commit> {
    if !git(dir, &["status", "--porcelain", "--untracked-files=no", "--", "."])?.is_empty() {
        return None;
    }
    let out = String::from_utf8(git(dir, &["log", "-1", "--format=%H %ct"])?).ok()?;
    let (id, time) = out.trim().split_once(' ')?;
    let url = git(dir, &["remote", "get-url", "origin"]).and_then(|o| web_address(String::from_utf8_lossy(&o).trim()));
    Some(Commit { id: id.into(), time: time.parse().ok()?, url })
}

/// `git@github.com:ada/shop.git` as `https://github.com/ada/shop`, without a name or password in it.
pub fn web_address(remote: &str) -> Option<String> {
    let rest = match remote.split_once("://") {
        Some(("https" | "http" | "ssh" | "git", r)) => r.to_string(),
        Some(_) => return None,
        None => {
            let (host, path) = remote.split_once(':').filter(|(h, _)| !h.contains('/') && h.contains(['@', '.']))?;
            format!("{host}/{path}")
        }
    };
    let (host, path) = rest.split_once('/')?;
    let host = host.rsplit_once('@').map_or(host, |(_, h)| h);
    // (An ssh port isn't the web's.)
    let host = if remote.starts_with("https://") { host } else { host.split(':').next()? };
    let path = path.trim_matches('/').trim_end_matches(".git");
    (host.contains('.') && !path.is_empty() && !path.contains(['?', '#', '@'])).then(|| format!("https://{host}/{path}"))
}

/// nami's own files, and git's.
fn is_namis(f: &str) -> bool {
    let name = f.rsplit('/').next().unwrap_or(f);
    f.split('/').any(|p| [".git", ".nami", ".github"].contains(&p))
        || name.ends_with(".nami")
        || name.ends_with(".nami.yaml")
        || ["nami.lock", ".nami-recipients", ".gitignore", ".gitattributes", ".gitmodules", ".dockerignore"].contains(&name)
}

fn is_an_image(at: &Path) -> bool {
    use std::io::Read;
    let mut head = [0; 16];
    fs::File::open(at).and_then(|mut f| f.read_exact(&mut head)).is_ok() && super::oci::is_archive(&head)
}

/// Why `f`, the file at `at`, is a secret. None: nothing says it is.
pub fn secret(f: &str, at: &Path) -> Option<&'static str> {
    if let Some(why) = secret_name(f) {
        return Some(why);
    }
    const MOST: u64 = 4 << 20;
    let m = at.symlink_metadata().ok()?;
    let data = (m.is_file() && m.len() <= MOST).then(|| fs::read(at).ok()).flatten()?;
    secret_text(f, &String::from_utf8_lossy(&data))
}

/// The same of a file that isn't on the disk: `data` is what's in it.
pub fn secret_in(f: &str, data: &[u8]) -> Option<&'static str> {
    secret_name(f).or_else(|| secret_text(f, &String::from_utf8_lossy(data)))
}

fn secret_name(f: &str) -> Option<&'static str> {
    let name = f.rsplit('/').next().unwrap_or(f).to_ascii_lowercase();
    let example = ["example", "sample", "template", "dist", "defaults", "schema"].iter().any(|e| name.split('.').any(|p| p == *e));
    if !example && (name == ".env" || name.starts_with(".env.") || name.ends_with(".env") || name == ".envrc") {
        return Some("a file of environment variables, which may be secret");
    }
    if ["id_rsa", "id_dsa", "id_ecdsa", "id_ed25519"].contains(&name.as_str()) || [".p12", ".pfx", ".jks", ".keystore", ".kdbx", ".ppk"].iter().any(|e| name.ends_with(e)) {
        return Some("a private key");
    }
    let whole = f.to_ascii_lowercase();
    if [".netrc", "_netrc", ".pgpass", ".git-credentials", ".vault-token"].contains(&name.as_str()) || [".aws/credentials", ".docker/config.json", ".kube/config"].iter().any(|e| whole.ends_with(e)) {
        return Some("a file of passwords");
    }
    None
}

fn secret_text(f: &str, text: &str) -> Option<&'static str> {
    // A key, not a program that mentions how one starts: base64 follows (in JSON after `\n`).
    let mut rest = text;
    while let Some((_, after)) = rest.split_once("PRIVATE KEY-----") {
        let body = after.replace("\\n", "\n");
        if body.lines().filter(|l| l.trim().len() >= 40 && l.trim().bytes().all(|b| b.is_ascii_alphanumeric() || b"+/=".contains(&b))).count() > 0 {
            return Some("it has a private key in it");
        }
        rest = after;
    }
    if text.match_indices("AGE-SECRET-KEY-1").any(|(at, k)| text[at + k.len()..].bytes().take_while(u8::is_ascii_alphanumeric).count() >= 50) {
        return Some("it has a private key in it");
    }
    let name = f.rsplit('/').next().unwrap_or(f);
    let signs: &[&str] = match name {
        ".npmrc" => &["_authToken=", "_auth=", "_password="],
        ".yarnrc.yml" => &["npmAuthToken:", "npmAuthIdent:"],
        ".pypirc" => &["password"],
        _ => &[],
    };
    // (`${NPM_TOKEN}` names one that's elsewhere.)
    let written = |l: &str| signs.iter().any(|s| l.split_once(s).is_some_and(|(_, v)| !v.trim_matches(['"', '\'', ' ', '=', ':']).starts_with('$')));
    text.lines().any(written).then_some("it has a password or a token in it")
}

/// Whether a variable's name or value says it's secret.
pub fn secret_variable(name: &str, value: &str) -> bool {
    let n = name.to_ascii_uppercase();
    let named = ["TOKEN", "SECRET", "PASSWORD", "PASSWD", "PASSPHRASE", "SECRET_KEY", "API_KEY", "APIKEY", "PRIVATE_KEY", "ACCESS_KEY", "ENCRYPTION_KEY", "CREDENTIALS"].iter().any(|w| n == *w || n.ends_with(&format!("_{w}")));
    // postgres://ada:password@db/shop
    let in_address = value.split_once("://").and_then(|(_, r)| r.split('/').next()).and_then(|h| h.rsplit_once('@')).is_some_and(|(who, _)| who.split_once(':').is_some_and(|(_, p)| !p.is_empty()));
    (named && !value.is_empty()) || in_address
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_by_name_and_by_what_is_in_them() {
        for f in [".env", "web/.env.production", "prod.env", "keys/id_ed25519", "a.p12", ".aws/credentials", "x/.netrc", ".envrc"] {
            assert!(secret_name(f).is_some(), "{f}");
        }
        for f in [".env.example", "env.js", "src/environment.ts", "id_rsa.pub", "keystore.go", "config.json", "a.pem", ".env.local.sample"] {
            assert!(secret_name(f).is_none(), "{f}");
        }
        let body = "MIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcwggSjAgEAAoIBAQC7".to_string();
        // (In two parts: the text of a key anywhere in the source stops an export.)
        let begin = ["BEGIN ", "PRIVATE KEY-----"].concat();
        assert!(secret_text("a.pem", &format!("-----{begin}\n{body}\n-----END PRIVATE KEY-----\n")).is_some());
        assert!(secret_text("account.json", &format!("{{\"private_key\": \"-----{begin}\\n{body}\\n\"}}")).is_some());
        assert!(secret_text("a.pem", &format!("-----BEGIN CERTIFICATE-----\n{body}\n-----END CERTIFICATE-----\n")).is_none());
        assert!(secret_text("pem.go", "if strings.Contains(s, \"PRIVATE KEY-----\") {\n\treturn nil\n}\n").is_none());
        assert!(secret_text(".npmrc", "//registry.npmjs.org/:_authToken=npm_abc\n").is_some());
        assert!(secret_text(".npmrc", "//registry.npmjs.org/:_authToken=${NPM_TOKEN}\n").is_none());
        assert!(secret_text("README.md", "password: x").is_none());
        assert!(secret_text("k", &format!("AGE-SECRET-KEY-1{}", "Q".repeat(58))).is_some());
    }

    #[test]
    fn variables() {
        for (k, v) in [("API_TOKEN", "x"), ("DB_PASSWORD", "x"), ("DATABASE_URL", "postgres://ada:pw@db/shop"), ("SECRET_KEY", "x")] {
            assert!(secret_variable(k, v), "{k}");
        }
        for (k, v) in [("TOKEN_TTL", "3600"), ("NODE_ENV", "production"), ("DATABASE_URL", "postgres://db/shop"), ("API_TOKEN", ""), ("KEYBOARD", "dk"), ("HOMEPAGE", "https://ada.dev/@ada:x")] {
            assert!(!secret_variable(k, v), "{k}");
        }
    }

    #[test]
    fn web_addresses_have_no_password() {
        let is = |r: &str| web_address(r);
        assert_eq!(is("git@github.com:ada/shop.git").as_deref(), Some("https://github.com/ada/shop"));
        assert_eq!(is("https://ada:token@github.com/ada/shop.git").as_deref(), Some("https://github.com/ada/shop"));
        assert_eq!(is("ssh://git@git.ada.dev:2222/ada/shop").as_deref(), Some("https://git.ada.dev/ada/shop"));
        assert_eq!(is("/home/ada/shop"), None);
        assert_eq!(is("file:///home/ada/shop"), None);
    }

    #[test]
    fn a_projects_files() {
        let dir = std::env::temp_dir().join(format!("nami-image-source-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("public")).unwrap();
        for (f, t) in [("project.nami", ""), ("nami.lock", "{}"), ("server.js", "1"), ("public/index.html", "2"), (".env", "A=1"), (".gitignore", "*.log\n"), ("x.log", "3"), ("shop.tar", "oci-layout\0\0\0\0\0\0\0")] {
            fs::write(dir.join(f), t).unwrap();
        }
        let s = Source::of(&dir);
        assert_eq!(s.files, ["public/index.html", "server.js"]);
        assert_eq!(s.left_out.iter().map(|(f, _)| f.as_str()).collect::<Vec<_>>(), [".env"]);
        assert!(s.commit.is_none());
        // In a repository: what git tracks, and its commit while nothing's changed.
        let run = |args: &[&str]| assert!(Command::new("git").arg("-C").arg(&dir).args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"]).args(args).output().unwrap().status.success(), "{args:?}");
        run(&["init", "-q"]);
        run(&["add", "server.js", "project.nami"]);
        run(&["commit", "-qm", "x"]);
        let s = Source::of(&dir);
        assert_eq!(s.files, ["server.js"]);
        assert_eq!(s.untracked, [".env", ".gitignore", "public/index.html"].iter().filter(|f| **f != ".gitignore").map(|f| f.to_string()).collect::<Vec<_>>());
        assert!(s.commit.as_ref().is_some_and(|c| c.id.len() == 40 && c.time > 1));
        fs::write(dir.join("server.js"), "changed").unwrap();
        let now = Source::of(&dir);
        assert!(now.commit.is_none() && now.changed == ["server.js"]);
        let copy = dir.with_extension("copy");
        s.copy_to(&copy).unwrap();
        assert_eq!(tree(&copy).unwrap().iter().map(|i| i.path.as_str()).collect::<Vec<_>>(), ["app/server.js"]);
        fs::remove_dir_all(&dir).unwrap();
        fs::remove_dir_all(&copy).unwrap();
    }
}
