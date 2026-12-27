//! [`Contents`] written as an OCI image: layers, configuration, manifest and index, as blobs in a
//! folder, and the archive that carries them. The same contents give the same bytes anywhere.
//!
//! Layers are gzip: every registry, Docker, containerd, Podman and image scanner reads it, while
//! zstd needs Docker 23 to load and is refused by some registries.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

use anyhow::{Context, Result};
use serde_json::{json, Value};
use sha2::{Digest as _, Sha256};

use super::contents::{Contents, Package};
use super::tar::Tar;

/// A container's file system is one mount of all its layers, and overlayfs as Docker uses it takes
/// 127. Layers a person adds on top (`FROM shop`) need room too.
const OWN_LAYERS: usize = 80;
/// Smaller store paths share layers: each layer is a request of its own when it's pulled.
const OWN_FROM: u64 = 512 * 1024;
const SHARED_LAYERS: usize = 8;

const LAYER: &str = "application/vnd.oci.image.layer.v1.tar+gzip";
const CONFIG: &str = "application/vnd.oci.image.config.v1+json";
pub const MANIFEST: &str = "application/vnd.oci.image.manifest.v1+json";
pub const INDEX: &str = "application/vnd.oci.image.index.v1+json";

#[derive(Debug, Clone, PartialEq)]
pub struct Blob {
    /// `sha256:...`.
    pub digest: String,
    pub size: u64,
}

#[derive(Debug, Clone)]
pub struct Layer {
    pub blob: Blob,
    /// Of the tar stream, before it's compressed.
    diff_id: String,
    pub about: String,
    /// What's in it, unpacked.
    pub unpacked: u64,
}

/// One processor's image.
#[derive(Debug, Clone)]
pub struct Image {
    pub system: &'static str,
    pub manifest: Blob,
    config: Blob,
    pub layers: Vec<Layer>,
}

impl Image {
    pub fn size(&self) -> u64 {
        self.layers.iter().map(|l| l.blob.size).sum::<u64>() + self.config.size + self.manifest.size
    }

    /// Everything the manifest names.
    pub fn blobs(&self) -> impl Iterator<Item = &Blob> {
        self.layers.iter().map(|l| &l.blob).chain([&self.config])
    }
}

/// What was made: blobs in `folder`, and the manifest (or the index of several) that names them.
pub struct Made {
    pub folder: PathBuf,
    pub images: Vec<Image>,
    /// What a tag points to.
    pub top: Blob,
    pub media_type: &'static str,
}

impl Made {
    pub fn file(&self, digest: &str) -> PathBuf {
        file_of(&self.folder, digest)
    }
}

fn file_of(folder: &Path, digest: &str) -> PathBuf {
    folder.join(digest.trim_start_matches("sha256:"))
}

/// As OCI names a processor.
pub fn processor(system: &str) -> &'static str {
    if system.starts_with("aarch64") { "arm64" } else { "amd64" }
}

#[derive(Debug)]
enum Part<'a> {
    Base,
    Packages(Vec<&'a Package>),
    App,
}

/// Which store paths go together, from the bottom up. Each big one has its own layer, so an upgrade
/// changes that layer alone; a small one's is decided by its name without its version, so it stays
/// where it is. What most others need comes first: it changes least, and Docker keeps a layer it has
/// only while all below it are the same.
fn split(packages: &[Package]) -> Vec<Vec<&Package>> {
    let needed = needed_by(packages);
    let mut big: Vec<&Package> = packages.iter().filter(|p| p.size >= OWN_FROM).collect();
    big.sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.base.cmp(&b.base)));
    big.truncate(OWN_LAYERS);
    let own: HashSet<&str> = big.iter().map(|p| p.base.as_str()).collect();
    big.sort_by(|a, b| needed[b.base.as_str()].cmp(&needed[a.base.as_str()]).then_with(|| a.name().cmp(b.name())).then_with(|| a.base.cmp(&b.base)));
    let mut out: Vec<Vec<&Package>> = big.into_iter().map(|p| vec![p]).collect();
    let mut shared: Vec<Vec<&Package>> = vec![Vec::new(); SHARED_LAYERS];
    for p in packages.iter().filter(|p| !own.contains(p.base.as_str())) {
        let (name, _) = crate::tell::name_version(p.name());
        shared[usize::from(Sha256::digest(name.as_bytes())[0]) % SHARED_LAYERS].push(p);
    }
    for l in &mut shared {
        l.sort_by(|a, b| a.base.cmp(&b.base));
    }
    out.extend(shared.into_iter().filter(|l| !l.is_empty()));
    out
}

