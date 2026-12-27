//! A tar stream that depends only on what's put in it: root's or a number's files, in order, all
//! from the same second (the Nix store's, which Python's compiled files are checked against).

use std::collections::HashSet;
use std::io::{Read, Write};
use std::path::Path;

use anyhow::{ensure, Context, Result};

use super::contents::{Data, Item, Node};

const BLOCK: usize = 512;
const MTIME: u64 = 1;

pub struct Tar<W: Write> {
    w: W,
    /// The folders written: each comes before what's in it, once.
    folders: HashSet<String>,
}

impl<W: Write> Tar<W> {
    pub fn new(w: W) -> Self {
        Tar { w, folders: HashSet::new() }
    }

    pub fn item(&mut self, i: &Item) -> Result<()> {
        let path = i.path.trim_matches('/');
        ensure!(!path.is_empty() && !path.split('/').any(|c| c.is_empty() || c == "." || c == ".."), "{:?} isn't a path in an image", i.path);
        self.above(path)?;
        match &i.node {
            Node::Folder => {
                if self.folders.insert(path.to_string()) {
                    self.header(format!("{path}/").as_bytes(), b'5', i.mode, i.owner, 0, b"")?;
                }
            }
            Node::Link(to) => self.header(path.as_bytes(), b'2', 0o777, i.owner, 0, to.as_bytes())?,
            Node::File(Data::Bytes(b)) => {
                self.header(path.as_bytes(), b'0', i.mode, i.owner, b.len() as u64, b"")?;
                self.data(&mut &b[..], b.len() as u64, path)?;
            }
            Node::File(Data::Here(at, size)) => self.file(path.as_bytes(), i.mode, i.owner, at, *size)?,
        }
        Ok(())
    }

    fn above(&mut self, path: &str) -> Result<()> {
        for (at, _) in path.match_indices('/') {
            if self.folders.insert(path[..at].to_string()) {
                self.header(format!("{}/", &path[..at]).as_bytes(), b'5', 0o755, 0, 0, b"")?;
            }
        }
        Ok(())
    }

    fn file(&mut self, path: &[u8], mode: u32, owner: u32, at: &Path, size: u64) -> Result<()> {
        let mut f = std::fs::File::open(at).with_context(|| format!("reading {}", at.display()))?;
        self.header(path, b'0', mode, owner, size, b"")?;
        self.data(&mut f, size, &at.display().to_string())
    }

    /// A store path as the store has it: root's, for reading alone.
    pub fn store_path(&mut self, base: &str, here: &Path) -> Result<()> {
        let path = format!("nix/store/{base}");
        self.above(&path)?;
        self.tree(path.into_bytes(), here)
    }

    fn tree(&mut self, path: Vec<u8>, here: &Path) -> Result<()> {
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::PermissionsExt;
        let m = here.symlink_metadata().with_context(|| format!("reading {}", here.display()))?;
        if m.file_type().is_symlink() {
            return self.header(&path, b'2', 0o777, 0, 0, std::fs::read_link(here)?.as_os_str().as_bytes());
        }
        if m.is_file() {
            return self.file(&path, if m.permissions().mode() & 0o100 != 0 { 0o555 } else { 0o444 }, 0, here, m.len());
        }
        ensure!(m.is_dir(), "{}: not a file, a folder or a link", here.display());
        self.header(&[&path[..], b"/"].concat(), b'5', 0o555, 0, 0, b"")?;
        let mut names = crate::nar::names_in(here)?;
        names.sort();
        for (name, on_disk) in names {
            self.tree([&path[..], b"/", &name].concat(), &here.join(on_disk))?;
        }
        Ok(())
    }

    /// For the archive around an image.
    pub fn plain(&mut self, path: &str, data: &mut impl Read, size: u64) -> Result<()> {
        self.header(path.as_bytes(), b'0', 0o644, 0, size, b"")?;
        self.data(data, size, path)
    }

    pub fn finish(mut self) -> Result<W> {
        self.w.write_all(&[0; BLOCK * 2])?;
        Ok(self.w)
    }

    fn data(&mut self, from: &mut impl Read, size: u64, what: &str) -> Result<()> {
        let n = std::io::copy(&mut from.by_ref().take(size), &mut self.w)?;
        ensure!(n == size && from.read(&mut [0])? == 0, "{what} changed while it was read");
        self.w.write_all(&[0; BLOCK][..(BLOCK - (size % BLOCK as u64) as usize) % BLOCK])?;
        Ok(())
    }

