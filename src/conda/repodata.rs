//! What conda-forge has: its sharded repodata (CEP 16). Each kind of computer has an index of a
//! few hundred kB (package name -> the sha256 of its shard), and each package a shard of a few
//! kB with every build of it: what it needs, its size and sha256. A shard is held to the sha256
//! in the index and kept, so a later look fetches the index and what changed. The index itself
//! has no signature: conda-forge publishes none, so it's trusted as TLS gives it.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::Read;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use anyhow::{anyhow, bail, ensure, Context, Result};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::version::Version;
use super::{System, CHANNEL_URL};
use crate::store::Store;

/// What one file unpacks to at most: an index or a shard.
const UNPACKED_MAX: u64 = 512 << 20;
/// How long an index is used without asking for a newer one (what conda-forge's server says).
const INDEX_AGE: Duration = Duration::from_secs(20 * 60);
/// A shard not used for this long is deleted.
const SHARD_AGE: Duration = Duration::from_secs(60 * 86_400);

/// One build of a package.
#[derive(Debug, Clone)]
pub struct Record {
    pub name: String,
    pub version: Version,
    pub build: String,
    pub build_number: u64,
    pub depends: Vec<String>,
    pub constrains: Vec<String>,
    /// Features it turns on: an older way to mark a variant nobody asked for.
    pub features: bool,
    pub timestamp: u64,
    pub subdir: String,
    pub file: String,
    pub sha256: String,
    pub size: u64,
    pub license: Option<String>,
}

impl Record {
    pub fn url(&self) -> String {
        format!("{CHANNEL_URL}/{}/{}", self.subdir, self.file)
    }

    /// None: a record nami can't use (no sha256, a version it can't read, a name with a path).
    fn of(subdir: &str, file: &str, v: &Value) -> Option<Record> {
        let s = |k: &str| v[k].as_str().map(String::from);
        let list = |k: &str| v[k].as_array().into_iter().flatten().filter_map(|d| d.as_str().map(String::from)).collect::<Vec<_>>();
        let sha256 = s("sha256").filter(|h| crate::keep::is_sha256(h))?;
        super::file_ok(file).then_some(())?;
        Some(Record {
            name: s("name")?.to_ascii_lowercase(),
            version: Version::parse(v["version"].as_str()?)?,
            build: s("build")?,
            build_number: v["build_number"].as_u64().unwrap_or(0),
            depends: list("depends"),
            constrains: list("constrains"),
            features: v["track_features"].as_str().is_some_and(|f| !f.trim().is_empty()) || v["track_features"].as_array().is_some_and(|l| !l.is_empty()),
            timestamp: v["timestamp"].as_u64().unwrap_or(0),
            subdir: subdir.to_string(),
            file: file.to_string(),
            sha256,
            size: v["size"].as_u64().unwrap_or(0),
            license: s("license").filter(|l| !l.is_empty()),
        })
    }
}

/// Where the solver gets a package's builds.
pub trait Builds {
    fn of(&self, name: &str) -> Result<Rc<Vec<Rc<Record>>>>;
    /// Those of several, got at the same time: the solver will ask for them.
    fn warm(&self, _names: &[String]) -> Result<()> {
        Ok(())
    }
}

// ---------- msgpack ----------

/// msgpack as JSON's values, bytes as their hex: all an index or a shard has.
pub fn unpack(data: &[u8]) -> Result<Value> {
    let mut at = 0;
    let v = value(data, &mut at, 0)?;
    ensure!(at == data.len(), "more after its end");
    Ok(v)
}

fn take<'a>(d: &'a [u8], at: &mut usize, n: usize) -> Result<&'a [u8]> {
    let s = at.checked_add(n).and_then(|end| d.get(*at..end)).ok_or_else(|| anyhow!("cut short"))?;
    *at += n;
    Ok(s)
}

fn number(d: &[u8], at: &mut usize, n: usize) -> Result<u64> {
    Ok(take(d, at, n)?.iter().fold(0, |x, b| (x << 8) | u64::from(*b)))
}

