//! Compiles and runs every program in `tests/run`, `tests/errors` and `examples`
//! and compares what it prints with the `.out` file next to it.
//!
//! `UPDATE=1 cargo test` rewrites the expected output; review the diff afterwards.
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap()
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
    assert_eq!(run(), ("Unhandled exception: no name (RuntimeError)\n  at src/greeter.hsn:8\n".into(), false));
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
        if path == "/slow" {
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
    // Formatting is stable, also for the core library
    assert!(output(hsn().args(["fmt", "--check"]).arg(&f)).1);
    for f in ["prelude", "spec", "http", "json", "optparse", "regexp"] {
        let (o, ok) = output(hsn().args(["fmt", "--check"]).arg(format!("crates/hesson-std/src/{f}.hsn")));
        assert!(ok, "{o}");
    }
}
