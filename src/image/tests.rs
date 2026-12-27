use super::*;

#[test]
fn names_for_an_image() {
    for (from, to) in [("shop", "shop"), ("Ada's Shop", "ada-s-shop"), ("shop_api", "shop-api"), ("--", "app")] {
        assert_eq!(image_name(from), to);
        registry::Name::parse(&format!("{to}:latest")).unwrap();
    }
    assert_eq!(system_of("arm").unwrap(), "aarch64-linux");
    assert_eq!(system_of("amd64").unwrap(), "x86_64-linux");
    assert!(system_of("riscv").is_err());
}

fn project(environment: &[(&str, &str)]) -> Project {
    Project { env: environment.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(), ..Project::default() }
}

fn nothing() -> Gathered {
    Gathered { name: "shop".into(), contents: Vec::new(), app_from: String::new(), entry_from: String::new(), left_out: Vec::new(), notes: Vec::new() }
}

fn options(env: &[&str]) -> Options {
    Options { project: None, run: None, shell: false, environment: env.iter().map(|e| e.to_string()).collect(), files: Vec::new(), with: Vec::new(), without: Vec::new(), locked: false, arch: Vec::new() }
}

#[test]
fn no_secret_is_in_the_environment() {
    let p = project(&[
        ("API", "!secret abc"),
        ("DB_PASSWORD", "hunter2"),
        ("DATABASE_URL", "postgres://ada:hunter2@db/shop"),
        ("DATA", "$NAMI_PROJECT/data"),
        ("PATH", "$NAMI_PROJECT/scripts:$PATH"),
        ("CACHE", "$XDG_CACHE_HOME/shop"),
        ("NODE_ENV", "development"),
    ]);
    let (mut env, mut g) = (BTreeMap::from([("PATH".to_string(), "/x/bin".to_string())]), nothing());
    set_environment(&mut env, &p, &options(&["NODE_ENV=production"]), &mut g).unwrap();
    assert_eq!(env, BTreeMap::from([("DATA", "/app/data"), ("PATH", "/app/scripts:/x/bin"), ("NODE_ENV", "production")].map(|(k, v)| (k.to_string(), v.to_string()))));
    assert_eq!(g.left_out.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(), ["API", "CACHE", "DATABASE_URL", "DB_PASSWORD"]);
    assert!(!format!("{:?}", g.left_out).contains("hunter2"));
    let e = set_environment(&mut env, &p, &options(&["API_TOKEN=hunter2"]), &mut g).unwrap_err();
    assert!(!format!("{e:#}").contains("hunter2"), "{e:#}");
    // CACHE given by hand is in, and no longer said to be left out.
    let mut g = nothing();
    set_environment(&mut env, &p, &options(&["CACHE=/tmp"]), &mut g).unwrap();
    assert!(env["CACHE"] == "/tmp" && !g.left_out.iter().any(|(k, _)| k == "CACHE"));
}

#[test]
fn a_command_that_takes_a_shell_says_so() {
    let dir = std::env::temp_dir().join(format!("nami-image-command-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("package.json"), r#"{ "scripts": { "start": "node server.js" }, "dependencies": { "x": "1" } }"#).unwrap();
    let entry = |c: &str, shell: bool| command_entry(c, "the task start", shell, &dir).map_err(|e| e.to_string());
    assert_eq!(entry("node server.js", false).unwrap(), ["node", "server.js"]);
    assert!(entry("node server.js $PORT", false).unwrap_err().contains("--shell"));
    assert_eq!(entry("node server.js $PORT", true).unwrap(), ["/bin/sh", "-c", "exec node server.js $PORT"]);
    assert!(entry("npm start", false).unwrap_err().contains("--run \"node server.js\""));
    assert_eq!(entry("npm start", true).unwrap(), ["npm", "start"]);
    assert!(has_dependencies(&dir));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A program's first 64 bytes and a little more: for `machine`.
fn elf(machine: u8) -> Vec<u8> {
    let mut b = vec![0; 80];
    b[..6].copy_from_slice(b"\x7fELF\x02\x01");
    b[18] = machine;
    b
}

#[test]
fn a_program_for_another_processor_is_refused() {
    let item = |path: &str, data: Vec<u8>| Item { path: path.into(), node: Node::File(Data::Bytes(data)), mode: 0o755, owner: 0 };
    let dir = Path::new("/home/ada/shop");
    let look = |path: &str, machine: u8| look(&[item(path, elf(machine))], "aarch64-linux", dir);
    assert!(look("app/bin/shop", 183).is_ok());
    assert!(look("app/bin/shop", 62).unwrap_err().to_string().contains("bin/shop in /home/ada/shop is built for another processor"));
    assert!(look("app/node_modules/x/build/Release/x.node", 62).is_err());
    assert!(look("app/node_modules/x/prebuilds/linux-x64/x.node", 62).is_ok());
    let text = item("app/run", b"#!/nix/store/0123456789abcdfghijklmnpqrsvwxyz-bash-5.3/bin/bash".to_vec());
    assert_eq!(super::look(&[text], "x86_64-linux", dir).unwrap().references.len(), 1);
}
