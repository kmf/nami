//! A plugin that says what it shows: `data`, `view` and `bar` in plugin.nami, read into a
//! [`Program`] with its names, functions and shapes checked. Only here has the language `if`,
//! `else`, `for` and the call of an imported function; in every other file they're mistakes.
//!
//! A line in `data` is a plain value or one call on names, never a call in a call. So every
//! program ends, and what a plugin can reach is read from its file: the hosts in its addresses,
//! and what the packages it imports say of their functions.

#[path = "plugin/program.rs"]
pub mod program;
#[path = "../duration.rs"]
mod duration;

use std::collections::{BTreeMap, BTreeSet, HashSet};

use serde_json::Value;

use super::{hinted, mistake, plain, text, tokens, Import, Mistake, Node, Reader, Row, Token};
use program::*;

/// The words of a block of the plugin, for a line that starts with one it hasn't.
const TOP: [&str; 9] = ["about", "places", "every", "data", "view", "bar", "at", "widget", "share"];
const PLACES: [&str; 3] = ["bar", "widget", "settings"];
const SIZES: [&str; 3] = ["small", "medium", "large"];
/// What a widget hasn't: it takes no keys, doesn't scroll, and is dragged by the pointer.
const NOT_ON_A_WIDGET: [(&str, &str); 3] = [("text-field", "it takes the keyboard"), ("choice", "its options need a pop-up"), ("slider", "dragging moves the widget")];
/// Each time starts the plugin.
const SOONEST: u64 = 30;

/// A plugin and all that's wrong in its file.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Plugin {
    pub name: String,
    pub about: String,
    pub places: Vec<String>,
    pub program: Program,
    /// What isn't wrong but likely not meant.
    pub notes: Vec<String>,
}

#[derive(Clone, Copy, PartialEq)]
enum Has {
    Nothing,
    Text,
    Number,
    YesNo,
    List,
    /// Anything that can be shown, and it can be left out.
    Shown,
}

/// A component: what its second value is, its fields, and its steps.
struct Kind {
    name: &'static str,
    titled: bool,
    value: Has,
    fields: &'static [(&'static str, Has)],
    steps: &'static str,
}

