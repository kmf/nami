//! What an image has in it, as plain data: store paths, files, people, environment, what starts.
//! Nothing here knows of layers or registries: [`super::oci`] writes it as a container image, and
//! another writer could make something else of it.

use std::collections::BTreeMap;
use std::path::PathBuf;

use anyhow::{Context, Result};

use crate::bundle::project::APP;

/// The person a container's program runs as. The number is distroless' `nonroot`: Kubernetes'
/// `runAsNonRoot` takes only a number.
pub const USER: User = User { name: "app", id: 65532, home: "/home/app" };

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct User {
    pub name: &'static str,
    pub id: u32,
    pub home: &'static str,
}

/// A store path in the image, with everything it refers to in there too.
#[derive(Debug, Clone)]
pub struct Package {
    /// `<hash>-nodejs-22.12.0`.
    pub base: String,
    /// Where it is on this computer.
    pub here: PathBuf,
    pub references: Vec<String>,
    pub nar_hash: String,
    pub size: u64,
    /// The name in the catalog, for one put in by name.
    pub listed: Option<String>,
    pub license: Option<String>,
}

impl Package {
    /// `nodejs-22.12.0`.
    pub fn name(&self) -> &str {
        self.base.get(33..).unwrap_or(&self.base)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Node {
    Folder,
    File(Data),
    Link(String),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Data {
    Bytes(Vec<u8>),
    /// A file on this computer, and its size.
    Here(PathBuf, u64),
}

/// A file, folder or link, at its path in the image. Folders above it needn't be listed.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub path: String,
    pub node: Node,
    pub mode: u32,
    /// The user and group it belongs to: 0 is root.
    pub owner: u32,
}

impl Item {
    pub fn size(&self) -> u64 {
        match &self.node {
            Node::File(Data::Bytes(b)) => b.len() as u64,
            Node::File(Data::Here(_, n)) => *n,
            _ => 0,
        }
    }

    pub fn folder(path: &str, mode: u32, owner: u32) -> Item {
        Item { path: path.into(), node: Node::Folder, mode, owner }
    }

    pub fn text(path: &str, text: String) -> Item {
        Item { path: path.into(), node: Node::File(Data::Bytes(text.into_bytes())), mode: 0o644, owner: 0 }
    }

    pub fn link(path: &str, to: &str) -> Item {
        Item { path: path.into(), node: Node::Link(to.into()), mode: 0o777, owner: 0 }
    }

    /// A file or link of this computer's, root's in the image and readable by all.
    pub fn of(path: String, here: PathBuf) -> Result<Item> {
        use std::os::unix::fs::PermissionsExt;
        let m = here.symlink_metadata().with_context(|| format!("reading {}", here.display()))?;
        if m.file_type().is_symlink() {
            let to = std::fs::read_link(&here)?;
            return Ok(Item::link(&path, &to.to_string_lossy()));
        }
        let mode = if m.permissions().mode() & 0o100 != 0 { 0o755 } else { 0o644 };
        Ok(Item { path, node: Node::File(Data::Here(here, m.len())), mode, owner: 0 })
    }
}

#[derive(Debug, Clone)]
pub struct Contents {
    pub name: String,
    pub version: Option<String>,
    /// `x86_64-linux`, `aarch64-linux`.
    pub system: &'static str,
    /// The closure of everything in it, by path.
    pub packages: Vec<Package>,
    /// What a program expects around it: /etc, /tmp, the user's home.
    pub base: Vec<Item>,
    /// The project's own, in /app.
    pub app: Vec<Item>,
    pub user: User,
    pub environment: BTreeMap<String, String>,
    /// The program and its arguments, started without a shell.
    pub entry: Vec<String>,
    /// The folder it starts in.
    pub dir: &'static str,
    /// org.opencontainers.image.*'s names, without that.
    pub labels: BTreeMap<String, String>,
    /// When it was made, in seconds: never the clock's.
    pub made: u64,
}

impl Contents {
    pub fn app_size(&self) -> u64 {
        self.app.iter().map(Item::size).sum()
    }

    pub fn size(&self) -> u64 {
        self.packages.iter().map(|p| p.size).sum::<u64>() + self.app_size() + self.base.iter().map(Item::size).sum::<u64>()
    }
}

/// The files around the program. `certificates` is the bundle in the store.
pub fn base(user: User, certificates: &str) -> Vec<Item> {
    let User { name, id, home } = user;
    let certs = |at: &str| Item::link(at, certificates);
    vec![
        Item::text("etc/passwd", format!("root:x:0:0:root:/root:/sbin/nologin\n{name}:x:{id}:{id}:{name}:{home}:/sbin/nologin\nnobody:x:65534:65534:nobody:/:/sbin/nologin\n")),
        Item::text("etc/group", format!("root:x:0:\n{name}:x:{id}:\nnogroup:x:65534:\n")),
        Item::text("etc/nsswitch.conf", "passwd: files\ngroup: files\nhosts: files dns\n".into()),
        certs("etc/ssl/certs/ca-certificates.crt"),
        certs("etc/ssl/certs/ca-bundle.crt"),
        certs("etc/ssl/cert.pem"),
        Item::folder(home.trim_start_matches('/'), 0o755, id),
        Item::folder("tmp", 0o1777, 0),
        Item::folder(APP.trim_start_matches('/'), 0o755, 0),
    ]
}
