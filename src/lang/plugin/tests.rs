use super::*;

/// None: nami's public repo, which has no namiOS and so none of its examples.
fn examples(name: &str) -> Option<(String, std::path::PathBuf)> {
    let dir = std::path::Path::new(option_env!("NAMI_TREE").unwrap_or(env!("CARGO_MANIFEST_DIR"))).ancestors().find(|d| d.join("namios/examples/plugins").is_dir())?.join("namios/examples/plugins");
    let dir = Some(dir.join("packages").join(name).join("plugin")).filter(|d| d.is_dir()).unwrap_or(dir.join(name));
    Some((std::fs::read_to_string(dir.join("plugin.nami")).unwrap(), dir))
}

/// A plugin with these lines in `data`, and this view.
fn wrong_in(imports: &str, data: &str, view: &str) -> String {
    let src = format!("{imports}\nplugin \"A\" {{\n\tplaces {{\n\t\tsettings\n\t}}\n\tdata {{\n{data}\n\t}}\n\tview {{\n{view}\n\t}}\n}}\n");
    match read(&src, &|_| None) {
        Ok(p) => format!("ok {:?}", p.map(|p| p.notes)),
        Err(all) => all.iter().map(|m| format!("{}: {} | {}\n", m.line, m.message, m.hint.clone().unwrap_or_default())).collect(),
    }
}

const LIST: &str = "from std import list\nfrom std import fetch\n";
const REPLY: &str = "reply fetch.json \"https://a.example.com/x\" list {\nline text\nat time\nlate time optional\n}\n";

#[test]
fn the_examples_are_read() {
    let Some((_, currency)) = examples("currency") else { return };
    let packages = currency.ancestors().nth(2).unwrap().to_path_buf();
    let mut names: Vec<String> = std::fs::read_dir(packages).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    assert!(names.len() >= 30, "{names:?}");
    names.extend(["departures", "dns", "weather"].map(String::from));
    for name in &names {
        let (text, dir) = examples(name).unwrap();
        let p = read(&text, &|at| std::fs::read_to_string(dir.join(at)).ok());
        assert!(p.as_ref().is_ok_and(|p| p.as_ref().is_some_and(|p| p.notes.is_empty())), "{name}: {p:#?}");
        // And by nami, which has no more than the file.
        assert!(super::super::from_str(&text).is_ok(), "{name}");
    }
}

#[test]
fn what_a_plugin_reaches_is_read_from_it() {
    if examples("weather").is_none() {
        return;
    }
    let read = |name: &str| {
        let (text, dir) = examples(name).unwrap();
        read(&text, &|at| std::fs::read_to_string(dir.join(at)).ok()).unwrap().unwrap().program
    };
    assert_eq!(read("weather").hosts, ["geocoding.example.com", "api.example.com"]);
    let dns = read("dns");
    assert_eq!(dns.functions.keys().collect::<Vec<_>>(), ["networks.encrypt", "networks.use-server", "networks.wifi"]);
    assert_eq!(dns.functions["networks.wifi"].commands, ["nmcli"]);
    let said = wrong_in("from std import fetch", "host \"a.example.com\"\nx fetch.text \"https://{host}/x\"", "row \"X\" x");
    assert!(said.contains("the address doesn't say its host"), "{said}");
    let said = wrong_in("from std import fetch", "host \"b\"\nx fetch.text \"https://a.example.com{host}\"", "row \"X\" x");
    assert!(said.contains("the address doesn't say its host"), "{said}");
}

#[test]
fn lines_are_in_the_order_they_need() {
    let Some((text, _)) = examples("currency") else { return };
    let p = read(&text, &|_| None).unwrap().unwrap();
    let names: Vec<&str> = p.program.data.iter().map(|l| l.name.as_str()).collect();
    let at = |n: &str| names.iter().position(|x| *x == n).unwrap();
    assert!(at("day") < at("found") && at("found") < at("rate") && at("rate") < at("exact") && at("exact") < at("total"));
    let said = wrong_in("from std import math", "a math.add b 1\nb math.add c 1\nc math.add a 1", "row \"A\" a");
    assert!(said.contains("7: these lines need each other: a needs b needs c needs a | One of them has to be a plain value."), "{said}");
}

#[test]
fn a_field_and_a_name_are_never_taken_for_each_other() {
    let ask = |data: &str| wrong_in(LIST, &format!("{REPLY}{data}"), "for r in sorted {\nrow r.line r.at\n}");
    assert!(ask("sorted list.sort reply at").starts_with("ok"));
    // Both a field and a line in data: said, not guessed.
    let said = ask("at 5\nsorted list.sort reply at");
    assert!(said.contains("list.sort: at is a field of the items of reply and also a name here | Give the line at in data another name. Here the field is meant."), "{said}");
    // Only a line in data.
    let said = ask("by \"at\"\nsorted list.sort reply by");
    assert!(said.contains("list.sort takes the name of a field there, and by is text in data"), "{said}");
    // Neither.
    let said = ask("sorted list.sort reply when");
    assert!(said.contains("the items of reply have no when | They have: line, at, late."), "{said}");
    // Where a value goes, a field's name isn't one.
    let said = ask("sorted list.where reply line at");
    assert!(said.contains("there's no at here"), "{said}");
}