const fn kind(name: &'static str, titled: bool, value: Has, fields: &'static [(&'static str, Has)], steps: &'static str) -> Kind {
    Kind { name, titled, value, fields, steps }
}

const KINDS: [Kind; 10] = [
    kind("section", false, Has::Nothing, &[("note", Has::Text)], ""),
    kind("row", true, Has::Shown, &[("detail", Has::Shown), ("icon", Has::Text)], "click"),
    kind("switch", true, Has::YesNo, &[("detail", Has::Shown)], "change"),
    kind("choice", true, Has::Text, &[("detail", Has::Shown)], "change"),
    kind("button", true, Has::Nothing, &[("title", Has::Text), ("detail", Has::Shown), ("main", Has::YesNo)], "click"),
    kind("text", true, Has::Nothing, &[("headline", Has::YesNo)], ""),
    kind("text-field", true, Has::Shown, &[("detail", Has::Shown), ("placeholder", Has::Text)], "change"),
    kind("slider", true, Has::Number, &[("min", Has::Number), ("max", Has::Number), ("step", Has::Number), ("unit", Has::Text), ("detail", Has::Shown)], "change"),
    kind("progress", true, Has::Number, &[("max", Has::Number), ("detail", Has::Shown)], ""),
    kind("chart", true, Has::List, &[("x", Has::Nothing), ("y", Has::Nothing), ("kind", Has::Nothing), ("unit", Has::Text)], ""),
];

/// Whether a plugin's lines say what it shows, or are those of a plugin with a command.
fn says(rows: &[Row]) -> bool {
    rows.iter().any(|r| matches!(text(&r.name), Some("data" | "view" | "places" | "at" | "every")))
}

/// Whether the block in `src` is a plugin's.
pub(super) fn starts(src: &str) -> bool {
    src.lines().any(|l| l.starts_with("plugin "))
}

struct Opened {
    imports: Vec<Import>,
    title: String,
    rows: Vec<Row>,
    line: usize,
}

/// The imports and the one block of a file, before any word in it is known.
fn opened(src: &str) -> Result<Opened, Mistake> {
    let mut r = Reader { tokens: tokens(src)?, at: 0, deep: 0, takes_on: false, long: true, on: Vec::new() };
    let mut imports: Vec<Import> = Vec::new();
    loop {
        r.skip();
        let (t, line) = r.next();
        match t {
            Token::Word(w) if w == "from" => {
                let these = super::import(&mut r, line)?;
                let end = r.ended();
                imports.extend(these.into_iter().map(|(here, address, at)| Import { here, address, line: at, all: (line, end) }));
            }
            Token::Word(w) if w == "plugin" || w == "package" => {
                let title = match r.next().0 {
                    Token::Word(s) | Token::Text(s) => s,
                    _ => return Err(mistake(line, format!("{w} needs a name"))),
                };
                let Node::Rows(rows) = r.value()? else { return Err(mistake(line, format!("{w} {title} needs a {{ on its line"))) };
                r.skip();
                return match r.next() {
                    (Token::Eof, _) => Ok(Opened { imports, title, rows, line }),
                    (_, at) => Err(mistake(at, format!("nothing comes after the {w}'s block"))),
                };
            }
            _ => return Err(mistake(line, "a plugin's file has its imports and then plugin \"Name\" {")),
        }
    }
}

/// The plugin in `src`; `package` has the text of a package.nami at a path from its folder.
/// None for a plugin with a command (`run`), which `from_str` reads as before.
#[allow(dead_code)] // (nami's app reads them so.)
pub fn read(src: &str, package: &dyn Fn(&str) -> Option<String>) -> Result<Option<Plugin>, Vec<Mistake>> {
    let o = opened(src).map_err(|m| vec![m])?;
    if !says(&o.rows) {
        return Ok(None);
    }
    checked(o, Some(package)).map(Some)
}

/// What's wrong in a plugin's block that can be seen without its packages. (`from_str`'s.)
pub(super) fn first_mistake(src: &str) -> Result<Option<Plugin>, Mistake> {
    let o = opened(src)?;
    if !says(&o.rows) {
        return Ok(None);
    }
    checked(o, None).map(Some).map_err(|mut all| all.swap_remove(0))
}

/// Where a value can come from by its name, the innermost last.
type Scope = Vec<(String, Shape, bool)>;

struct Checker<'a> {
    wrong: Vec<Mistake>,
    notes: Vec<String>,
    modules: Vec<(&'a str, usize)>,
    /// The packages' functions by the name each has here; None for one that isn't here to read.
    packages: BTreeMap<String, Option<BTreeMap<String, Function>>>,
    used: HashSet<String>,
    /// The names in `data`, and which are plain.
    state: BTreeSet<String>,
    hosts: Vec<String>,
}

fn checked(o: Opened, package: Option<&dyn Fn(&str) -> Option<String>>) -> Result<Plugin, Vec<Mistake>> {
    let mut c = Checker { wrong: Vec::new(), notes: Vec::new(), modules: Vec::new(), packages: BTreeMap::new(), used: HashSet::new(), state: BTreeSet::new(), hosts: Vec::new() };
    let mut out = Plugin { name: o.title.clone(), ..Default::default() };
    c.imports(&o.imports, package);
    let mut had: HashSet<&str> = HashSet::new();
    let (mut data, mut at): (&[Row], Vec<(&Row, String)>) = (&[], Vec::new());
    for r in &o.rows {
        let name = text(&r.name).unwrap_or_default();
        if name != "at" && !had.insert(name) {
            c.say(hinted(r.line, format!("{name} is given twice"), "Keep one."));
            continue;
        }
        match (name, r.values.as_slice()) {
            ("about", [Node::Text(t)]) => out.about = t.clone(),
            ("about", _) => c.say(hinted(r.line, "about is one sentence in quotes", "about \"Departures from one stop.\"")),
            ("places", [Node::Rows(rows)]) => {
                for r in rows {
                    let place = text(&r.name).unwrap_or_default();
                    if !PLACES.contains(&place) || !r.values.is_empty() {
                        c.say(mistake(r.line, format!("places has no {place}. It has one or more of: bar, widget, settings, one to a line.")));
                    }
                    out.places.push(place.to_string());
                }
            }
            // (A number alone is seconds, as in all of nami's files.)
            ("every", [v]) => match text(v).map(duration::seconds) {
                Some(Ok(n)) if (SOONEST..=86400).contains(&n) => out.program.every = n,
                Some(Err(why)) => c.say(mistake(r.line, format!("every: {why}"))),
                _ => c.say(hinted(r.line, format!("every is {SOONEST}s at least, and a day at most"), "every \"60s\"")),
            },
            ("every", _) => c.say(hinted(r.line, "every is how often what it shows is read again", "every \"60s\"")),
            ("data", [Node::Rows(rows)]) => data = rows,
            ("view" | "bar" | "widget" | "share", [Node::Rows(_)]) => {}
            ("at", [Node::Word(n), Node::Rows(_)]) => at.push((r, n.clone())),
            ("at", _) => c.say(hinted(r.line, "at takes a time's name and what to do then", "at ends { ... }, with ends a line in data")),
            ("places" | "data" | "view" | "bar" | "widget" | "share", _) => c.say(mistake(r.line, format!("{name} is a block: {name} {{ ... }}"))),
            ("access", _) => c.say(hinted(r.line, "a plugin has no access of its own", "namiOS reads the hosts from its addresses, and a package's function names its commands.")),
            _ => c.say(mistake(r.line, format!("a plugin has no {name}. It has: {}.", TOP.join(", ")))),
        }
    }
    let rows = |name: &str| o.rows.iter().find(|r| text(&r.name) == Some(name)).and_then(|r| match r.values.as_slice() { [Node::Rows(rows)] => Some(rows.as_slice()), _ => None });
    let (view, bar) = (rows("view").unwrap_or_default(), rows("bar").unwrap_or_default());
    // Its size, and what it shows.
    let (sizes, widget): (Vec<Row>, Vec<Row>) = rows("widget").unwrap_or_default().iter().cloned().partition(|r| text(&r.name) == Some("size"));
    // Every name first, then what sets a `none`, and with those the shapes.
    let mut scope = c.plain_lines(data);
    let steps: Vec<&[Row]> = [view, &widget].into_iter().chain(at.iter().filter_map(|(r, _)| match &r.values[1] { Node::Rows(rows) => Some(rows.as_slice()), _ => None })).collect();
    for _ in 0..3 {
        let (wrong, notes, hosts) = (c.wrong.clone(), c.notes.clone(), c.hosts.clone());
        c.computed(data, &mut scope);
        c.set_later(&steps, &mut scope);
        (c.wrong, c.notes, c.hosts) = (wrong, notes, hosts);
    }
    out.program.data = c.computed(data, &mut scope);
    out.program.view = c.items(view, &mut scope, &["view"]);
    out.program.widget = c.items(&widget, &mut scope, &["widget"]);
    out.program.size = c.size(&sizes);
    out.program.bar = c.bar(bar, &scope);
    for (r, name) in &at {
        match scope.iter().find(|s| s.0 == *name) {
            Some((_, Shape::Time | Shape::Any | Shape::Nothing, _)) if c.state.contains(name) => {}
            Some(_) => c.say(mistake(r.line, format!("at {name}: {name} has to be a time that's set, such as ends none"))),
            None => c.no_name(r.line, name, &scope),
        }
        let Node::Rows(rows) = &r.values[1] else { continue };
        let steps = c.steps(rows, &scope);
        out.program.at.push((name.clone(), steps));
    }
    for r in rows("share").unwrap_or_default() {
        let what = text(&r.name).unwrap_or_default();
        let [Node::Word(name)] = r.values.as_slice() else {
            c.say(hinted(r.line, format!("{what} takes the name of a line in data"), "share { text phrase }, with phrase \"\" in data"));
            continue;
        };
        if !SHARED.contains(&what) {
            c.say(mistake(r.line, format!("share has no {what}. It has one or more of: {}, one to a line.", SHARED.join(", "))));
            continue;
        }
        match scope.iter().find(|s| s.0 == *name) {
            Some((_, Shape::Text | Shape::Any | Shape::Nothing, _)) if c.state.contains(name) => {}
            Some(_) => c.say(hinted(r.line, format!("{what} {name}: {name} has to be plain text in data, as what's shared is put there"), format!("{name} \"\""))),
            None => c.no_name(r.line, name, &scope),
        }
        if out.program.share.insert(what.into(), name.clone()).is_some() {
            c.say(hinted(r.line, format!("{what} is given twice"), "Keep one."));
        }
    }
    let places = |p: &str| out.places.iter().any(|x| x == p);
    if out.places.is_empty() {
        c.say(mistake(o.line, "places is missing. It has one or more of: bar, widget, settings, one to a line."));
    }
    let opens = places("bar") || places("settings") || !places("widget");
    if view.is_empty() && opens {
        c.say(mistake(o.line, "view is missing. It's what the panel or the page shows."));
    }
    if !view.is_empty() && !opens && rows("share").is_none() {
        c.say(mistake(o.line, "there's a view, but places has neither bar nor settings, where it would be shown"));
    }
    if view.is_empty() && !opens && rows("share").is_some() {
        c.say(mistake(o.line, "view is missing. It's what's shown when something is shared with the plugin."));
    }
    if places("widget") && widget.is_empty() {
        c.say(hinted(o.line, "places has widget, so the plugin needs a widget block", "widget { size small and text \"{name}\", one to a line }"));
    }
    if !places("widget") && !widget.is_empty() && !out.places.is_empty() {
        c.say(mistake(o.line, "there's a widget block, but places has no widget"));
    }
    if places("bar") && bar.is_empty() {
        c.say(hinted(o.line, "places has bar, so the plugin needs a bar block", "bar { icon \"clock\" and text \"{name}\", one to a line }"));
    }
    if !places("bar") && !bar.is_empty() && !out.places.is_empty() {
        c.say(mistake(o.line, "there's a bar block, but places has no bar"));
    }
    for i in &o.imports {
        if !c.used.contains(&i.here) {
            c.say(hinted(i.line, format!("{} is imported and never used", i.here), "Take the import out."));
        }
    }
    out.program.every = out.program.every.max(if out.program.every == 0 { 60 } else { SOONEST });
    out.program.functions = c.packages.iter().filter_map(|(name, f)| Some((name, f.as_ref()?))).flat_map(|(name, fs)| fs.iter().map(move |(f, how)| (format!("{name}.{f}"), how.clone()))).filter(|(name, _)| c.used.contains(name)).collect();
    out.program.hosts = std::mem::take(&mut c.hosts);
    out.notes = std::mem::take(&mut c.notes);
    if c.wrong.is_empty() {
        return Ok(out);
    }
    c.wrong.sort_by_key(|m| m.line);
    let mut had = HashSet::new();
    c.wrong.retain(|m| had.insert((m.line, m.message.clone())));
    Err(c.wrong)
}

fn is_name(w: &str) -> bool {
    w.starts_with(|c: char| c.is_ascii_lowercase()) && w.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') && !["if", "else", "for", "in", "set", "value", "data", "empty", "none", "true", "false"].contains(&w)
}

/// `{name}` and `{name.field}` in a text, `{{` being a `{`.
fn parts(t: &str) -> Result<Vec<Part>, String> {
    let (mut out, mut said, mut rest) = (Vec::new(), String::new(), t);
    while let Some(at) = rest.find(['{', '}']) {
        said.push_str(&rest[..at]);
        let brace = &rest[at..];
        if brace.starts_with("{{") || brace.starts_with("}}") {
            said.push_str(&brace[..1]);
            rest = &brace[2..];
            continue;
        }
        let Some(end) = brace.find('}').filter(|e| *e > 0) else { return Err(format!("a {} in a text is written twice: {0}{0}", &brace[..1])) };
        let name = brace[1..end].trim();
        if name.is_empty() || !name.split('.').all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))) {
            return Err(format!("{{{name}}}: a text takes a name in {{ }}, such as {{total}} or {{d.line}}. What has to be worked out is a line in data."));
        }
        if !said.is_empty() {
            out.push(Part::Text(std::mem::take(&mut said)));
        }
        out.push(Part::Path(name.split('.').map(String::from).collect()));
        rest = &brace[end + 1..];
    }
    said.push_str(rest);
    if !said.is_empty() || out.is_empty() {
        out.push(Part::Text(said));
    }
    Ok(out)
}

fn literal(n: &Node) -> Option<Value> {
    Some(match n {
        Node::Text(t) => t.as_str().into(),
        Node::Word(w) => match plain(w) {
            serde_yaml::Value::Bool(b) => b.into(),
            serde_yaml::Value::Null => Value::Null,
            serde_yaml::Value::Number(n) => serde_json::Number::from_f64(n.as_f64()?)?.into(),
            _ => return None,
        },
        Node::List(l) => l.iter().map(|i| literal(&i.node)).collect::<Option<Vec<_>>>()?.into(),
        Node::Rows(rows) => rows.iter().map(|r| match r.values.as_slice() {
            [v] => Some((text(&r.name)?.to_string(), literal(v)?)),
            _ => None,
        }).collect::<Option<serde_json::Map<_, _>>>()?.into(),
        Node::Tagged(..) => return None,
    })
}

fn shape_of(v: &Value) -> Shape {
    match v {
        Value::Null => Shape::Nothing,
        Value::Bool(_) => Shape::YesNo,
        Value::Number(_) => Shape::Number,
        Value::String(_) => Shape::Text,
        Value::Array(l) => Shape::List(Box::new(l.first().map_or(Shape::Any, shape_of))),
        Value::Object(m) => Shape::Map(Box::new(m.values().next().map_or(Shape::Any, shape_of))),
    }
}

