//! Compiles and runs every program in `tests/run`, `tests/errors` and `examples`
//! and compares what it prints with the `.out` file next to it.
//!
//! `UPDATE=1 cargo test` rewrites the expected output; review the diff afterwards.
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

fn root() -> PathBuf {
    hesson_syntax::canonical(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")).unwrap()
}

fn hsn() -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_hsn"));
    c.current_dir(root()).env("HESSON_CACHE", root().join("target/hsn-cache")).env("NO_COLOR", "1");
    c
}

fn output(c: &mut Command) -> (String, bool) {
    let o = c.output().unwrap();
    (String::from_utf8(o.stdout).unwrap() + &String::from_utf8(o.stderr).unwrap(), o.status.success())
}

fn suite(dir: &str, succeeds: bool) {
    let mut files: Vec<PathBuf> = std::fs::read_dir(root().join(dir)).unwrap().map(|e| e.unwrap().path()).collect();
    files.retain(|p| p.extension().is_some_and(|e| e == "hsn"));
    // Programs that need `sh`, a time zone by name or `/dev/null`
    files.retain(|p| cfg!(unix) || !p.file_name().unwrap().to_string_lossy().starts_with("unix_"));
    files.sort();
    assert!(!files.is_empty());
    let next = AtomicUsize::new(0);
    let failed = Mutex::new(vec![]);
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| while let Some(f) = files.get(next.fetch_add(1, Ordering::Relaxed)) {
                let name = f.strip_prefix(root()).unwrap();
                let (got, ok) = output(hsn().arg("run").arg(name));
                let want = f.with_extension("out");
                if std::env::var_os("UPDATE").is_some() {
                    std::fs::write(&want, &got).unwrap();
                }
                let want = std::fs::read_to_string(&want).unwrap_or_default();
                if got != want || ok != succeeds {
                    failed.lock().unwrap().push(format!("{} (success: {ok})\n--- expected\n{want}--- got\n{got}", name.display()));
                }
            });
        }
    });
    let failed = failed.into_inner().unwrap();
    assert!(failed.is_empty(), "{} of {} failed:\n\n{}", failed.len(), files.len(), failed.join("\n"));
}

#[test]
fn programs() {
    suite("tests/run", true);
}

#[test]
fn examples() {
    suite("examples", true);
}

/// The samples of the reference print what the `# =>` in them says, or give the error after `# error:`.
#[test]
fn reference() {
    let tmp = root().join("target/test-reference");
    let _ = std::fs::remove_dir_all(&tmp);
    let text = std::fs::read_to_string(root().join("docs/REFERENCE.md")).unwrap();
    let samples: Vec<_> = text.split("```ruby").skip(1).map(|s| s.split("\n```").next().unwrap()).collect();
    assert!(samples.len() > 25, "{}", samples.len());
    let after = |code: &str, mark: &str| code.lines().filter_map(|l| Some(l.split_once(mark)?.1)).collect::<Vec<_>>().join(", ");
    let check = |i: usize, code: &str| {
        let dir = tmp.join(i.to_string());
        std::fs::create_dir_all(&dir).unwrap();
        let (kind, code) = code.split_once('\n').unwrap();
        std::fs::write(dir.join("main.hsn"), code).unwrap();
        if kind.trim() == "error" {
            let (out, ok) = output(hsn().current_dir(&dir).args(["check", "main.hsn"]));
            let wanted = after(code, "# error: ");
            return (ok || wanted.is_empty() || !out.contains(&wanted)).then(|| format!("{code}\n{out}"));
        }
        let (out, ok) = output(hsn().current_dir(&dir).args(["run", "main.hsn"]));
        let wanted = after(code, "# => ");
        (!ok || wanted.is_empty() || out.trim_end().replace('\n', ", ") != wanted).then(|| format!("{code}\n{out}"))
    };
    let samples = std::sync::Mutex::new(samples.into_iter().enumerate());
    let wrong = std::sync::Mutex::new(vec![]);
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| loop {
                let Some((i, code)) = samples.lock().unwrap().next() else { break };
                wrong.lock().unwrap().extend(check(i, code));
            });
        }
    });
    let wrong = wrong.into_inner().unwrap();
    assert!(wrong.is_empty(), "{}", wrong.join("\n----\n"));
}

