//! `hsn`, the Hesson command-line tool.
mod analyse;
mod bind;
mod convert;
mod cross;
mod debug;
mod doc;
mod gem;
mod libs;
mod packages;
mod pattern;
mod play;
mod profile;
mod project;
mod repl;
mod report;
mod ruby_lexer;
mod rustc;
mod setup;
mod stamp;

use hesson_syntax::ast::{Expr, ExprKind};
use hesson_syntax::{canonical, fmt, parser, Diag, SourceMap, Span};
use hesson_typeck::{check, hir::Program, Input};
pub use libs::{LIBS, PRELUDE, REGEXP, SPEC};
use project::Project;
use std::collections::HashMap;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::{exit, Command};

const USAGE: &str = "\
Hesson, a Ruby-like language that compiles to Rust

Usage: hsn <command> [options]

  new <name>            create a project; --lib for a package that others can use
  run [file] [args]     compile and run a file, or the current project
  build [file]          compile; -o <path> copies the program there,
                        --target <system> builds for another one: linux, linux-arm,
                        windows, mac or mac-intel; --strip makes a smaller file
                        without line numbers; --ruby builds an extension that
                        Ruby can load
  gem [file]            the same extension, packed as a gem
  debug [file] [args]   run it step by step; --dap is for editors
  profile [file] [args] run it, and show which methods and lines take the time;
                        -o <file.html> makes a flame graph
  check [file]          only report type errors
  test [files]          run *_spec.hsn files
  fmt [files]           format files or directories; --check only reports
  emit [file]           print the generated Rust
  convert <file.rb>     rewrite a Ruby file to Hesson, and list what it cannot do
  doc                   make a page about the project, doc/index.html
  doc <name>            explain a class or method, such as String#center
  play [file]           try out code in the browser; --port <n>, --no-open
  repl [file]           try out code in the terminal, line by line
  add <crate>           use a crate from crates.io; --features <a,b>
  add --git <address>   use Hesson code from git; --version, --branch, --tag, --rev
  add --path <dir>      use Hesson code from another directory
  remove <name>         stop using a crate or package
  update [name]         take newer versions, and write them in Hesson.lock
  packages              list what this project uses
  bind <crate>          show what a crate offers to Hesson
  lsp                   start the language server, for editors
  setup                 check that Rust is there, or install it

Options for run, build and test:
  --release             optimise the program
  --locked              fail if Hesson.lock has to change, for CI";

pub fn fail(msg: impl std::fmt::Display) -> ! {
    let (r, o) = if color() { ("\x1b[1;31m", "\x1b[0m") } else { ("", "") };
    eprintln!("{r}error{o}: {msg}");
    exit(1)
}

pub fn color() -> bool {
    std::io::stderr().is_terminal() && std::env::var_os("NO_COLOR").is_none()
}

fn main() {
    // `hsn bind regex | head` closes the pipe before everything is written
    let usual = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |p| {
        if p.payload().downcast_ref::<String>().is_some_and(|s| s.starts_with("failed printing to stdout")) {
            exit(0);
        }
        usual(p)
    }));
    // Inference recurses along the call graph of the program
    let t = std::thread::Builder::new().stack_size(1 << 30).spawn(real_main).unwrap();
    if t.join().is_err() {
        eprintln!("\nThis is a bug in the Hesson compiler, not in your program.");
        exit(101);
    }
}

/// Takes an option and its value out of the arguments.
fn option(args: &mut Vec<String>, name: &str) -> Option<String> {
    let i = args.iter().position(|a| a == name)?;
    args.remove(i);
    if i >= args.len() {
        fail(format!("`{name}` needs a value"));
    }
    Some(args.remove(i))
}

