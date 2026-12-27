//! Which builds a program is with all it needs. The search itself is resolvo's, the solver
//! rattler and pixi use (a CDCL SAT solver): it finds a set that fits when there's one, and says
//! why when there's none. This file tells it conda's rules: which builds there are, what each
//! needs and rules out (`constrains`), and which to try first.

use std::any::Any;
use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Display;
use std::rc::Rc;

use anyhow::{anyhow, bail, Result};
use resolvo::utils::{Pool, VersionSet};
use resolvo::{
    Candidates, Condition, ConditionId, Dependencies, DependencyProvider, HintDependenciesAvailable, Interner, KnownDependencies, NameId, Problem, SolvableId, Solver, SolverCache, StringId, UnsolvableOrCancelled, VersionSetId, VersionSetUnionId,
};

use super::repodata::{Builds, Record};
use super::version::{Spec, Version};

/// What a computer has that no package brings: its glibc, kernel or macOS (`__glibc`, `__osx`).
#[derive(Debug, Clone)]
pub struct Virtual {
    pub name: &'static str,
    pub version: String,
    pub build: String,
}

/// Something that can be chosen: a build, or what the computer has.
pub struct Choice {
    version: Version,
    build: String,
    /// None: it's the computer's.
    record: Option<Rc<Record>>,
}

impl Display for Choice {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{}", self.version.as_str())
    }
}

impl VersionSet for Spec {
    type V = Choice;
}

struct Provider<'a> {
    pool: Pool<Spec, String>,
    builds: &'a dyn Builds,
    here: &'a [Virtual],
    /// Each name's choices, once.
    of: RefCell<HashMap<NameId, Vec<SolvableId>>>,
    /// The channel couldn't be asked: the search stops.
    failed: RefCell<Option<anyhow::Error>>,
}

impl Provider<'_> {
    fn set(&self, s: Spec) -> VersionSetId {
        let name = self.pool.intern_package_name(s.name.clone());
        self.pool.intern_version_set(name, s)
    }

    fn choices(&self, name: NameId) -> Vec<SolvableId> {
        if let Some(l) = self.of.borrow().get(&name) {
            return l.clone();
        }
        let said = self.pool.resolve_package_name(name);
        let mut l = Vec::new();
        if said.starts_with("__") {
            for v in self.here.iter().filter(|v| v.name == said) {
                if let Some(version) = Version::parse(&v.version) {
                    l.push(self.pool.intern_solvable(name, Choice { version, build: v.build.clone(), record: None }));
                }
            }
        } else {
            match self.builds.of(said) {
                Ok(records) => l.extend(records.iter().map(|r| self.pool.intern_solvable(name, Choice { version: r.version.clone(), build: r.build.clone(), record: Some(r.clone()) }))),
                Err(e) => {
                    self.failed.borrow_mut().get_or_insert(e);
                }
            }
        }
        self.of.borrow_mut().insert(name, l.clone());
        l
    }

    fn choice(&self, id: SolvableId) -> &Choice {
        &self.pool.resolve_solvable(id).record
    }

    /// The newest version `spec` allows, of those there are.
    fn newest(&self, spec: &Spec) -> Option<Version> {
        let name = self.pool.intern_package_name(spec.name.clone());
        self.choices(name).into_iter().map(|i| self.choice(i)).filter(|c| spec.fits(&c.version, &c.build)).map(|c| c.version.clone()).max()
    }

    /// Two builds of one version, alike but for what they need (Python 3.12's and 3.13's): the
    /// one that lets the newest be had, Python before the rest.
    fn by_needs(&self, builds: &mut [SolvableId]) {
        let needs: Vec<BTreeMap<String, Spec>> = builds.iter().map(|i| self.choice(*i).record.iter().flat_map(|r| &r.depends).filter_map(|d| Spec::parse(d)).filter(|s| !s.name.starts_with("__")).map(|s| (s.name.clone(), s)).collect()).collect();
        let names: BTreeSet<&String> = needs.iter().flat_map(|n| n.keys()).collect();
        // (Asked only of those the builds differ in.)
        let differ: Vec<&String> = names.into_iter().filter(|n| needs.iter().any(|m| m.get(*n) != needs[0].get(*n))).collect();
        let _ = self.builds.warm(&differ.iter().map(|n| n.to_string()).collect::<Vec<_>>());
        let first = |n: &str| (n != "python", n != "python_abi");
        let mut differ = differ;
        differ.sort_by_key(|n| (first(n), n.to_string()));
        let allows: HashMap<SolvableId, Vec<Option<Version>>> = builds.iter().zip(&needs).map(|(i, m)| (*i, differ.iter().map(|n| m.get(*n).and_then(|s| self.newest(s))).collect())).collect();
        builds.sort_by(|a, b| {
            let (va, vb) = (&allows[a], &allows[b]);
            va.iter()
                .zip(vb)
                .map(|(x, y)| match (x, y) {
                    (Some(x), Some(y)) => y.cmp(x),
                    // (One that doesn't need it says nothing of it.)
                    _ => Ordering::Equal,
                })
                .find(|o| o.is_ne())
                .unwrap_or_else(|| {
                    let r = |i: &SolvableId| self.choice(*i).record.as_ref().map(|r| (r.timestamp, r.file.clone()));
                    r(b).cmp(&r(a))
                })
        });
    }
}