fn value(d: &[u8], at: &mut usize, depth: usize) -> Result<Value> {
    ensure!(depth < 32, "nested too deep");
    let tag = number(d, at, 1)? as u8;
    let text = |d: &[u8], at: &mut usize, n: usize| -> Result<Value> { Ok(Value::String(std::str::from_utf8(take(d, at, n)?).context("not UTF-8")?.to_string())) };
    let list = |d: &[u8], at: &mut usize, n: usize| -> Result<Value> { (0..n).map(|_| value(d, at, depth + 1)).collect::<Result<Vec<_>>>().map(Value::Array) };
    let map = |d: &[u8], at: &mut usize, n: usize| -> Result<Value> {
        let mut out = serde_json::Map::new();
        for _ in 0..n {
            let Value::String(k) = value(d, at, depth + 1)? else { bail!("a key that isn't text") };
            out.insert(k, value(d, at, depth + 1)?);
        }
        Ok(Value::Object(out))
    };
    Ok(match tag {
        0x00..=0x7f => tag.into(),
        0x80..=0x8f => map(d, at, usize::from(tag & 15))?,
        0x90..=0x9f => list(d, at, usize::from(tag & 15))?,
        0xa0..=0xbf => text(d, at, usize::from(tag & 31))?,
        0xc0 => Value::Null,
        0xc2 | 0xc3 => Value::Bool(tag == 0xc3),
        0xc4..=0xc6 => {
            let n = number(d, at, 1 << (tag - 0xc4))? as usize;
            Value::String(crate::prefetch::hex(take(d, at, n)?))
        }
        0xca => f64::from(f32::from_be_bytes(take(d, at, 4)?.try_into().unwrap())).into(),
        0xcb => f64::from_be_bytes(take(d, at, 8)?.try_into().unwrap()).into(),
        0xcc..=0xcf => number(d, at, 1 << (tag - 0xcc))?.into(),
        0xd0 => i64::from(number(d, at, 1)? as i8).into(),
        0xd1 => i64::from(number(d, at, 2)? as i16).into(),
        0xd2 => i64::from(number(d, at, 4)? as i32).into(),
        0xd3 => (number(d, at, 8)? as i64).into(),
        0xd9..=0xdb => {
            let n = number(d, at, 1 << (tag - 0xd9))? as usize;
            text(d, at, n)?
        }
        0xdc | 0xdd => {
            let n = number(d, at, 2 << (tag - 0xdc))? as usize;
            list(d, at, n)?
        }
        0xde | 0xdf => {
            let n = number(d, at, 2 << (tag - 0xde))? as usize;
            map(d, at, n)?
        }
        0xe0..=0xff => i64::from(tag as i8).into(),
        _ => bail!("a kind of value nami doesn't read ({tag:#x})"),
    })
}

fn unzstd(data: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    zstd::stream::read::Decoder::new(data)?.take(UNPACKED_MAX + 1).read_to_end(&mut out)?;
    ensure!(out.len() as u64 <= UNPACKED_MAX, "it unpacks to more than {} MB", UNPACKED_MAX >> 20);
    Ok(out)
}

/// A shard's builds, those conda-forge took back left out, and a .tar.bz2 where the same build
/// is a .conda too.
pub fn records(subdir: &str, shard: &Value) -> Vec<Record> {
    let mut out: BTreeMap<String, Record> = BTreeMap::new();
    let removed: Vec<&str> = shard["removed"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    for (key, end) in [("packages.conda", ".conda"), ("packages", ".tar.bz2")] {
        for (file, v) in shard[key].as_object().into_iter().flatten() {
            let Some(stem) = file.strip_suffix(end) else { continue };
            if removed.contains(&file.as_str()) || removed.contains(&stem) || out.contains_key(stem) {
                continue;
            }
            if let Some(r) = Record::of(subdir, file, v) {
                out.insert(stem.to_string(), r);
            }
        }
    }
    out.into_values().collect()
}

// ---------- the channel ----------

/// One folder's index: package name -> its shard's sha256.
type Index = BTreeMap<String, String>;

fn index_of(data: &[u8]) -> Result<Index> {
    let v = unpack(&unzstd(data)?)?;
    ensure!(v["version"].as_u64().unwrap_or(1) <= 1, "it's of a newer format");
    // (Shards beside the index, as conda-forge's are; another place would be another host's word.)
    ensure!(v["info"]["shards_base_url"].as_str().unwrap_or_default().trim_start_matches("./").is_empty(), "its shards are at an address nami doesn't read");
    Ok(v["shards"].as_object().context("no shards")?.iter().filter_map(|(k, v)| Some((k.clone(), v.as_str().filter(|h| crate::keep::is_sha256(h))?.to_string()))).collect())
}

/// The channel for one kind of computer: its own folder's packages, and `noarch`'s.
pub struct Channel<'a> {
    store: &'a Store,
    indexes: Vec<(String, std::sync::Arc<Index>)>,
    had: RefCell<HashMap<String, Rc<Vec<Rc<Record>>>>>,
}