fn real_main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    // A C compiler runs this program as its `ar`
    if std::env::var_os("HESSON_AR").is_some() {
        exit(cross::ar(&args));
    }
    if args.is_empty() {
        println!("{USAGE}");
        return;
    }
    let cmd = args.remove(0);
    // Options after the file name belong to the program that is run
    let mut take = |flag: &str| {
        let runs = matches!(cmd.as_str(), "run" | "debug" | "profile");
        let end = if runs { args.iter().position(|a| !a.starts_with('-')).unwrap_or(args.len()) } else { args.len() };
        args[..end].iter().position(|a| a == flag).map(|i| args.remove(i)).is_some()
    };
    let release = take("--release");
    let only_check = take("--check");
    let as_lib = cmd == "new" && take("--lib");
    if cmd != "fmt" && cmd != "play" && take("--locked") {
        packages::LOCKED.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    if cmd == "debug" && take("--dap") {
        debug::serve();
    }
    let no_open = cmd == "play" && take("--no-open");
    let of_library = cmd == "doc" && take("--library");
    let ruby = cmd == "build" && take("--ruby");
    let strip = cmd == "build" && take("--strip");
    let target = args.iter().position(|a| matches!(cmd.as_str(), "build" | "gem") && (a == "--target" || a.starts_with("--target="))).map(|i| {
        let a = args.remove(i);
        let name = a.strip_prefix("--target=").map(String::from).or_else(|| (i < args.len()).then(|| args.remove(i)));
        cross::triple(&name.unwrap_or_else(|| fail("`--target` needs a system, such as linux")))
    });
    let port = args.iter().position(|a| cmd == "play" && a == "--port").map(|i| {
        args.remove(i);
        let n = (i < args.len()).then(|| args.remove(i));
        n.and_then(|n| n.parse().ok()).unwrap_or_else(|| fail("`--port` needs a number"))
    });
    if cmd == "add" {
        let mut get = |n: &str| option(&mut args, n);
        let (git, path, version, features) = (get("--git"), get("--path"), get("--version"), get("--features"));
        let pick = ["branch", "tag", "rev"].into_iter().find_map(|k| Some((k.to_string(), get(&format!("--{k}"))?)));
        if let Some(a) = args.iter().find(|a| a.starts_with('-')) {
            fail(format!("unknown option `{a}`"));
        }
        let (name, at) = match args.pop().map(|n| n.split_once('@').map_or((n.clone(), None), |(n, v)| (n.into(), Some(v.to_string())))) {
            Some((n, v)) => (Some(n), v),
            None => (None, None),
        };
        return packages::add(packages::Add { name, git, path, version: version.or(at), pick, features });
    }
    if !matches!(cmd.as_str(), "run" | "debug" | "profile") || args.first().is_some_and(|a| a.starts_with('-')) {
        if let Some(a) = args.iter().find(|a| a.starts_with('-') && *a != "-o" && !(cmd == "fmt" && *a == "-") && !(cmd == "repl" && *a == repl::STEP) && !(cmd.starts_with('-'))) {
            fail(format!("unknown option `{a}`"));
        }
    }
    match cmd.as_str() {
        "new" => match args.first() {
            Some(n) => project::create(n, as_lib),
            None => fail("usage: hsn new <name>"),
        },
        "run" | "debug" | "profile" => {
            let out = match args.first().map(|a| a.as_str()) {
                Some("-o") if cmd == "profile" => option(&mut args, "-o"),
                _ => None,
            };
            let is_file = args.first().is_some_and(|a| a.ends_with(".hsn"));
            // In a project it is an argument of the program
            let project = project::find_root(&std::env::current_dir().unwrap()).is_some();
            if !is_file && !project && args.first().is_some_and(|a| Path::new(a).exists()) {
                fail(format!("`{}` is not a .hsn file", args[0]));
            }
            let file = is_file.then(|| args.remove(0));
            let own = file.is_none();
            let entry = entry(file);
            if own && !entry.ends_with("src/main.hsn") {
                fail("this is a package for other projects, without a src/main.hsn to run; `hsn test` runs its specs");
            }
            if cmd == "debug" {
                debug::run(&entry, &args);
            }
            if cmd == "profile" {
                profile::run(&entry, &args, out);
            }
            let bin = compile(Project::of(&entry), &entry, release, false);
            launch(&bin, &args)
        }
        "build" => {
            let out = option(&mut args, "-o");
            let entry = entry(args.pop());
            if ruby {
                let (bin, offer) = gem::build(&entry, release, target.clone());
                let to = out.unwrap_or_else(|| format!("{}.{}", offer.name, gem::suffix(target.as_deref())));
                gem::place(&bin, Path::new(&to));
                println!("Built {to}");
                return offer.show();
            }
            if strip && !release {
                fail("`--strip` goes with `--release`");
            }
            let bin = compile(Project { triple: target, ..Project::of(&entry) }, &entry, release, strip);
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
        "convert" => {
            let out = option(&mut args, "-o");
            match args.first() {
                Some(f) => convert::run(f, out),
                None => fail("usage: hsn convert <file.rb>"),
            }
        }
        "doc" => {
            let out = option(&mut args, "-o");
            doc::run(args.pop(), out, of_library)
        }
        "gem" => gem::pack(&entry(args.pop()), target),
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
        "remove" => match args.first() {
            Some(n) => packages::remove(n),
            None => fail("usage: hsn remove <name>"),
        },
        "update" => packages::update(args.first().map(|a| a.as_str())),
        "packages" => packages::list(),
        "play" => {
            let file = args.pop().map(|f| entry(Some(f)));
            play::serve(file, port, !no_open)
        }
        "repl" if args.first().is_some_and(|a| a == repl::STEP) => repl::step(),
        "repl" => repl::run(args.pop().map(|f| entry(Some(f)))),
        "lsp" => match std::env::current_exe() {
            Ok(me) => exit(hesson_lsp::serve(me)),
            Err(e) => fail(format!("cannot find the hsn program: {e}")),
        },
        "analyse" => analyse::run(),
        "setup" => setup::run(),
        "test" => test(args, release),
        "fmt" => format_files(args, only_check),
        "help" | "--help" | "-h" => println!("{USAGE}"),
        "version" | "--version" | "-V" => println!("hsn {}", env!("CARGO_PKG_VERSION")),
        // `hsn file.hsn` is short for `hsn run file.hsn`
        f if f.ends_with(".hsn") => {
            let bin = {
                let entry = entry(Some(cmd));
                compile(Project::of(&entry), &entry, release, false)
            };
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
            let p = project::main_file(&r).unwrap_or_else(|| fail(format!("{} does not exist", r.join("src/main.hsn").display())));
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
    /// The project that is being built, which may have packages with projects of their own
    root: Option<PathBuf>,
    /// Which file each `require` loads
    requires: Vec<(Span, u32)>,
}

impl Loader {
    fn load(&mut self, path: &Path, from: Option<Span>) {
        let bad = |sm: &SourceMap, why: String| match from {
            Some(s) => stop(&Diag::new(s, why), sm),
            None => fail(why),
        };
        let Ok(real) = canonical(path) else {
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
        if from.is_none() && self.root.is_none() {
            self.root = real.parent().and_then(project::find_root);
        }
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
        // `require "regex"` is a package or a crate, `require "./regex"` a file
        if let Some(p) = packages::wanted(self.root.as_deref(), path, r) {
            let p = p.unwrap_or_else(|why| stop(&Diag::new(at, why), &self.sm));
            return self.load(&p, Some(at));
        }
        if let Some((root, name)) = bind::wanted(self.root.as_deref(), path, r) {
            let p = bind::file(&root, &name).unwrap_or_else(|why| stop(&Diag::new(at, why), &self.sm));
            return self.load(&p, Some(at));
        }
        let mut p = path.parent().unwrap_or(Path::new("")).join(r.trim_start_matches("./"));
        if p.extension().is_none_or(|e| e != "hsn" && e != "rs") {
            p.as_mut_os_string().push(".hsn");
        }
        if !r.contains(['/', '.']) {
            if r != "ruby" && LIBS.iter().any(|l| l.0 == r) {
                return self.library(r);
            }
            if !p.exists() {
                let libs: Vec<&str> = LIBS.iter().map(|l| l.0).filter(|l| *l != "ruby").collect();
                let d = Diag::new(at, format!("cannot find {}", p.display()));
                let d = d.help(format!("if `{r}` is a crate, add it with `hsn add {r}`, and a package with `hsn add --git <address>`; the libraries that come with Hesson are {}", libs.join(", ")));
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

fn compile(pr: Project, entry: &Path, release: bool, strip: bool) -> PathBuf {
    let pr = if strip { pr.stripped() } else { pr };
    if let Some(bin) = stamp::fresh(&pr, release) {
        return bin;
    }
    let p = analyse(entry, &[]);
    let bin = rustc::build(pr.clone(), &p, release);
    stamp::save(&pr, &p.sm, release);
    bin
}

fn walk(dir: &Path, want: &dyn Fn(&str) -> bool, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut items: Vec<_> = rd.flatten().map(|e| e.path()).collect();
    items.sort();
    for p in items {
        let name = p.file_name().unwrap().to_string_lossy().to_string();
        // A package in this directory has files of its own
        if name.starts_with('.') || name == "target" || p.join("Hesson.toml").is_file() {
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
    let mut files = vec![];
    for a in if args.is_empty() { vec![".".into()] } else { args } {
        let p = PathBuf::from(a);
        if p.is_dir() {
            walk(&p, &|n| n.ends_with(".hsn"), &mut files);
        } else {
            files.push(p);
        }
    }
    // `hsn fmt -` is for editors: from standard input to standard output
    let piped = files == [PathBuf::from("-")];
    let (mut changed, mut failed) = (0, false);
    for f in &files {
        let text = if piped { std::io::read_to_string(std::io::stdin()) } else { std::fs::read_to_string(f) };
        let text = text.unwrap_or_else(|e| fail(format!("cannot read {}: {e}", f.display())));
        let new = match fmt::format(&text) {
            Ok(new) => new,
            // The other files can still be formatted
            Err(d) => {
                let mut sm = SourceMap::default();
                sm.add(&if piped { "standard input".into() } else { f.display().to_string() }, &text, false, None);
                analyse::stop(&d, &sm);
                failed = true;
                continue;
            }
        };
        if piped && !only_check {
            print!("{new}");
            continue;
        }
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
    if failed || only_check && changed > 0 {
        exit(1);
    }
}