impl Interner for Provider<'_> {
    type NameId = NameId;
    type SolvableId = SolvableId;

    fn display_solvable(&self, solvable: SolvableId) -> impl Display + '_ {
        let c = self.choice(solvable);
        format!("{} {}", self.pool.resolve_package_name(self.solvable_name(solvable)), c.version.as_str())
    }
    fn display_merged_solvables<'a>(&'a self, solvables: &'a [SolvableId]) -> impl Display + 'a {
        let Some(first) = solvables.first() else { return String::new() };
        let mut versions: Vec<&Version> = solvables.iter().map(|s| &self.choice(*s).version).collect();
        versions.sort();
        versions.dedup();
        let said = match versions.as_slice() {
            l if l.len() > 4 => format!("{} to {} ({} versions)", l[0].as_str(), l[l.len() - 1].as_str(), l.len()),
            l => l.iter().map(|v| v.as_str()).collect::<Vec<_>>().join(" | "),
        };
        format!("{} {said}", self.pool.resolve_package_name(self.solvable_name(*first)))
    }
    fn display_name(&self, name: NameId) -> impl Display + '_ {
        self.pool.resolve_package_name(name)
    }
    fn display_version_set(&self, version_set: VersionSetId) -> impl Display + '_ {
        self.pool.resolve_version_set(version_set)
    }
    fn display_string(&self, string_id: StringId) -> impl Display + '_ {
        self.pool.resolve_string(string_id)
    }
    fn version_set_name(&self, version_set: VersionSetId) -> NameId {
        self.pool.resolve_version_set_package_name(version_set)
    }
    fn solvable_name(&self, solvable: SolvableId) -> NameId {
        self.pool.resolve_solvable(solvable).name
    }
    fn version_sets_in_union(&self, union: VersionSetUnionId) -> impl Iterator<Item = VersionSetId> {
        self.pool.resolve_version_set_union(union)
    }
    fn resolve_condition(&self, condition: ConditionId) -> Condition {
        self.pool.resolve_condition(condition).clone()
    }
}

impl DependencyProvider for Provider<'_> {
    async fn filter_candidates(&self, candidates: &[SolvableId], version_set: VersionSetId, inverse: bool) -> Vec<SolvableId> {
        let spec = self.pool.resolve_version_set(version_set);
        candidates.iter().copied().filter(|c| { let c = self.choice(*c); spec.fits(&c.version, &c.build) != inverse }).collect()
    }

    async fn get_candidates(&self, name: NameId) -> Option<Candidates<SolvableId>> {
        let candidates = self.choices(name);
        // (A build's needs come with its shard: asking for them costs nothing more.)
        (!candidates.is_empty()).then(|| Candidates { candidates, hint_dependencies_available: HintDependenciesAvailable::None, ..Default::default() })
    }

    /// The newest version, then its highest build number, then what it needs; a build that turns
    /// on a feature last.
    async fn sort_candidates(&self, _solver: &SolverCache<Self>, solvables: &mut [SolvableId]) {
        let key = |i: &SolvableId| {
            let c = self.choice(*i);
            let r = c.record.as_ref();
            (r.is_some_and(|r| r.features), std::cmp::Reverse(&c.version), std::cmp::Reverse(r.map_or(0, |r| r.build_number)))
        };
        solvables.sort_by(|a, b| key(a).cmp(&key(b)));
        let mut at = 0;
        while at < solvables.len() {
            let end = solvables[at..].iter().position(|i| key(i) != key(&solvables[at])).map_or(solvables.len(), |n| at + n);
            // (Only among the newest: the rest are seldom looked at, and would each be fetched for.)
            if end - at > 1 && at < 8 {
                self.by_needs(&mut solvables[at..end]);
            }
            at = end;
        }
    }

    async fn get_dependencies(&self, solvable: SolvableId) -> Dependencies {
        let Some(r) = self.choice(solvable).record.as_ref() else { return Dependencies::Known(KnownDependencies::default()) };
        let mut known = KnownDependencies::default();
        for (l, needed) in [(&r.depends, true), (&r.constrains, false)] {
            for d in l {
                match Spec::parse(d) {
                    Some(s) if needed => known.requirements.push(self.set(s).into()),
                    Some(s) => known.constrains.push(self.set(s)),
                    None => return Dependencies::Unknown(self.pool.intern_string(format!("nami doesn't read what it asks for: {d}"))),
                }
            }
        }
        Dependencies::Known(known)
    }

    fn should_cancel_with_value(&self) -> Option<Box<dyn Any>> {
        self.failed.borrow().is_some().then(|| Box::new(()) as Box<dyn Any>)
    }
}

