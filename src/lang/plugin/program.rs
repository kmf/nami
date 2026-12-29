//! A plugin's program as its checked file says it: data, a view, and what a click does. No text
//! of the file is left to read, so `nami-plugin` (namios/plugin), which runs it, has only this.
//! The functions it can import from `std` are here too, by what they take and give.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// What a value is. `Any`: not known, after a mistake or from a package that isn't here.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Shape {
    Text,
    Number,
    YesNo,
    Time,
    Duration,
    Bytes,
    /// `none`, before anything has been set.
    Nothing,
    Any,
    List(Box<Shape>),
    Map(Box<Shape>),
    Record(Vec<Field>),
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct Field {
    pub name: String,
    pub shape: Shape,
    #[serde(default)]
    pub optional: bool,
}

impl Shape {
    pub fn said(&self) -> String {
        match self {
            Shape::Text => "text".into(),
            Shape::Number => "a number".into(),
            Shape::YesNo => "a yes-no".into(),
            Shape::Time => "a time".into(),
            Shape::Duration => "a duration".into(),
            Shape::Bytes => "bytes".into(),
            Shape::Nothing => "none".into(),
            Shape::Any => "a value".into(),
            Shape::List(_) => "a list".into(),
            Shape::Map(_) => "a map".into(),
            Shape::Record(f) => format!("a block with {}", f.iter().map(|f| f.name.as_str()).collect::<Vec<_>>().join(", ")),
        }
    }
}

