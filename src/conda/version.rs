//! conda's versions and what a package asks of another: `python >=3.10,<4.0a0`,
//! `python_abi 3.13.* *_cp313`. The order is conda's own (its VersionOrder): numbers by value,
//! letters before numbers, `dev` before letters, `post` after everything, `1!2.0` a later epoch.

use std::cmp::Ordering;

/// A part of a version's component.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Part {
    /// `dev`, which comes before anything.
    Dev,
    Word(String),
    Number(u128),
    /// `post`, which comes after anything.
    Post,
}

impl Part {
    fn rank(&self) -> u8 {
        match self {
            Part::Dev => 0,
            Part::Word(_) => 1,
            Part::Number(_) => 2,
            Part::Post => 3,
        }
    }
}

impl Ord for Part {
    fn cmp(&self, o: &Part) -> Ordering {
        match (self, o) {
            (Part::Word(a), Part::Word(b)) => a.cmp(b),
            (Part::Number(a), Part::Number(b)) => a.cmp(b),
            _ => self.rank().cmp(&o.rank()),
        }
    }
}

impl PartialOrd for Part {
    fn partial_cmp(&self, o: &Part) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}

const ZERO: Part = Part::Number(0);

type Component = Vec<Part>;

#[derive(Debug, Clone)]
pub struct Version {
    said: String,
    /// The epoch, then each component between dots.
    main: Vec<Component>,
    /// After a `+`.
    local: Vec<Component>,
}

fn components(s: &str) -> Option<Vec<Component>> {
    // (`1.0.1_`, as openssl had once: the underscore is the last component's.)
    let (s, last) = match s.strip_suffix('_') {
        Some(r) if !r.is_empty() => (r, true),
        _ => (s, false),
    };
    let mut out = Vec::new();
    for c in s.replace('_', ".").split('.') {
        if c.is_empty() || c.contains(['!', '+']) {
            return None;
        }
        let mut parts: Component = Vec::new();
        let b = c.as_bytes();
        let mut at = 0;
        while at < b.len() {
            let digit = b[at].is_ascii_digit();
            let end = b[at..].iter().position(|x| x.is_ascii_digit() != digit).map_or(b.len(), |n| at + n);
            let run = &c[at..end];
            parts.push(match run {
                _ if digit => Part::Number(run.parse().ok()?),
                "post" => Part::Post,
                "dev" => Part::Dev,
                w => Part::Word(w.to_string()),
            });
            at = end;
        }
        // (`1.a` is `1.0a`.)
        if !b[0].is_ascii_digit() {
            parts.insert(0, ZERO);
        }
        out.push(parts);
    }
    if last {
        out.last_mut()?.push(Part::Word("_".into()));
    }
    Some(out)
}

fn cmp_parts(a: &[Part], b: &[Part]) -> Ordering {
    (0..a.len().max(b.len())).map(|i| a.get(i).unwrap_or(&ZERO).cmp(b.get(i).unwrap_or(&ZERO))).find(|o| o.is_ne()).unwrap_or(Ordering::Equal)
}

fn cmp_components(a: &[Component], b: &[Component]) -> Ordering {
    (0..a.len().max(b.len())).map(|i| cmp_parts(a.get(i).map_or(&[], Vec::as_slice), b.get(i).map_or(&[], Vec::as_slice))).find(|o| o.is_ne()).unwrap_or(Ordering::Equal)
}

impl Version {
    pub fn parse(s: &str) -> Option<Version> {
        let said = s.trim().to_ascii_lowercase();
        if said.is_empty() || !said.bytes().all(|b| b.is_ascii_alphanumeric() || b"._+!-".contains(&b)) {
            return None;
        }
        let v = said.replace('-', "_");
        let (epoch, rest) = v.split_once('!').unwrap_or(("0", &v));
        let (main, local) = match rest.split_once('+') {
            Some((m, l)) => (m, components(l)?),
            None => (rest, Vec::new()),
        };
        let mut all = vec![vec![Part::Number(epoch.parse().ok()?)]];
        all.extend(components(main)?);
        Some(Version { said, main: all, local })
    }

