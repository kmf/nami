//! What macOS has instead of Linux's /proc and /etc/passwd. A Mac's people are in Directory
//! Services, not /etc/passwd, so getpwuid finds them.

#![cfg_attr(target_os = "linux", allow(dead_code))]

use std::ffi::{CStr, CString};
use std::path::{Path, PathBuf};

pub struct Account {
    pub name: String,
    pub uid: u32,
    pub gid: u32,
    #[allow(dead_code)]
    pub home: PathBuf,
}

pub fn euid() -> u32 {
    // SAFETY: no arguments, always succeeds.
    unsafe { libc::geteuid() }
}

fn account_of(pw: &libc::passwd) -> Option<Account> {
    // SAFETY: getpw*_r filled these in, pointing into our buffer.
    let name = unsafe { CStr::from_ptr(pw.pw_name) }.to_str().ok()?.to_string();
    let home = if pw.pw_dir.is_null() { PathBuf::new() } else { PathBuf::from(unsafe { CStr::from_ptr(pw.pw_dir) }.to_string_lossy().into_owned()) };
    Some(Account { name, uid: pw.pw_uid, gid: pw.pw_gid, home })
}

pub fn account_by_uid(uid: u32) -> Option<Account> {
    let mut pw: libc::passwd = unsafe { std::mem::zeroed() };
    let mut buf = vec![0 as libc::c_char; 16384];
    let mut out: *mut libc::passwd = std::ptr::null_mut();
    // SAFETY: the buffer and struct outlive the call; `out` is null or `&mut pw`.
    let rc = unsafe { libc::getpwuid_r(uid, &mut pw, buf.as_mut_ptr(), buf.len(), &mut out) };
    if rc != 0 || out.is_null() {
        return None;
    }
    account_of(&pw)
}

pub fn account_by_name(login: &str) -> Option<Account> {
    let c = CString::new(login).ok()?;
    let mut pw: libc::passwd = unsafe { std::mem::zeroed() };
    let mut buf = vec![0 as libc::c_char; 16384];
    let mut out: *mut libc::passwd = std::ptr::null_mut();
    // SAFETY: as above.
    let rc = unsafe { libc::getpwnam_r(c.as_ptr(), &mut pw, buf.as_mut_ptr(), buf.len(), &mut out) };
    if rc != 0 || out.is_null() {
        return None;
    }
    account_of(&pw)
}

/// Whose nami this is: their home. (The daemon has no $HOME, nor what it runs: the account's own
/// then.) Root's is never a person's: macOS's sudo keeps $HOME, and root would make folders there that
/// the person's nami can't write to, and take their settings files for root's.
pub fn home() -> Option<PathBuf> {
    let own = || account_by_uid(euid()).map(|a| a.home);
    let home = std::env::var_os("HOME").filter(|h| !h.is_empty()).map(PathBuf::from).or_else(own)?;
    let another = euid() == 0 && owner(&home).is_some_and(|u| u != 0);
    if another { own().or(Some(home)) } else { Some(home) }
}

/// The cache folder: $XDG_CACHE_HOME, else ~/.cache.
pub fn cache_home() -> Option<PathBuf> {
    let home = home();
    if let Some(home) = home.as_deref().filter(|h| h.is_absolute() && euid() != 0) {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| take_back(home, 0));
    }
    cache_home_in(std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from), home)
}

fn cache_home_in(cache: Option<PathBuf>, home: Option<PathBuf>) -> Option<PathBuf> {
    cache.filter(|p| p.is_absolute()).or_else(|| home.filter(|h| h.is_absolute()).map(|h| h.join(".cache")))
}

/// Whose a file or a folder is, not what a link leads to.
fn owner(p: &Path) -> Option<u32> {
    use std::os::unix::fs::MetadataExt;
    p.symlink_metadata().ok().map(|m| m.uid())
}

/// A folder of nami's in a person's home that nami made as root (up to 0.50.0, on a Mac) is put
/// aside, so that the person's nami can make theirs: ~/.cache/nami and ~/.local/state/nami. The
/// folders above it go with it when root made them for it alone. Only the folder it's in has to be
/// the person's for that. What was in it is root's, or downloaded again.
fn take_back(home: &Path, root: u32) {
    for parts in [&[".cache", "nami"][..], &[".local", "state", "nami"]] {
        let paths: Vec<PathBuf> = (1..=parts.len()).map(|n| home.join(parts[..n].iter().collect::<PathBuf>())).collect();
        let Some(top) = paths.iter().position(|p| owner(p) == Some(root)) else { continue };
        let alone = (top..parts.len() - 1).all(|n| std::fs::read_dir(&paths[n]).is_ok_and(|d| d.flatten().all(|e| e.file_name() == parts[n + 1])));
        if alone {
            put_aside(&paths[top]);
        }
    }
}

/// `nami` as `nami.root`, or gone when it's empty.
fn put_aside(p: &Path) {
    if std::fs::remove_dir(p).is_ok() {
        return;
    }
    let name = p.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let to = (0..100).map(|n| p.with_file_name(if n == 0 { format!("{name}.root") } else { format!("{name}.root-{n}") })).find(|t| t.symlink_metadata().is_err());
    if let Some(to) = to {
        let _ = std::fs::rename(p, to);
    }
}

/// Seconds and microseconds since 1970, so a reused pid isn't taken for it. None: no such
/// process.
#[cfg(target_os = "macos")]
pub fn process_start(pid: u32) -> Option<String> {
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // SAFETY: proc_pidinfo writes at most `size` bytes into `info`.
    let n = unsafe { libc::proc_pidinfo(pid as libc::c_int, libc::PROC_PIDTBSDINFO, 0, &mut info as *mut _ as *mut libc::c_void, size) };
    (n == size).then(|| format!("{}.{:06}", info.pbi_start_tvsec, info.pbi_start_tvusec))
}