/// Do the benchmarks still compile? `bench/run.py --check` compares them with the other languages.
#[test]
fn benchmarks() {
    for d in std::fs::read_dir(root().join("bench")).unwrap().map(|e| e.unwrap().path()).filter(|p| p.is_dir()) {
        let file = d.join(d.file_name().unwrap()).with_extension("hsn");
        let (out, ok) = output(hsn().arg("check").arg(&file));
        assert!(ok, "{}: {out}", file.display());
    }
}

/// Programs that must be rejected, or that end with an exception.
#[test]
fn errors() {
    suite("tests/errors", false);
}

#[test]
fn project() {
    let tmp = root().join("target/test-project");
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();
    assert!(output(hsn().current_dir(&tmp).args(["new", "demo"])).1);
    let demo = tmp.join("demo");
    assert_eq!(output(hsn().current_dir(&demo).arg("run")), ("Hello, Hesson!\n".into(), true));
    let (spec, ok) = output(hsn().current_dir(&demo).arg("test"));
    assert!(ok && spec.contains("1 example, 0 failures"), "{spec}");

    // Every change counts, also after a run that had nothing to do, and going back to what it was
    let greeter = std::fs::read_to_string(demo.join("src/greeter.hsn")).unwrap();
    let run = || output(hsn().current_dir(&demo).arg("run"));
    for _ in 0..2 {
        std::fs::write(demo.join("src/greeter.hsn"), greeter.replace("Hello", "Bye")).unwrap();
        assert_eq!(run(), ("Bye, Hesson!\n".into(), true));
        assert_eq!(run(), ("Bye, Hesson!\n".into(), true));
        std::fs::write(demo.join("src/greeter.hsn"), &greeter).unwrap();
        assert_eq!(run(), ("Hello, Hesson!\n".into(), true));
    }
    // Each file is a Rust module, and an exception still names the right line
    std::fs::write(demo.join("src/greeter.hsn"), greeter.replace("    \"Hello", "    raise \"no name\" if name.size > 3\n    \"Hello")).unwrap();
    assert_eq!(run(), ("Unhandled exception: no name (RuntimeError)\n  at src/greeter.hsn:8 in Greeter#greeting\n  at src/main.hsn:3\n".into(), false));
    std::fs::write(demo.join("src/greeter.hsn"), &greeter).unwrap();

    // A local crate as a dependency, with a path relative to the project
    let dep = tmp.join("shout");
    std::fs::create_dir_all(dep.join("src")).unwrap();
    std::fs::write(dep.join("Cargo.toml"), "[package]\nname = \"shout\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[workspace]\n").unwrap();
    std::fs::write(dep.join("src/lib.rs"), "pub fn shout(s: &str) -> Result<String, String> { if s.is_empty() { Err(\"empty\".into()) } else { Ok(s.to_uppercase()) } }\npub struct Horn(u8);\nimpl Horn { pub fn new(n: i64) -> Result<Horn, std::num::TryFromIntError> { u8::try_from(n).map(Horn) }\n pub fn blow(&self) -> String { \"to\".repeat(self.0 as usize) }\n pub fn mute(&self) -> Result<(), String> { Err(\"stuck\".into()) } }").unwrap();
    let toml = std::fs::read_to_string(demo.join("Hesson.toml")).unwrap();
    std::fs::write(demo.join("Hesson.toml"), toml + "shout = { path = \"../shout\" }\n").unwrap();
    std::fs::write(
        demo.join("src/main.hsn"),
        "extern def shout(text : String) : String = \"shout::shout({&text})\"\nputs shout(\"hi\")\nbegin\n  shout(\"\")\nrescue e\n  puts e.inspect\nend\n\
        extern class Horn = \"shout::Horn\"\n\
        \x20 extern def self.new(n : Int) : Horn = \"shout::Horn::new({n})\"\n\
        \x20 extern def blow : String = \"{&self}.blow()\"\n\
        \x20 extern def mute : Nil = \"{&self}.mute()\"\nend\n\
        puts Horn.new(2).blow\n\
        puts((Horn.new(999).blow rescue \"too big\"))\n\
        begin\n  Horn.new(1).mute\nrescue e\n  puts e.message\nend\n",
    ).unwrap();
    assert_eq!(output(hsn().current_dir(&demo).arg("run")), ("HI\n#<RuntimeError: empty>\ntoto\ntoo big\nstuck\n".into(), true));
}