    pub fn as_str(&self) -> &str {
        &self.said
    }

    /// `1.2.*`: whether `self` is `prefix` as far as that goes (`1.2.3` and `1.2` are, `1.20` isn't).
    pub fn starts_with(&self, prefix: &Version) -> bool {
        let (v, p) = if prefix.local.is_empty() {
            (&self.main, &prefix.main)
        } else if cmp_components(&self.main, &prefix.main).is_eq() {
            (&self.local, &prefix.local)
        } else {
            return false;
        };
        let last = p.len() - 1;
        if (0..last).any(|i| cmp_parts(v.get(i).map_or(&[], Vec::as_slice), &p[i]).is_ne()) {
            return false;
        }
        let (c, want) = (v.get(last).map_or(&[] as &[Part], Vec::as_slice), &p[last]);
        let end = want.len() - 1;
        if (0..end).any(|i| c.get(i).unwrap_or(&ZERO) != &want[i]) {
            return false;
        }
        match (&want[end], c.get(end)) {
            (Part::Word(w), Some(Part::Word(h))) => h.starts_with(w.as_str()),
            (w, h) => h.unwrap_or(&ZERO) == w,
        }
    }

    /// `~=1.4.2`'s `1.4`: without the last component.
    fn shorter(&self) -> Option<Version> {
        let mut v = self.clone();
        (v.main.len() > 2).then(|| v.main.pop())?;
        v.local.clear();
        Some(v)
    }
}

impl PartialEq for Version {
    fn eq(&self, o: &Version) -> bool {
        self.cmp(o).is_eq()
    }
}
impl Eq for Version {}
impl PartialOrd for Version {
    fn partial_cmp(&self, o: &Version) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}
impl Ord for Version {
    fn cmp(&self, o: &Version) -> Ordering {
        cmp_components(&self.main, &o.main).then_with(|| cmp_components(&self.local, &o.local))
    }
}

/// `>=3.10,<4.0a0|5.*`: which versions fit.
#[derive(Debug, Clone)]
enum Which {
    Any,
    Is(Version),
    Not(Version),
    Less(Version),
    AtMost(Version),
    More(Version),
    AtLeast(Version),
    Starts(Version),
    NotStarts(Version),
    /// A pattern over the version's text: `1.*.3`.
    Glob(String),
    All(Vec<Which>),
    OneOf(Vec<Which>),
}

impl Which {
    fn parse(s: &str) -> Option<Which> {
        let mut at = 0;
        let w = Which::one_of(s, &mut at)?;
        (at == s.len()).then_some(w)
    }

    fn one_of(s: &str, at: &mut usize) -> Option<Which> {
        let mut l = vec![Which::all(s, at)?];
        while s[*at..].starts_with('|') {
            *at += 1;
            l.push(Which::all(s, at)?);
        }
        Some(if l.len() == 1 { l.pop()? } else { Which::OneOf(l) })
    }

    fn all(s: &str, at: &mut usize) -> Option<Which> {
        let mut l = vec![Which::one(s, at)?];
        while s[*at..].starts_with(',') {
            *at += 1;
            l.push(Which::one(s, at)?);
        }
        Some(if l.len() == 1 { l.pop()? } else { Which::All(l) })
    }

    fn one(s: &str, at: &mut usize) -> Option<Which> {
        if s[*at..].starts_with('(') {
            *at += 1;
            let w = Which::one_of(s, at)?;
            s[*at..].starts_with(')').then_some(())?;
            *at += 1;
            return Some(w);
        }
        let end = s[*at..].find([',', '|', ')']).map_or(s.len(), |n| *at + n);
        let term = &s[*at..end];
        *at = end;
        Which::term(term)
    }