#[cfg(not(target_os = "macos"))]
pub fn process_start(pid: u32) -> Option<String> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // After the name, which is in brackets and may have anything in it.
    stat.rsplit_once(')')?.1.split_whitespace().nth(19).map(String::from)
}

pub fn hostname() -> Option<String> {
    let mut buf = [0u8; 256];
    // SAFETY: gethostname writes at most buf.len() bytes.
    if unsafe { libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len()) } != 0 {
        return None;
    }
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    let name = String::from_utf8_lossy(&buf[..end]).trim().to_string();
    // A Mac says "ada-mbp.local".
    let name = name.strip_suffix(".local").map(str::to_string).unwrap_or(name);
    (!name.is_empty()).then_some(name)
}

/// A group's id by its name (a Mac's are in Directory Services too).
/// A group's name, by its id.
pub fn group_name(gid: u32) -> Option<String> {
    let mut gr: libc::group = unsafe { std::mem::zeroed() };
    let mut buf = vec![0 as libc::c_char; 16384];
    let mut out: *mut libc::group = std::ptr::null_mut();
    // SAFETY: the buffer and struct outlive the call; `out` is null or `&mut gr`.
    let rc = unsafe { libc::getgrgid_r(gid as libc::gid_t, &mut gr, buf.as_mut_ptr(), buf.len(), &mut out) };
    if rc != 0 || out.is_null() || gr.gr_name.is_null() {
        return None;
    }
    // SAFETY: getgrgid_r filled gr_name with a NUL-ended string in `buf`.
    Some(unsafe { std::ffi::CStr::from_ptr(gr.gr_name) }.to_string_lossy().into_owned())
}

pub fn group_id(name: &str) -> Option<u32> {
    let c = CString::new(name).ok()?;
    let mut gr: libc::group = unsafe { std::mem::zeroed() };
    let mut buf = vec![0 as libc::c_char; 16384];
    let mut out: *mut libc::group = std::ptr::null_mut();
    // SAFETY: the buffer and struct outlive the call; `out` is null or `&mut gr`.
    let rc = unsafe { libc::getgrnam_r(c.as_ptr(), &mut gr, buf.as_mut_ptr(), buf.len(), &mut out) };
    if rc != 0 || out.is_null() {
        return None;
    }
    Some(gr.gr_gid)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_root_and_this_process() {
        // Linux reads /etc/passwd, which a build's sandbox may not have.
        if cfg!(target_os = "macos") {
            let root = super::account_by_uid(0).expect("root");
            assert_eq!(root.name, "root");
            assert_eq!(super::account_by_name("root").map(|a| a.uid), Some(0));
            assert!(super::account_by_name("no-such-person-here").is_none());
        }
        let me = super::process_start(std::process::id()).expect("this process");
        assert_eq!(super::process_start(std::process::id()).as_deref(), Some(me.as_str()));
        assert!(super::hostname().is_some());
    }

    #[test]
    fn the_cache_without_a_home_in_the_environment() {
        let at = |c: Option<&str>, h: Option<&str>| cache_home_in(c.map(PathBuf::from), h.map(PathBuf::from));
        assert_eq!(at(Some("/c"), Some("/h")), Some("/c".into()));
        assert_eq!(at(Some("c"), Some("/h")), Some("/h/.cache".into()));
        assert_eq!(at(None, None), None);
        assert!(crate::sys::account_by_uid(crate::sys::euid()).is_some_and(|a| a.home.is_absolute()));
    }

    /// Root's folders are stood in for by the tests' own: whose they are is what's asked.
    #[test]
    fn a_cache_folder_root_made_is_put_aside() {
        let dir = std::env::temp_dir().join(format!("nami-cache-home-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let me = euid();
        // Somebody else's: left as it is.
        std::fs::create_dir_all(dir.join("a/.cache/nami/same")).unwrap();
        take_back(&dir.join("a"), me + 1);
        assert!(dir.join("a/.cache/nami/same").is_dir());
        // Only nami in ~/.cache: all of it aside, a second time too.
        for n in ["b/.cache.root/nami/same", "b/.cache.root-1/nami/same"] {
            std::fs::create_dir_all(dir.join("b/.cache/nami/same")).unwrap();
            take_back(&dir.join("b"), me);
            assert!(!dir.join("b/.cache").exists() && dir.join(n).is_dir(), "{n}");
        }
        // Other programs' caches there: never moved.
        std::fs::create_dir_all(dir.join("c/.cache/nami")).unwrap();
        std::fs::create_dir_all(dir.join("c/.cache/fontconfig")).unwrap();
        take_back(&dir.join("c"), me);
        assert!(dir.join("c/.cache/fontconfig").is_dir() && dir.join("c/.cache/nami").is_dir());
        // nami's state: ~/.local/state goes with it, but not a ~/.local with other things in it.
        std::fs::create_dir_all(dir.join("e/.local/state/nami/profile")).unwrap();
        take_back(&dir.join("e"), me);
        assert!(!dir.join("e/.local").exists() && dir.join("e/.local.root/state/nami/profile").is_dir());
        std::fs::create_dir_all(dir.join("f/.local/state/nami")).unwrap();
        std::fs::create_dir_all(dir.join("f/.local/share")).unwrap();
        take_back(&dir.join("f"), me);
        assert!(dir.join("f/.local/share").is_dir() && dir.join("f/.local/state/nami").is_dir());
        // Nothing there: nothing made.
        std::fs::create_dir_all(dir.join("d")).unwrap();
        take_back(&dir.join("d"), me);
        assert_eq!(std::fs::read_dir(dir.join("d")).unwrap().count(), 0);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