/// How many of the others need each, themselves or through what they need.
fn needed_by(packages: &[Package]) -> BTreeMap<&str, usize> {
    let refs: BTreeMap<&str, &[String]> = packages.iter().map(|p| (p.base.as_str(), p.references.as_slice())).collect();
    let mut count: BTreeMap<&str, usize> = refs.keys().map(|b| (*b, 0)).collect();
    for p in packages {
        let mut seen = BTreeSet::from([p.base.as_str()]);
        let mut stack = vec![p.base.as_str()];
        while let Some(b) = stack.pop() {
            for r in refs.get(b).into_iter().flat_map(|r| r.iter()) {
                if refs.contains_key(r.as_str()) && seen.insert(r) {
                    stack.push(r);
                    *count.entry(r).or_default() += 1;
                }
            }
        }
    }
    count
}

/// Writes every image's blobs into `folder`, and the index of them when they're several.
pub fn write(all: &[Contents], tag: &str, folder: &Path) -> Result<Made> {
    std::fs::create_dir_all(folder).with_context(|| format!("making {}", folder.display()))?;
    let images = all.iter().map(|c| image(c, folder)).collect::<Result<Vec<_>>>()?;
    if let [one] = images.as_slice() {
        return Ok(Made { folder: folder.into(), top: one.manifest.clone(), media_type: MANIFEST, images });
    }
    let index = json!({
        "schemaVersion": 2,
        "mediaType": INDEX,
        "manifests": images.iter().map(|i| described(i, None)).collect::<Vec<_>>(),
        "annotations": annotations(&all[0]),
    });
    crate::log::status(&format!("Writing {tag}"));
    let top = keep(folder, &serde_json::to_vec(&index)?)?;
    Ok(Made { folder: folder.into(), images, top, media_type: INDEX })
}

fn described(i: &Image, tag: Option<&str>) -> Value {
    let mut d = json!({ "mediaType": MANIFEST, "digest": i.manifest.digest, "size": i.manifest.size, "platform": { "architecture": processor(i.system), "os": "linux" } });
    if let Some(t) = tag {
        d["annotations"] = names(t);
    }
    d
}

/// How Podman and containerd find an archive's name for its image.
fn names(tag: &str) -> Value {
    json!({ "org.opencontainers.image.ref.name": tag, "io.containerd.image.name": super::registry::Name::whole(tag) })
}

fn annotations(c: &Contents) -> BTreeMap<String, String> {
    c.labels.iter().map(|(k, v)| (format!("org.opencontainers.image.{k}"), v.clone())).collect()
}