    fn term(t: &str) -> Option<Which> {
        let op = ["==", "!=", ">=", "<=", "~=", "=", "<", ">"].into_iter().find(|o| t.starts_with(o)).unwrap_or("");
        let v = &t[op.len()..];
        if v == "*" {
            // (`!=*` fits nothing, and nothing says it.)
            return (op != "!=").then_some(Which::Any);
        }
        // `1.2.*`, and `1.2*`, which conda reads the same.
        let (v, open) = match v.strip_suffix(".*").or(v.strip_suffix('*')) {
            Some(r) => (r, true),
            None => (v, false),
        };
        if v.contains('*') {
            let ok = v.bytes().all(|b| b.is_ascii_alphanumeric() || b"._+!-*".contains(&b));
            return (ok && ["", "=", "=="].contains(&op)).then(|| Which::Glob(format!("{v}{}", if open { "*" } else { "" })));
        }
        let v = Version::parse(v)?;
        Some(match op {
            "" | "==" if !open => Which::Is(v),
            "" | "==" | "=" => Which::Starts(v),
            "!=" if open => Which::NotStarts(v),
            "!=" => Which::Not(v),
            ">=" => Which::AtLeast(v),
            ">" => Which::More(v),
            "<=" => Which::AtMost(v),
            "<" => Which::Less(v),
            "~=" => Which::All(vec![Which::Starts(v.shorter()?), Which::AtLeast(v)]),
            _ => return None,
        })
    }

    fn fits(&self, v: &Version) -> bool {
        match self {
            Which::Any => true,
            Which::Is(w) => v == w,
            Which::Not(w) => v != w,
            Which::Less(w) => v < w,
            Which::AtMost(w) => v <= w,
            Which::More(w) => v > w,
            Which::AtLeast(w) => v >= w,
            Which::Starts(w) => v.starts_with(w),
            Which::NotStarts(w) => !v.starts_with(w),
            Which::Glob(g) => glob(g, v.as_str()),
            Which::All(l) => l.iter().all(|w| w.fits(v)),
            Which::OneOf(l) => l.iter().any(|w| w.fits(v)),
        }
    }
}

/// `*_cp313`: whether `s` is as `pattern` has it, a `*` any text.
fn glob(pattern: &str, s: &str) -> bool {
    let mut parts = pattern.split('*');
    let first = parts.next().unwrap_or_default();
    let Some(mut rest) = s.strip_prefix(first) else { return false };
    let parts: Vec<&str> = parts.collect();
    let Some((last, middle)) = parts.split_last() else { return rest.is_empty() };
    for m in middle {
        match rest.find(m) {
            Some(n) => rest = &rest[n + m.len()..],
            None => return false,
        }
    }
    rest.ends_with(last)
}

/// What a package asks of another: its name, which versions, which builds.
#[derive(Debug, Clone)]
pub struct Spec {
    pub name: String,
    said: String,
    which: Which,
    build: Option<String>,
}

// (By its text: the solver keeps one of each.)
impl PartialEq for Spec {
    fn eq(&self, o: &Spec) -> bool {
        self.name == o.name && self.said == o.said
    }
}
impl Eq for Spec {}
impl std::hash::Hash for Spec {
    fn hash<H: std::hash::Hasher>(&self, h: &mut H) {
        self.name.hash(h);
        self.said.hash(h);
    }
}

impl std::fmt::Display for Spec {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(if self.said.is_empty() { "*" } else { &self.said })
    }
}

