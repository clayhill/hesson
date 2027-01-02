//! Runs cargo on generated code and translates its errors.
use crate::project::Project;
use crate::{bind, color, cross, fail, setup};
use hesson_syntax::{Diag, SourceFile, Span};
use hesson_typeck::hir::Program;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{exit, Command, Stdio};

macro_rules! runtime {
    ($($f:literal)*) => { &[$(($f, include_str!(concat!("../../hesson-std/", $f)))),*] };
}
const RUNTIME: &[(&str, &str)] = runtime!("Cargo.toml" "src/lib.rs" "src/array.rs" "src/convert.rs" "src/csv.rs" "src/debug.rs" "src/error.rs" "src/file.rs" "src/foreign.rs" "src/hash.rs" "src/heap.rs" "src/http.rs" "src/io.rs" "src/json.rs" "src/num.rs" "src/parallel.rs" "src/pattern.rs" "src/play.rs" "src/process.rs" "src/profile.rs" "src/re.rs" "src/replay.rs" "src/ruby.rs" "src/stack.rs" "src/string.rs" "src/thread.rs" "src/time.rs");

/// The features of the runtime that built-in libraries need
const FEATURES: &[(&str, &str)] = &[("<http>", "http"), ("<json>", "json"), ("<regexp>", "regex"), ("<ruby>", "ruby")];

/// Leave unchanged files alone, so cargo does not rebuild them.
pub fn write(p: &Path, text: &str) {
    if std::fs::read_to_string(p).is_ok_and(|t| t == text) {
        return;
    }
    if let Err(e) = std::fs::create_dir_all(p.parent().unwrap()).and_then(|_| {
        // Rename into place, so that an hsn running at the same time never reads half a file
        let tmp = p.with_extension(format!("tmp{}", std::process::id()));
        std::fs::write(&tmp, text)?;
        std::fs::rename(&tmp, p)
    }) {
        fail(format!("cannot write {}: {e}", p.display()));
    }
}

pub fn manifest(pr: &Project) -> String {
    let mut deps = pr.deps.clone();
    let mut std = toml::Table::new();
    std.insert("path".into(), pr.std.display().to_string().into());
    if !pr.libs.is_empty() {
        std.insert("features".into(), pr.libs.clone().into());
    }
    deps.insert("hesson-std".into(), std.into());
    // The code is in `main.rs` for both, and cargo would also build that as a program
    let (auto, lib) = if pr.ruby { ("autobins = false\n", "[lib]\npath = \"src/main.rs\"\ncrate-type = [\"cdylib\"]\n\n") } else { ("", "") };
    let mut t = toml::Table::new();
    t.insert("dependencies".into(), deps.into());
    format!(
        "[package]\nname = {:?}\nversion = \"0.1.0\"\nedition = \"2021\"\n{auto}\n{lib}{t}\n[workspace]\n\n\
         [profile.dev]\nopt-level = 0\ndebug = \"line-tables-only\"\noverflow-checks = true\n\n\
         [profile.dev.package.\"*\"]\nopt-level = 2\n\n\
         [profile.release]\noverflow-checks = true\ncodegen-units = 1\nlto = true\ndebug = {}\n",
        pr.name,
        if pr.strip { "false\nstrip = true" } else { "\"line-tables-only\"" }
    )
}

pub fn write_runtime(pr: &Project) {
    for (f, text) in RUNTIME {
        write(&pr.std.join(f), text);
    }
}

/// Rust files that the program requires, with the names of their modules.
fn native(p: &Program) -> Vec<(String, &SourceFile)> {
    let mut out: Vec<(String, &SourceFile)> = vec![];
    for f in p.sm.files.iter().filter(|f| f.name.ends_with(".rs")) {
        let name = Path::new(&f.name).file_stem().unwrap().to_string_lossy().to_string();
        if !name.starts_with(|c: char| c.is_ascii_lowercase()) || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') || name == "main" {
            fail(format!("{}: `{name}` cannot be the name of a Rust module", f.name));
        }
        if let Some((_, other)) = out.iter().find(|o| o.0 == name) {
            fail(format!("{} and {} would be the same Rust module", other.name, f.name));
        }
        out.push((name, f));
    }
    out
}