/// Bindings generated from a crate that has a bit of everything.
#[test]
fn crates() {
    let tmp = root().join("target/test-crates");
    let _ = std::fs::remove_dir_all(&tmp);
    let krate = tmp.join("tiny-box");
    for d in [krate.join("src"), tmp.join("app/src")] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(krate.join("Cargo.toml"), "[package]\nname = \"tiny-box\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[workspace]\n").unwrap();
    std::fs::copy(root().join("tests/crate/lib.rs"), krate.join("src/lib.rs")).unwrap();
    let app = tmp.join("app");
    std::fs::write(app.join("Hesson.toml"), "[package]\nname = \"app\"\n[dependencies]\ntiny-box = { path = \"../tiny-box\" }\n").unwrap();
    for f in ["main.hsn", "native.rs"] {
        std::fs::copy(root().join("tests/crate").join(f), app.join("src").join(f)).unwrap();
    }
    let want = std::fs::read_to_string(root().join("tests/crate/main.out")).unwrap();
    let run = || {
        let (o, ok) = output(hsn().current_dir(&app).arg("run"));
        (o.replace("Reading the crate tiny-box, once...\n", ""), ok)
    };
    assert_eq!(run(), (want, true));

    let (text, ok) = output(hsn().current_dir(&app).args(["bind", "tiny_box"]));
    assert!(ok);
    let left: String = text.lines().filter_map(|l| l.strip_prefix("# Left out: ")).map(|l| format!("{l}\n")).collect();
    assert_eq!(left, std::fs::read_to_string(root().join("tests/crate/left_out.txt")).unwrap());

    // A change in a local crate shows up at once
    let lib = std::fs::read_to_string(krate.join("src/lib.rs")).unwrap();
    std::fs::write(krate.join("src/lib.rs"), lib + "\npub fn added() -> i32 { 7 }\n").unwrap();
    std::fs::write(app.join("src/main.hsn"), "require \"tiny_box\"\nputs TinyBox.added\n").unwrap();
    assert_eq!(run(), ("7\n".into(), true));
}