/// A shape as it's written after a name: `text`, `list time`, `list { ... }`, `text optional`.
fn shape(line: usize, of: &str, values: &[Node]) -> Result<(Shape, bool), Mistake> {
    let words: Vec<&str> = values.iter().filter_map(text).collect();
    let mut rest: Vec<&Node> = values.iter().collect();
    let optional = words.contains(&"optional");
    rest.retain(|n| text(n) != Some("optional"));
    let one = |n: Option<&&Node>| -> Result<Shape, Mistake> {
        Ok(match n {
            Some(Node::Word(w)) => match w.as_str() {
                "text" => Shape::Text,
                "number" => Shape::Number,
                "yes-no" => Shape::YesNo,
                "time" => Shape::Time,
                "duration" => Shape::Duration,
                "bytes" => Shape::Bytes,
                w => return Err(hinted(line, format!("{of}: {w} isn't what a value can be"), "text, number, yes-no, time, duration, bytes, a block { } of fields, or list or map before one of these. optional after it, when it can be missing.")),
            },
            Some(Node::Rows(rows)) => {
                let mut fields = Vec::new();
                for r in rows {
                    let name = text(&r.name).unwrap_or_default();
                    let (shape, optional) = shape(r.line, name, &r.values)?;
                    if fields.iter().any(|f: &Field| f.name == name) {
                        return Err(hinted(r.line, format!("{name} is given twice"), "Keep one."));
                    }
                    fields.push(Field { name: name.into(), shape, optional });
                }
                Shape::Record(fields)
            }
            _ => return Err(hinted(line, format!("{of} needs what it is after it"), format!("{of} text, or number, yes-no, time, duration, bytes, a block {{ }}, or list and one of these."))),
        })
    };
    let shape = match text_of(&rest) {
        Some("list") => Shape::List(Box::new(one(rest.get(1))?)),
        Some("map") => Shape::Map(Box::new(one(rest.get(1))?)),
        _ if rest.len() > 1 => return Err(mistake(line, format!("{of} is one thing: {}", words.join(" ")))),
        _ => one(rest.first())?,
    };
    Ok((shape, optional))
}

fn text_of<'a>(n: &[&'a Node]) -> Option<&'a str> {
    match n.first() {
        Some(Node::Word(w)) => Some(w),
        _ => None,
    }
}

/// The functions of a package.nami.
#[allow(dead_code)] // (read's.)
fn functions(src: &str, folder: &str) -> Result<BTreeMap<String, Function>, Mistake> {
    let o = opened(src)?;
    let Some(Row { values, line, .. }) = o.rows.iter().find(|r| text(&r.name) == Some("functions")) else { return Err(mistake(o.line, "it has no functions { ... }")) };
    functions_in(values, *line, folder)
}

pub(super) fn functions_in(values: &[Node], line: usize, folder: &str) -> Result<BTreeMap<String, Function>, Mistake> {
    let [Node::Rows(rows)] = values else { return Err(mistake(line, "functions is a block: functions { ... }")) };
    let mut out = BTreeMap::new();
    for r in rows {
        let name = text(&r.name).unwrap_or_default();
        let [Node::Rows(says)] = r.values.as_slice() else { return Err(hinted(r.line, format!("the function {name} is a block"), "run, takes, returns and access, one to a line")) };
        if !is_name(name) {
            return Err(mistake(r.line, format!("{name:?} can't be a function's name. It has small letters, digits and -.")));
        }
        let mut f = Function { folder: folder.into(), ..Default::default() };
        for s in says {
            match (text(&s.name).unwrap_or_default(), s.values.as_slice()) {
                ("run", [Node::Text(t)]) => f.run = vec![t.clone()],
                ("run", [Node::List(l)]) => f.run = l.iter().filter_map(|i| text(&i.node)).map(String::from).collect(),
                ("run", _) => return Err(hinted(s.line, "run is a command, and its first words in [ ]", "run \"./sizes\", or run [ \"./log\" \"add\" ]")),
                ("takes", [Node::Rows(rows)]) => {
                    for r in rows {
                        let name = text(&r.name).unwrap_or_default();
                        let (shape, _) = shape(r.line, name, &r.values)?;
                        if matches!(shape, Shape::Record(_) | Shape::List(_) | Shape::Map(_)) {
                            return Err(mistake(r.line, format!("{name}: a command is given text, number, yes-no, time, duration or bytes")));
                        }
                        f.takes.push((name.into(), shape));
                    }
                }
                ("returns", values) if !values.is_empty() => f.returns = Some(shape(s.line, "returns", values)?.0),
                ("access", [Node::Rows(rows)]) => {
                    for a in rows {
                        let names = match a.values.as_slice() {
                            [Node::Rows(rows)] => rows.iter().map(|r| text(&r.name).unwrap_or_default().to_string()).collect::<Vec<_>>(),
                            _ => return Err(mistake(a.line, "access has blocks with one name to a line: commands { ... }")),
                        };
                        match text(&a.name).unwrap_or_default() {
                            "commands" => f.commands = names,
                            "files" => f.files = names,
                            "network" => return Err(hinted(a.line, "a package's function can't reach the network", "Fetch it in the plugin, with fetch.json, and give the function the value.")),
                            other => return Err(mistake(a.line, format!("access has no {other}. It has commands and files."))),
                        }
                    }
                }
                ("takes" | "access" | "returns", _) => return Err(mistake(s.line, format!("{} is a block", text(&s.name).unwrap_or_default()))),
                (other, _) => return Err(mistake(s.line, format!("a function has no {other}. It has run, takes, returns and access."))),
            }
        }
        if f.run.is_empty() {
            return Err(hinted(r.line, format!("{name} has no run"), "run \"./sizes\": the program in the package's folder"));
        }
        if let Some(w) = f.files.iter().find(|w| !f.takes.iter().any(|(n, s)| n == *w && *s == Shape::Text)) {
            return Err(hinted(r.line, format!("access files has {w}, which {name} doesn't take as text"), "files names the inputs that hold a folder or a file."));
        }
        if let Some(c) = f.commands.iter().find(|c| c.is_empty() || c.starts_with(['.', '-']) || !c.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.+".contains(&b))) {
            return Err(hinted(r.line, format!("access commands: {c:?} isn't a command's name"), "The name alone, such as nmcli, without a path or arguments."));
        }
        let program = &f.run[0];
        if program.strip_prefix("./").is_none_or(|p| p.is_empty() || p.split('/').any(|p| p == "..")) {
            return Err(hinted(r.line, format!("{name} runs {program}, which isn't in the package's folder"), "run \"./sizes\": a program beside package.nami. It can start the commands in access."));
        }
        out.insert(name.to_string(), f);
    }
    Ok(out)
}

/// Whether a value of `is` can go where `wants` is.
fn fits(is: &Shape, wants: &Shape) -> bool {
    match (is, wants) {
        (Shape::Any | Shape::Nothing, _) | (_, Shape::Any | Shape::Nothing) => true,
        (Shape::List(a), Shape::List(b)) | (Shape::Map(a), Shape::Map(b)) => fits(a, b),
        (Shape::Record(_), Shape::Record(_)) => true,
        // Both are counted.
        (Shape::Number, Shape::Bytes) | (Shape::Bytes, Shape::Number) => true,
        _ => is == wants,
    }
}

