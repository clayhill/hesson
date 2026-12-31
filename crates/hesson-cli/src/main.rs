//! `hsn`, the Hesson command-line tool.
mod analyse;
mod bind;
mod pattern;
mod play;
mod project;
mod rustc;
mod stamp;

use hesson_syntax::ast::{Expr, ExprKind};
use hesson_syntax::{fmt, parser, Diag, SourceMap, Span};
use hesson_typeck::{check, hir::Program, Input};
use project::Project;
use std::collections::HashMap;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::{exit, Command};

const PRELUDE: &str = include_str!("../../hesson-std/src/prelude.hsn");
const SPEC: &str = include_str!("../../hesson-std/src/spec.hsn");
/// Libraries that come with `hsn`: `require "json"`
pub const LIBS: &[(&str, &str)] = &[
    ("json", include_str!("../../hesson-std/src/json.hsn")),
    ("http", include_str!("../../hesson-std/src/http.hsn")),
    ("optparse", include_str!("../../hesson-std/src/optparse.hsn")),
];
/// Loaded when a program has a regular expression in it, without `require`
const REGEXP: &str = include_str!("../../hesson-std/src/regexp.hsn");

const USAGE: &str = "\
Hesson, a Ruby-like language that compiles to Rust

Usage: hsn <command> [options]

  new <name>            create a project
  run [file] [args]     compile and run a file, or the current project
  build [file]          compile; -o <path> copies the program there
  check [file]          only report type errors
  test [files]          run *_spec.hsn files
  fmt [files]           fix indentation; --check only reports
  emit [file]           print the generated Rust
  play [file]           try out code in the browser; --port <n>, --no-open
  bind <crate>          show what a crate offers to Hesson
  lsp                   start the language server, for editors

Options for run, build and test:
  --release             optimise the program";

pub fn fail(msg: impl std::fmt::Display) -> ! {
    let (r, o) = if color() { ("\x1b[1;31m", "\x1b[0m") } else { ("", "") };
    eprintln!("{r}error{o}: {msg}");
    exit(1)
}

pub fn color() -> bool {
    std::io::stderr().is_terminal() && std::env::var_os("NO_COLOR").is_none()
}

fn main() {
    // Inference recurses along the call graph of the program
    let t = std::thread::Builder::new().stack_size(1 << 30).spawn(real_main).unwrap();
    if t.join().is_err() {
        eprintln!("\nThis is a bug in the Hesson compiler, not in your program.");
        exit(101);
    }
}

fn real_main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        println!("{USAGE}");
        return;
    }
    let cmd = args.remove(0);
    // Options after the file name belong to the program that is run
    let mut take = |flag: &str| {
        let end = if cmd == "run" { args.iter().position(|a| !a.starts_with('-')).unwrap_or(args.len()) } else { args.len() };
        args[..end].iter().position(|a| a == flag).map(|i| args.remove(i)).is_some()
    };
    let release = take("--release");
    let only_check = take("--check");
    let no_open = cmd == "play" && take("--no-open");
    let port = args.iter().position(|a| cmd == "play" && a == "--port").map(|i| {
        args.remove(i);
        let n = (i < args.len()).then(|| args.remove(i));
        n.and_then(|n| n.parse().ok()).unwrap_or_else(|| fail("`--port` needs a number"))
    });
    if cmd != "run" || args.first().is_some_and(|a| a.starts_with('-')) {
        if let Some(a) = args.iter().find(|a| a.starts_with('-') && *a != "-o" && !(cmd.starts_with('-'))) {
            fail(format!("unknown option `{a}`"));
        }
    }
    match cmd.as_str() {
        "new" => match args.first() {
            Some(n) => project::create(n),
            None => fail("usage: hsn new <name>"),
        },
        "run" => {
            let is_file = args.first().is_some_and(|a| a.ends_with(".hsn"));
            if !is_file && args.first().is_some_and(|a| Path::new(a).exists()) {
                fail(format!("`{}` is not a .hsn file", args[0]));
            }
            let file = is_file.then(|| args.remove(0));
            let entry = entry(file);
            let bin = compile(&entry, release);
            launch(&bin, &args)
        }
        "build" => {
            let mut out = None;
            if let Some(i) = args.iter().position(|a| a == "-o") {
                if i + 1 >= args.len() {
                    fail("`-o` needs a path");
                }
                out = Some(args.remove(i + 1));
                args.remove(i);
            }
            let entry = entry(args.pop());
            let bin = compile(&entry, release);
            match out {
                Some(o) => {
                    if let Err(e) = std::fs::copy(&bin, &o) {
                        fail(format!("cannot write {o}: {e}"));
                    }
                    println!("Built {o}");
                }
                None => println!("Built {}", bin.display()),
            }
        }
        "check" => {
            analyse(&entry(args.pop()), &[]);
            println!("No errors");
        }
        "emit" => {
            let rust = hesson_codegen::generate(&analyse(&entry(args.pop()), &[])).rust;
            let body = rust.split("pub static FILES").next().unwrap();
            print!("{}", rustc::pretty(body));
        }
        "bind" => match args.first() {
            Some(n) => bind::show(n),
            None => fail("usage: hsn bind <crate>"),
        },
        "play" => {
            let file = args.pop().map(|f| entry(Some(f)));
            play::serve(file, port, !no_open)
        }
        "lsp" => match std::env::current_exe() {
            Ok(me) => exit(hesson_lsp::serve(me)),
            Err(e) => fail(format!("cannot find the hsn program: {e}")),
        },
        "analyse" => analyse::run(),
        "test" => test(args, release),
        "fmt" => format_files(args, only_check),
        "help" | "--help" | "-h" => println!("{USAGE}"),
        "version" | "--version" | "-V" => println!("hsn {}", env!("CARGO_PKG_VERSION")),
        // `hsn file.hsn` is short for `hsn run file.hsn`
        f if f.ends_with(".hsn") => {
            let bin = compile(&entry(Some(cmd)), release);
            launch(&bin, &args)
        }
        c => fail(format!("unknown command `{c}`; run `hsn help`")),
    }
}