/// Packages from git and from a directory, and what Hesson.lock keeps.
#[test]
fn packages() {
    let tmp = root().join("target/test-packages");
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();
    let git = |dir: &str, args: &[&str]| {
        let mut c = Command::new("git");
        c.current_dir(tmp.join(dir)).args(["-c", "user.name=test", "-c", "user.email=test@example.com", "-c", "commit.gpgsign=false", "-c", "tag.gpgsign=false", "-c", "init.defaultBranch=main"]);
        let (o, ok) = output(c.args(args));
        assert!(ok, "git {args:?}: {o}");
    };
    let write = |f: &str, text: &str| std::fs::write(tmp.join(f), text).unwrap();
    let run = |dir: &str, args: &[&str]| {
        let (o, ok) = output(hsn().env("HESSON_CACHE", tmp.join("cache")).current_dir(tmp.join(dir)).args(args));
        (o.lines().filter(|l| !l.starts_with("Fetching ")).map(|l| format!("{l}\n")).collect::<String>(), ok)
    };
    let good = |dir: &str, args: &[&str]| {
        let (o, ok) = run(dir, args);
        assert!(ok, "{args:?}: {o}");
        o
    };
    let bad = |dir: &str, args: &[&str], why: &str| {
        let (o, ok) = run(dir, args);
        assert!(!ok && o.contains(why), "{args:?}: {o}");
    };
    let app = |packages: &str| write("app/Hesson.toml", &format!("[package]\nname = \"app\"\n[packages]\n{packages}\n"));

    good(".", &["new", "--lib", "colors"]);
    assert!(good("colors", &["test"]).contains("1 example, 0 failures"));
    bad("colors", &["run"], "this is a package for other projects");
    git("colors", &["init", "-q"]);
    let release = |v: &str| {
        write("colors/Hesson.toml", &format!("[package]\nname = \"colors\"\nversion = \"{v}\"\n"));
        write("colors/src/colors.hsn", &format!("module Colors\n  VERSION = \"{v}\"\nend\n"));
        git("colors", &["add", "-A"]);
        git("colors", &["commit", "-qm", v]);
        git("colors", &["tag", &format!("v{v}")]);
    };
    for v in ["1.0.0", "1.1.0", "2.0.0"] {
        release(v);
    }

    // A package that needs another one, and has more than one file
    good(".", &["new", "--lib", "tables"]);
    write("tables/Hesson.toml", "[package]\nname = \"tables\"\nversion = \"0.1.0\"\n[packages]\ncolors = { git = \"../colors\", version = \"1\" }\n");
    write("tables/src/tables.hsn", "require \"colors\"\n\nmodule Tables\n  def self.colors = \"colors #{Colors::VERSION}\"\nend\n");
    write("tables/src/wide.hsn", "module Tables\n  def self.wide = true\nend\n");

    good(".", &["new", "app"]);
    write("app/src/main.hsn", "require \"tables\"\nrequire \"tables/wide\"\nputs Tables.colors, Tables.wide\n");
    bad("app", &["run"], "hsn add --git");
    assert!(good("app", &["add", "--path", "../tables"]).contains("Added the package tables 0.1.0"));
    assert_eq!(good("app", &["run", "--locked"]), "colors 1.1.0\ntrue\n");

    // The lock file decides, until an update
    release("1.2.0");
    assert_eq!(good("app", &["run"]), "colors 1.1.0\ntrue\n");
    assert_eq!(good("app", &["update"]), "colors 1.1.0 -> 1.2.0\n");
    assert_eq!(good("app", &["run"]), "colors 1.2.0\ntrue\n");
    assert_eq!(good("app", &["update"]), "Everything is as new as Hesson.toml allows\n");

    // A change in a directory shows up at once
    write("tables/src/wide.hsn", "module Tables\n  def self.wide = false\nend\n");
    assert_eq!(good("app", &["run"]), "colors 1.2.0\nfalse\n");

    // The project can ask for a version too, if it suits everyone
    let path = "tables = { path = \"../tables\" }\n";
    app(&format!("{path}colors = {{ git = \"../colors\", version = \"=1.0.0\" }}"));
    bad("app", &["run", "--locked"], "`--locked` does not let me change it");
    assert_eq!(good("app", &["run"]), "colors 1.0.0\nfalse\n");
    app(&format!("{path}colors = {{ git = \"../colors\", version = \"2\" }}"));
    bad("app", &["run"], "no version of `colors` suits everyone. With 2.0.0:\n  this project wants ^2\n  tables 0.1.0 wants ^1");

    // Without the repository, a fresh copy of the project still works from the cache
    app(path);
    good("app", &["run"]);
    std::fs::rename(tmp.join("colors"), tmp.join("away")).unwrap();
    std::fs::remove_dir_all(tmp.join("app/.hesson")).unwrap();
    assert_eq!(good("app", &["run", "--locked"]), "colors 1.0.0\nfalse\n");
    std::fs::rename(tmp.join("away"), tmp.join("colors")).unwrap();

    for (packages, why) in [
        ("x = \"1.0\"", "say where the package `x` is"),
        ("json = { path = \"y\" }", "comes with Hesson"),
        ("x = { path = \"../colors\" }", "the package is called `colors` and not `x`"),
        ("colors = { git = \"../colors\", version = \"9\" }", "the newest releases are 2.0.0, 1.2.0, 1.1.0, 1.0.0"),
        ("colors = { git = \"../colors\", branch = \"nope\" }", "has no branch `nope`"),
        ("colors = { git = \"--upload-pack=x\" }", "the address of the package `colors` is not valid"),
        ("colors = { git = \"../colors\", branch = \"--x\" }", "is not valid"),
    ] {
        app(packages);
        bad("app", &["packages"], why);
    }
}