/// The builds of the newest version of each package that `name` needs, and what those need, got
/// together: nearly all the solver asks for, one after another.
fn warm(builds: &dyn Builds, name: &str) -> Result<()> {
    let mut seen = BTreeSet::from([name.to_string()]);
    let mut next = vec![name.to_string()];
    while !next.is_empty() {
        builds.warm(&next)?;
        let mut then = Vec::new();
        for n in &next {
            let l = builds.of(n)?;
            let Some(newest) = l.iter().map(|r| &r.version).max() else { continue };
            for d in l.iter().filter(|r| r.version == *newest).flat_map(|r| &r.depends) {
                let d = d.split(|c: char| c.is_whitespace() || "=<>!~[".contains(c)).next().unwrap_or_default().to_ascii_lowercase();
                if !d.is_empty() && !d.starts_with("__") && seen.insert(d.clone()) {
                    then.push(d);
                }
            }
        }
        next = then;
    }
    Ok(())
}

/// The builds `name` at `version` is, itself and all it needs, on a computer with `here`: each
/// after what it needs.
pub fn solve(builds: &dyn Builds, name: &str, version: Option<&str>, here: &[Virtual]) -> Result<Vec<Rc<Record>>> {
    let asked = Spec::asked(name, version).ok_or_else(|| anyhow!("{} isn't a version", version.unwrap_or_default()))?;
    let there = builds.of(name)?;
    if there.is_empty() {
        bail!(NotThere(format!("conda-forge has no package called {name} for this kind of computer")));
    }
    if !there.iter().any(|r| asked.fits(&r.version, &r.build)) {
        let newest = there.iter().map(|r| &r.version).max().map(Version::as_str).unwrap_or_default();
        bail!(NotThere(format!("conda-forge has no {name} {}: its newest is {newest}", version.unwrap_or_default())));
    }
    warm(builds, name)?;
    // The newest version first, then the next: the solver, given them all, may settle for one it
    // comes upon earlier. (The first is nearly always the one.)
    let mut versions: Vec<&Version> = there.iter().filter(|r| asked.fits(&r.version, &r.build)).map(|r| &r.version).collect();
    versions.sort_by(|a, b| b.cmp(a));
    versions.dedup();
    let mut first = None;
    for v in versions.into_iter().take(TRIED) {
        match solve_for(builds, name, Spec::exactly(name, v), here) {
            Ok(l) => return Ok(l),
            Err(e) if e.is::<NoFit>() => drop(first.get_or_insert(e)),
            Err(e) => return Err(e),
        }
    }
    // (Any of the rest; and when there's none, why the newest isn't one.)
    solve_for(builds, name, asked, here).map_err(|e| first.filter(|_| e.is::<NoFit>()).unwrap_or(e))
}

/// How many versions are tried one by one.
const TRIED: usize = 30;

/// No builds fit together, and why.
#[derive(Debug)]
pub struct NoFit(String);