#[test]
fn durations_are_written_as_in_every_file() {
    let every = |v: &str| read(&format!("plugin \"A\" {{\n\tplaces {{\n\t\tsettings\n\t}}\n\tevery {v}\n\tview {{\n\t\ttext \"a\"\n\t}}\n}}\n"), &|_| None).map(|p| p.unwrap().program.every).map_err(|m| m[0].message.clone());
    assert_eq!((every("\"60s\""), every("\"5m\""), every("\"1h\""), every("60")), (Ok(60), Ok(300), Ok(3600), Ok(60)));
    assert!(every("\"5min\"").unwrap_err().contains("the unit is s, m, h, d or w"));
    assert!(every("\"5s\"").unwrap_err().contains("30s at least"));
    let after = |v: &str| wrong_in("from std import time", &format!("x time.after {v}"), "row \"X\" x");
    assert!(after("\"25m\"").starts_with("ok"));
    assert!(after("25").contains("takes a duration there, and 25 is a number"));
    assert!(after("\"25\"").contains("isn't a duration (like 300s, 5m"));
}

#[test]
fn what_likely_goes_wrong_is_said_with_what_to_write() {
    let all = "from std import {\nmath\nlogic\ntime\n}";
    let said = |data: &str, view: &str| wrong_in(all, data, view);
    for (data, view, says) in [
        ("a 1\nb a + 1", "row \"B\" b", "The language has no operators: they're functions, as math.add a b"),
        ("a 1\nb math.round math.add a 1 2", "row \"B\" b", "math.add is given to another function | One function to a line"),
        ("a 1\nb math.add a", "row \"B\" b", "math.add takes 2, and here it's given 1"),
        ("a 1\nb math.plus a 1", "row \"B\" b", "there's no math.plus. math has: math.add,"),
        ("place Aarhus", "row \"B\" place", "there's no Aarhus here | A name is a line in data, or a for's. Text goes in quotes: \"Aarhus\"."),
        ("total 1", "row \"B\" totl", "there's no totl here | Is it total?"),
        ("a \"x\"\nb math.add a 1", "row \"B\" b", "a is text"),
        ("a 1", "if a > 1 {\nrow \"B\" a\n}", "if takes one name: if a > 1 isn't one"),
        ("a 1", "if a {\nrow \"B\" a\n} else {\nrow \"C\" a\n}", "else goes on a line of its own"),
        ("a 1\nb math.add a 1", "slider \"B\" b", "it needs change { ... }"),
        ("a 1\nb math.add a 1", "button \"B\" {\nclick {\nset b 2\n}\n}", "b is computed, so it can't be set"),
        ("a 1", "row \"B\" a {\ncolor \"red\"\n}", "row has no color. namiOS draws every component itself"),
        ("a 1", "text_field \"B\" a", "Is it text-field?"),
        ("a 1\na 2", "row \"B\" a", "a is in data twice"),
        ("a list.count b", "row \"B\" a", "list isn't imported | At the top of the file: from std import list"),
        ("a 1", "row \"{a + 1}\"", "a text takes a name in { }"),
    ] {
        let got = said(data, view);
        assert!(got.contains(says), "{data} / {view}\n{got}\nnot {says}");
    }
    // One mistake doesn't bring others with it: the imports not used, and the one.
    let got = said("a 1\nb a + 1\nc math.add b 1\nd logic.equal c 2\ne time.now", "row \"B\" c\nrow \"E\" e\nif d {\nrow \"D\" d\n}");
    assert_eq!(got.lines().count(), 1, "{got}");
}