/// Answers with what it was asked: enough of HTTP to test the client without the internet.
fn answer(mut c: std::net::TcpStream) {
    use std::io::{BufRead, BufReader, Read, Write};
    let mut lines = BufReader::new(c.try_clone().unwrap());
    loop {
        let mut first = String::new();
        if lines.read_line(&mut first).unwrap_or(0) == 0 {
            return;
        }
        let (mut size, mut kind, mut x) = (0, String::new(), String::new());
        loop {
            let mut l = String::new();
            lines.read_line(&mut l).unwrap();
            let Some((k, v)) = l.trim().split_once(": ") else { break };
            match k.to_lowercase().as_str() {
                "content-length" => size = v.parse().unwrap(),
                "content-type" => kind = v.into(),
                "x-a" => x = v.into(),
                _ => {}
            }
        }
        let mut body = vec![0; size];
        lines.read_exact(&mut body).unwrap();
        let mut words = first.split(' ');
        let (method, path) = (words.next().unwrap(), words.next().unwrap());
        if path.starts_with("/slow") {
            std::thread::sleep(std::time::Duration::from_secs(1));
        }
        let status = match path {
            "/r" => "302 Found\r\nLocation: /x?r=1",
            "/no" => "404 Not Found",
            _ => "200 OK",
        };
        let body = String::from_utf8(body).unwrap().replace('"', "'");
        let text = format!(r#"{{"method": "{method}", "path": "{path}", "body": "{body}", "type": "{kind}", "x": "{x}"}}"#);
        let sent = if method == "HEAD" { "" } else { &text };
        if write!(c, "HTTP/1.1 {status}\r\nContent-Length: {}\r\nX-Two: 1\r\nX-Two: 2\r\n\r\n{sent}", text.len()).is_err() {
            return;
        }
    }
}

#[test]
fn http() {
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let site = format!("http://{}", server.local_addr().unwrap());
    std::thread::spawn(move || server.incoming().flatten().for_each(|c| {
        std::thread::spawn(|| answer(c));
    }));
    let (got, ok) = output(hsn().args(["run", "tests/http/main.hsn", &site]).arg(root().join("target/test-http.txt")));
    let want = root().join("tests/http/main.out");
    if std::env::var_os("UPDATE").is_some() {
        std::fs::write(&want, &got).unwrap();
    }
    assert_eq!(got, std::fs::read_to_string(want).unwrap());
    assert!(ok);
}

#[test]
fn formatting() {
    let dir = root().join("target/test-fmt");
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("a.hsn");
    std::fs::write(&f, "def f(x)\nif x\n      1\n  else\n2\nend\nend\n").unwrap();
    assert!(!output(hsn().args(["fmt", "--check"]).arg(&f)).1);
    assert!(output(hsn().arg("fmt").arg(&f)).1);
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "def f(x)\n  if x\n    1\n  else\n    2\n  end\nend\n");
    // Lines from Windows keep their ends, and strings do not get to see them
    std::fs::write(&f, "if true\r\nputs \"a\r\nb\".size\r\nend\r\n").unwrap();
    assert!(output(hsn().arg("fmt").arg(&f)).1);
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "if true\r\n  puts \"a\r\nb\".size\r\nend\r\n");
    assert_eq!(output(hsn().arg("run").arg(&f)), ("3\n".into(), true));
    // All of the layout, and formatting it again changes nothing
    let pipe = |file: &str| {
        let text = std::fs::File::open(root().join(file)).unwrap();
        output(hsn().args(["fmt", "-"]).stdin(text))
    };
    let want = std::fs::read_to_string(root().join("tests/fmt/messy.out")).unwrap();
    assert_eq!(pipe("tests/fmt/messy.hsn"), (want.clone(), true));
    assert_eq!(pipe("tests/fmt/messy.out"), (want, true));
    // Our own code has the layout
    let (o, ok) = output(hsn().current_dir(root()).args(["fmt", "--check", "crates", "apps/linkcheck", "examples", "bench"]));
    assert!(ok, "{o}");
    // A file with an error does not keep the others from being formatted
    std::fs::write(dir.join("b.hsn"), "def f(\n").unwrap();
    std::fs::write(&f, "x=1\n").unwrap();
    assert!(!output(hsn().arg("fmt").arg(dir.join("b.hsn")).arg(&f)).1);
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "x = 1\n");
}