/// The file to compile: as given, or `src/main.hsn` of the project.
fn entry(file: Option<String>) -> PathBuf {
    if let Some(f) = file {
        if !Path::new(&f).is_file() {
            fail(format!("no such file: {f}"));
        }
        return f.into();
    }
    match project::find_root(&std::env::current_dir().unwrap()) {
        Some(r) => {
            let p = r.join("src/main.hsn");
            if !p.is_file() {
                fail(format!("{} does not exist", p.display()));
            }
            // Short paths make better messages
            p.strip_prefix(std::env::current_dir().unwrap()).map(PathBuf::from).unwrap_or(p)
        }
        None => fail("no file given and no Hesson.toml found"),
    }
}

fn launch(bin: &Path, args: &[String]) {
    match Command::new(bin).args(args).status() {
        Ok(s) => exit(s.code().unwrap_or(1)),
        Err(e) => fail(format!("cannot start {}: {e}", bin.display())),
    }
}

fn stop(d: &Diag, sm: &SourceMap) -> ! {
    analyse::stop(d, sm);
    exit(1)
}

/// A program that is being read.
#[derive(Default)]
struct Loader {
    sm: SourceMap,
    prelude: Vec<Vec<Expr>>,
    user: Vec<Vec<Expr>>,
    seen: HashMap<PathBuf, u32>,
    /// Files that are open in an editor, as they are there
    texts: HashMap<PathBuf, String>,
    /// Which file each `require` loads
    requires: Vec<(Span, u32)>,
}

impl Loader {
    fn load(&mut self, path: &Path, from: Option<Span>) {
        let bad = |sm: &SourceMap, why: String| match from {
            Some(s) => stop(&Diag::new(s, why), sm),
            None => fail(why),
        };
        let Ok(real) = path.canonicalize() else {
            bad(&self.sm, format!("cannot find {}", path.display()))
        };
        if let Some(f) = self.seen.get(&real) {
            self.requires.extend(from.map(|s| (s, *f)));
            return;
        }
        let text = match self.texts.get(&real).cloned().map_or_else(|| std::fs::read_to_string(path), Ok) {
            Ok(t) => t,
            Err(e) => bad(&self.sm, format!("cannot read {}: {e}", path.display())),
        };
        let f = self.sm.add(&path.display().to_string(), &text, false, None);
        self.seen.insert(real, f);
        self.requires.extend(from.map(|s| (s, f)));
        // Rust next to the program: `rustc::build` compiles it as a module
        if path.extension().is_some_and(|e| e == "rs") {
            return;
        }
        let ast = parser::parse_file(&self.sm, f).unwrap_or_else(|d| stop(&d, &self.sm));
        for e in &ast {
            if let ExprKind::Require(r) = &e.kind {
                self.require(path, r, e.span);
            }
        }
        self.patterns(f, &text);
        self.user.push(ast);
    }

    fn require(&mut self, path: &Path, r: &str, at: Span) {
        // `require "regex"` is a crate, `require "./regex"` a file
        if let Some((root, name)) = bind::wanted(path, r) {
            let p = bind::file(&root, &name).unwrap_or_else(|why| stop(&Diag::new(at, why), &self.sm));
            return self.load(&p, Some(at));
        }
        let mut p = path.parent().unwrap_or(Path::new("")).join(r.trim_start_matches("./"));
        if p.extension().is_none_or(|e| e != "hsn" && e != "rs") {
            p.as_mut_os_string().push(".hsn");
        }
        if !r.contains(['/', '.']) {
            if LIBS.iter().any(|l| l.0 == r) {
                return self.library(r);
            }
            if !p.exists() {
                let libs: Vec<&str> = LIBS.iter().map(|l| l.0).collect();
                let d = Diag::new(at, format!("cannot find {}", p.display()));
                let d = d.help(format!("if `{r}` is a crate, add it to [dependencies] in Hesson.toml; the libraries that come with Hesson are {}", libs.join(", ")));
                stop(&d, &self.sm);
            }
        }
        self.load(&p, Some(at))
    }

