//! The packages the daily run found and didn't list, and why (community-failed.json, beside
//! community.json and signed with it): `nami package status` tells a package's author.
//!
//! The output is what other people's builds and checks printed, so it's cleaned (`clean`)
//! where it's written and again where it's shown; packaging/community-discover.py cleans it
//! too, before the list's job signs it.

use std::path::Path;

use anyhow::{anyhow, ensure, Context, Result};
use serde::{Deserialize, Serialize};

use super::{Recipe, Store, Tested};

/// Next to community.json.
pub const FILE: &str = "community-failed.json";
/// The last lines kept of a step's output, the longest a line may be, and how many failures of
/// one repo keep theirs.
pub const LINES: usize = 20;
pub const WIDTH: usize = 200;
const PER_REPO: usize = 20;
/// The daily run is late when the list is older than this: a day, and the hours a run may take.
const LATE: u64 = 36 * 3600;
const DAY: u64 = 24 * 3600;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Failure {
    pub repo: String,
    /// The package's name, its folder's.
    pub package: String,
    /// Its folder in the repo: packages/<name>.
    pub path: String,
    pub commit: String,
    /// `read`, `build` or `checks`.
    pub step: String,
    #[serde(default)]
    pub output: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Failures {
    pub format: u32,
    pub made: String,
    pub failures: Vec<Failure>,
}

impl Failures {
    pub fn find(&self, repo: &str, path: &str, commit: &str) -> Option<&Failure> {
        self.failures.iter().find(|f| f.repo.eq_ignore_ascii_case(repo) && f.path == path && f.commit == commit)
    }

    /// Adds `r`'s failure, with the output its test had.
    pub fn add(&mut self, r: &Recipe, tested: &Tested) {
        let reason = tested.failed.as_deref().unwrap_or_default();
        let had = self.failures.iter().filter(|f| f.repo == r.repo).count();
        let output = if had < PER_REPO { tested.output.clone() } else { Vec::new() };
        self.failures.push(Failure { repo: r.repo.clone(), package: r.name.clone(), path: r.path.clone(), commit: r.commit.clone(), step: step_of(reason).into(), output });
    }
}

/// The step a reason is of (`test_folder` words them).
pub fn step_of(reason: &str) -> &'static str {
    if reason.starts_with("doesn't read") {
        "read"
    } else if reason.starts_with("doesn't build") {
        "build"
    } else {
        "checks"
    }
}

/// A step that failed, in words.
pub fn step_said(step: &str) -> &'static str {
    match step {
        "read" => "its package file has an error",
        "build" => "the build failed",
        _ => "a check failed",
    }
}

/// A build's log, by the path its error names (`full log: <path>`), only from `logs`, where nami
/// keeps them: the error has the build's own words in it too.
fn log_of(error: &str, logs: &Path) -> Option<String> {
    let at = error.rsplit("full log: ").next()?.split(['\n', ')']).next()?.trim();
    let at = Path::new(at).canonicalize().ok().filter(|p| logs.canonicalize().is_ok_and(|l| p.starts_with(l)))?;
    let mut f = std::fs::File::open(at).ok()?;
    let long = f.metadata().ok()?.len();
    std::io::Seek::seek(&mut f, std::io::SeekFrom::Start(long.saturating_sub(64 << 10))).ok()?;
    let mut data = Vec::new();
    std::io::Read::read_to_end(&mut f, &mut data).ok()?;
    Some(String::from_utf8_lossy(&data).into_owned())
}

/// The last lines a failed build printed: its log's, else what the error says.
pub fn build_output(error: &str, logs: &Path) -> Vec<String> {
    log_of(error, logs).map(|l| clean(&l)).filter(|l| !l.is_empty()).unwrap_or_else(|| clean(without_log(error)))
}

/// A reason without the path of a log on the computer that ran the test.
pub fn without_log(reason: &str) -> &str {
    let cut = reason.find("full log: ").unwrap_or(reason.len());
    reason[..cut].trim_end_matches([' ', ';', '/', '(', '\n'])
}

/// The last LINES lines of `text` that say something, each at most WIDTH letters, without what
/// a terminal acts on: escape sequences, control characters, and those that turn text around
/// or hide it.
pub fn clean(text: &str) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for l in plain(text).lines() {
        // (A progress line written over itself: what it ended as.)
        let l = l.trim_end_matches('\r').rsplit('\r').next().unwrap_or_default();
        let l: String = l.chars().map(|c| if c == '\t' { ' ' } else { c }).filter(|c| !hidden(*c)).collect();
        let l = l.trim_end();
        if l.is_empty() {
            continue;
        }
        lines.push(if l.chars().count() > WIDTH { format!("{}…", l.chars().take(WIDTH - 1).collect::<String>()) } else { l.to_string() });
    }
    lines.split_off(lines.len().saturating_sub(LINES))
}