/// Compares with a file, or writes it with `UPDATE=1`.
fn same(file: &str, got: &str) {
    let file = root().join(file);
    if std::env::var_os("UPDATE").is_some() {
        std::fs::write(&file, got).unwrap();
    }
    let want = std::fs::read_to_string(&file).unwrap_or_default();
    if want != got && got.len() < 5000 {
        println!("--- expected\n{want}--- got\n{got}");
    }
    assert!(want == got, "{} is not up to date; run `UPDATE=1 cargo test` and look at the changes", file.display());
}

/// The page on the website is the one of `hsn play`, with only the type checker.
#[test]
fn playground() {
    let read = |f: &str| std::fs::read_to_string(root().join(f)).unwrap();
    let examples: Vec<(&str, String)> = [
        ("A bank", "bank"), ("Counting words", "wordcount"), ("Game of Life", "life"), ("A calculator", "calculator"),
        ("An HTML builder", "html"), ("Units", "units"), ("A form", "form"), ("Database records", "orm"), ("A web framework", "web"),
    ].map(|(title, f)| (title, read(&format!("examples/{f}.hsn")))).into();
    let data = serde_json::json!({ "checker": true, "name": "website", "code": read("site/play.hsn"), "examples": examples });
    let page = read("crates/hesson-cli/src/play.html");
    let page = page.replace("{{title}}", "Hesson playground").replace(" nonce=\"{{nonce}}\"", "").replace("{{data}}", &data.to_string().replace('<', "\\u003c"));
    same("site/play.html", &page);
}

#[test]
fn doc() {
    let tmp = root().join("target/test-doc");
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();
    let doc = |args: &[&str]| output(hsn().current_dir(&tmp).arg("doc").args(args));
    // The page on the website
    assert!(doc(&["--library"]).1);
    same("site/library.html", &std::fs::read_to_string(tmp.join("library.html")).unwrap());
    // A program. Only the part that is not the same for every page
    let file = root().join("tests/doc/shop.hsn");
    let (out, ok) = doc(&[file.to_str().unwrap(), "-o", "out/shop.html"]);
    assert!(ok && out.ends_with("4 classes and modules, 10 methods\n"), "{out}");
    let page = std::fs::read_to_string(tmp.join("out/shop.html")).unwrap();
    same("tests/doc/shop.out", page.split("<main>").nth(1).unwrap().split("</main>").next().unwrap());
    // It replaces its own page, and no other
    assert!(doc(&[file.to_str().unwrap(), "-o", "out/shop.html"]).1);
    std::fs::write(tmp.join("mine.html"), "mine").unwrap();
    assert!(!doc(&[file.to_str().unwrap(), "-o", "mine.html"]).1);
    // In the terminal
    assert_eq!(doc(&["String#center"]), ("String#center(width : Int, with : String = \" \") : String\n".into(), true));
    assert!(doc(&["Array#each_slice"]).0.starts_with("Enumerable#each_slice(size : Int, &)\n"));
    assert!(doc(&["JSON.parse"]).0.contains("require \"json\""));
    assert!(doc(&["Date"]).0.contains("Days without a time."));
    let (out, ok) = doc(&["Array#sliec"]);
    assert!(!ok && out.contains("nothing is called `Array#sliec`"), "{out}");
}