    /// Names that don't fit come first, in an entry of their own (GNU's), which every container
    /// runtime reads.
    fn header(&mut self, name: &[u8], kind: u8, mode: u32, owner: u32, size: u64, link: &[u8]) -> Result<()> {
        for (kind, text) in [(b'K', link), (b'L', name)] {
            if text.len() > 100 {
                self.block(b"././@LongLink", kind, 0o644, 0, text.len() as u64 + 1, b"")?;
                self.data(&mut text.chain(&[0u8][..]), text.len() as u64 + 1, "a name")?;
            }
        }
        self.block(name, kind, mode, owner, size, link)
    }

    fn block(&mut self, name: &[u8], kind: u8, mode: u32, owner: u32, size: u64, link: &[u8]) -> Result<()> {
        let mut h = [0u8; BLOCK];
        let mut put = |at: usize, len: usize, s: &[u8]| {
            let n = s.len().min(len);
            h[at..at + n].copy_from_slice(&s[..n]);
        };
        put(0, 100, name);
        put(100, 8, format!("{mode:07o}\0").as_bytes());
        put(108, 8, format!("{owner:07o}\0").as_bytes());
        put(116, 8, format!("{owner:07o}\0").as_bytes());
        put(136, 12, format!("{MTIME:011o}\0").as_bytes());
        put(148, 8, b"        ");
        put(156, 1, &[kind]);
        put(157, 100, link);
        put(257, 8, b"ustar  \0");
        if size < 0o100000000000 {
            put(124, 12, format!("{size:011o}\0").as_bytes());
        } else {
            // 8 GiB and more, in binary.
            put(124, 4, &[0x80, 0, 0, 0]);
            put(128, 8, &size.to_be_bytes());
        }
        let sum: u32 = h.iter().map(|b| u32::from(*b)).sum();
        h[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        self.w.write_all(&h)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_reads_back_and_is_the_same_each_time() {
        let dir = std::env::temp_dir().join(format!("nami-image-tar-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = dir.join("here");
        std::fs::create_dir_all(store.join("bin")).unwrap();
        std::fs::write(store.join("bin/x"), "x").unwrap();
        std::os::unix::fs::symlink("b".repeat(150), store.join("link")).unwrap();
        let make = || {
            let mut t = Tar::new(Vec::new());
            t.item(&Item::text("etc/passwd", "root\n".into())).unwrap();
            t.item(&Item::text(&format!("app/{}/x", "a".repeat(120)), "y".repeat(600))).unwrap();
            t.item(&Item::folder("home/app", 0o755, 65532)).unwrap();
            t.item(&Item::folder("tmp", 0o1777, 0)).unwrap();
            t.store_path("00000000000000000000000000000000-x-1", &store).unwrap();
            t.finish().unwrap()
        };
        let data = make();
        assert_eq!(data, make());
        assert_eq!(data.len() % BLOCK, 0);
        std::fs::write(dir.join("t.tar"), &data).unwrap();
        let out = std::process::Command::new("tar").env("TZ", "UTC0").env("LC_ALL", "C").args(["--numeric-owner", "-tvf"]).arg(dir.join("t.tar")).output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        for (mode, owner, name) in [("drwxr-xr-x", "0/0", "etc/"), ("-rw-r--r--", "0/0", "etc/passwd"), ("drwxr-xr-x", "65532/65532", "home/app/"), ("drwxrwxrwt", "0/0", "tmp/"), ("dr-xr-xr-x", "0/0", "nix/store/00000000000000000000000000000000-x-1/bin/"), ("-r--r--r--", "0/0", "nix/store/00000000000000000000000000000000-x-1/bin/x")] {
            // (A Mac's tar: `drwxr-xr-x  0 65532  65532  0 Jan  1  1970 home/app/`.)
            let ids: Vec<&str> = owner.split('/').collect();
            let said = |l: &str| if cfg!(target_os = "macos") { l.split_whitespace().skip(2).take(2).eq(ids.iter().copied()) && l.contains(" 1970 ") } else { l.contains(owner) && l.contains("1970-01-01 00:00") };
            assert!(text.lines().any(|l| l.starts_with(mode) && l.ends_with(name) && said(l)), "{mode} {owner} {name} in\n{text}");
        }
        assert!(text.contains(&"b".repeat(150)) && text.contains(&format!("app/{}/x", "a".repeat(120))));
        assert_eq!(text.matches(" nix/store/\n").count(), 1);
    }
}