    fn library(&mut self, name: &str) {
        let file = format!("<{name}>");
        if self.seen.insert(PathBuf::from(&file), 0).is_some() {
            return;
        }
        let ast = self.internal(&file, LIBS.iter().find(|l| l.0 == name).unwrap().1);
        for e in &ast {
            if let ExprKind::Require(r) = &e.kind {
                self.library(r);
            }
        }
        self.prelude.push(ast);
    }

    /// Checks the regular expressions of a file, and loads `Regexp` if there are any.
    fn patterns(&mut self, f: u32, text: &str) {
        let Some(found) = hesson_syntax::lexer::patterns(text, f) else { return };
        for (at, source, flags) in found {
            if let Err(why) = pattern::check(&source, &flags) {
                stop(&why.at(at), &self.sm);
            }
        }
        if self.seen.insert(PathBuf::from("<regexp>"), 0).is_none() {
            let ast = self.internal("<regexp>", REGEXP);
            self.prelude.push(ast);
        }
    }

    fn internal(&mut self, name: &str, text: &str) -> Vec<Expr> {
        let f = self.sm.add(name, text, true, None);
        parser::parse_file(&self.sm, f).unwrap_or_else(|d| stop(&d, &self.sm))
    }
}

/// Reads a program and everything it requires; dependencies come first.
fn load(entry: &Path, specs: &[PathBuf], texts: HashMap<PathBuf, String>) -> Loader {
    let mut l = Loader { texts, ..Loader::default() };
    let ast = l.internal("<prelude>", PRELUDE);
    l.prelude.push(ast);
    if specs.is_empty() {
        l.load(entry, None);
    } else {
        let ast = l.internal("<spec>", SPEC);
        l.prelude.push(ast);
        for s in specs {
            l.load(s, None);
        }
        let ast = l.internal("<spec end>", "Spec.finish");
        l.user.push(ast);
    }
    l
}

fn analyse(entry: &Path, specs: &[PathBuf]) -> Program {
    let l = load(entry, specs, HashMap::new());
    match check(Input { sm: l.sm, prelude: l.prelude, user: l.user, notes: false, probe: None }) {
        Ok(p) => p,
        Err(e) => stop(&e.diag, &e.sm),
    }
}

fn compile(entry: &Path, release: bool) -> PathBuf {
    let pr = Project::of(entry);
    if let Some(bin) = stamp::fresh(&pr, release) {
        return bin;
    }
    let p = analyse(entry, &[]);
    let bin = rustc::build(Project::of(entry), &p, release);
    stamp::save(&pr, &p.sm, release);
    bin
}

fn walk(dir: &Path, want: &dyn Fn(&str) -> bool, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut items: Vec<_> = rd.flatten().map(|e| e.path()).collect();
    items.sort();
    for p in items {
        let name = p.file_name().unwrap().to_string_lossy().to_string();
        if name.starts_with('.') || name == "target" {
            continue;
        }
        if p.is_dir() {
            walk(&p, want, out);
        } else if want(&name) {
            out.push(p.strip_prefix(".").map(PathBuf::from).unwrap_or(p));
        }
    }
}

fn test(args: Vec<String>, release: bool) {
    let mut files: Vec<PathBuf> = args.into_iter().map(|a| entry(Some(a))).collect();
    if files.is_empty() {
        walk(Path::new("."), &|n| n.ends_with("_spec.hsn"), &mut files);
    }
    if files.is_empty() {
        fail("no *_spec.hsn files found");
    }
    let p = analyse(&files[0], &files);
    let mut project = Project::of(&files[0]);
    project.name.push_str("_spec");
    let bin = rustc::build(project, &p, release);
    launch(&bin, &[])
}

fn format_files(args: Vec<String>, only_check: bool) {
    let mut files: Vec<PathBuf> = args.into_iter().map(PathBuf::from).collect();
    if files.is_empty() {
        walk(Path::new("."), &|n| n.ends_with(".hsn"), &mut files);
    }
    let mut changed = 0;
    for f in &files {
        let text = std::fs::read_to_string(f).unwrap_or_else(|e| fail(format!("cannot read {}: {e}", f.display())));
        let new = fmt::format(&text).unwrap_or_else(|d| {
            let mut sm = SourceMap::default();
            sm.add(&f.display().to_string(), &text, false, None);
            stop(&d, &sm)
        });
        if new != text {
            changed += 1;
            println!("{}{}", if only_check { "needs formatting: " } else { "formatted " }, f.display());
            if !only_check {
                if let Err(e) = std::fs::write(f, new) {
                    fail(format!("cannot write {}: {e}", f.display()));
                }
            }
        }
    }
    if only_check && changed > 0 {
        exit(1);
    }
}