/// `hsn test`, with examples that fail on purpose.
#[test]
fn specs() {
    let (out, ok) = output(hsn().args(["test", "tests/spec/errors_spec.hsn"]));
    assert!(!ok, "{out}");
    same("tests/spec/errors.out", &out);
}

/// Every session in tests/repl, each in a directory of its own.
#[test]
fn repl() {
    std::thread::scope(|s| {
        for name in ["values", "world", "classes"] {
            s.spawn(move || {
                let dir = root().join("target/test-repl").join(name);
                let _ = std::fs::remove_dir_all(&dir);
                std::fs::create_dir_all(&dir).unwrap();
                let lines = std::fs::File::open(root().join(format!("tests/repl/{name}.txt"))).unwrap();
                // In the order in which it is written
                let out = std::fs::File::create(dir.join("../").join(format!("{name}.out"))).unwrap();
                hsn().current_dir(&dir).arg("repl").stdin(lines).stderr(out.try_clone().unwrap()).stdout(out).status().unwrap();
                same(&format!("tests/repl/{name}.out"), &std::fs::read_to_string(dir.join("../").join(format!("{name}.out"))).unwrap());
            });
        }
    });
}

/// The samples of the tutorial print what it says under them, and its project works.
#[test]
fn tutorial() {
    let tmp = root().join("target/test-tutorial");
    let _ = std::fs::remove_dir_all(&tmp);
    let text = std::fs::read_to_string(root().join("docs/TUTORIAL.md")).unwrap();
    // Every block with its first line, and whether only empty lines are above it
    let mut blocks: Vec<(String, String, bool)> = vec![];
    let (mut inside, mut right_after) = (false, false);
    for line in text.lines() {
        match line.strip_prefix("```") {
            Some(_) if inside => (inside, right_after) = (false, true),
            Some(kind) => {
                blocks.push((kind.into(), String::new(), right_after));
                inside = true;
            }
            None if inside => blocks.last_mut().unwrap().1 += &format!("{line}\n"),
            None => right_after &= line.is_empty(),
        }
    }
    let project = tmp.join("spend");
    for (kind, code, _) in &blocks {
        if let Some((_, name)) = kind.split_once(" file=") {
            std::fs::create_dir_all(project.join(name).parent().unwrap()).unwrap();
            std::fs::write(project.join(name), code).unwrap();
        }
    }
    std::fs::write(project.join("Hesson.toml"), "[package]\nname = \"spend\"\n").unwrap();
    let samples: Vec<_> = blocks.windows(2).filter(|w| w[1].0 == "text" && w[1].2).collect();
    assert!(samples.len() > 8, "{}", samples.len());
    std::thread::scope(|s| {
        for (i, w) in samples.iter().enumerate() {
            let (tmp, project) = (&tmp, &project);
            s.spawn(move || {
                let got = if w[0].0 == "ruby" {
                    let dir = tmp.join(i.to_string());
                    std::fs::create_dir_all(&dir).unwrap();
                    std::fs::write(dir.join("main.hsn"), &w[0].1).unwrap();
                    output(hsn().current_dir(&dir).args(["run", "main.hsn"])).0
                } else {
                    output(hsn().current_dir(project).args(w[0].1.split_whitespace().skip(1))).0
                };
                assert_eq!(got.trim(), w[1].1.trim(), "sample {i}:\n{}", w[0].1);
            });
        }
    });
    let (out, ok) = output(hsn().current_dir(&project).arg("test"));
    assert!(ok, "{out}");
}