impl std::fmt::Display for NoFit {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for NoFit {}

fn solve_for(builds: &dyn Builds, name: &str, asked: Spec, here: &[Virtual]) -> Result<Vec<Rc<Record>>> {
    let said = asked.to_string();
    let provider = Provider { pool: Pool::new(), builds, here, of: RefCell::default(), failed: RefCell::new(None) };
    let root = provider.set(asked);
    let mut solver = Solver::new(provider);
    let problem = Problem::new().requirements(vec![root.into()]);
    let chosen = match solver.solve(problem) {
        Ok(l) => l,
        Err(UnsolvableOrCancelled::Unsolvable(c)) => {
            let why = c.display_user_friendly(&solver).to_string();
            // (It can run to hundreds of lines, each a build of the same few packages.)
            let lines: Vec<String> = why.trim_end().lines().map(|l| l.chars().take(300).collect()).collect();
            let more = if lines.len() > 16 { format!("\n  and {} more lines like these", lines.len() - 16) } else { String::new() };
            bail!(NoFit(format!("no builds of conda-forge's fit together for {name} {said}:\n{}{more}", lines[..lines.len().min(16)].join("\n"))));
        }
        Err(UnsolvableOrCancelled::Cancelled(_)) => return Err(solver.provider().failed.borrow_mut().take().unwrap_or_else(|| anyhow!("the search was stopped"))),
    };
    if let Some(e) = solver.provider().failed.borrow_mut().take() {
        return Err(e);
    }
    let records: Vec<Rc<Record>> = chosen.into_iter().filter_map(|i| solver.provider().choice(i).record.clone()).collect();
    Ok(in_order(records))
}

/// conda-forge has none of it.
#[derive(Debug)]
pub struct NotThere(String);

impl std::fmt::Display for NotThere {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for NotThere {}

/// Each after what it needs, by name where nothing says; one of two that need each other first.
fn in_order(records: Vec<Rc<Record>>) -> Vec<Rc<Record>> {
    let by_name: BTreeMap<String, Rc<Record>> = records.into_iter().map(|r| (r.name.clone(), r)).collect();
    fn put(name: &str, by_name: &BTreeMap<String, Rc<Record>>, seen: &mut BTreeSet<String>, out: &mut Vec<Rc<Record>>) {
        let Some(r) = by_name.get(name).filter(|_| seen.insert(name.to_string())) else { return };
        let mut needs: Vec<String> = r.depends.iter().filter_map(|d| Spec::parse(d)).map(|s| s.name).collect();
        needs.sort();
        for n in needs {
            put(&n, by_name, seen, out);
        }
        out.push(r.clone());
    }
    let (mut seen, mut out) = (BTreeSet::new(), Vec::new());
    for n in by_name.keys() {
        put(n, &by_name, &mut seen, &mut out);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds as `name version build number: needs; ... ! what those of others must be; ...`.
    struct Few(BTreeMap<String, Vec<Rc<Record>>>);

    impl Few {
        fn new(lines: &str) -> Few {
            let mut m: BTreeMap<String, Vec<Rc<Record>>> = BTreeMap::new();
            for l in lines.lines().map(str::trim).filter(|l| !l.is_empty()) {
                let (head, rest) = l.split_once(':').unwrap_or((l, ""));
                let h: Vec<&str> = head.split_whitespace().collect();
                let (needs, not) = rest.split_once(" ! ").unwrap_or((rest, ""));
                let list = |s: &str| s.split(';').map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect::<Vec<_>>();
                let build = h.get(2).copied().unwrap_or("0");
                m.entry(h[0].into()).or_default().push(Rc::new(Record {
                    name: h[0].into(),
                    version: Version::parse(h[1]).unwrap(),
                    build: build.into(),
                    build_number: h.get(3).map_or(0, |n| n.parse().unwrap()),
                    depends: list(needs),
                    constrains: list(not),
                    features: h.get(4).is_some(),
                    timestamp: 0,
                    subdir: "noarch".into(),
                    file: format!("{}-{}-{build}.conda", h[0], h[1]),
                    sha256: "a".repeat(64),
                    size: 1,
                    license: None,
                }));
            }
            Few(m)
        }
    }

    impl Builds for Few {
        fn of(&self, name: &str) -> Result<Rc<Vec<Rc<Record>>>> {
            anyhow::ensure!(name != "unreachable", "asking for it: no network");
            Ok(Rc::new(self.0.get(name).cloned().unwrap_or_default()))
        }
    }

    fn here() -> Vec<Virtual> {
        vec![Virtual { name: "__glibc", version: "2.42".into(), build: "0".into() }, Virtual { name: "__unix", version: "0".into(), build: "0".into() }]
    }

    fn chosen(lines: &str, name: &str, version: Option<&str>) -> Result<String> {
        Ok(solve(&Few::new(lines), name, version, &here())?.iter().map(|r| r.file.trim_end_matches(".conda").to_string()).collect::<Vec<_>>().join(" "))
    }

    #[test]
    fn the_newest_that_fits_together() {
        let l = "
            tool 1.0 0: lib >=1,<2; __unix
            tool 2.0 0: lib >=2; other
            tool 3.0 0: lib >=3; other
            lib 1.5
            lib 2.5: __glibc >=2.17,<3.0.a0
            lib 3.0: __glibc >=2.99
            other 1.0: ! lib >=2.5
            other 2.0: ! lib >=2
            unrelated 1";
        // 3.0 needs a lib that needs a newer glibc than there is: 2.0, with what it needs first.
        assert_eq!(chosen(l, "tool", None).unwrap(), "lib-2.5-0 other-2.0-0 tool-2.0-0");
        assert_eq!(chosen(l, "tool", Some("1")).unwrap(), "lib-1.5-0 tool-1.0-0");
        let e = chosen(l, "tool", Some("3")).unwrap_err().to_string();
        assert!(e.starts_with("no builds of conda-forge's fit together for tool 3.0:") && e.contains("__glibc"), "{e}");
        let e = chosen(l, "tool", Some("9")).unwrap_err();
        assert!(e.is::<NotThere>() && e.to_string() == "conda-forge has no tool 9: its newest is 3.0", "{e}");
        assert!(chosen(l, "nothing", None).unwrap_err().is::<NotThere>());
    }

    #[test]
    fn what_a_build_rules_out() {
        let l = "
            tool 1: a; b
            a 2: ! b >=2
            a 1
            b 1";
        // a 2 has no b it allows: a 1.
        assert_eq!(chosen(l, "tool", None).unwrap(), "a-1-0 b-1-0 tool-1-0");
    }

    #[test]
    fn which_build_of_a_version() {
        let l = "
            tool 1 py312_1 1: python 3.12.*
            tool 1 py313_1 1: python 3.13.*
            tool 1 py314_0 0: python 3.14.*
            python 3.12.1
            python 3.13.1
            python 3.14.1";
        assert_eq!(chosen(l, "tool", None).unwrap(), "python-3.13.1-0 tool-1-py313_1", "the highest build number, then the newest Python");
        let l = "
            tool 1: blas
            blas 2 mkl_9 9 feature
            blas 2 open_1 1";
        assert_eq!(chosen(l, "tool", None).unwrap(), "blas-2-open_1 tool-1-0", "a feature nobody asked for comes last");
    }

    /// conda-forge's own shards of 2026-12-27, as downloaded: ripgrep's and what it needs.
    struct Recorded;

    impl Builds for Recorded {
        fn of(&self, name: &str) -> Result<Rc<Vec<Rc<Record>>>> {
            let at = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("tests/fixtures/conda/{name}.msgpack.zst"));
            let Ok(data) = std::fs::read(at) else { return Ok(Rc::default()) };
            let shard = super::super::repodata::unpack(&zstd::decode_all(&data[..])?)?;
            Ok(Rc::new(super::super::repodata::records("linux-64", &shard).into_iter().map(Rc::new).collect()))
        }
    }

    #[test]
    fn ripgrep_from_what_conda_forge_has() {
        let files = |version| solve(&Recorded, "ripgrep", version, &here()).unwrap().iter().map(|r| r.file.clone()).collect::<Vec<_>>();
        assert_eq!(files(None), ["libgomp-16.2.0-he0feb66_10.conda", "_openmp_mutex-4.5-20_gnu.conda", "libgcc-16.2.0-ha9f2e26_10.conda", "ripgrep-16.0.0-hf19af3b_0.conda"]);
        assert_eq!(files(Some("14")).last().unwrap(), "ripgrep-14.1.1-h8fae777_1.conda");
        // Its libgcc needs glibc 2.17: with an older one there's nothing.
        let old = [Virtual { name: "__glibc", version: "2.12".into(), build: "0".into() }];
        assert!(solve(&Recorded, "ripgrep", Some("16"), &old).unwrap_err().is::<NoFit>());
    }

    #[test]
    fn needs_in_a_circle_and_unread() {
        let l = "
            pip 1: python
            python 3: pip; tz
            tz 1";
        assert_eq!(chosen(l, "python", None).unwrap(), "tz-1-0 python-3-0 pip-1-0");
        // A build with a need nami can't read is passed over for one it can.
        let l = "
            tool 2: lib[when='x']
            tool 1";
        assert_eq!(chosen(l, "tool", None).unwrap(), "tool-1-0");
        let e = chosen("tool 1: unreachable", "tool", None).unwrap_err();
        assert!(format!("{e:#}").contains("no network"), "{e:#}");
    }
}