/// One line of it, for a sentence.
pub fn clean_line(text: &str) -> String {
    clean(text).join(" ")
}

fn hidden(c: char) -> bool {
    c.is_control() || matches!(c, '\u{ad}' | '\u{61c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{fff9}'..='\u{fffb}' | '\u{e0000}'..='\u{e007f}')
}

/// Without its escape sequences: `ESC [ ... letter`, `ESC ] ... BEL` (or `ESC \`), `ESC x`.
fn plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('[') => {
                while chars.next_if(|c| !('@'..='~').contains(c) && *c != '\n').is_some() {}
                chars.next_if(|c| *c != '\n');
            }
            Some(']' | 'P' | '_' | '^') => {
                while chars.next_if(|c| !matches!(c, '\u{7}' | '\u{1b}' | '\n')).is_some() {}
                if chars.next_if_eq(&'\u{1b}').is_some() {
                    chars.next_if_eq(&'\\');
                } else {
                    chars.next_if_eq(&'\u{7}');
                }
            }
            Some('\n') => out.push('\n'),
            _ => {}
        }
    }
    out
}

/// The list as it's published now, and what failed (None: this address has no such file, or
/// not one signed by a key this computer trusts).
pub struct Published {
    pub list: super::List,
    pub failures: Option<Failures>,
}

/// Fetched now, not the copy a search keeps for a day.
pub fn published(store: &Store) -> Result<Published> {
    let from = super::url(store).ok_or_else(|| anyhow!("this computer's catalog has no list of community packages"))?;
    let get = |from: &str| -> Result<Option<(Vec<u8>, Vec<u8>)>> {
        let Some(data) = super::read(store, from)? else { return Ok(None) };
        let sig = super::read(store, &format!("{from}.sig"))?.ok_or_else(|| anyhow!("{from} isn't signed"))?;
        Ok(Some((data, sig)))
    };
    let (data, sig) = get(&from)?.ok_or_else(|| anyhow!("{from}: not found"))?;
    let mut list = super::verified(store, &data, &sig)?;
    if from.starts_with("https://") || from.starts_with("http://") {
        let cache = super::cache_file();
        list = super::not_older(cache.as_deref(), list)?;
        if let Some(c) = &cache {
            super::keep(c, &data, &sig);
            super::note_made(c, &list);
        }
    }
    let beside = from.rsplit_once('/').map_or_else(|| FILE.to_string(), |(d, _)| format!("{d}/{FILE}"));
    let failures = get(&beside).and_then(|f| f.map(|(d, s)| verified(store, &d, &s)).transpose()).unwrap_or_else(|e| {
        eprintln!("{}", crate::style::err().dim(&format!("Why packages failed can't be read: {e:#}")));
        None
    });
    Ok(Published { list, failures })
}

fn verified(store: &Store, data: &[u8], sig: &[u8]) -> Result<Failures> {
    crate::catalog::CatalogKeys::of(store).verify(data, &String::from_utf8_lossy(sig)).with_context(|| format!("{FILE}'s signature"))?;
    let f: Failures = serde_json::from_slice(data).with_context(|| format!("reading {FILE}"))?;
    ensure!(f.format == super::FORMAT, "{FILE} is in a newer format ({}); a newer nami reads it", f.format);
    Ok(f)
}

/// When the next list comes, as far as the last one's date tells.
#[derive(Debug, PartialEq, Clone, Copy)]
pub enum Next {
    /// About then (seconds since 1970).
    About(u64),
    /// A day has passed; the run may be under way.
    Due,
    /// The list is older than a daily run leaves it: this old.
    Late(u64),
    /// The list doesn't say when it was made.
    Unknown,
}

pub fn next(made: &str, now: u64) -> Next {
    match seconds(made) {
        None => Next::Unknown,
        Some(m) if m + DAY > now => Next::About(m + DAY),
        Some(m) if m + LATE > now => Next::Due,
        Some(m) => Next::Late(now - m),
    }
}

/// When the next list comes, in sentences.
pub fn next_said(made: &str, now: u64) -> String {
    let last = format!("The list is made once a day, last on {}", date_said(made));
    match next(made, now) {
        Next::About(t) => format!("{last}. The next run is due about {}.", date_said(&crate::image::oci::time(t))),
        Next::Due => format!("{last}. The next run is due now."),
        Next::Late(old) => format!("{last}, {} ago. Its daily run has not finished since, so when the next list comes is not known.", if old < 2 * DAY { crate::tell::count((old / 3600) as usize, "hour", "hours") } else { crate::tell::count((old / DAY) as usize, "day", "days") }),
        Next::Unknown => "The list does not say when it was made, so when the next one comes is not known.".into(),
    }
}

