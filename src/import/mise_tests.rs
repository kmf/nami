//! mise's files as nami's: real ones (tests/fixtures/import/mise), and each form by itself.

use super::shell::{command, script};
use super::tools::{version, Version};
use super::*;
use crate::import::{merge, plan, Options, Tier};
use crate::project::Project;

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/import/mise")
}

fn folder(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let d = std::env::temp_dir().join(format!("nami-mise-{name}-{}", std::process::id())).join("shop");
    let _ = std::fs::remove_dir_all(&d);
    for (f, text) in files {
        let f = d.join(f);
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(&f, text).unwrap();
        if text.starts_with("#!") {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
    d
}

/// The nami file a folder gives, once it's valid, and what isn't converted.
fn import(dir: &Path) -> (String, Vec<String>) {
    let opts = Options { path: dir.to_path_buf(), to: None, file: None, host: None, user: None, dry_run: true, json: false };
    let p = plan(&opts, None).unwrap();
    assert_eq!(p.tier, Tier::Project);
    let wrong: Vec<String> = crate::config::check_project(&p.yaml, dir, None).into_iter().filter(|d| d.severity == crate::config::Severity::Error).map(|d| d.message).collect();
    assert!(wrong.is_empty(), "{}: {wrong:?}\n{}", dir.display(), p.yaml);
    // Again, into what it made: nothing new, and nothing said twice.
    let (again, added, kept) = merge(&p.yaml, &p.found, Tier::Project, p.target.file_name().map(|_| detect(dir).unwrap()).unwrap().file_name().unwrap().to_str().unwrap()).unwrap();
    assert!(added.is_empty() && kept.is_empty(), "{}: {added:?} {kept:?}", dir.display());
    assert_eq!(again, p.yaml, "{}", dir.display());
    (p.yaml, p.found.unconverted.iter().map(|u| format!("{}: {}", u.what, u.why)).collect())
}

fn one(name: &str, files: &[(&str, &str)]) -> (String, Vec<String>, Project) {
    let d = folder(name, files);
    let (text, not) = import(&d);
    std::fs::write(d.join("project.nami"), &text).unwrap();
    let p = crate::project::read(&d.join("project.nami")).unwrap();
    std::fs::remove_dir_all(d.parent().unwrap()).unwrap();
    (text, not, p)
}

#[test]
fn real_files() {
    let mut names: Vec<String> = std::fs::read_dir(fixtures()).unwrap().flatten().filter(|e| e.path().is_dir()).map(|e| e.file_name().into_string().unwrap()).collect();
    names.sort();
    assert!(names.len() >= 15, "{names:?}");
    for n in &names {
        let (text, not) = import(&fixtures().join(n));
        assert!(text.contains(&format!("project {} {{", crate::lang::name(n))), "{text}");
        assert!(text.contains("packages {"), "{n}: {text}");
        assert!(not.iter().all(|l| l.contains(": ")), "{n}: {not:?}");
    }
    let (atmos, not) = import(&fixtures().join("atmos"));
    assert!(atmos.contains("opentofu 1.12.6") && not.len() == 8, "{atmos}");
    let (nx, not) = import(&fixtures().join("nx"));
    assert!(nx.contains("nodejs 26.12.1") && nx.contains("temurin-bin-24") && nx.contains("dotnet-sdk 9"), "{nx}");
    assert!(not.iter().any(|l| l.contains("JAVA17_HOME")), "{not:?}");
    let (usage, _) = import(&fixtures().join("usage"));
    assert!(usage.contains("{cli/,}src/**/*.rs") && usage.contains("target/debug/rtx"), "{usage}");
}

#[test]
fn versions() {
    let at = |v: &str| Version::At(v.into());
    for (tool, said, want) in [
        ("node", "22", at("22")),
        ("node", "v22.11.0", at("22.11.0")),
        ("node", "lts", Version::Newest),
        ("node", "lts/*", Version::Newest),
        ("node", "lts/hydrogen", at("18")),
        ("node", "lts-jod", at("22")),
        ("java", "lts", at("25")),
        ("jq", "latest", Version::Newest),
        ("go", "prefix:1.20", at("1.20")),
        ("node", ">=18", Version::Newest),
        ("node", "^20.1.0", at("20")),
        ("x", "^0.4.2", at("0.4")),
        ("x", "~1.2.3", at("1.2")),
        ("x", "~> 5.0", at("5.0")),
        ("x", "20.x", at("20")),
    ] {
        assert_eq!(version(tool, said), want, "{tool} {said}");
    }
    for no in ["ref:main", "tag:v1", "path:/opt/x", "sub-1:latest", "system", ">=18 <20", "18 || 20", "nightly", "lts/none"] {
        assert!(matches!(version("node", no), Version::No(_)), "{no}");
    }
}

#[test]
fn tools_by_their_backend() {
    let (text, not, p) = one(
        "tools",
        &[(
            "mise.toml",
            r#"
[tools]
node = ["22", "20"]
python = "3.13"
java = "corretto-21.0.4.7.1"
rust = { version = "1.90", components = "rust-analyzer,rust-src", targets = ["wasm32-wasip1"] }
helm = "3"
yq = "4"
vercel = "latest"
oc = "4"
terraform = { version = "1.9", os = ["linux"] }
winget-thing = { version = "1", os = ["windows"] }
"npm:@angular/cli" = "19"
"pipx:black" = "24"
"pipx:black[jupyter]" = "24"
"pipx:git+https://github.com/psf/black.git" = "latest"
"cargo:eza" = "latest"
"go:golang.org/x/tools/gopls" = "0.17.0"
"go:github.com/mikefarah/yq/v4" = "latest"
"gem:rubocop" = "1.60"
"dotnet:csharpier" = "1.0"
"ubi:sharkdp/bat" = "0.25"
"asdf:mise-plugins/mise-x" = "1"
"github:casey/just" = "ref:main"
"conda:ffmpeg" = "7"
"conda:samtools" = { version = "1", channel = "bioconda" }
"spm:nicklockwood/SwiftFormat" = "0.55"
"spm:https://github.com/yonaskolb/Mint.git" = "latest"
"spm:https://example.org/a/b.git" = "latest"
kontrol = "1"
[settings]
disable_tools = ["kontrol"]
"#,
        )],
    );
    let mut want = vec!["nodejs@22", "python3@3.13", "corretto21", "cargo@1.90", "rustc@1.90", "clippy@1.90", "rustfmt@1.90", "rust-analyzer", "kubernetes-helm@3", "yq-go@4", "npm:vercel", "terraform@1.9", "npm:@angular/cli@19", "pypi:black@24", "crates:eza", "go:golang.org/x/tools/gopls@v0.17.0", "go:github.com/mikefarah/yq/v4", "gem:rubocop@1.60", "dotnet:csharpier@1.0", "conda:ffmpeg@7", "swift:github.com/nicklockwood/SwiftFormat@0.55", "swift:github.com/yonaskolb/Mint"];
    if crate::lang::is_source("github") {
        want.push("github:sharkdp/bat@0.25");
    } else {
        assert!(not.iter().any(|l| l.contains("from github import sharkdp/bat")), "{not:?}");
    }
    let (mut had, mut want): (Vec<&str>, Vec<&str>) = (p.packages.iter().map(String::as_str).collect(), want);
    had.sort();
    want.sort();
    assert_eq!(had, want, "{text}");
    assert!(text.contains("yq/v4 as yq"), "{text}");
    for l in ["node 20", "rust-src", "wasm32-wasip1", "[tools] oc:", "`os = [\"linux\"]`", "winget-thing", "extras", "git repository", "asdf backend", "ref:main", "kontrol", "channel bioconda", "not a repository on GitHub or GitLab"] {
        assert!(not.iter().any(|n| n.contains(l)), "{l}: {not:#?}");
    }
}

#[test]
fn variables() {
    let (text, not, p) = one(
        "env",
        &[
            (
                "mise.toml",
                r#"
[vars]
name = "shop"
[env]
B = "{{env.A}}/b"
A = "{{config_root}}/a"
C = "${B}:$HOME"
PORT = 8080
DEBUG = true
OFF = false
NAME = "{{ vars.name }}-{{ config_root ~ '/x' }}"
NOW = "{{ exec(command='date') }}"
MAYBE = "{% if x %}y{% endif %}"
FALL = "${NOTHERE:-x}"
NODE_ENV = { default = "development" }
DATABASE_URL = { required = true }
SELF = "$SELF:more"
_.path = ["./bin", "{{config_root}}/node_modules/.bin", "~/tools", { path = "late", position = "append" }]
_.file = [".env", ".env.local", "gone.env"]
_.source = "env.sh"
_.python.venv = { path = ".venv", create = true }
"#,
            ),
            (".env", "# x\nexport API_URL=\"https://example.com\" \nAPI_TOKEN=abc\nPLAIN=a b # c\nPORT=1\nWHERE=$A\n"),
            (".env.local", "MINE=1\n"),
            (".gitignore", ".env.local\n"),
            ("env.sh", "touch ran\n"),
        ],
    );
    let want = [
        ("A", "$NAMI_PROJECT/a"),
        ("B", "$NAMI_PROJECT/a/b"),
        ("C", "$NAMI_PROJECT/a/b:$HOME"),
        ("PORT", "8080"),
        ("DEBUG", "true"),
        ("NAME", "shop-$NAMI_PROJECT/x"),
        ("NODE_ENV", "development"),
        ("SELF", "$SELF:more"),
        ("API_URL", "https://example.com"),
        ("PLAIN", "a b"),
        ("WHERE", "$NAMI_PROJECT/a"),
        ("VIRTUAL_ENV", "$NAMI_PROJECT/.venv"),
        ("PATH", "$NAMI_PROJECT/bin:$NAMI_PROJECT/node_modules/.bin:$HOME/tools:$NAMI_PROJECT/.venv/bin:$PATH"),
    ];
    let mut had = p.env.clone();
    for (k, v) in want {
        assert_eq!(had.remove(k).as_deref(), Some(v), "{k}\n{text}");
    }
    assert!(had.is_empty(), "{had:?}");
    assert!(!text.contains("abc") && !text.contains("MINE"), "{text}");
    for l in ["[env] OFF", "NOW: the output of a command", "MAYBE: a template with conditions", "FALL: uses ${NOTHERE:-x}", "NODE_ENV: `default`", "DATABASE_URL: `required`", "late: `position", "API_TOKEN: named like secrets", ".env.local: git ignores it", "gone.env: there's no such file", "_.source env.sh", "`create`"] {
        assert!(not.iter().any(|n| n.contains(l)), "{l}: {not:#?}");
    }
}

#[test]
fn tasks() {
    let (text, not, p) = one(
        "tasks",
        &[
            (
                "mise.toml",
                r##"
[tasks]
lint = "eslint ."
"lint:css" = "stylelint ."
"lint:md" = ["markdownlint .", "vale ."]
[tasks.build]
description = "Builds it"
alias = ["b"]
run = "cargo build --release"
sources = ["Cargo.toml", "src/**/*.rs", "!src/gen/**"]
outputs = ["target/release/shop"]
[tasks.web]
dir = "{{config_root}}/web"
env = { NODE_ENV = "production", ROOT = "{{config_root}}" }
run = "npm run build"
sources = ["src/**", "../package.json"]
outputs = { auto = true }
[tasks.far]
run = "x"
sources = ["../../other/**", "a"]
[tasks.test]
depends = ["b", "lint:*"]
depends_post = "clean"
run = "cargo test"
[tasks.all]
run = [{ task = "build" }, { tasks = ["web"] }, "echo done; echo {{config_root}}", { task = "lint", args = ["--fix"] }]
[tasks.multi]
run = '''
cd web
npm ci
'''
[tasks.steps]
run = ["cd web && npm ci", "npm test"]
[tasks.bash]
run = """
#!/usr/bin/env bash
set -euo pipefail
echo 'hi'
"""
[tasks.array]
run = """
#!/bin/bash
a=(1 2); echo ${#a[@]}
"""
[tasks.py]
shell = "python3 -c"
run = "print(1)"
[tasks.deno]
run = "#!/usr/bin/env -S deno run\nconsole.log(1)"
[tasks.sure]
confirm = "Really?"
run = "rm -rf x"
[tasks.args]
usage = 'arg "<f>"'
run = "cat ${usage_f?}"
[tasks.quoted]
run = "echo '{{config_root}}'"
[tasks.calls]
run = "mise run b --force && mise install"
[tasks.other]
depends = ["//web:build"]
[tasks.asks]
depends = ["build --release"]
[tasks.tool]
tools = { node = "22" }
run = "node x.js"
"##,
            ),
            ("mise-tasks/db/migrate.sh", "#!/usr/bin/env bash\n#MISE description=\"Moves the database on\"\n#MISE depends=[\n#MISE  \"build\",\n#MISE ]\n#MISE sources=[\"db/**\"]\necho x\n"),
            ("mise-tasks/db/_default", "#!/bin/sh\necho db\n"),
            ("mise-tasks/deploy", "#!/bin/sh\n#USAGE arg \"<where>\"\necho $usage_where\n"),
            ("mise-tasks/notes.txt", "x\n"),
        ],
    );
    let run = |n: &str| p.tasks.get(n).unwrap_or_else(|| panic!("no {n}: {text}")).run.clone().unwrap_or_default().trim_end().to_string();
    let depends = |n: &str| p.tasks[n].depends.join(" ");
    assert_eq!(run("lint"), "eslint .");
    assert_eq!(run("lint:md"), "markdownlint . && vale .");
    let build = &p.tasks["build"];
    assert_eq!((build.inputs.clone(), build.outputs.clone()), (vec!["Cargo.toml".to_string(), "src/**/*.rs".into()], vec!["target/release/shop".to_string()]));
    assert_eq!(build.description.as_deref(), Some("Builds it"));
    assert_eq!(run("b"), "nami run build");
    assert_eq!(run("web"), "cd \"$NAMI_PROJECT/web\" && export NODE_ENV=production && export ROOT=\"$NAMI_PROJECT\" && npm run build");
    assert_eq!((p.tasks["web"].inputs.clone(), p.tasks["web"].outputs.len()), (vec!["web/src/**".to_string(), "package.json".into()], 0));
    assert!(p.tasks["far"].inputs.is_empty());
    assert_eq!(depends("test"), "build lint:css lint:md");
    assert_eq!(depends("all"), "build web");
    assert_eq!(run("all"), "set -e\necho done; echo $NAMI_PROJECT\nnami run lint '--fix'");
    assert_eq!(run("multi"), "set -e\ncd web\nnpm ci");
    assert_eq!(run("steps"), "(cd web && npm ci) && npm test");
    assert_eq!(run("bash"), "bash -c '\nset -euo pipefail\necho '\\''hi'\\''\n' bash");
    assert_eq!(run("array"), "bash -c 'a=(1 2); echo ${#a[@]}' array");
    assert_eq!(run("py"), "python3 -c 'print(1)'");
    assert_eq!(run("sure"), "printf '%s [y/N] ' \"Really?\" && read -r answer && [ \"$answer\" = y ] && rm -rf x");
    assert_eq!(run("calls"), "nami run --force build && mise install");
    assert_eq!(run("db:migrate"), "\"$NAMI_PROJECT/mise-tasks/db/migrate.sh\"");
    assert_eq!((depends("db:migrate"), p.tasks["db:migrate"].inputs.clone()), ("build".into(), vec!["db/**".to_string()]));
    assert_eq!(run("db"), "\"$NAMI_PROJECT/mise-tasks/db/_default\"");
    assert_eq!(p.packages, ["nodejs@22"]);
    for l in ["!src/gen/**", "far sources: ../../other/**: outside the project's folder, so the task always runs", "test depends_post clean", "deno: a script for", "args: takes arguments", "quoted: `{{config_root}}` between single quotes", "runs mise itself (`mise install`)", "other: depends on a task of another project", "asks: depends on a task with arguments", "deploy: takes arguments"] {
        assert!(not.iter().any(|n| n.contains(l)), "{l}: {not:#?}");
    }
    for gone in ["deno", "args", "quoted", "other", "asks", "deploy", "notes"] {
        assert!(!p.tasks.contains_key(gone), "{gone}");
    }
}

#[test]
fn one_command() {
    let c = |b: &[&str], s: &[&str]| command(&b.iter().map(|x| x.to_string()).collect::<Vec<_>>(), &s.iter().map(|x| x.to_string()).collect::<Vec<_>>(), false);
    assert_eq!(c(&[], &["a || b"]), "a || b");
    assert_eq!(c(&[], &["a; b"]), "set -e\na; b");
    assert_eq!(c(&[], &["a || b", "c"]), "set -e\na || b\nc");
    assert_eq!(c(&[], &["a 2>&1", "c"]), "a 2>&1 && c");
    assert_eq!(c(&[], &["X=1", "c"]), "(X=1) && c");
    assert!(script("/usr/bin/env ruby", "puts 1", "x").unwrap() == "ruby -e 'puts 1'");
    assert_eq!(script("/bin/bash -e", "a", "x y").unwrap(), "bash -e -c 'a' 'x y'");
    assert!(script("/usr/bin/env -S uv run --script", "a", "x").is_err());
}

#[test]
fn several_files_and_those_of_one_person() {
    let (text, not, p) = one(
        "several",
        &[
            ("mise.toml", "[tools]\nnode = \"22\"\n[env]\nA = \"root\"\n[hooks]\nenter = \"echo hi\"\n"),
            (".config/mise/conf.d/go.toml", "[tools]\ngo = \"1.24\"\nnode = \"18\"\n[env]\nA = \"d\"\nB = \"d\"\n"),
            (".tool-versions", "nodejs 16 # old\nruby 3.4\n"),
            (".nvmrc", "14\n"),
            ("mise.local.toml", "[env]\nMINE = \"1\"\n"),
            ("mise.production.toml", "[env]\nP = \"1\"\n"),
        ],
    );
    let mut had = p.packages.clone();
    had.sort();
    assert_eq!(had, ["go@1.24", "nodejs@22", "ruby@3.4"], "{text}");
    assert_eq!((p.env["A"].as_str(), p.env["B"].as_str(), p.env.len()), ("root", "d", 2));
    for l in ["mise.toml [hooks] enter", "mise.local.toml: one person's", "mise.production.toml: read by mise only with MISE_ENV=production"] {
        assert!(not.iter().any(|n| n.contains(l)), "{l}: {not:#?}");
    }
}

#[test]
fn version_files_alone() {
    let (_, not, p) = one("alone", &[(".nvmrc", "lts/iron\n"), (".python-version", "3.12.4\n3.11\n"), (".ruby-version", "ruby-3.3.0\n")]);
    assert_eq!(p.packages, ["nodejs@20", "python3@3.12.4", "ruby@3.3.0"]);
    assert_eq!(not.len(), 1, "{not:?}");
    let (_, not, p) = one("own", &[(".python-version", "my-env\n"), (".tool-versions", "java temurin-21.0.5+11.0.LTS\nerlang 27.1\nelixir 1.18.4-otp-27\n")]);
    // (Without a catalog, Erlang's and Elixir's own names can't be looked up.)
    assert_eq!(p.packages, ["beamPackages.elixir", "beamPackages.erlang", "temurin-bin-21"], "{not:?}");
}

#[test]
fn dotfiles_stay_dotfiles() {
    for (name, own) in [("dot", ".zshrc"), ("stow", "zsh/.zshrc")] {
        let d = folder(name, &[(".config/mise/config.toml", "[tools]\nnode = \"22\"\n"), (own, "x\n")]);
        assert!(crate::import::detect(&d, None).is_err() && crate::import::detect(&d, Some(Tier::User)).is_err());
        assert!(crate::import::detect(&d, Some(Tier::Project)).is_ok());
        std::fs::remove_dir_all(d.parent().unwrap()).unwrap();
    }
}

#[test]
fn which_folder_a_file_is_for() {
    for (f, root) in [("/p/mise.toml", "/p"), ("/p/.mise.toml", "/p"), ("/p/.config/mise.toml", "/p"), ("/p/.config/mise/config.toml", "/p"), ("/p/mise/config.toml", "/p"), ("/p/.mise/conf.d/a.toml", "/p"), ("/p/.config/mise/conf.d/a.toml", "/p"), ("/p/.tool-versions", "/p"), ("/p/mise.dev.toml", "/p")] {
        assert_eq!(root_of(Path::new(f)), Path::new(root), "{f}");
    }
}
