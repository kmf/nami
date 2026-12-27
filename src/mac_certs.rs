//! The certificates nixpkgs' programs verify HTTPS with on a Mac: `/nix/var/nami/ca-certificates.pem`,
//! made of `/etc/ssl/cert.pem` and the roots in macOS's SystemRootCertificates keychain, which has
//! ones the file lacks (SSL.com's ECC root). An administrator's own keychain isn't read: what's in it
//! isn't all trusted as a root.
//!
//! Root makes it: the installer (`nami os-update --set-up`), the daemon as it starts, and the
//! daily update; and again when one of the two has changed ([`make`]). Until then, and without it,
//! programs read `/etc/ssl/cert.pem` ([`file`]).

use std::collections::HashSet;
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{ensure, Context, Result};

/// Beside nami.sh, which names it too (install-mac.sh).
pub const BUNDLE: &str = "/nix/var/nami/ca-certificates.pem";
pub const APPLES: &str = "/etc/ssl/cert.pem";
const KEYCHAIN: &str = "/System/Library/Keychains/SystemRootCertificates.keychain";

/// The file for NIX_SSL_CERT_FILE; none when a Mac has neither.
pub fn file() -> Option<&'static str> {
    [BUNDLE, APPLES].into_iter().find(|f| Path::new(f).metadata().is_ok_and(|m| m.is_file() && m.len() > 0))
}

/// Each certificate in `texts`, once, in their order; whatever is between them is left out.
fn merged(texts: &[&str]) -> (String, usize) {
    const BEGIN: &str = "-----BEGIN CERTIFICATE-----";
    const END: &str = "-----END CERTIFICATE-----";
    let (mut out, mut seen) = (String::new(), HashSet::new());
    for t in texts {
        for part in t.split(BEGIN).skip(1) {
            let Some((body, _)) = part.split_once(END) else { continue };
            let body: String = body.split_whitespace().collect();
            if body.is_empty() || !body.bytes().all(|b| b.is_ascii_alphanumeric() || b"+/=".contains(&b)) || !seen.insert(body.clone()) {
                continue;
            }
            out += BEGIN;
            for line in body.as_bytes().chunks(64) {
                out.push('\n');
                out += std::str::from_utf8(line).unwrap_or_default();
            }
            out += &format!("\n{END}\n");
        }
    }
    (out, seen.len())
}

/// The file's first line: what it was made from, by size and time.
fn made_from(sources: &[&Path]) -> String {
    use std::os::unix::fs::MetadataExt;
    let each: Vec<String> = sources
        .iter()
        .map(|p| match p.metadata() {
            Ok(m) => format!("{} {} {}.{}", p.display(), m.len(), m.mtime(), m.mtime_nsec()),
            Err(_) => format!("{} -", p.display()),
        })
        .collect();
    format!("# Made by nami from {}\n", each.join(", "))
}

/// Makes `bundle` of `pem` and what `roots` reads from `keychain`, unless it's made of these
/// already. Whether it was made.
fn make(bundle: &Path, pem: &Path, keychain: &Path, roots: impl FnOnce() -> Result<String>) -> Result<bool> {
    use std::os::unix::fs::PermissionsExt;
    let head = made_from(&[pem, keychain]);
    if std::fs::read_to_string(bundle).is_ok_and(|t| t.starts_with(&head) && t.len() > head.len()) {
        return Ok(false);
    }
    let roots = roots()?;
    ensure!(merged(&[&roots]).1 > 0, "macOS's root certificates came out empty");
    let (text, _) = merged(&[&std::fs::read_to_string(pem).unwrap_or_default(), &roots]);
    let new = bundle.with_extension(format!("pem.new-{}", std::process::id()));
    let _ = std::fs::remove_file(&new);
    let done = std::fs::write(&new, head + &text).and_then(|()| std::fs::set_permissions(&new, std::fs::Permissions::from_mode(0o644))).and_then(|()| std::fs::rename(&new, bundle));
    if done.is_err() {
        let _ = std::fs::remove_file(&new);
    }
    done.with_context(|| format!("writing {}", bundle.display()))?;
    Ok(true)
}

fn keychain_roots() -> Result<String> {
    let out = Command::new("/usr/bin/security").args(["find-certificate", "-a", "-p", KEYCHAIN]).stdin(Stdio::null()).output().context("running security")?;
    ensure!(out.status.success(), "security find-certificate: {}", String::from_utf8_lossy(&out.stderr).trim());
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// [`make`] on this Mac, as root. A failure is said and stops nothing: the file there stays.
pub fn make_here(root: &Path) {
    if !crate::index::MAC || root != Path::new("/") || !crate::profile::is_root() || !Path::new("/nix/var/nami").is_dir() {
        return;
    }
    if let Err(e) = make(Path::new(BUNDLE), Path::new(APPLES), Path::new(KEYCHAIN), keychain_roots) {
        eprintln!("warning: nixpkgs' programs verify HTTPS with {APPLES} alone: {e:#}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pem(body: &str) -> String {
        format!("-----BEGIN CERTIFICATE-----\n{body}\n-----END CERTIFICATE-----\n")
    }

    #[test]
    fn made_of_both_once_and_again_when_one_changes() {
        use std::os::unix::fs::PermissionsExt;
        let d = std::env::temp_dir().join(format!("nami-mac-certs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let (bundle, apples, chain) = (d.join("ca-certificates.pem"), d.join("cert.pem"), d.join("roots.keychain"));
        let long = "A".repeat(100);
        std::fs::write(&apples, format!("### A root\nCertificate:\n  Data\n{}{}", pem(&long), pem("BBBB"))).unwrap();
        std::fs::write(&chain, "1").unwrap();
        // (The same certificate, its lines broken elsewhere.)
        let roots = || Ok(format!("{}{}", pem(&format!("{}\n{}", &long[..50], &long[50..])), pem("CC==")));
        assert!(make(&bundle, &apples, &chain, roots).unwrap());
        let text = std::fs::read_to_string(&bundle).unwrap();
        assert_eq!(text.matches("BEGIN CERTIFICATE").count(), 3, "{text}");
        assert!(text.starts_with("# Made by nami from ") && text.contains(&format!("{}\n{}\n", &long[..64], &long[64..])) && !text.contains("Data"));
        assert_eq!(bundle.metadata().unwrap().permissions().mode() & 0o777, 0o644);
        assert!(!make(&bundle, &apples, &chain, || panic!("nothing changed")).unwrap());
        // A macOS update changes the keychain. Unreadable, the file there stays.
        std::fs::write(&chain, "22").unwrap();
        assert!(make(&bundle, &apples, &chain, || Ok(String::new())).is_err());
        assert_eq!(std::fs::read_to_string(&bundle).unwrap(), text);
        assert!(make(&bundle, &apples, &chain, || Ok(pem("DDDD"))).unwrap());
        assert!(std::fs::read_to_string(&bundle).unwrap().contains("DDDD"));
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 3, "nothing left beside it");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn every_shell_names_the_same_files() {
        let sh = include_str!("../install-mac.sh");
        assert!(sh.contains(&format!("for _nami_c in {BUNDLE} {APPLES}; do")));
        assert!(crate::mac_shells::fallback_fish().contains(&format!("for f in {BUNDLE} {APPLES}\n")));
    }
}