/// `2026-12-27T03:41:09Z` as `2026-12-27 03:41 UTC`.
pub fn date_said(t: &str) -> String {
    match seconds(t) {
        Some(_) => format!("{} {} UTC", &t[..10], &t[11..16]),
        None => clean_line(t),
    }
}

/// `YYYY-MM-DDTHH:MM:SSZ` as seconds since 1970.
pub fn seconds(t: &str) -> Option<u64> {
    let b = t.as_bytes();
    if b.len() != 20 || !t.is_ascii() || [(4, b'-'), (7, b'-'), (10, b'T'), (13, b':'), (16, b':'), (19, b'Z')].iter().any(|(i, c)| b[*i] != *c) {
        return None;
    }
    let n = |r: std::ops::Range<usize>| t[r].parse::<i64>().ok().filter(|n| *n >= 0);
    let (y, m, d) = (n(0..4)?, n(5..7)?, n(8..10)?);
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    // Days since 1970-01-01 of a date (Howard Hinnant's days_from_civil).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
    u64::try_from(days * 86_400 + n(11..13)? * 3600 + n(14..16)? * 60 + n(17..19)?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_is_plain_short_and_the_last_of_it() {
        assert_eq!(clean("\u{1b}[31mred\u{1b}[0m\ttab\r\n\n  \n\u{1b}]0;title\u{7}after\n"), ["red tab", "after"]);
        assert_eq!(clean("10%\r50%\r100% done\n"), ["100% done"]);
        assert_eq!(clean("a\u{202e}b\u{200b}c\u{0}\u{8}d\u{9b}e"), ["abcde"]);
        let many: String = (0..100).map(|n| format!("line {n}\n")).collect();
        let c = clean(&many);
        assert_eq!((c.len(), c[0].as_str(), c[LINES - 1].as_str()), (LINES, "line 80", "line 99"));
        assert_eq!(clean(&"x".repeat(5000))[0].chars().count(), WIDTH);
        // Cleaned again, it's the same.
        assert_eq!(clean(&c.join("\n")), c);
        assert!(clean("\u{1b}").is_empty() && clean("\u{1b}[").is_empty() && clean("\u{1b}]x").is_empty());
    }

    #[test]
    fn a_failed_build_says_its_log() {
        let logs = std::env::temp_dir().join(format!("nami-failed-logs-{}", std::process::id()));
        std::fs::create_dir_all(&logs).unwrap();
        let log = logs.join("x.log");
        std::fs::write(&log, "configure\nmain.c:1: error: no zlib.h\n").unwrap();
        let error = format!("build failed (exit status: 2); full log: {}", log.display());
        assert_eq!(build_output(&error, &logs), ["configure", "main.c:1: error: no zlib.h"]);
        assert_eq!(without_log(&error), "build failed (exit status: 2)");
        // A build that names another file isn't given it.
        assert_eq!(build_output(&error, &logs.join("other")), ["build failed (exit status: 2)"]);
        assert_eq!(build_output(&format!("x: full log: /etc/hostname\nfull log: {}/../../etc/hostname", logs.display()), &logs), ["x:"]);
        std::fs::remove_dir_all(&logs).unwrap();
        assert_eq!(build_output(&error, &logs), ["build failed (exit status: 2)"], "the log is gone");
        assert_eq!([step_of("doesn't build: x"), step_of("doesn't read: line 1: x"), step_of("check “x” failed: no doesn't match \"y\"")], ["build", "read", "checks"]);
    }

    #[test]
    fn the_next_list_by_the_last_ones_date() {
        assert_eq!(seconds("1970-01-02T00:00:01Z"), Some(86_401));
        assert_eq!(seconds("2026-12-26T23:59:59Z"), Some(1_798_329_599));
        for bad in ["", "2026-12-26", "2026-13-26T23:59:59Z", "2026-12-26T23:59:59+", "yesterday, or then"] {
            assert_eq!(seconds(bad), None, "{bad}");
        }
        let made = "2026-12-26T03:41:09Z";
        let m = seconds(made).unwrap();
        assert_eq!(next(made, m + 3600), Next::About(m + DAY));
        assert_eq!(next(made, m + DAY), Next::Due);
        assert_eq!(next(made, m + 9 * DAY), Next::Late(9 * DAY));
        assert_eq!(next_said(made, m + 3600), "The list is made once a day, last on 2026-12-26 03:41 UTC. The next run is due about 2026-12-27 03:41 UTC.");
        assert!(next_said(made, m + 9 * DAY).contains("9 days ago. Its daily run has not finished since"));
        assert!(!next_said(made, m + 9 * DAY).contains("due"), "no time the list's date contradicts");
        assert!(next_said("", m).contains("not known"));
    }
}