impl Checker<'_> {
    fn say(&mut self, m: Mistake) {
        self.wrong.push(m);
    }

    fn note(&mut self, n: String) {
        if !self.notes.contains(&n) {
            self.notes.push(n);
        }
    }

    fn imports(&mut self, imports: &[Import], package: Option<&dyn Fn(&str) -> Option<String>>) {
        for i in imports {
            let here = i.here.clone();
            if self.packages.contains_key(&here) || self.modules.iter().any(|m| m.0 == here) {
                self.say(hinted(i.line, format!("{here} is imported twice"), "Give one another name: import ... as ..."));
                continue;
            }
            if let Some(module) = i.address.strip_prefix("std:") {
                match std_modules().into_iter().find(|m| *m == module) {
                    Some(m) if here == m => self.modules.push((m, i.line)),
                    Some(m) => self.say(mistake(i.line, format!("{m} from std keeps its name"))),
                    None => self.say(mistake(i.line, format!("std has no {module}. It has: {}.", std_modules().join(", ")))),
                }
            } else if i.address.starts_with("./") {
                let at = format!("{}/package.nami", i.address);
                let found = package.map(|p| p(&at).ok_or_else(|| mistake(i.line, format!("there's no {at}"))).and_then(|t| functions(&t, &i.address).map_err(|m| mistake(i.line, format!("{at}:{}: {}{}", m.line, m.message, m.hint.map(|h| format!(". {h}")).unwrap_or_default())))));
                match found {
                    Some(Err(m)) => {
                        self.say(m);
                        self.packages.insert(here, None);
                    }
                    Some(Ok(f)) => drop(self.packages.insert(here, Some(f))),
                    None => drop(self.packages.insert(here, None)),
                }
            } else {
                self.say(hinted(i.line, format!("a plugin can't import {here} from there yet"), "It imports from std, and packages in its own folder: from ./functions import networks"));
            }
        }
    }

    fn no_name(&mut self, line: usize, name: &str, scope: &Scope) {
        let near = scope.iter().map(|s| s.0.as_str()).find(|n| near(n, name));
        self.say(hinted(line, format!("there's no {name} here"), near.map_or(format!("A name is a line in data, or a for's. Text goes in quotes: \"{name}\"."), |n| format!("Is it {n}?"))));
    }

    /// The names in `data`, the plain ones with their shapes.
    fn plain_lines(&mut self, rows: &[Row]) -> Scope {
        let mut scope: Scope = Vec::new();
        for r in rows {
            let name = text(&r.name).unwrap_or_default().to_string();
            if !is_name(&name) {
                self.say(mistake(r.line, format!("{name} can't be a name in data. It starts with a small letter, and if, else, for, in, set, value, data, empty and none are taken.")));
                continue;
            }
            if self.modules.iter().any(|m| m.0 == name) || self.packages.contains_key(&name) {
                self.say(hinted(r.line, format!("{name} is imported, so it can't be a name in data too"), "Give the line another name."));
                continue;
            }
            if scope.iter().any(|s| s.0 == name) {
                self.say(hinted(r.line, format!("{name} is in data twice"), "Keep one. A plugin changes a value with set, in click, change or at."));
                continue;
            }
            let value = match r.values.as_slice() {
                [Node::Text(t)] if !parts(t).is_ok_and(|p| matches!(p.as_slice(), [Part::Text(_)])) => None,
                [v] => literal(v),
                _ => None,
            };
            if value.is_some() {
                self.state.insert(name.clone());
            }
            let shape = value.as_ref().map_or(Shape::Any, shape_of);
            scope.push((name, shape.clone(), shape == Shape::Nothing));
        }
        scope
    }

    /// Every line of `data`, each after those it needs, and the shapes of the computed ones.
    fn computed(&mut self, rows: &[Row], scope: &mut Scope) -> Vec<Line> {
        let mut out: Vec<Line> = Vec::new();
        let mut left: Vec<&Row> = Vec::new();
        for r in rows {
            let name = text(&r.name).unwrap_or_default();
            if !scope.iter().any(|s| s.0 == name) || out.iter().any(|l| l.name == name) || left.iter().any(|l| text(&l.name) == Some(name)) {
                continue;
            }
            if self.state.contains(name) {
                let (shape, value) = (scope.iter().find(|s| s.0 == name).map_or(Shape::Any, |s| s.1.clone()), r.values.first().and_then(literal).unwrap_or_default());
                out.push(Line { name: name.into(), source: Source::Plain(value), shape });
            } else {
                left.push(r);
            }
        }
        // Until no line is left whose names are all there.
        while !left.is_empty() {
            let names: Vec<&str> = left.iter().filter_map(|r| text(&r.name)).collect();
            let needs = |r: &Row| names.iter().copied().filter(|n| mentions(&r.values, n)).collect::<Vec<_>>();
            let Some(at) = left.iter().position(|r| needs(r).is_empty()) else {
                // Round and round from the first: what it needs, and what that needs.
                let mut round = vec![names[0]];
                loop {
                    let next = needs(left[names.iter().position(|n| n == round.last().unwrap_or(&"")).unwrap_or(0)])[0];
                    if let Some(from) = round.iter().position(|n| *n == next) {
                        round.drain(..from);
                        round.push(next);
                        break;
                    }
                    round.push(next);
                }
                let line = left[names.iter().position(|n| *n == round[0]).unwrap_or(0)].line;
                self.say(hinted(line, format!("these lines need each other: {}", round.join(" needs ")), "One of them has to be a plain value."));
                return out;
            };
            let r = left.remove(at);
            let name = text(&r.name).unwrap_or_default().to_string();
            let (source, shape, optional) = self.source(r.line, &name, &r.values, scope);
            if let Some(s) = scope.iter_mut().find(|s| s.0 == name) {
                (s.1, s.2) = (shape.clone(), optional);
            }
            out.push(Line { name, source, shape });
        }
        out
    }

    /// What a line that starts as `none` becomes: the shape the first step gives it that sets it.
    fn set_later(&mut self, blocks: &[&[Row]], scope: &mut Scope) {
        fn sets<'a>(rows: &'a [Row], out: &mut Vec<&'a Row>) {
            for r in rows {
                if text(&r.name) == Some("set") && r.values.len() >= 2 {
                    out.push(r);
                }
                r.values.iter().for_each(|v| if let Node::Rows(rows) = v { sets(rows, out) });
            }
        }
        let mut all = Vec::new();
        blocks.iter().for_each(|b| sets(b, &mut all));
        for r in all {
            let name = text(&r.values[0]).unwrap_or_default();
            if !scope.iter().any(|s| s.0 == name && s.1 == Shape::Nothing) {
                continue;
            }
            let shape = self.source(r.line, name, &r.values[1..], scope).1;
            if shape != Shape::Any && let Some(s) = scope.iter_mut().find(|s| s.0 == name) {
                s.1 = shape;
            }
        }
    }

    /// A value or one call, its shape, and whether it can be missing.
    fn source(&mut self, line: usize, name: &str, values: &[Node], scope: &Scope) -> (Source, Shape, bool) {
        let nothing = (Source::Value(Expr::Nothing), Shape::Any, true);
        match values {
            [] => self.say(hinted(line, format!("{name} has no value"), "A plain value, or a function and what it takes.")),
            [Node::Word(w), args @ ..] if self.is_call(w) => {
                let (call, optional) = self.call(line, w, args, scope);
                if call.shape == Shape::Nothing {
                    self.say(hinted(line, format!("{w} does something and gives nothing back"), "It goes in click, change or at, on a line of its own."));
                }
                let shape = call.shape.clone();
                return (Source::Call(call), shape, optional);
            }
            [one] => {
                if let Some(v) = literal(one).filter(|v| !v.is_string()) {
                    let shape = shape_of(&v);
                    return (Source::Plain(v), shape, false);
                }
                if !matches!(one, Node::Word(_) | Node::Text(_)) {
                    self.say(mistake(line, format!("{name}: a block or list of plain values has only text, numbers, true and false in it")));
                    return nothing;
                }
                let (e, shape, optional) = self.expr(line, one, scope);
                return (Source::Value(e), shape, optional);
            }
            [first, ..] => {
                let said: Vec<&str> = values.iter().filter_map(text).collect();
                let sum = said.iter().any(|w| ["+", "-", "*", "/", "==", "=", "<", ">", "and", "or", "?"].contains(w));
                let hint = if sum { "The language has no operators: they're functions, as math.add a b, or logic.equal a b.".to_string() } else { "A function comes first, with its module: math.multiply amount rate.".into() };
                let first = text(first).unwrap_or("{");
                if first.contains('.') && !sum && self.module_of(line, first) {
                    return nothing;
                }
                self.say(hinted(line, format!("{name} takes one value or one function"), hint));
            }
        }
        nothing
    }

    /// Whether `w` is written as a function: `math.add`, with math imported or one of std's.
    fn is_call(&self, w: &str) -> bool {
        w.split_once('.').is_some_and(|(m, f)| !f.contains('.') && (self.modules.iter().any(|x| x.0 == m) || self.packages.contains_key(m)))
    }

    /// Says that a function's module isn't imported, if that's what's wrong.
    fn module_of(&mut self, line: usize, w: &str) -> bool {
        let m = w.split('.').next().unwrap_or_default();
        let std = std_modules().contains(&m);
        if std {
            self.say(hinted(line, format!("{m} isn't imported"), format!("At the top of the file: from std import {m}")));
        }
        std
    }

    fn call(&mut self, line: usize, name: &str, values: &[Node], scope: &Scope) -> (Call, bool) {
        let (module, function) = name.split_once('.').unwrap_or((name, ""));
        self.used.insert(module.to_string());
        let mut out = Call { function: name.into(), args: Vec::new(), shape: Shape::Any };
        if let Some(package) = self.packages.get(module) {
            let Some(package) = package.clone() else { return (out, true) };
            let Some(f) = package.get(function).cloned() else {
                self.say(mistake(line, format!("{module} has no function {function}. It has: {}.", package.keys().map(String::as_str).collect::<Vec<_>>().join(", "))));
                return (out, true);
            };
            self.used.insert(name.to_string());
            out.shape = f.returns.clone().unwrap_or(Shape::Nothing);
            let takes = f.takes.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>().join(" ");
            if values.len() != f.takes.len() {
                self.say(mistake(line, format!("{name} takes {}, and here it's given {}", if f.takes.is_empty() { "nothing".to_string() } else { format!("{}: {name} {takes}", f.takes.len()) }, values.len())));
                return (out, true);
            }
            let mut missing = false;
            for (v, (what, wants)) in values.iter().zip(&f.takes) {
                let (e, is, optional) = self.arg(line, v, scope);
                missing |= optional;
                if !fits(&is, wants) {
                    self.say(mistake(line, format!("{name}: {what} is {}, and {} is {}", wants.said(), written(v), is.said())));
                }
                out.args.push(e);
            }
            return (out, missing);
        }
        let Some(f) = std_function(name) else {
            let has: Vec<&str> = STD.iter().map(|s| s.name).filter(|n| n.starts_with(&format!("{module}."))).collect();
            self.say(mistake(line, format!("there's no {name}. {module} has: {}.", has.join(", "))));
            return (out, true);
        };
        // What it gives, said after it.
        let mut values = values;
        if f.gives == Gives::Said {
            let words = values.iter().skip(f.takes.len()).count();
            if words == 0 {
                self.say(hinted(line, format!("{name} needs the shape of what it gives"), "Only the fields you use: fetch.json \"https://...\" { date text }, or list { name text } for a list."));
                return (out, true);
            }
            match shape(line, name, &values[f.takes.len()..]) {
                Ok((s, _)) => out.shape = s,
                Err(m) => self.say(m),
            }
            values = &values[..f.takes.len()];
        }
        let least = f.takes.iter().filter(|t| **t != Takes::MaybeField).count();
        if values.len() < least || values.len() > f.takes.len() {
            // (A call in a call is the likeliest reason.)
            if let Some(w) = values.iter().filter_map(text).find(|w| self.is_call(w)) {
                self.say(nested(line, w));
            } else {
                self.say(hinted(line, format!("{name} takes {}, and here it's given {}", if f.takes.is_empty() { "nothing".to_string() } else { f.takes.len().to_string() }, values.len()), f.says));
            }
            return (out, true);
        }
        let (mut shapes, mut missing): (Vec<Shape>, bool) = (Vec::new(), false);
        // The list's fields, for the names of them.
        for (i, (v, takes)) in values.iter().zip(f.takes).enumerate() {
            if matches!(takes, Takes::Field | Takes::MaybeField) {
                let Some(field) = text(v) else {
                    self.say(hinted(line, format!("{name}: a field's name goes here"), f.says));
                    return (out, true);
                };
                // (Two things by one name on a line would read as either.)
                if let Some(s) = scope.iter().find(|s| s.0 == field) {
                    let has = matches!(shapes.first(), Some(Shape::List(of)) if matches!(&**of, Shape::Record(f) if f.iter().any(|f| f.name == field)));
                    let (what, hint) = if has {
                        (format!("{name}: {field} is a field of the items of {} and also a name here", written(&values[0])), format!("Give the line {field} in data another name. Here the field is meant."))
                    } else {
                        (format!("{name} takes the name of a field there, and {field} is {} in data", s.1.said()), f.says.to_string())
                    };
                    self.say(hinted(line, what, hint));
                    shapes.push(Shape::Any);
                    out.args.push(Expr::Field(field.into()));
                    continue;
                }
                let of = match shapes.first() {
                    Some(Shape::List(of)) => (**of).clone(),
                    _ => Shape::Any,
                };
                let (shape, optional) = match &of {
                    Shape::Record(fields) => match fields.iter().find(|f| f.name == field) {
                        Some(f) => (f.shape.clone(), f.optional),
                        None => {
                            self.say(hinted(line, format!("{name}: the items of {} have no {field}", written(&values[0])), format!("They have: {}.", fields.iter().map(|f| f.name.as_str()).collect::<Vec<_>>().join(", "))));
                            (Shape::Any, false)
                        }
                    },
                    Shape::Any => (Shape::Any, false),
                    other => {
                        self.say(mistake(line, format!("{name}: {} is a list of {}, which has no fields", written(&values[0]), other.said())));
                        (Shape::Any, false)
                    }
                };
                if optional && f.gives != Gives::Filled {
                    self.note(format!("line {line}: an item without {field} is left out, as it's optional. list.fill gives it another field's value."));
                }
                if i == 2 && f.gives == Gives::Filled && !fits(&shape, &shapes[1]) {
                    self.say(mistake(line, format!("{name}: {field} is {}, not {}", shape.said(), shapes[1].said())));
                }
                shapes.push(shape);
                out.args.push(Expr::Field(field.into()));
                continue;
            }
            // A duration is written as in all of nami's files: "25m".
            if let (Takes::Duration, Node::Text(t)) = (takes, v) {
                match duration::seconds(t) {
                    Ok(n) if !t.trim().bytes().all(|b| b.is_ascii_digit()) => out.args.push(Expr::Number(n as f64)),
                    _ => self.say(mistake(line, format!("{name}: {t:?} isn't a duration (like {})", duration::EXAMPLES))),
                }
                shapes.push(Shape::Duration);
                continue;
            }
            let (e, is, optional) = self.arg(line, v, scope);
            missing |= optional && !matches!(f.name, "logic.equal") && !(f.name == "logic.choose" && i > 0);
            let last = shapes.last().cloned().unwrap_or(Shape::Any);
            let ordered = matches!(is, Shape::Number | Shape::Bytes | Shape::Duration | Shape::Time);
            let ok = match takes {
                Takes::Text => fits(&is, &Shape::Text),
                Takes::Number => fits(&is, &Shape::Number),
                Takes::Ordered => ordered || matches!(is, Shape::Any | Shape::Nothing),
                Takes::YesNo => fits(&is, &Shape::YesNo),
                Takes::Time => fits(&is, &Shape::Time),
                Takes::Duration => fits(&is, &Shape::Duration),
                Takes::List => matches!(is, Shape::List(_) | Shape::Any | Shape::Nothing),
                Takes::Map => matches!(is, Shape::Map(_) | Shape::Any | Shape::Nothing),
                Takes::Record => matches!(is, Shape::Record(_) | Shape::Any | Shape::Nothing),
                Takes::Any | Takes::Field | Takes::MaybeField => true,
                Takes::LikeField | Takes::LikeLast => fits(&is, &last),
            };
            if !ok {
                let wants = match takes {
                    Takes::Text => "text".to_string(),
                    Takes::Number => "a number".into(),
                    Takes::Ordered => "a number, bytes, a duration or a time".into(),
                    Takes::YesNo => "a yes-no".into(),
                    Takes::Time => "a time".into(),
                    Takes::Duration => "a duration".into(),
                    Takes::List => "a list".into(),
                    Takes::Map => "a map".into(),
                    Takes::Record => "a block of lists".into(),
                    _ => last.said(),
                };
                self.say(hinted(line, format!("{name} takes {wants} there, and {} is {}", written(v), is.said()), f.says));
            }
            shapes.push(is);
            out.args.push(e);
        }
        if module == "fetch" {
            self.host(line, name, out.args.first());
        }
        let first = shapes.first().cloned().unwrap_or(Shape::Any);
        let item = |s: &Shape| match s { Shape::List(i) => (**i).clone(), _ => Shape::Any };
        out.shape = match f.gives {
            Gives::Text => Shape::Text,
            Gives::Texts => Shape::List(Box::new(Shape::Text)),
            Gives::Number => Shape::Number,
            Gives::YesNo => Shape::YesNo,
            Gives::Time => Shape::Time,
            Gives::Duration => Shape::Duration,
            // The time between two.
            Gives::Same if name == "math.subtract" && first == Shape::Time && shapes.get(1) == Some(&Shape::Time) => Shape::Duration,
            Gives::Same => first,
            Gives::Second => shapes.get(1).cloned().filter(|s| *s != Shape::Nothing).or(shapes.get(2).cloned()).unwrap_or(Shape::Any),
            Gives::Filled => match item(&first) {
                Shape::Record(mut fields) => {
                    let field = |i: usize| match out.args.get(i) { Some(Expr::Field(f)) => f.clone(), _ => String::new() };
                    let other = fields.iter().find(|f| f.name == field(2)).is_some_and(|f| f.optional);
                    if let Some(f) = fields.iter_mut().find(|f| f.name == field(1)) {
                        f.optional = other;
                    }
                    Shape::List(Box::new(Shape::Record(fields)))
                }
                _ => first,
            },
            Gives::One => item(&first),
            Gives::OfField => shapes.get(1).cloned().unwrap_or_else(|| item(&first)),
            Gives::Value => match first { Shape::Map(v) => *v, _ => Shape::Any },
            Gives::Rows => match first {
                Shape::Record(fields) => {
                    if let Some(f) = fields.iter().find(|f| !matches!(f.shape, Shape::List(_) | Shape::Any)) {
                        self.say(hinted(line, format!("list.rows: {} is {}, not a list", f.name, f.shape.said()), "Every field of the block is a list, as in time list time."));
                    }
                    Shape::List(Box::new(Shape::Record(fields.into_iter().map(|f| Field { shape: item(&f.shape), ..f }).collect())))
                }
                _ => Shape::Any,
            },
            Gives::Said => out.shape,
            Gives::Done => Shape::Nothing,
        };
        // What there may be none of.
        let can_miss = matches!(f.name, "list.get" | "list.item" | "list.max" | "list.min" | "text.number" | "math.divide");
        (out, missing || can_miss)
    }

    /// The host an address names, which has to be written in it.
    fn host(&mut self, line: usize, name: &str, address: Option<&Expr>) {
        let start = match address {
            Some(Expr::Text(parts)) => match parts.first() {
                Some(Part::Text(t)) => (t.clone(), parts.len() == 1),
                _ => (String::new(), true),
            },
            _ => (String::new(), true),
        };
        let hint = "The address starts with https:// and the host as they are, and a / after it: \"https://api.example.com/rates?base={have}\". So it's known which hosts a plugin asks.";
        let host = start.0.split_once("://").filter(|(s, _)| *s == "https" || *s == "http").map(|(s, rest)| (s, rest.split(['/', '?', '#']).next().unwrap_or_default(), rest.contains(['/', '?', '#'])));
        match host {
            Some((scheme, host, ends)) if (ends || start.1) && is_host(host) => {
                if scheme == "http" && host.contains('.') && !host.ends_with(".local") && !host.ends_with(".lan") && !host.split(':').next().unwrap_or(host).bytes().all(|b| b.is_ascii_digit() || b == b'.') {
                    self.say(mistake(line, format!("{name}: {host} is asked with https://, not http://")));
                }
                if !self.hosts.iter().any(|h| h == host) {
                    self.hosts.push(host.to_string());
                }
            }
            _ => self.say(hinted(line, format!("{name}: the address doesn't say its host"), hint)),
        }
    }

    /// A value given to a function or shown: never a call.
    fn arg(&mut self, line: usize, n: &Node, scope: &Scope) -> (Expr, Shape, bool) {
        if let Some(w) = text(n).filter(|w| matches!(n, Node::Word(_)) && self.is_call(w)) {
            self.say(nested(line, w));
            return (Expr::Nothing, Shape::Any, true);
        }
        self.expr(line, n, scope)
    }

    fn expr(&mut self, line: usize, n: &Node, scope: &Scope) -> (Expr, Shape, bool) {
        match n {
            Node::Text(t) => match parts(t) {
                Ok(parts) => {
                    let mut missing = false;
                    for p in &parts {
                        if let Part::Path(p) = p {
                            let (shape, optional) = self.path(line, p, scope);
                            missing |= optional;
                            if matches!(shape, Shape::List(_) | Shape::Map(_) | Shape::Record(_)) {
                                self.say(mistake(line, format!("{{{}}} is {}, which can't be in a text. Name one of its fields.", p.join("."), shape.said())));
                            }
                        }
                    }
                    (Expr::Text(parts), Shape::Text, missing)
                }
                Err(why) => {
                    self.say(mistake(line, why));
                    (Expr::Nothing, Shape::Any, false)
                }
            },
            Node::Word(w) => match plain(w) {
                serde_yaml::Value::Bool(b) => (Expr::YesNo(b), Shape::YesNo, false),
                serde_yaml::Value::Null => (Expr::Nothing, Shape::Nothing, true),
                serde_yaml::Value::Number(n) => (Expr::Number(n.as_f64().unwrap_or_default()), Shape::Number, false),
                _ => {
                    let path: Path = w.split('.').map(String::from).collect();
                    let (shape, optional) = self.path(line, &path, scope);
                    (Expr::Path(path), shape, optional)
                }
            },
            _ => {
                self.say(mistake(line, "a value here is a name, a number, true, false, none, or text in quotes"));
                (Expr::Nothing, Shape::Any, false)
            }
        }
    }

    fn path(&mut self, line: usize, path: &Path, scope: &Scope) -> (Shape, bool) {
        let Some((_, mut shape, mut optional)) = scope.iter().rev().find(|s| s.0 == path[0]).cloned() else {
            if !(path.len() > 1 && self.module_of(line, &path[0])) {
                self.no_name(line, &path[0], scope);
            }
            return (Shape::Any, false);
        };
        for (i, field) in path.iter().enumerate().skip(1) {
            let whole = path[..i].join(".");
            shape = match shape {
                Shape::Any | Shape::Nothing => return (Shape::Any, optional),
                Shape::Record(fields) => match fields.iter().find(|f| f.name == *field) {
                    Some(f) => {
                        optional |= f.optional;
                        f.shape.clone()
                    }
                    None => {
                        self.say(hinted(line, format!("{whole} has no {field}"), format!("It has: {}. Its shape says which fields there are.", fields.iter().map(|f| f.name.as_str()).collect::<Vec<_>>().join(", "))));
                        return (Shape::Any, false);
                    }
                },
                Shape::Map(_) => {
                    self.say(hinted(line, format!("{whole} is a map, so {field} isn't its field"), format!("list.get {whole} \"{field}\" gives the value for a key.")));
                    return (Shape::Any, false);
                }
                Shape::List(_) => {
                    self.say(hinted(line, format!("{whole} is a list, so it has no {field}"), format!("for item in {whole} {{ ... }} shows each. list.item {whole} 1 is the first, on a line in data.")));
                    return (Shape::Any, false);
                }
                other => {
                    self.say(mistake(line, format!("{whole} is {}, so it has no {field}", other.said())));
                    return (Shape::Any, false);
                }
            };
        }
        (shape, optional)
    }

    fn when(&mut self, r: &Row, scope: &Scope) -> Option<Path> {
        let words: Vec<&str> = r.values.iter().filter_map(text).collect();
        match r.values.as_slice() {
            [Node::Word(w), Node::Rows(_)] if !self.is_call(w) => {
                let path: Path = w.split('.').map(String::from).collect();
                self.path(r.line, &path, scope);
                Some(path)
            }
            _ => {
                self.say(hinted(r.line, format!("if takes one name: if {} isn't one", words.join(" ")), "Give what it asks a line in data, last logic.equal round 4, and write if last { ... }. A name is no when it's false, missing, or empty."));
                None
            }
        }
    }

    /// The rows in blocks: each `if` with the `else` after it.
    fn else_of<'r>(&mut self, rows: &'r [Row], i: usize) -> Option<&'r [Row]> {
        match rows.get(i + 1) {
            Some(r) if text(&r.name) == Some("else") => match r.values.as_slice() {
                [Node::Rows(rows)] => Some(rows),
                _ => {
                    self.say(hinted(r.line, "else is a block of its own: else { ... }", "For another question, an if goes in it."));
                    Some(&[])
                }
            },
            _ => None,
        }
    }

    fn alone(&mut self, r: &Row, rows: &[Row], i: usize) {
        if i == 0 || text(&rows[i - 1].name) != Some("if") {
            self.say(mistake(r.line, "else comes right after the } of an if"));
        }
    }

    /// A widget's: medium if it doesn't say.
    fn size(&mut self, rows: &[Row]) -> String {
        if let Some(r) = rows.get(1) {
            self.say(hinted(r.line, "size is given twice", "Keep one."));
        }
        let Some(r) = rows.first() else { return "medium".into() };
        match r.values.as_slice() {
            [v] if text(v).is_some_and(|s| SIZES.contains(&s)) => text(v).unwrap_or_default().into(),
            _ => {
                self.say(hinted(r.line, "size is small, medium or large", "size medium"));
                "medium".into()
            }
        }
    }

    fn items(&mut self, rows: &[Row], scope: &mut Scope, within: &[&str]) -> Vec<Item> {
        let mut out = Vec::new();
        for (i, r) in rows.iter().enumerate() {
            let name = text(&r.name).unwrap_or_default();
            match name {
                "if" => {
                    let other = self.else_of(rows, i).map(|o| self.items(o, scope, within)).unwrap_or_default();
                    let Some(Node::Rows(then)) = r.values.last() else {
                        self.when(r, scope);
                        continue;
                    };
                    let (when, then) = (self.when(r, scope), self.items(then, scope, within));
                    out.push(Item::If { when: when.unwrap_or_default(), then, other });
                }
                "else" => self.alone(r, rows, i),
                "for" => out.extend(self.each(r, scope, within)),
                "empty" => self.say(hinted(r.line, "empty goes in a for", "for d in soon { ... and empty \"No departures.\" }: it's shown when the list has nothing in it.")),
                _ => out.extend(self.component(r, scope, within).map(|c| Item::Is(Box::new(c)))),
            }
        }
        out
    }

    fn each(&mut self, r: &Row, scope: &mut Scope, within: &[&str]) -> Option<Item> {
        let [Node::Word(name), Node::Word(is_in), Node::Word(list), Node::Rows(rows)] = r.values.as_slice() else {
            self.say(hinted(r.line, "for takes a name, in, and a list", "for d in departures { ... }"));
            return None;
        };
        if is_in != "in" || !is_name(name) || scope.iter().any(|s| s.0 == *name) {
            self.say(hinted(r.line, format!("for {name} {is_in}: a new name comes first, then in"), "for d in departures { ... }"));
            return None;
        }
        let list: Path = list.split('.').map(String::from).collect();
        let item = match self.path(r.line, &list, scope).0 {
            Shape::List(item) => *item,
            Shape::Any | Shape::Nothing => Shape::Any,
            other => {
                self.say(mistake(r.line, format!("for goes through a list, and {} is {}", list.join("."), other.said())));
                Shape::Any
            }
        };
        let deep = scope.len();
        scope.push((name.clone(), item, false));
        let (mut data, mut empty, mut rest) = (Vec::new(), None, Vec::new());
        for r in rows {
            match (text(&r.name).unwrap_or_default(), r.values.as_slice()) {
                ("data", [Node::Rows(lines)]) => {
                    for l in lines {
                        let name = text(&l.name).unwrap_or_default().to_string();
                        if !is_name(&name) || scope.iter().any(|s| s.0 == name) {
                            self.say(mistake(l.line, format!("{name} is taken, or can't be a name in data")));
                            continue;
                        }
                        let (source, shape, optional) = self.source(l.line, &name, &l.values, scope);
                        if matches!(&source, Source::Call(c) if !std_function(&c.function).is_some_and(|f| !f.name.starts_with("fetch."))) {
                            self.say(hinted(l.line, format!("{name}: a request or a package's function can't be asked for each item"), "The package's function can give all of it in one list."));
                        }
                        scope.push((name.clone(), shape.clone(), optional));
                        data.push(Line { name, source, shape });
                    }
                }
                ("empty", [v]) => empty = Some(self.arg(r.line, v, &scope[..deep].to_vec()).0),
                _ => rest.push(r.clone()),
            }
        }
        let items = self.items(&rest, scope, within);
        scope.truncate(deep);
        Some(Item::For { name: name.clone(), list, data, items, empty })
    }

    fn component(&mut self, r: &Row, scope: &mut Scope, within: &[&str]) -> Option<Component> {
        let name = text(&r.name).unwrap_or_default();
        let Some(k) = KINDS.iter().find(|k| k.name == name) else {
            let hint = match name {
                "set" => "set goes in click, change or at.".to_string(),
                "list" => "for d in departures { row ... } shows a list.".into(),
                "data" => "data is a block of the plugin, or in a for.".into(),
                "text_field" | "input" | "field" => "Is it text-field?".into(),
                _ if self.is_call(name) => "A function is a line in data, and the view has its name.".into(),
                "size" if within.contains(&"widget") => "size is a line of the widget block itself.".into(),
                _ => format!("There are: {}, and if, else and for.", KINDS.iter().map(|k| k.name).collect::<Vec<_>>().join(", ")),
            };
            self.say(hinted(r.line, format!("there's no component {name}"), hint));
            return None;
        };
        if within.contains(&"widget") && let Some((_, why)) = NOT_ON_A_WIDGET.iter().find(|n| n.0 == name) {
            self.say(hinted(r.line, format!("a widget can't have a {name}: {why}"), "Put it in view. A press on the widget opens that."));
            return None;
        }
        if name == "section" && within.contains(&"section") {
            self.say(mistake(r.line, "a section can't be in a section. Put it beside."));
        }
        let mut out = Component { kind: name.into(), ..Default::default() };
        let (values, block) = match r.values.split_last() {
            Some((Node::Rows(rows), values)) => (values, Some(rows.as_slice())),
            _ => (r.values.as_slice(), None),
        };
        let most = 1 + usize::from(k.value != Has::Nothing);
        if values.len() > most || values.is_empty() && k.titled {
            let has = match name { "text" => "text \"Words\"".to_string(), "button" => "button \"Label\" { click { ... } }".into(), "row" => "row \"Title\" value".into(), "section" => "section \"Title\" { ... }".into(), _ => format!("{name} \"Title\" name {{ ... }}") };
            self.say(hinted(r.line, format!("{name} takes {}", if most == 1 { "one value" } else { "a title and a value" }), format!("{has}. Its other fields go in {{ }}, one to a line.")));
            return None;
        }
        if let Some(t) = values.first() {
            let (e, shape, _) = self.arg(r.line, t, scope);
            self.shown(r.line, name, "title", &shape);
            out.title = Some(e);
        }
        if let Some(v) = values.get(1) {
            let (e, shape, _) = self.arg(r.line, v, scope);
            let ok = match k.value {
                Has::YesNo => fits(&shape, &Shape::YesNo),
                Has::Number => fits(&shape, &Shape::Number) || shape == Shape::Duration,
                Has::List => matches!(shape, Shape::List(_) | Shape::Any | Shape::Nothing),
                Has::Text => matches!(shape, Shape::Text | Shape::Number | Shape::Any | Shape::Nothing),
                _ => {
                    self.shown(r.line, name, "value", &shape);
                    true
                }
            };
            if !ok {
                self.say(mistake(r.line, format!("{name}: {} is {}, and it has to be {}", written(v), shape.said(), match k.value { Has::YesNo => "a yes-no", Has::Number => "a number", Has::List => "a list", _ => "text" })));
            }
            if k.steps == "change" && let Expr::Path(p) = &e && p.len() == 1 && self.state.contains(&p[0]) {
                out.sets = Some(p[0].clone());
            }
            if name == "chart" {
                self.chart(r, block.unwrap_or_default(), &shape, &mut out);
            }
            out.value = Some(e);
        } else if !matches!(k.value, Has::Nothing | Has::Shown) || name == "text-field" {
            self.say(hinted(r.line, format!("{name} needs what it shows after its title"), format!("{name} \"Title\" name, with name a line in data")));
        }
        let mut items = Vec::new();
        let mut had = HashSet::new();
        for f in block.unwrap_or_default() {
            let field = text(&f.name).unwrap_or_default();
            if name == "section" && !(field == "note" && f.values.len() == 1) {
                items.push(f.clone());
                continue;
            }
            if !had.insert(field) {
                self.say(hinted(f.line, format!("{field} is given twice"), "Keep one."));
            }
            match (field, f.values.as_slice()) {
                (s, [Node::Rows(steps)]) if s == k.steps && !s.is_empty() => {
                    let deep = scope.len();
                    if s == "change" {
                        let shape = match k.value { Has::YesNo => Shape::YesNo, Has::Number => Shape::Number, _ => Shape::Text };
                        scope.push(("value".into(), shape, false));
                    }
                    out.steps = Some(self.steps(steps, scope));
                    scope.truncate(deep);
                }
                (s, _) if s == k.steps && !s.is_empty() => self.say(mistake(f.line, format!("{s} is a block with what to do: {s} {{ ... }}"))),
                ("options", [Node::Rows(rows)]) if name == "choice" => {
                    for o in rows {
                        let value = text(&o.name).unwrap_or_default();
                        match o.values.as_slice() {
                            [] => out.options.push((value.into(), value.into())),
                            [l] if text(l).is_some() => out.options.push((value.into(), text(l).unwrap_or_default().into())),
                            _ => self.say(hinted(o.line, "an option is its value, and what it's called if that's something else", "\"9001\" \"Central\"")),
                        }
                    }
                }
                ("options", [Node::Word(w)]) if name == "choice" => {
                    let path: Path = w.split('.').map(String::from).collect();
                    let (shape, _) = self.path(f.line, &path, scope);
                    if !fits(&shape, &Shape::List(Box::new(Shape::Text))) {
                        self.say(mistake(f.line, format!("options is a block of texts or a list of text, and {w} is {}", shape.said())));
                    }
                    out.options_of = Some(path);
                }
                ("options", _) if name == "choice" => self.say(hinted(f.line, "options is a block, one to a line, or a list's name", "options { EUR and DKK, one to a line }")),
                _ => {
                    let Some((_, has)) = k.fields.iter().find(|x| x.0 == field) else {
                        let look = ["color", "colour", "font", "size", "style", "width", "height", "background", "padding", "margin", "bold", "weight", "align"].iter().any(|w| field.contains(w));
                        let mut all: Vec<&str> = k.fields.iter().map(|x| x.0).collect();
                        all.extend((name == "choice").then_some("options"));
                        all.extend((!k.steps.is_empty()).then_some(k.steps));
                        self.say(mistake(f.line, format!("{name} has no {field}.{} It has: {}.", if look { " namiOS draws every component itself, so a plugin can't set its look." } else { "" }, all.join(", "))));
                        continue;
                    };
                    let [v] = f.values.as_slice() else {
                        self.say(mistake(f.line, format!("{field} takes one value")));
                        continue;
                    };
                    // (A chart's own, read with its list.)
                    if *has == Has::Nothing {
                        continue;
                    }
                    let (e, shape, _) = match (field, v) {
                        ("icon", Node::Word(w)) => (Expr::Text(vec![Part::Text(w.clone())]), Shape::Text, false),
                        _ => self.arg(f.line, v, scope),
                    };
                    let ok = match has { Has::YesNo => fits(&shape, &Shape::YesNo), Has::Number => fits(&shape, &Shape::Number), Has::Text => fits(&shape, &Shape::Text), _ => { self.shown(f.line, name, field, &shape); true } };
                    if !ok {
                        self.say(mistake(f.line, format!("{name}: {field} is {}, and {} is {}", match has { Has::YesNo => "true or false", Has::Number => "a number", _ => "text in quotes" }, written(v), shape.said())));
                    }
                    out.fields.insert(field.into(), e);
                }
            }
        }
        if name == "section" {
            let mut inner = within.to_vec();
            inner.push("section");
            if let Some(n) = block.unwrap_or_default().iter().find(|f| text(&f.name) == Some("note")) && let [v] = n.values.as_slice() {
                out.fields.insert("note".into(), self.arg(n.line, v, scope).0);
            }
            if items.is_empty() {
                self.say(mistake(r.line, "a section has components in it: section \"Title\" { ... }"));
            }
            out.items = self.items(&items, scope, &inner);
        }
        if name == "choice" && out.options.is_empty() && out.options_of.is_none() {
            self.say(hinted(r.line, "choice needs options", "options { ... }, one to a line: \"9001\" \"Central\""));
        }
        if name == "button" && out.steps.is_none() {
            self.say(mistake(r.line, "button needs click { ... }: what it does"));
        }
        if k.steps == "change" && out.sets.is_none() && out.steps.is_none() && out.value.is_some() {
            self.say(hinted(r.line, format!("{name} shows a value that isn't a plain one in data, so it needs change {{ ... }}"), "In change, value is the new one: change { networks.encrypt n.id value }"));
        }
        Some(out)
    }

    fn chart(&mut self, r: &Row, block: &[Row], shape: &Shape, out: &mut Component) {
        let field = |f: &str| block.iter().find(|r| text(&r.name) == Some(f)).and_then(|r| r.values.first()).and_then(text);
        let item = match shape { Shape::List(i) => (**i).clone(), _ => Shape::Any };
        for f in ["x", "y"] {
            let Some(name) = field(f) else {
                if matches!(item, Shape::Record(_)) {
                    self.say(hinted(r.line, format!("chart needs {f}"), "x and y name the fields: x day and y hours, one to a line"));
                }
                continue;
            };
            let at = block.iter().find(|r| text(&r.name) == Some(f)).map_or(r.line, |r| r.line);
            match &item {
                Shape::Record(fields) => match fields.iter().find(|x| x.name == name) {
                    None => self.say(mistake(at, format!("chart: the items have no {name}. They have: {}.", fields.iter().map(|f| f.name.as_str()).collect::<Vec<_>>().join(", ")))),
                    Some(x) if f == "y" && !matches!(x.shape, Shape::Number | Shape::Bytes | Shape::Duration | Shape::Any) => self.say(mistake(at, format!("chart: y is a number, and {name} is {}", x.shape.said()))),
                    _ => {}
                },
                Shape::Any => {}
                other => self.say(mistake(at, format!("chart: the items are {}, which has no fields. Leave out x and y.", other.said()))),
            }
            out.fields.insert(f.into(), Expr::Field(name.into()));
        }
        match field("kind") {
            None | Some("bars" | "line") => drop(field("kind").map(|k| out.fields.insert("kind".into(), Expr::Field(k.into())))),
            Some(other) => self.say(mistake(r.line, format!("chart: kind is bars or line, not {other}"))),
        }
    }

    /// Whether a value can be shown as text.
    fn shown(&mut self, line: usize, of: &str, what: &str, shape: &Shape) {
        if matches!(shape, Shape::List(_) | Shape::Map(_) | Shape::Record(_)) {
            self.say(mistake(line, format!("{of}: its {what} is {}, which isn't one value", shape.said())));
        }
    }

    fn steps(&mut self, rows: &[Row], scope: &Scope) -> Vec<Step> {
        let mut out = Vec::new();
        for (i, r) in rows.iter().enumerate() {
            let name = text(&r.name).unwrap_or_default();
            match name {
                "set" => {
                    let [Node::Word(to), values @ ..] = r.values.as_slice() else {
                        self.say(hinted(r.line, "set takes a name in data and its new value", "set stop \"9001\", or set ends time.after 25"));
                        continue;
                    };
                    let (source, shape, _) = self.source(r.line, to, values, scope);
                    let was = scope.iter().find(|s| s.0 == *to).map(|s| s.1.clone());
                    match was {
                        None => self.no_name(r.line, to, scope),
                        Some(_) if !self.state.contains(to) => self.say(hinted(r.line, format!("{to} is computed, so it can't be set"), "Set what it's computed from.")),
                        Some(was) if !fits(&shape, &was) => self.say(mistake(r.line, format!("{to} is {}, and this is {}", was.said(), shape.said()))),
                        _ => {}
                    }
                    if matches!(&source, Source::Call(c) if c.function.starts_with("fetch.") || std_function(&c.function).is_none()) {
                        self.say(hinted(r.line, format!("set {to}: a request or a package's function goes in data"), "It's asked again by itself when what it takes changes."));
                    }
                    out.push(Step::Set(to.clone(), source));
                }
                "if" => {
                    let other = self.else_of(rows, i).map(|o| self.steps(o, scope)).unwrap_or_default();
                    let when = self.when(r, scope);
                    let Some(Node::Rows(then)) = r.values.last() else { continue };
                    let then = self.steps(then, scope);
                    out.push(Step::If { when: when.unwrap_or_default(), then, other });
                }
                "else" => self.alone(r, rows, i),
                w if self.is_call(w) => {
                    let (call, _) = self.call(r.line, w, &r.values, scope);
                    if !matches!(call.shape, Shape::Nothing | Shape::Any) {
                        self.say(hinted(r.line, format!("{w} gives {} that nothing takes", call.shape.said()), "A function that gives something is a line in data."));
                    }
                    out.push(Step::Call(call));
                }
                w if w.contains('.') && self.module_of(r.line, w) => {}
                other => self.say(hinted(r.line, format!("{other} isn't something to do"), "There are: set name value, a function such as notify.send \"Title\" \"Text\", and if.")),
            }
        }
        out
    }

    fn bar(&mut self, rows: &[Row], scope: &Scope) -> Vec<BarItem> {
        let mut out = Vec::new();
        for (i, r) in rows.iter().enumerate() {
            match (text(&r.name).unwrap_or_default(), r.values.as_slice()) {
                ("icon", [n]) if text(n).is_some() => out.push(BarItem::Icon(text(n).unwrap_or_default().into())),
                ("text", [v]) => {
                    let (e, shape, _) = self.arg(r.line, v, scope);
                    self.shown(r.line, "bar", "text", &shape);
                    out.push(BarItem::Text(e));
                }
                ("countdown", [Node::Word(w)]) => {
                    let path: Path = w.split('.').map(String::from).collect();
                    let (shape, _) = self.path(r.line, &path, scope);
                    if !fits(&shape, &Shape::Time) {
                        self.say(mistake(r.line, format!("countdown goes to a time, and {w} is {}", shape.said())));
                    }
                    out.push(BarItem::Countdown(path));
                }
                ("if", values) => {
                    let other = self.else_of(rows, i).map(|o| self.bar(o, scope)).unwrap_or_default();
                    let when = self.when(r, scope);
                    let Some(Node::Rows(then)) = values.last() else { continue };
                    out.push(BarItem::If { when: when.unwrap_or_default(), then: self.bar(then, scope), other });
                }
                ("else", _) => self.alone(r, rows, i),
                ("run" | "click", _) => self.say(hinted(r.line, "this plugin says what it shows, so its bar runs nothing", "A press opens the view. bar has icon, text and countdown.")),
                (other, _) => self.say(mistake(r.line, format!("bar has no {other}. It has: icon, text, countdown, if and else."))),
            }
        }
        out
    }
}