impl Spec {
    /// As a package's `depends` writes one. None: one nami doesn't read.
    pub fn parse(s: &str) -> Option<Spec> {
        let s = s.trim();
        let s = s.rsplit_once("::").map_or(s, |(_, r)| r);
        let (s, bracket) = match s.split_once('[') {
            Some((a, b)) => (a, Some(b.trim().strip_suffix(']')?)),
            None => (s, None),
        };
        let end = s.find(|c: char| c.is_whitespace() || "=<>!~".contains(c)).unwrap_or(s.len());
        let (name, rest) = (s[..end].to_ascii_lowercase(), s[end..].trim());
        if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)) {
            return None;
        }
        // The version, spaces beside its signs aside (`>= 1.0, <2`), then the build.
        let mut words: Vec<String> = Vec::new();
        let joins = |c: char| ",|=<>!~(".contains(c);
        for w in rest.split_whitespace() {
            match words.last_mut() {
                Some(l) if l.ends_with(joins) || w.starts_with([',', '|', ')']) => l.push_str(w),
                _ => words.push(w.to_string()),
            }
        }
        let (mut version, mut build) = match words.as_slice() {
            [] => (None, None),
            [v] => (Some(v.clone()), None),
            [v, b] => (Some(v.clone()), Some(b.clone())),
            _ => return None,
        };
        // `name=1.2=build` and `name ==1.2=build`, written with no space.
        if build.is_none()
            && let Some(v) = &version
            && !v.contains([',', '|', '<', '>', '!', '~'])
            && let (ops, Some((v2, b))) = (v.len() - v.trim_start_matches('=').len(), v.trim_start_matches('=').split_once('='))
        {
            (version, build) = (Some(format!("{}{v2}", &v[..ops])), Some(b.to_string()));
        }
        for kv in bracket.unwrap_or_default().split(',').map(str::trim).filter(|k| !k.is_empty()) {
            // (A version with a comma in brackets isn't split here: refused as unread.)
            let (k, v) = kv.split_once('=')?;
            let v = v.trim().trim_matches(['\'', '"']).to_string();
            match k.trim() {
                "version" => version = Some(v),
                "build" => build = Some(v),
                _ => return None,
            }
        }
        let build = build.filter(|b| b != "*");
        let which = match &version {
            Some(v) => Which::parse(v)?,
            None => Which::Any,
        };
        let said = [version.unwrap_or_default(), build.clone().unwrap_or_default()].join(" ").trim().to_string();
        Some(Spec { name, said, which, build })
    }

    /// `name` at a version as a nami file has it: `7` is any 7.x, `7.1.1` that one.
    pub fn asked(name: &str, version: Option<&str>) -> Option<Spec> {
        Some(match version {
            Some(v) => Spec { name: name.to_string(), said: format!("{v}.*"), which: Which::Starts(Version::parse(v)?), build: None },
            None => Spec { name: name.to_string(), said: String::new(), which: Which::Any, build: None },
        })
    }

    pub fn exactly(name: &str, version: &Version) -> Spec {
        Spec { name: name.to_string(), said: version.as_str().to_string(), which: Which::Is(version.clone()), build: None }
    }

    pub fn fits(&self, version: &Version, build: &str) -> bool {
        self.which.fits(version) && self.build.as_deref().is_none_or(|b| glob(b, build))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &str) -> Version {
        Version::parse(s).unwrap_or_else(|| panic!("{s}"))
    }

    #[test]
    fn versions_in_condas_order() {
        // conda's own test of its VersionOrder.
        let rising = [
            "0.4", "0.4.1.rc", "0.4.1", "0.5a1", "0.5b3", "0.5C1", "0.5", "0.9.6", "0.960923", "1.0", "1.1dev1", "1.1_", "1.1a1", "1.1.dev1", "1.1.a1", "1.1", "1.1.post1", "1.1post1", "1996.07.12", "1!0.4.1", "1!3.1.1.6", "2!0.4.1",
        ];
        for w in rising.windows(2) {
            // (`1.1.post1` is `1.1.0post1`, before `1.1post1`.)
            assert!(v(w[0]) < v(w[1]), "{} < {}", w[0], w[1]);
        }
        for (a, b) in [("0.4", "0.4.0"), ("1.1.0post1", "1.1.post1"), ("1.0", "0!1.0"), ("1-2", "1_2")] {
            assert_eq!(v(a), v(b));
        }
        for w in ["1.0.1dev", "1.0.1_", "1.0.1a", "1.0.1b", "1.0.1c", "1.0.1d", "1.0.1rc", "1.0.1", "1.0.1post.a", "1.0.1post.b", "1.0.1post.z", "1.0.1post.za", "1.0.2"].windows(2) {
            assert!(v(w[0]) < v(w[1]), "{} < {}", w[0], w[1]);
        }
        assert!(v("1!164.3095") > v("164.9999") && v("2026.12.1") > v("2026.9.30") && v("1.0+1") > v("1.0"));
        for bad in ["", "3.5&1", "5.5..mw", "1!2!3", "a!1.0", "1 0"] {
            assert!(Version::parse(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn what_a_dependency_asks_for() {
        let fits = |spec: &str, version: &str, build: &str| Spec::parse(spec).unwrap_or_else(|| panic!("{spec}")).fits(&v(version), build);
        for (spec, yes, no) in [
            ("a", "1", ""),
            ("a *", "1", ""),
            ("a >=1.8.5,<3.0a0", "2.9.1", "3.0"),
            ("a >=1.8.5,<3.0a0", "1.8.5", "1.8.4"),
            ("a >=1!164.3095,<1!165", "1!164.3095", "164.3095"),
            ("a 1.7.*", "1.7", "1.70"),
            ("a 1.7*", "1.7.1", "1.8"),
            ("a 1.7", "1.7.0", "1.7.1"),
            ("a =1.7", "1.7.1", "1.8"),
            ("a ==1.7", "1.7", "1.7.1"),
            ("a !=1.7", "1.7.1", "1.7.0"),
            ("a !=1.7.*", "1.8", "1.7.3"),
            ("a ~=1.4.2", "1.4.9", "1.5"),
            ("a 3.8.*|>=3.10", "3.8.1", "3.9"),
            ("a (>=1,<2)|>3", "1.5", "2.5"),
            ("a >= 1.0, <2", "1.5", "2"),
            ("a>=1.0", "1.0", "0.9"),
            ("a >=2.7,!=3.0.*,<4", "3.1", "3.0.2"),
            ("a >=1.2.*", "1.2", "1.1"),
            ("a 1.*.3", "1.2.3", "1.2.4"),
            ("a 1.0a", "1.0a", "1.0b"),
            ("conda-forge::a >1", "2", "1"),
            ("a[version='>=2']", "2", "1"),
        ] {
            assert!(fits(spec, yes, "0"), "{spec} {yes}");
            assert!(no.is_empty() || !fits(spec, no, "0"), "{spec} {no}");
        }
        assert!(fits("python_abi 3.13.* *_cp313", "3.13", "8_cp313") && !fits("python_abi 3.13.* *_cp313", "3.13", "8_cp313t"));
        assert!(fits("libblas * *openblas", "3.9.0", "34_h59b9bed_openblas") && !fits("libblas * *mkl", "3.9.0", "34_h59b9bed_openblas"));
        assert!(fits("a 1.2.3 h1_0", "1.2.3", "h1_0") && !fits("a 1.2.3 h1_0", "1.2.3", "h1_1"));
        assert!(fits("a=1.2=h1_0", "1.2.3", "h1_0") && !fits("a=1.2=h1_0", "1.2.3", "h2"));
        // As libgcc's constraint on libgcc-ng has it.
        assert!(fits("libgcc-ng ==15.2.0=*_14", "15.2.0", "h69a702a_14") && !fits("libgcc-ng ==15.2.0=*_14", "15.2.0", "h69a702a_7") && !fits("libgcc-ng ==15.2.0=*_14", "15.2.1", "h_14"));
        assert!(glob("a*b*c", "axxbxc") && !glob("a*b*c", "axxc") && glob("*", "") && !glob("ab", "abc"));
        for bad in ["", "a b c d", "a >=", "a[when='python']", "a ^1.2$", "a (1"] {
            assert!(Spec::parse(bad).is_none(), "{bad}");
        }
        let asked = |s: &str, x: &str| Spec::asked("a", Some(s)).unwrap().fits(&v(x), "");
        assert!(asked("7", "7.1.1") && !asked("7", "70") && asked("7.1.1", "7.1.1") && !asked("7.1", "7.10"));
    }
}