fn image(c: &Contents, folder: &Path) -> Result<Image> {
    let mut parts = vec![Part::Base];
    parts.extend(split(&c.packages).into_iter().map(Part::Packages));
    parts.push(Part::App);
    crate::log::status(&format!("Compressing {} layers", parts.len()));
    let next = AtomicUsize::new(0);
    let done: Vec<Mutex<Option<Result<Layer>>>> = parts.iter().map(|_| Mutex::new(None)).collect();
    let jobs = std::thread::available_parallelism().map_or(4, |n| n.get()).min(16);
    std::thread::scope(|s| {
        for _ in 0..jobs {
            s.spawn(|| {
                while let Some(part) = { let i = next.fetch_add(1, Ordering::Relaxed); parts.get(i).map(|p| (i, p)) } {
                    *done[part.0].lock().unwrap() = Some(layer(c, part.1, folder, part.0));
                }
            });
        }
    });
    let layers = done.into_iter().map(|l| l.into_inner().unwrap().context("a layer is missing")?).collect::<Result<Vec<_>>>()?;
    let mut env = vec![];
    env.extend(c.environment.iter().map(|(k, v)| format!("{k}={v}")));
    let config = json!({
        "architecture": processor(c.system),
        "os": "linux",
        "created": time(c.made),
        "config": {
            "User": format!("{0}:{0}", c.user.id),
            "Env": env,
            "Entrypoint": c.entry,
            "WorkingDir": c.dir,
            "Labels": annotations(c),
        },
        "rootfs": { "type": "layers", "diff_ids": layers.iter().map(|l| &l.diff_id).collect::<Vec<_>>() },
        "history": layers.iter().map(|l| json!({ "created": time(c.made), "created_by": "nami image", "comment": l.about })).collect::<Vec<_>>(),
    });
    let config = keep(folder, &serde_json::to_vec(&config)?)?;
    let manifest = json!({
        "schemaVersion": 2,
        "mediaType": MANIFEST,
        "config": { "mediaType": CONFIG, "digest": config.digest, "size": config.size },
        "layers": layers.iter().map(|l| json!({ "mediaType": LAYER, "digest": l.blob.digest, "size": l.blob.size })).collect::<Vec<_>>(),
        "annotations": annotations(c),
    });
    let manifest = keep(folder, &serde_json::to_vec(&manifest)?)?;
    Ok(Image { system: c.system, manifest, config, layers })
}

fn layer(c: &Contents, part: &Part, folder: &Path, n: usize) -> Result<Layer> {
    let tmp = folder.join(format!(".layer-{}-{n}", processor(c.system)));
    let file = Hashed::new(BufWriter::with_capacity(1 << 20, File::create(&tmp).with_context(|| format!("writing {}", tmp.display()))?));
    // (No name, no time, and the system as unknown: gzip's header is the same everywhere.)
    let mut tar = Tar::new(Hashed::new(flate2::write::GzEncoder::new(file, flate2::Compression::new(6))));
    let (about, unpacked) = match part {
        Part::Base => {
            for i in &c.base {
                tar.item(i)?;
            }
            ("users, certificates and folders".to_string(), c.base.iter().map(|i| i.size()).sum())
        }
        Part::App => {
            for i in &c.app {
                tar.item(i)?;
            }
            ("the app".to_string(), c.app_size())
        }
        Part::Packages(l) => {
            for p in l {
                tar.store_path(&p.base, &p.here)?;
            }
            (l.iter().map(|p| p.name()).collect::<Vec<_>>().join(", "), l.iter().map(|p| p.size).sum())
        }
    };
    let (gz, diff_id, _) = tar.finish()?.done();
    let (mut file, digest, size) = gz.finish()?.done();
    file.flush()?;
    let blob = Blob { digest, size };
    std::fs::rename(&tmp, file_of(folder, &blob.digest))?;
    Ok(Layer { blob, diff_id, about, unpacked })
}

fn keep(folder: &Path, data: &[u8]) -> Result<Blob> {
    let blob = Blob { digest: format!("sha256:{}", crate::catalog::sha256_hex(data)), size: data.len() as u64 };
    std::fs::write(file_of(folder, &blob.digest), data)?;
    Ok(blob)
}

struct Hashed<W> {
    inner: W,
    hash: Sha256,
    size: u64,
}

impl<W> Hashed<W> {
    fn new(inner: W) -> Self {
        Hashed { inner, hash: Sha256::new(), size: 0 }
    }

    fn done(self) -> (W, String, u64) {
        (self.inner, format!("sha256:{}", self.hash.finalize().iter().map(|b| format!("{b:02x}")).collect::<String>()), self.size)
    }
}