fn writable(d: &std::path::Path) -> bool {
    std::ffi::CString::new(d.as_os_str().as_encoded_bytes()).is_ok_and(|p| unsafe { libc::access(p.as_ptr(), libc::W_OK) } == 0)
}

/// Where the indexes and shards are kept: nami's cache, or the person's own.
fn folder(store: &Store) -> Result<PathBuf> {
    let d = store.cache_dir().join("conda");
    let ours = |d: &PathBuf| fs::create_dir_all(d.join("shards")).is_ok() && writable(d);
    if ours(&d) {
        return Ok(d);
    }
    // (A look, `nami info`, has the computer's store open, whose folder isn't the person's.)
    let base = std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from).or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache"))).context("no HOME")?;
    let mine = base.join("nami/conda");
    fs::create_dir_all(mine.join("shards")).with_context(|| format!("making {}", mine.display()))?;
    Ok(mine)
}

fn young(at: &std::path::Path, age: Duration) -> bool {
    at.metadata().and_then(|m| m.modified()).ok().and_then(|m| m.elapsed().ok()).is_some_and(|e| e < age)
}

/// A file of the channel, tried three times. `None`: there's none.
pub fn fetch(store: &Store, url: &str, range: Option<&str>) -> Result<Option<Vec<u8>>> {
    let mut tries = 0;
    loop {
        let mut req = store.http().get(url).timeout(Duration::from_secs(300));
        if let Some(r) = range {
            req = req.set("Range", r);
        }
        let failed = match req.call() {
            Ok(r) => {
                let mut out = Vec::new();
                match r.into_reader().take(UNPACKED_MAX).read_to_end(&mut out) {
                    Ok(_) => return Ok(Some(out)),
                    Err(e) => anyhow!("reading {url}: {e}"),
                }
            }
            Err(crate::net::Error::Status(404 | 410, _)) => return Ok(None),
            Err(crate::net::Error::Status(s, _)) if s < 500 && s != 429 => bail!("asking {url}: status code {s}"),
            Err(e) => anyhow!("asking {url}: {e}"),
        };
        if tries >= 2 {
            return Err(failed);
        }
        tries += 1;
        std::thread::sleep(Duration::from_secs(2 * tries));
    }
}

/// A folder's index, from the last twenty minutes or fetched.
fn index(store: &Store, subdir: &str) -> Result<Index> {
    let at = folder(store)?.join(format!("{subdir}.msgpack.zst"));
    if young(&at, INDEX_AGE)
        && let Some(i) = fs::read(&at).ok().and_then(|d| index_of(&d).ok())
    {
        return Ok(i);
    }
    let url = format!("{CHANNEL_URL}/{subdir}/repodata_shards.msgpack.zst");
    let data = fetch(store, &url, None)?.with_context(|| format!("{url} isn't there"))?;
    let i = index_of(&data).with_context(|| format!("reading {url}"))?;
    crate::store::write_atomic(&at, &data)?;
    Ok(i)
}

/// The shard with this sha256, kept from before or fetched, as its file.
fn shard(store: &Store, subdir: &str, sha256: &str) -> Result<Vec<u8>> {
    let dir = folder(store)?.join("shards");
    let at = dir.join(sha256);
    let is_it = |d: &[u8]| crate::prefetch::hex(&Sha256::digest(d)) == sha256;
    if let Some(d) = fs::read(&at).ok().filter(|d| is_it(d)) {
        if !young(&at, Duration::from_secs(86_400)) {
            let _ = fs::File::options().write(true).open(&at).and_then(|f| f.set_modified(std::time::SystemTime::now()));
        }
        return Ok(d);
    }
    let url = format!("{CHANNEL_URL}/{subdir}/{sha256}.msgpack.zst");
    let data = fetch(store, &url, None)?.with_context(|| format!("{url} isn't there"))?;
    ensure!(is_it(&data), "{url} isn't what conda-forge's index names: its sha256 is {}", crate::prefetch::hex(&Sha256::digest(&data)));
    crate::store::write_atomic(&at, &data)?;
    Ok(data)
}