pub type Path = Vec<String>;

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Part {
    Text(String),
    Path(Path),
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Expr {
    Text(Vec<Part>),
    Number(f64),
    YesNo(bool),
    Nothing,
    Path(Path),
    /// A field's name, for a function on a list.
    Field(String),
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct Call {
    /// `math.add`, or a package's `networks.wifi`.
    pub function: String,
    pub args: Vec<Expr>,
    /// What it gives.
    pub shape: Shape,
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Source {
    /// The plugin's state: kept, and set by controls and steps.
    Plain(serde_json::Value),
    Value(Expr),
    Call(Call),
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct Line {
    pub name: String,
    pub source: Source,
    pub shape: Shape,
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Step {
    Set(String, Source),
    Call(Call),
    If { when: Path, then: Vec<Step>, other: Vec<Step> },
}

#[derive(Clone, PartialEq, Debug, Default, Serialize, Deserialize)]
pub struct Component {
    pub kind: String,
    pub title: Option<Expr>,
    pub value: Option<Expr>,
    /// The state a control sets by itself.
    pub sets: Option<String>,
    pub fields: BTreeMap<String, Expr>,
    /// A choice's: value and label, or a list's name.
    pub options: Vec<(String, String)>,
    pub options_of: Option<Path>,
    pub steps: Option<Vec<Step>>,
    pub items: Vec<Item>,
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Item {
    Is(Box<Component>),
    If { when: Path, then: Vec<Item>, other: Vec<Item> },
    For { name: String, list: Path, data: Vec<Line>, items: Vec<Item>, empty: Option<Expr> },
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BarItem {
    Icon(String),
    Text(Expr),
    Countdown(Path),
    If { when: Path, then: Vec<BarItem>, other: Vec<BarItem> },
}

/// A package's function: its command, run in a sandbox of its own (namios's `plugin_run`).
#[derive(Clone, PartialEq, Debug, Default, Serialize, Deserialize)]
pub struct Function {
    pub run: Vec<String>,
    pub takes: Vec<(String, Shape)>,
    pub returns: Option<Shape>,
    pub commands: Vec<String>,
    /// Which of its inputs name a folder or file it reads.
    pub files: Vec<String>,
    /// The package's folder, from the plugin's.
    pub folder: String,
}

#[derive(Clone, PartialEq, Debug, Default, Serialize, Deserialize)]
pub struct Program {
    pub every: u64,
    /// Each after those it needs.
    pub data: Vec<Line>,
    pub view: Vec<Item>,
    /// What it shows on the desktop, and its size: small, medium or large.
    #[serde(default)]
    pub widget: Vec<Item>,
    #[serde(default)]
    pub size: String,
    pub bar: Vec<BarItem>,
    /// What it takes from the Share sheet (`SHARED`), and the line in data each goes into.
    #[serde(default)]
    pub share: BTreeMap<String, String>,
    /// What's done when the time in a line has come.
    pub at: Vec<(String, Vec<Step>)>,
    pub functions: BTreeMap<String, Function>,
    /// The hosts its addresses name.
    pub hosts: Vec<String>,
}

/// What can be shared with a plugin: text, a web address, or a picture (its file's path).
pub const SHARED: [&str; 3] = ["text", "link", "image"];

/// What one of std's functions takes at a place.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Takes {
    Text,
    Number,
    /// A number, bytes, a duration or a time: what has an order.
    Ordered,
    YesNo,
    Time,
    Duration,
    List,
    Map,
    Record,
    Any,
    /// The name of a field of the list before it.
    Field,
    /// The same, or left out for a list of plain values.
    MaybeField,
    /// What the field before it is.
    LikeField,
    /// What the value before it is.
    LikeLast,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Gives {
    Text,
    Texts,
    Number,
    YesNo,
    Time,
    Duration,
    /// What it's given first.
    Same,
    /// What it's given second.
    Second,
    /// The list it's given, with that field in every item.
    Filled,
    /// One of the list's.
    One,
    /// What the list's field is.
    OfField,
    /// A map's value.
    Value,
    Rows,
    /// The shape after it.
    Said,
    /// Nothing: a step, not a line in data.
    Done,
}

pub struct Std {
    pub name: &'static str,
    pub takes: &'static [Takes],
    pub gives: Gives,
    /// How it's written, and what it gives.
    pub says: &'static str,
}

const fn f(name: &'static str, takes: &'static [Takes], gives: Gives, says: &'static str) -> Std {
    Std { name, takes, gives, says }
}

pub const STD: &[Std] = &[
    f("fetch.json", &[Takes::Text], Gives::Said, "fetch.json \"https://host/path?q={name}\" { shape }: what the address answers, as JSON"),
    f("fetch.text", &[Takes::Text], Gives::Text, "fetch.text \"https://host/path\": what the address answers, as text"),
    f("list.count", &[Takes::List], Gives::Number, "list.count list: how many items"),
    f("list.fill", &[Takes::List, Takes::Field, Takes::Field], Gives::Filled, "list.fill list field other: the list, with other's value where field is missing"),
    f("list.first", &[Takes::List, Takes::Number], Gives::Same, "list.first list 8: the first 8 items"),
    f("list.from", &[Takes::List, Takes::Field, Takes::LikeField], Gives::Same, "list.from list field value: the items whose field is the value or more, or later"),
    f("list.get", &[Takes::Map, Takes::Any], Gives::Value, "list.get map key: the map's value for that key"),
    f("list.item", &[Takes::List, Takes::Number], Gives::One, "list.item list 1: the first item"),
    f("list.last", &[Takes::List, Takes::Number], Gives::Same, "list.last list 8: the last 8 items"),
    f("list.max", &[Takes::List, Takes::MaybeField], Gives::OfField, "list.max list field: the largest"),
    f("list.min", &[Takes::List, Takes::MaybeField], Gives::OfField, "list.min list field: the smallest"),
    f("list.rows", &[Takes::Record], Gives::Rows, "list.rows block: a block of lists of the same length, as a list of items with those fields"),
    f("list.sort", &[Takes::List, Takes::MaybeField], Gives::Same, "list.sort list field: the smallest or earliest first"),
    f("list.sort-down", &[Takes::List, Takes::MaybeField], Gives::Same, "list.sort-down list field: the largest or latest first"),
    f("list.sum", &[Takes::List, Takes::MaybeField], Gives::OfField, "list.sum list field: all of them added"),
    f("list.until", &[Takes::List, Takes::Field, Takes::LikeField], Gives::Same, "list.until list field value: the items whose field is less than the value, or earlier"),
    f("list.where", &[Takes::List, Takes::Field, Takes::LikeField], Gives::Same, "list.where list field value: the items whose field is the value"),
    f("list.without", &[Takes::List, Takes::Field, Takes::LikeField], Gives::Same, "list.without list field value: the items whose field isn't the value"),
    f("logic.and", &[Takes::YesNo, Takes::YesNo], Gives::YesNo, "logic.and a b: whether both are true"),
    f("logic.choose", &[Takes::YesNo, Takes::Any, Takes::LikeLast], Gives::Second, "logic.choose yes-no a b: a when it's true, else b"),
    f("logic.equal", &[Takes::Any, Takes::LikeLast], Gives::YesNo, "logic.equal a b: whether they're the same"),
    f("logic.greater", &[Takes::Ordered, Takes::LikeLast], Gives::YesNo, "logic.greater a b: whether a is more than b, or later"),
    f("logic.less", &[Takes::Ordered, Takes::LikeLast], Gives::YesNo, "logic.less a b: whether a is less than b, or earlier"),
    f("logic.not", &[Takes::YesNo], Gives::YesNo, "logic.not a: the opposite"),
    f("logic.or", &[Takes::YesNo, Takes::YesNo], Gives::YesNo, "logic.or a b: whether one of them is true"),
    f("math.add", &[Takes::Ordered, Takes::Ordered], Gives::Same, "math.add a b"),
    f("math.divide", &[Takes::Ordered, Takes::Number], Gives::Same, "math.divide a b: missing when b is 0"),
    f("math.multiply", &[Takes::Ordered, Takes::Number], Gives::Same, "math.multiply a b"),
    f("math.round", &[Takes::Ordered, Takes::Number], Gives::Same, "math.round a 2: with at most 2 decimals"),
    f("math.subtract", &[Takes::Ordered, Takes::Ordered], Gives::Same, "math.subtract a b: a without b"),
    f("notify.send", &[Takes::Text, Takes::Text], Gives::Done, "notify.send \"Title\" \"Text\": a notification"),
    f("text.contains", &[Takes::Text, Takes::Text], Gives::YesNo, "text.contains text part: whether the part is in it, in any case"),
    f("text.number", &[Takes::Text], Gives::Number, "text.number text: the number it's written as, or missing"),
    f("text.split", &[Takes::Text, Takes::Text], Gives::Texts, "text.split text \",\": the parts as a list"),
    f("time.after", &[Takes::Duration], Gives::Time, "time.after \"25m\": the time 25 minutes from now. For a number of minutes in data, time.minutes makes it a duration first"),
    f("time.day", &[Takes::Time], Gives::Text, "time.day time: Mon"),
    f("time.minutes", &[Takes::Number], Gives::Duration, "time.minutes 25: a number of minutes as a duration"),
    f("time.count-minutes", &[Takes::Duration], Gives::Number, "time.count-minutes duration: how many minutes it is, as a number"),
    f("time.now", &[], Gives::Time, "time.now: the time now"),
    f("time.since", &[Takes::Time], Gives::Duration, "time.since time: how long ago"),
    f("time.today", &[], Gives::Time, "time.today: midnight, as today began"),
    f("time.until", &[Takes::Time], Gives::Duration, "time.until time: how long until then"),
];

pub fn std_function(name: &str) -> Option<&'static Std> {
    STD.iter().find(|s| s.name == name)
}

pub fn std_modules() -> Vec<&'static str> {
    let mut all: Vec<&str> = STD.iter().filter_map(|s| s.name.split_once('.').map(|n| n.0)).collect();
    all.dedup();
    all
}