/// Whether two names are likely meant to be one: a letter more, less or other.
fn near(a: &str, b: &str) -> bool {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let start = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let end = a[start..].iter().rev().zip(b[start..].iter().rev()).take_while(|(x, y)| x == y).count();
    a.len().max(b.len()) > 2 && (a.len() - start - end).max(b.len() - start - end) <= 1
}

fn nested(line: usize, w: &str) -> Mistake {
    hinted(line, format!("{w} is given to another function"), "One function to a line: give it a name of its own in data, and use the name.")
}

fn written(n: &Node) -> String {
    match n {
        Node::Text(t) => format!("{t:?}"),
        _ => text(n).unwrap_or("this").to_string(),
    }
}

/// Whether a line's values name `name`, as a word or in a text.
fn mentions(values: &[Node], name: &str) -> bool {
    values.iter().any(|v| match v {
        Node::Word(w) => w.split('.').next() == Some(name),
        Node::Text(t) => parts(t).is_ok_and(|p| p.iter().any(|p| matches!(p, Part::Path(p) if p[0] == name))),
        _ => false,
    })
}

pub fn is_host(host: &str) -> bool {
    let (name, port) = host.split_once(':').map_or((host, None), |(n, p)| (n, Some(p)));
    port.is_none_or(|p| p.parse::<u16>().is_ok_and(|p| p > 0)) && !name.is_empty() && name.split('.').all(|part| !part.is_empty() && !part.starts_with('-') && part.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'))
}

#[cfg(test)]
#[path = "plugin/tests.rs"]
mod tests;