impl<W: Write> Write for Hashed<W> {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        let n = self.inner.write(data)?;
        self.hash.update(&data[..n]);
        self.size += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

/// The image as one file: an OCI layout in a tar. One processor's has Docker's own list too, which
/// Docker before 25 loads by.
pub fn archive(made: &Made, tag: &str, out: &Path) -> Result<u64> {
    crate::log::status(&format!("Writing {}", out.display()));
    let tmp = out.with_file_name(format!(".{}.tmp{}", out.file_name().unwrap_or_default().to_string_lossy(), std::process::id()));
    let written = (|| -> Result<()> {
        let mut tar = Tar::new(BufWriter::with_capacity(1 << 20, File::create(&tmp).with_context(|| format!("writing {}", tmp.display()))?));
        let mut text = |path: &str, v: Value| -> Result<()> {
            let data = serde_json::to_vec(&v)?;
            tar.plain(path, &mut &data[..], data.len() as u64)
        };
        text(FIRST, json!({ "imageLayoutVersion": "1.0.0" }))?;
        let mut blobs: BTreeMap<&str, u64> = made.images.iter().flat_map(|i| i.blobs().chain([&i.manifest])).map(|b| (b.digest.as_str(), b.size)).collect();
        blobs.insert(&made.top.digest, made.top.size);
        let entry = match made.images.as_slice() {
            [one] => {
                let path = |b: &Blob| format!("blobs/sha256/{}", b.digest.trim_start_matches("sha256:"));
                text("manifest.json", json!([{ "Config": path(&one.config), "RepoTags": [tag], "Layers": one.layers.iter().map(|l| path(&l.blob)).collect::<Vec<_>>() }]))?;
                described(one, Some(tag))
            }
            _ => json!({ "mediaType": INDEX, "digest": made.top.digest, "size": made.top.size, "annotations": names(tag) }),
        };
        text("index.json", json!({ "schemaVersion": 2, "mediaType": INDEX, "manifests": [entry] }))?;
        for (digest, size) in blobs {
            tar.plain(&format!("blobs/sha256/{}", digest.trim_start_matches("sha256:")), &mut File::open(made.file(digest))?, size)?;
        }
        tar.finish()?.flush()?;
        Ok(())
    })();
    if let Err(e) = written.and_then(|()| std::fs::rename(&tmp, out).with_context(|| format!("writing {}", out.display()))) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(std::fs::metadata(out)?.len())
}

const FIRST: &str = "oci-layout";

/// Whether a file starts as [`archive`]'s do: an image made before isn't part of the next.
pub fn is_archive(head: &[u8]) -> bool {
    head.starts_with(b"oci-layout\0")
}

/// 1970-01-01T00:00:01Z.
pub fn time(secs: u64) -> String {
    let (days, s) = ((secs / 86400) as i64, secs % 86400);
    // Days to a date (Howard Hinnant's civil_from_days).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (d, m) = (doy - (153 * mp + 2) / 5 + 1, if mp < 10 { mp + 3 } else { mp - 9 });
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", s / 3600, s / 60 % 60, s % 60)
}

#[cfg(test)]
mod tests {
    use super::super::contents::{base, Item, USER};
    use super::*;

    fn package(n: usize, name: &str, size: u64, references: &[&str]) -> Package {
        Package { base: format!("{n:032}-{name}"), here: PathBuf::new(), references: references.iter().map(|r| r.to_string()).collect(), nar_hash: String::new(), size, listed: None, license: None }
    }

    fn names_of(l: &[Vec<&Package>]) -> Vec<Vec<String>> {
        l.iter().map(|l| l.iter().map(|p| p.name().to_string()).collect()).collect()
    }