/// Shards not used for two months go.
fn tidy(store: &Store) {
    let Ok(dir) = folder(store) else { return };
    for e in fs::read_dir(dir.join("shards")).into_iter().flatten().flatten() {
        if !young(&e.path(), SHARD_AGE) {
            let _ = fs::remove_file(e.path());
        }
    }
}

impl<'a> Channel<'a> {
    pub fn open(store: &'a Store, system: System) -> Result<Channel<'a>> {
        tidy(store);
        // (`noarch`'s is the same for every kind of computer: read once.)
        static READ: std::sync::Mutex<Vec<(String, std::sync::Arc<Index>)>> = std::sync::Mutex::new(Vec::new());
        let mut indexes = Vec::new();
        for subdir in [system.subdir(), "noarch"] {
            let had = READ.lock().unwrap().iter().find(|(s, _)| s == subdir).map(|(_, i)| i.clone());
            let i = match had {
                Some(i) => i,
                None => {
                    let i = std::sync::Arc::new(index(store, subdir)?);
                    READ.lock().unwrap().push((subdir.to_string(), i.clone()));
                    i
                }
            };
            indexes.push((subdir.to_string(), i));
        }
        Ok(Channel { store, indexes, had: RefCell::default() })
    }

    /// Every package's name, for a search.
    pub fn names(&self) -> std::collections::BTreeSet<&str> {
        self.indexes.iter().flat_map(|(_, i)| i.keys().map(String::as_str)).collect()
    }
}

impl Builds for Channel<'_> {
    fn of(&self, name: &str) -> Result<Rc<Vec<Rc<Record>>>> {
        if let Some(r) = self.had.borrow().get(name) {
            return Ok(r.clone());
        }
        self.warm(&[name.to_string()])?;
        Ok(self.had.borrow().get(name).cloned().unwrap_or_default())
    }