/// Compile the program and return the path of the binary.
pub fn build(mut pr: Project, p: &Program, release: bool) -> PathBuf {
    pr.libs = FEATURES.iter().filter(|f| p.sm.files.iter().any(|s| s.internal && s.name == f.0)).map(|f| f.1).collect();
    setup::rust();
    let mut c = Command::new("cargo");
    c.arg(if pr.ruby { "rustc" } else { "build" }).arg("--quiet").arg("--message-format=json").arg("--manifest-path").arg(pr.dir.join("Cargo.toml"));
    c.env("CARGO_TARGET_DIR", &pr.target).stderr(Stdio::piped());
    if release {
        c.arg("--release");
    }
    if pr.frames {
        c.env("RUSTFLAGS", "-Cforce-frame-pointers=yes");
    }
    let headers = pr.triple.as_ref().is_none_or(|t| cross::prepare(&mut c, t));
    if pr.ruby && pr.triple.as_ref().map_or(cfg!(target_os = "macos"), |t| t.contains("apple")) {
        // The program that loads it has the functions of Ruby
        c.args(["--lib", "--", "-C", "link-arg=-Wl,-undefined,dynamic_lookup"]);
    }
    if let (false, Some(http)) = (headers, pr.libs.iter_mut().find(|l| **l == "http")) {
        *http = "http-ring";
        eprintln!("note: without a C compiler for this system, HTTPS leaves out the key exchange that is safe from quantum computers");
    }
    let pr = &pr;
    let mut out = hesson_codegen::pieces(p);
    write_runtime(pr);
    write(&pr.dir.join("Cargo.toml"), &manifest(pr));
    let native = native(p);
    let own = native.iter().map(|(n, f)| (n.clone(), f.text.to_string()));
    let texts: Vec<&str> = out.iter().map(|o| o.rust.as_str()).collect();
    let extra: Vec<(String, String)> = bind::used(pr, &texts).into_iter().chain(own).collect();
    let src = pr.dir.join("src");
    for (name, text) in &extra {
        write(&src.join(format!("{name}.rs")), text);
        for o in &mut out {
            // At the end, so that no lines move
            o.rust.push_str(&if o.name == "main" { format!("\nmod {name};\n") } else { format!("\nuse crate::{name};\n") });
        }
    }
    for o in &out {
        write(&src.join(format!("{}.rs", o.name)), &o.rust);
    }
    pr.take_lock();
    let r = match c.output() {
        Ok(r) => r,
        Err(_) => fail("cannot run `cargo`; try `hsn setup`"),
    };
    let bin = pr.binary(release);
    if r.status.success() {
        pr.keep_lock();
        return bin;
    }
    report(pr, p, &out, &String::from_utf8_lossy(&r.stdout), &String::from_utf8_lossy(&r.stderr));
    exit(1)
}

fn report(pr: &Project, p: &Program, out: &[hesson_codegen::Piece], json: &str, stderr: &str) {
    let mut shown = 0;
    let mut own = false;
    let mut in_native = false;
    for line in json.lines() {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else { continue };
        let m = &v["message"];
        if v["reason"] != "compiler-message" || m["level"] != "error" {
            continue;
        }
        let Some(sp) = m["spans"].as_array().and_then(|s| s.iter().find(|s| s["is_primary"] == true)) else { continue };
        // An error in a Rust file of the program is one for its author to read
        let file = sp["file_name"].as_str().unwrap_or("");
        if let Some((n, f)) = native(p).iter().find(|(n, _)| file.ends_with(&format!("src/{n}.rs"))) {
            let text = m["rendered"].as_str().unwrap_or("");
            eprintln!("{}", text.replace(&format!("src/{n}.rs"), &f.name).trim_end());
            shown += 1;
            in_native = true;
            continue;
        }
        let at = sp["line_start"].as_u64().unwrap_or(0) as u32;
        let Some(piece) = out.iter().find(|o| Path::new(file).file_stem().is_some_and(|f| f == o.name.as_str())) else { continue };
        let i = piece.lines.partition_point(|l| l.0 <= at);
        let code = sp["text"][0]["text"].as_str().unwrap_or("").trim().to_string();
        if i == 0 || shown >= 5 {
            continue;
        }
        let (_, f, l) = piece.lines[i - 1];
        let file = p.sm.file(f);
        let lo: usize = file.text.split_inclusive('\n').take(l as usize - 1).map(|s| s.len()).sum();
        let text = p.sm.line_text(f, l as usize);
        let lo = lo + text.len() - text.trim_start().len();
        let msg = m["message"].as_str().unwrap_or("").to_string();
        // Rust in the program itself comes from its templates
        let ext = p.classes.iter().any(|c| c.extern_.is_some()) || !pr.deps.is_empty() || file.text.contains("extern def");
        own |= ext;
        let d = Diag::new(Span::new(f, lo, lo + text.trim().len()), format!("Rust rejected the generated code: {msg}")).help(format!("the Rust line is: {code}"));
        eprint!("{}", d.render(&p.sm, color()));
        shown += 1;
    }
    if shown == 0 {
        // Dependency resolution and linking problems have no source position
        eprint!("{stderr}");
        if stderr.contains("linker") && stderr.contains("not found") {
            if let Some(help) = setup::no_linker() {
                eprintln!("\n{help}");
            } else if cfg!(windows) {
                eprintln!("\ninstall the C++ build tools from https://visualstudio.microsoft.com/visual-cpp-build-tools/");
            }
        }
        return;
    }
    if in_native && !own {
        return;
    }
    if own {
        eprintln!("\nCheck the templates of your `extern def`s.");
    } else {
        eprintln!("\nThis is a bug in the Hesson compiler, not in your program.");
    }
    eprintln!("Generated code: {}", pr.dir.join("src").display());
}

/// Format Rust with rustfmt when it is installed.
pub fn pretty(code: &str) -> String {
    let run = || -> Option<String> {
        let mut c = Command::new("rustfmt").args(["--edition", "2021"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
        c.stdin.take()?.write_all(code.as_bytes()).ok()?;
        let o = c.wait_with_output().ok()?;
        o.status.success().then(|| String::from_utf8_lossy(&o.stdout).into_owned())
    };
    run().unwrap_or_else(|| code.to_string())
}