    #[test]
    fn an_upgrade_changes_only_its_layers() {
        let glibc = format!("{:032}-glibc-2.42", 1);
        let make = |node: &str, zlib: &str| {
            let node_n = if node == "nodejs-22.1" { 2 } else { 3 };
            vec![package(1, "glibc-2.42", 30 << 20, &[]), package(node_n, node, 90 << 20, &[&glibc]), package(4, "icu-76", 40 << 20, &[&glibc]), package(5, zlib, 1000, &[&glibc]), package(6, "libffi-3", 1000, &[&glibc])]
        };
        let (a, b) = (make("nodejs-22.1", "zlib-1.3"), make("nodejs-22.2", "zlib-1.4"));
        let (a, b) = (names_of(&split(&a)), names_of(&split(&b)));
        assert_eq!(a[..3], [vec!["glibc-2.42"], vec!["icu-76"], vec!["nodejs-22.1"]]);
        let changed: Vec<_> = b.iter().filter(|l| !a.contains(l)).collect();
        assert_eq!(changed.len(), 2, "{a:?} {b:?}");
        assert!(changed.iter().any(|l| l.contains(&"zlib-1.4".to_string())) && changed.iter().any(|l| **l == ["nodejs-22.2"]));
    }

    #[test]
    fn there_are_never_more_layers_than_a_runtime_takes() {
        let many: Vec<Package> = (0..500).map(|n| package(n, &format!("p{n}-1.0"), if n % 2 == 0 { 1 << 20 } else { 10 }, &[])).collect();
        let l = split(&many);
        assert_eq!(l.len(), OWN_LAYERS + SHARED_LAYERS);
        assert_eq!(l.iter().map(Vec::len).sum::<usize>(), 500);
    }

    #[test]
    fn times() {
        assert_eq!(time(1), "1970-01-01T00:00:01Z");
        assert_eq!(time(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(time(1_798_329_599), "2026-12-26T23:59:59Z");
    }

    #[test]
    fn the_same_contents_are_the_same_image() {
        let dir = std::env::temp_dir().join(format!("nami-image-oci-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let c = Contents {
            name: "shop".into(),
            version: Some("1.2".into()),
            system: "x86_64-linux",
            packages: Vec::new(),
            base: base(USER, "/nix/store/x/ca-bundle.crt"),
            app: vec![Item::text("app/index.html", "hello".into())],
            user: USER,
            environment: BTreeMap::from([("A".to_string(), "1".to_string())]),
            entry: vec!["/app/shop".into()],
            dir: "/app",
            labels: BTreeMap::from([("version".to_string(), "1.2".to_string())]),
            made: 1,
        };
        let one = write(std::slice::from_ref(&c), "shop:1.2", &dir.join("a")).unwrap();
        let two = write(std::slice::from_ref(&c), "shop:1.2", &dir.join("b")).unwrap();
        assert_eq!(one.top, two.top);
        let manifest: Value = serde_json::from_slice(&std::fs::read(one.file(&one.top.digest)).unwrap()).unwrap();
        assert_eq!(manifest["annotations"]["org.opencontainers.image.version"], "1.2");
        let config: Value = serde_json::from_slice(&std::fs::read(one.file(manifest["config"]["digest"].as_str().unwrap())).unwrap()).unwrap();
        assert_eq!(config["config"]["User"], "65532:65532");
        assert_eq!(config["config"]["Entrypoint"], json!(["/app/shop"]));
        assert_eq!(config["created"], "1970-01-01T00:00:01Z");
        // Another app: only its layer changes.
        let other = Contents { app: vec![Item::text("app/index.html", "bye".into())], ..c.clone() };
        let three = write(std::slice::from_ref(&other), "shop:1.2", &dir.join("c")).unwrap();
        let (a, b) = (&one.images[0].layers, &three.images[0].layers);
        assert!(a[0].blob == b[0].blob && a.last().unwrap().blob != b.last().unwrap().blob);
        // For two processors, an index names both.
        let arm = Contents { system: "aarch64-linux", ..c };
        let both = write(&[other, arm], "shop:1.2", &dir.join("d")).unwrap();
        let index: Value = serde_json::from_slice(&std::fs::read(both.file(&both.top.digest)).unwrap()).unwrap();
        assert_eq!(index["manifests"].as_array().unwrap().iter().map(|m| m["platform"]["architecture"].as_str().unwrap()).collect::<Vec<_>>(), ["amd64", "arm64"]);
        let out = dir.join("shop.tar");
        archive(&one, "shop:1.2", &out).unwrap();
        assert!(is_archive(&std::fs::read(&out).unwrap()));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