    fn warm(&self, names: &[String]) -> Result<()> {
        let wanted: Vec<(&String, &str, &String)> = names
            .iter()
            .filter(|n| !self.had.borrow().contains_key(*n))
            .flat_map(|n| self.indexes.iter().filter_map(move |(subdir, i)| Some((n, subdir.as_str(), i.get(n)?))))
            .collect();
        let got: std::sync::Mutex<Vec<(usize, Vec<Record>)>> = std::sync::Mutex::new(Vec::new());
        let failed: std::sync::Mutex<Option<anyhow::Error>> = std::sync::Mutex::new(None);
        let next = std::sync::atomic::AtomicUsize::new(0);
        let store = self.store;
        std::thread::scope(|s| {
            for _ in 0..16.min(wanted.len()) {
                s.spawn(|| {
                    loop {
                        let n = next.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        let Some((name, subdir, sha)) = wanted.get(n).filter(|_| failed.lock().unwrap().is_none()) else { return };
                        match shard(store, subdir, sha).and_then(|d| unpack(&unzstd(&d)?)) {
                            Ok(v) => {
                                let l = records(subdir, &v).into_iter().filter(|r| r.name == **name).collect();
                                got.lock().unwrap().push((n, l));
                            }
                            Err(e) => {
                                failed.lock().unwrap().get_or_insert(e.context(format!("reading conda-forge's builds of {name}")));
                            }
                        }
                    }
                });
            }
        });
        if let Some(e) = failed.into_inner().unwrap() {
            return Err(e);
        }
        let mut got = got.into_inner().unwrap();
        got.sort_by_key(|(n, _)| *n);
        let mut by_name: HashMap<String, Vec<Rc<Record>>> = names.iter().filter(|n| !self.had.borrow().contains_key(*n)).map(|n| (n.clone(), Vec::new())).collect();
        for (n, l) in got {
            by_name.entry(wanted[n].0.clone()).or_default().extend(l.into_iter().map(Rc::new));
        }
        let mut had = self.had.borrow_mut();
        for (n, l) in by_name {
            had.insert(n, Rc::new(l));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// JSON as msgpack, a 64-digit hex as its 32 bytes: enough to write a shard with.
    pub fn pack(v: &Value) -> Vec<u8> {
        match v {
            Value::Null => vec![0xc0],
            Value::Bool(b) => vec![if *b { 0xc3 } else { 0xc2 }],
            Value::Number(n) => {
                let mut o = vec![0xcf];
                o.extend(n.as_u64().unwrap().to_be_bytes());
                o
            }
            Value::String(s) if s.len() == 64 && crate::keep::is_sha256(s) => {
                let mut o = vec![0xc4, 32];
                o.extend((0..32).map(|i| u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).unwrap()));
                o
            }
            Value::String(s) => {
                let mut o = vec![0xda];
                o.extend((s.len() as u16).to_be_bytes());
                o.extend(s.as_bytes());
                o
            }
            Value::Array(l) => {
                let mut o = vec![0xdc];
                o.extend((l.len() as u16).to_be_bytes());
                l.iter().for_each(|x| o.extend(pack(x)));
                o
            }
            Value::Object(m) => {
                let mut o = vec![0xde];
                o.extend((m.len() as u16).to_be_bytes());
                for (k, x) in m {
                    o.push(0xd9);
                    o.push(k.len() as u8);
                    o.extend(k.as_bytes());
                    o.extend(pack(x));
                }
                o
            }
        }
    }

    #[test]
    fn msgpack() {
        assert_eq!(unpack(&[0x83, 0xa1, b'a', 0x01, 0xa1, b'b', 0x92, 0xc3, 0xc0, 0xa1, b'c', 0xff]).unwrap(), serde_json::json!({"a": 1, "b": [true, null], "c": -1}));
        assert_eq!(unpack(&[0xc4, 2, 0xab, 0xcd]).unwrap(), "abcd");
        assert_eq!(unpack(&[0xcd, 1, 0]).unwrap(), 256);
        assert_eq!(unpack(&[0xd1, 0xff, 0xfe]).unwrap(), -2);
        assert_eq!(unpack(&[0xcb, 0x3f, 0xf8, 0, 0, 0, 0, 0, 0]).unwrap(), 1.5);
        let whole = pack(&serde_json::json!({"a": ["x", {"b": "c"}], "h": "ab".repeat(32)}));
        assert_eq!(unpack(&whole).unwrap()["h"], "ab".repeat(32));
        for n in 0..whole.len() {
            assert!(unpack(&whole[..n]).is_err());
        }
        // A list that says it's four thousand million long, and one in itself for ever.
        assert!(unpack(&[0xdd, 0xff, 0xff, 0xff, 0xff]).is_err() && unpack(&[0x91; 1000]).is_err() && unpack(&[0xc1]).is_err());
    }

    #[test]
    fn a_shard_and_an_index() {
        let sha = "c".repeat(64);
        let r = |v: &str| serde_json::json!({"name": "Tool", "version": v, "build": "h1_0", "build_number": 2, "depends": ["python >=3.10"], "sha256": sha, "size": 9, "track_features": ""});
        let shard = serde_json::json!({
            "packages": {"tool-1.0-h1_0.tar.bz2": r("1.0"), "tool-0.9-h1_0.tar.bz2": r("0.9"), "tool-0.8-h1_0.tar.bz2": {"name": "tool", "version": "0.8", "build": "h1_0", "sha256": null}, "../tool-0.7-h1_0.tar.bz2": r("0.7")},
            "packages.conda": {"tool-1.0-h1_0.conda": r("1.0"), "tool-1.1-h1_0.conda": r("1.1")},
            "removed": ["tool-1.1-h1_0.conda"],
        });
        let l = records("linux-64", &unpack(&pack(&shard)).unwrap());
        assert_eq!(l.iter().map(|r| r.file.as_str()).collect::<Vec<_>>(), ["tool-0.9-h1_0.tar.bz2", "tool-1.0-h1_0.conda"]);
        assert_eq!((l[1].name.as_str(), l[1].build_number, l[1].features, l[1].url().as_str()), ("tool", 2, false, "https://conda.anaconda.org/conda-forge/linux-64/tool-1.0-h1_0.conda"));
        let packed = |v: Value| zstd::encode_all(&pack(&v)[..], 1).unwrap();
        let i = index_of(&packed(serde_json::json!({"version": 1, "info": {"shards_base_url": ""}, "shards": {"tool": sha}}))).unwrap();
        assert_eq!(i["tool"], sha);
        assert!(index_of(&packed(serde_json::json!({"info": {"shards_base_url": "https://example.org/"}, "shards": {}}))).is_err());
        assert!(index_of(&packed(serde_json::json!({"version": 2, "shards": {}}))).is_err());
    }
}