/// Converts every Ruby program in `tests/convert`. What `hsn convert` says about it is in the
/// `.out` file, and a program without remarks has to print the same as it does in Ruby.
#[test]
fn convert() {
    let tmp = root().join("target/test-convert");
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();
    let ruby = Command::new("ruby").arg("-v").output().is_ok_and(|o| o.status.success());
    let mut files: Vec<PathBuf> = std::fs::read_dir(root().join("tests/convert")).unwrap().map(|e| e.unwrap().path()).collect();
    files.retain(|p| p.extension().is_some_and(|e| e == "rb"));
    assert!(!files.is_empty());
    std::thread::scope(|s| {
        for f in &files {
            let tmp = &tmp;
            s.spawn(move || {
                let name = f.file_stem().unwrap().to_str().unwrap();
                let hesson = format!("{name}.hsn");
                let (mut got, ok) = output(hsn().current_dir(tmp).arg("convert").arg(f).args(["-o", &hesson]));
                assert!(ok, "{got}");
                got = got.replace("lib\\helper", "lib/helper");
                if !got.contains("your attention") {
                    let (printed, ok) = output(hsn().current_dir(tmp).args(["run", &hesson]));
                    assert!(ok, "{name}: {printed}");
                    if ruby {
                        assert_eq!(output(Command::new("ruby").arg(f)).0.replace("\r\n", "\n"), printed, "{name} in Ruby and in Hesson");
                    }
                    got += "\nWhat it prints:\n";
                    got += &printed;
                }
                let want = f.with_extension("out");
                if std::env::var_os("UPDATE").is_some() {
                    std::fs::write(&want, &got).unwrap();
                }
                assert_eq!(std::fs::read_to_string(&want).unwrap_or_default(), got, "{name}");
            });
        }
    });
    // It never writes over a file
    let (out, ok) = output(hsn().current_dir(&tmp).arg("convert").arg(root().join("tests/convert/bank.rb")).args(["-o", "bank.hsn"]));
    assert!(!ok && out.contains("exists already"), "{out}");
}

/// Two extensions in one Ruby program, and a gem.
#[test]
#[cfg(unix)]
fn ruby() {
    if !Command::new("ruby").arg("-v").output().is_ok_and(|o| o.status.success()) {
        assert!(std::env::var_os("CI").is_none(), "CI has to test with Ruby");
        return eprintln!("skipped, because there is no Ruby here");
    }
    let tmp = root().join("target/test-ruby");
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();
    for f in ["fast", "more"] {
        let file = root().join(format!("tests/ruby/{f}.hsn"));
        let (out, ok) = output(hsn().current_dir(&tmp).args(["build", "--ruby"]).arg(file));
        assert!(ok, "{out}");
        if f == "fast" {
            assert!(out.ends_with("Left out:\n  Fast.helper: `x` has no type\n  Fast.untyped: `x` has no type\n"), "{out}");
        } else {
            assert!(out.ends_with("Left out:\n  More.made: the result is a Thread, which Ruby cannot use\n"), "{out}");
        }
    }
    let o = Command::new("ruby").current_dir(&tmp).arg(root().join("tests/ruby/main.rb")).output().unwrap();
    let out = String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr);
    assert!(out.ends_with(" checks\n") && out.lines().count() == 1 && o.status.code() == Some(3), "{out}{}", o.status);

    std::fs::create_dir_all(tmp.join("words/src")).unwrap();
    let words = tmp.join("words");
    std::fs::write(words.join("Hesson.toml"), "[package]\nname = \"word-tools\"\nversion = \"1.2.0\"\ndescription = \"Counts words, it's fast\"\n").unwrap();
    std::fs::write(words.join("src/main.hsn"), "def count(text : String) = text.split.tally\n").unwrap();
    let (out, ok) = output(hsn().current_dir(&words).arg("gem"));
    assert!(ok && out.starts_with("Built word-tools-1.2.0-") && out.ends_with("Ruby can call WordTools.count\n"), "{out}");
    let gem = out.lines().next().unwrap().trim_start_matches("Built ");
    let home = tmp.join("gems");
    let (out, ok) = output(Command::new("gem").current_dir(&words).env("GEM_HOME", &home).args(["install", "--local", "--no-document", gem]));
    assert!(ok, "{out}");
    let code = "require 'word-tools'; print WordTools.count('a b a').to_a.flatten.join(' ')";
    assert_eq!(output(Command::new("ruby").current_dir(&tmp).env("GEM_HOME", &home).args(["-e", code])), ("a 2 b 1".into(), true));
}