#[test]
fn a_widget_and_what_it_cant_have() {
    let ask = |places: &str, rest: &str| match read(&format!("plugin \"A\" {{\n\tplaces {{\n{places}\n\t}}\n\tdata {{\n\t\ta 1\n\t\ton true\n\t}}\n{rest}\n}}\n"), &|_| None) {
        Ok(p) => format!("ok {} {}", p.as_ref().map_or("", |p| &p.program.size), p.as_ref().map_or(0, |p| p.program.widget.len())),
        Err(all) => all.iter().map(|m| format!("{}: {} | {}\n", m.line, m.message, m.hint.clone().unwrap_or_default())).collect(),
    };
    assert_eq!(ask("widget", "widget {\ntext \"{a}\"\n}"), "ok medium 1");
    assert_eq!(ask("widget", "widget {\nsize small\ntext \"{a}\"\nswitch \"On\" on\nbutton \"More\" {\nclick {\nset a 2\n}\n}\nif on {\nrow \"A\" a\n}\n}"), "ok small 4");
    assert_eq!(ask("bar\nwidget\nsettings", "bar {\ntext \"{a}\"\n}\nview {\nrow \"A\" a\n}\nwidget {\nsize large\nrow \"A\" a\n}"), "ok large 1");
    for (places, rest, says) in [
        ("widget", "", "1: places has widget, so the plugin needs a widget block"),
        ("settings", "view {\nrow \"A\" a\n}\nwidget {\nrow \"A\" a\n}", "there's a widget block, but places has no widget"),
        ("settings", "", "view is missing"),
        ("widget", "view {\nrow \"A\" a\n}\nwidget {\nrow \"A\" a\n}", "places has neither bar nor settings"),
        ("widget", "widget {\nsize big\nrow \"A\" a\n}", "10: size is small, medium or large"),
        ("widget", "widget {\nsize small\nsize small\nrow \"A\" a\n}", "11: size is given twice"),
        ("widget", "widget {\ntext-field \"A\" a\n}", "10: a widget can't have a text-field: it takes the keyboard"),
        ("widget", "widget {\nif on {\nslider \"A\" a\n}\n}", "11: a widget can't have a slider: dragging moves the widget"),
        ("widget", "widget {\nsection \"S\" {\nchoice \"A\" a {\noptions {\nx\n}\n}\n}\n}", "11: a widget can't have a choice: its options need a pop-up"),
        ("widget", "widget 5", "widget is a block: widget { ... }"),
        ("desk", "view {\nrow \"A\" a\n}", "places has no desk. It has one or more of: bar, widget, settings"),
    ] {
        let got = ask(places, rest);
        assert!(got.contains(says), "{rest}\n{got}\nnot {says}");
    }
    // One with a command is as before.
    assert!(read("plugin \"A\" {\n\twidget {\n\t\trun \"date\"\n\t}\n}\n", &|_| None).unwrap().is_none());
}

#[test]
fn a_program_is_only_in_a_plugin() {
    for text in ["user {\n\tif a {\n\t\tb c\n\t}\n}\n", "system laptop {\n\tdata {\n\t\ta 1\n\t}\n}\n", "package a {\n\tfor x {\n\t\ta 1\n\t}\n}\n"] {
        let text = text.replace("user {", "user ada {");
        assert!(super::super::from_str(&text).unwrap_err().hint.is_some_and(|h| h.contains("Only a plugin has data, view, if, else and for")), "{text}");
    }
    let m = super::super::from_str("from std import math\nuser ada {\n\tpackages {\n\t\tmath\n\t}\n}\n").unwrap_err();
    assert_eq!(m.message, "std is for a plugin that says what it shows");
}

#[test]
fn a_packages_functions() {
    let ask = |says: &str| functions(&format!("package a {{\n\tfunctions {{\n\t\tx {{\n{says}\n\t\t}}\n\t}}\n}}\n"), "./a").map_err(|m| m.message);
    let f = &ask("run [ \"./log\" \"add\" ]\ntakes {\nb text\na number\n}\nreturns list {\nid text\nn number optional\n}").unwrap()["x"];
    assert_eq!((f.run.len(), f.takes[0].0.as_str(), f.takes[1].0.as_str()), (2, "b", "a"));
    assert!(ask("run \"nmcli\"").unwrap_err().contains("isn't in the package's folder"));
    assert!(ask("run \"./../../x\"").unwrap_err().contains("isn't in the package's folder"));
    assert!(ask("run \"./x\"\naccess {\nnetwork {\na.example.com\n}\n}").unwrap_err().contains("can't reach the network"));
    assert!(ask("run \"./x\"\naccess {\nfiles {\nb\n}\n}").unwrap_err().contains("doesn't take as text"));
}

#[test]
fn what_is_shared_goes_into_a_line() {
    let with = |share: &str, places: &str, data: &str| {
        let src = format!("plugin \"A\" {{\n\tplaces {{\n\t\t{places}\n\t}}\n\tshare {{\n{share}\n\t}}\n\tdata {{\n{data}\n\t}}\n\tview {{\n\t\ttext word\n\t}}\n}}\n");
        read(&src, &|_| None).map(|p| p.unwrap().program.share).map_err(|all| all.iter().map(|m| format!("{}: {}", m.line, m.message)).collect::<Vec<_>>().join("\n"))
    };
    let both = with("text word\nlink word", "settings", "word \"\"").unwrap();
    assert_eq!(both.into_iter().collect::<Vec<_>>(), [("link".to_string(), "word".to_string()), ("text".into(), "word".into())]);
    for (share, data, says) in [
        ("film word", "word \"\"", "6: share has no film. It has one or more of: text, link, image, one to a line."),
        ("text", "word \"\"", "6: text takes the name of a line in data"),
        ("text word", "word 5", "6: text word: word has to be plain text in data, as what's shared is put there"),
        ("text word\ntext word", "word \"\"", "7: text is given twice"),
        ("text wrod", "word \"\"", "wrod"),
    ] {
        let said = with(share, "settings", data).unwrap_err();
        assert!(said.contains(says), "{share}: {said}");
    }
}
