//! `hsn repl`: a console.
//!
//! A new line can change the type of everything before it, so each line makes a new program of
//! all lines so far. The runtime keeps a journal of what the earlier ones did outside of the
//! program (see `replay.rs`), so that they only seem to run once.
use crate::project::{cache, find_root, Project};
use crate::{fail, rustc, stop, Loader, PRELUDE};
use hesson_syntax::ast::{Expr, ExprKind as K};
use hesson_syntax::{parser, Diag, SourceMap};
use hesson_typeck::hir::{Program, Ty};
use hesson_typeck::notes::Kind;
use hesson_typeck::{check, Input, Probe, Watch};
use rustyline::completion::{Completer, Pair};
use rustyline::error::ReadlineError;
use rustyline::history::DefaultHistory;
use rustyline::validate::{ValidationContext, ValidationResult, Validator};
use rustyline::{CompletionType, Config, Context, Editor};
use rustyline::{Helper, Highlighter, Hinter};
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashSet};
use std::fs::File;
use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// `hsn repl --step` compiles one line. It is a process of its own, so that a mistake ends only that.
pub const STEP: &str = "--step";
const AROUND: &str = include_str!("../../hesson-std/src/repl.hsn");

const HELP: &str = "\
Type any Hesson code to see its value and type. A line that is not finished goes on with the
next one; an empty line ends it anyway. Tab completes a name.

  doc String#center   explain a class or method
  help                show this text
  exit                leave (or Ctrl-D)

A line that fails is forgotten. If you define a method again, the earlier lines use the new
one too, so a variable that was made with the old one changes along.";

fn load(lines: &[String]) -> (Loader, Vec<Expr>, Vec<String>) {
    let mut l = Loader { root: find_root(&std::env::current_dir().unwrap()), ..Loader::default() };
    for (name, text) in [("<prelude>", PRELUDE), ("<repl>", AROUND)] {
        let ast = l.internal(name, text);
        l.prelude.push(ast);
    }
    let (mut locals, mut last) = (vec![], vec![]);
    for (i, text) in lines.iter().enumerate() {
        let name = format!("({})", i + 1);
        let f = l.sm.add(&name, text, false, None);
        let ast = parser::parse_next(&l.sm, f, &mut locals).unwrap_or_else(|d| stop(&d, &l.sm));
        for e in &ast {
            if let K::Require(r) = &e.kind {
                l.require(Path::new(&name), r, e.span);
            }
        }
        l.patterns(f, text);
        if i + 1 == lines.len() {
            let now = l.internal("<now>", "__repl_now");
            l.user.push(now);
            last = ast.clone();
        }
        l.user.push(ast);
    }
    let done = l.internal("<done>", "__repl_done");
    l.user.push(done);
    (l, last, locals)
}

/// Compiles the lines that it reads as JSON, and answers with what there is to know about it.
pub fn step() {
    let r: Value = serde_json::from_reader(std::io::stdin().lock()).unwrap_or_default();
    let lines: Vec<String> = r["lines"].as_array().into_iter().flatten().filter_map(|l| Some(l.as_str()?.to_string())).collect();
    let name = r["name"].as_str().unwrap_or("repl");
    let input = |sure: Option<bool>| {
        let (l, last, locals) = load(&lines);
        let file = last.first().map(|e| e.span.file);
        let probe = sure.and_then(|sure| Some(Probe { what: Watch::Values(file?), sure }));
        (Input { sm: l.sm, prelude: l.prelude, user: l.user, notes: true, probe }, last, locals)
    };
    // Showing the value must never be the reason that a line does not compile
    let usual = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| ()));
    let found = [Some(false), Some(true)].into_iter().find_map(|sure| {
        std::panic::catch_unwind(|| {
            let (i, last, locals) = input(sure);
            Some((check(i).ok()?, last, locals))
        }).ok().flatten()
    });
    std::panic::set_hook(usual);
    let (p, last, locals) = found.unwrap_or_else(|| {
        let (i, last, locals) = input(None);
        match check(i) {
            Ok(p) => (p, last, locals),
            Err(e) => stop(&e.diag, &e.sm),
        }
    });
    let project = match find_root(&std::env::current_dir().unwrap()) {
        Some(root) => Project::in_root(&root, name),
        None => Project { name: name.into(), dir: cache().join("scripts").join(name), target: cache().join("target"), std: cache().join("hesson-std"), deps: toml::Table::new(), libs: vec![], triple: None, strip: false, frames: false, ruby: false, root: None },
    };
    // The places whose values to show, with their types
    let places: Vec<&Expr> = match last.last() {
        Some(Expr { kind: K::MultiAssign(ts, _), .. }) => ts.iter().collect(),
        e => e.into_iter().collect(),
    };
    let shown: Vec<Value> = places.iter().map(|e| {
        let ty = p.notes.iter().find(|n| n.kind == Kind::Statement && n.span == e.span).and_then(|n| n.texts.first());
        json!({ "at": e.span.lo, "type": ty })
    }).collect();
    let keep = !last.iter().all(|e| Pure::new(&p).expr(e));
    let words = words(&p, &locals);
    let bin = rustc::build(project, &p, false);
    println!("{}", json!({ "program": bin, "shown": shown, "keep": keep, "locals": locals, "words": words }));
}

/// Finds lines that change nothing, which do not have to run again: `fib(40)`.
struct Pure<'a> {
    p: &'a Program,
    /// Methods of the program that were looked at, or are being looked at
    seen: HashSet<String>,
}

/// Methods that leave their object as it is. Their blocks are looked at separately.
const HARMLESS: &[&str] = &[
    "+", "-", "*", "/", "%", "**", "==", "!=", "<", ">", "<=", ">=", "<=>", "[]", "[]?", "&", "|", "^", "~", "-@", "=~", "puts", "p", "print", "pp",
    "size", "length", "count", "sum", "min", "max", "map", "select", "filter", "reject", "find", "reduce", "inject", "each", "times", "upto", "downto",
    "step", "sort", "sort_by", "reverse", "uniq", "first", "last", "join", "split", "chars", "lines", "bytes", "upcase", "downcase", "capitalize", "strip",
    "to_s", "to_i", "to_f", "to_a", "to_h", "inspect", "class", "zip", "each_with_index", "each_slice", "each_cons", "group_by", "partition", "tally",
    "any?", "all?", "none?", "empty?", "include?", "nil?", "even?", "odd?", "zero?", "abs", "round", "floor", "ceil", "keys", "values", "flat_map",
    "start_with?", "end_with?", "center", "ljust", "rjust", "gsub", "sub", "scan", "match", "match?", "take", "drop", "compact", "flatten", "dup",
];

impl<'a> Pure<'a> {
    fn new(p: &'a Program) -> Self {
        Pure { p, seen: HashSet::new() }
    }
    fn written(&self, s: hesson_syntax::Span) -> bool {
        !self.p.sm.file(self.p.sm.origin(s).file).internal
    }
    fn name(&mut self, n: &str) -> bool {
        // A method of the program may do anything, whatever it is called
        if self.p.classes.iter().any(|c| c.defs.iter().chain(&c.sdefs).any(|d| d.name == n && self.written(d.span))) {
            return false;
        }
        let defs = self.p.funcs.get(n).cloned().unwrap_or_default();
        if !defs.iter().any(|d| self.written(d.span)) {
            return HARMLESS.contains(&n);
        }
        // Variables inside the method are its own
        !self.seen.insert(n.into()) || defs.iter().all(|d| d.extern_.is_none() && d.params.iter().all(|p| p.default.as_ref().is_none_or(|e| self.inside(e))) && d.body.iter().all(|e| self.inside(e)))
    }
    fn inside(&mut self, e: &Expr) -> bool {
        match &e.kind {
            K::Assign(t, v) | K::OpAssign(t, _, v) => matches!(t.kind, K::Ident(_)) && self.inside(v),
            K::Return(v) | K::Break(v) | K::Next(v) => v.as_ref().is_none_or(|v| self.inside(v)),
            K::While { .. } => self.parts(e, true),
            _ => self.look(e, true),
        }
    }
    fn expr(&mut self, e: &Expr) -> bool {
        self.look(e, false)
    }
    fn look(&mut self, e: &Expr, inside: bool) -> bool {
        let fine = match &e.kind {
            K::Nil | K::Bool(_) | K::Int(_) | K::Float(_) | K::Str(_) | K::Interp(_) | K::Sym(_) | K::Array(..) | K::Hash(..) | K::Tuple(_) | K::Range(..) => true,
            K::And(..) | K::Or(..) | K::Not(_) | K::If(..) | K::Case(..) | K::Block(_) | K::IsA(..) | K::As(..) | K::Splat(_) | K::Const(_) => true,
            // A variable, or a call without arguments
            K::Ident(n) => inside || !self.p.funcs.contains_key(n) || self.name(n),
            K::Call(c) => self.name(&c.name),
            _ => false,
        };
        // Inside a method a name may be one of its variables and a call as well
        let fine = fine && match &e.kind {
            K::Ident(n) if inside && self.p.funcs.contains_key(n) => self.name(n),
            _ => true,
        };
        fine && self.parts(e, inside)
    }
    fn parts(&mut self, e: &Expr, inside: bool) -> bool {
        let mut all = true;
        e.children(&mut |c| all = all && if inside { self.inside(c) } else { self.expr(c) });
        all
    }
}

/// What Tab can complete: names, and the methods of each variable and class (`name.`).
fn words(p: &Program, locals: &[String]) -> Value {
    let plain = |n: &str| !n.starts_with("__") && n.starts_with(|c: char| c.is_alphabetic() || c == '_') && !n.ends_with('=') && n != "initialize";
    let mut names: BTreeSet<&str> = p.funcs.keys().map(|k| k.as_str()).chain(p.classes.iter().map(|c| c.name.as_str())).chain(p.globals.iter().map(|g| g.name.as_str())).filter(|n| plain(n)).collect();
    names.extend(["def", "class", "module", "if", "unless", "while", "case", "when", "then", "begin", "rescue", "end", "do", "require", "return", "true", "false", "nil", "raise", "loop"]);
    let mut every = BTreeSet::new();
    let mut of = serde_json::Map::new();
    let methods = |c: usize, own: bool| {
        let (mut out, mut todo) = (BTreeSet::new(), vec![c]);
        while let Some(c) = todo.pop() {
            let k = &p.classes[c];
            out.extend(if own { &k.sdefs } else { &k.defs }.iter().map(|d| d.name.as_str()).filter(|n| plain(n)));
            todo.extend(k.parent);
            if !own {
                todo.extend(k.includes.iter().map(|i| i.0));
            }
        }
        out
    };
    for (i, c) in p.classes.iter().enumerate().filter(|(_, c)| !c.name.starts_with("__")) {
        every.extend(methods(i, false));
        let mut own = methods(i, true);
        if !c.module && !c.abstract_ {
            own.insert("new");
        }
        of.insert(c.name.clone(), json!(own));
    }
    for l in p.insts[p.main].body.iter().flat_map(|b| &b.locals) {
        if let (true, &(Ty::Con(c, _) | Ty::Exact(c, _))) = (locals.contains(&l.name), &l.ty) {
            of.insert(l.name.clone(), json!(methods(c, false)));
        }
    }
    names.extend(locals.iter().map(|l| l.as_str()));
    json!({ "names": names, "of": of, "methods": every })
}

/// Is there more to come? Then the next line belongs to this one.
fn unfinished(text: &str, locals: &[String]) -> bool {
    // An empty line ends it, for when this guess is wrong
    if text.ends_with("\n\n") || text.trim().is_empty() {
        return false;
    }
    let mut sm = SourceMap::default();
    let f = sm.add("", text, false, None);
    match parser::parse_next(&sm, f, &mut locals.to_vec()) {
        Ok(_) => false,
        Err(Diag { msg, span, .. }) => msg.contains("is never closed") || span.lo as usize >= text.trim_end().len(),
    }
}

/// What the editor needs to know.
#[derive(Helper, Highlighter, Hinter, Default)]
struct Help {
    locals: Vec<String>,
    words: Value,
}

impl Validator for Help {
    fn validate(&self, c: &mut ValidationContext) -> rustyline::Result<ValidationResult> {
        let text = c.input();
        let more = command(text).is_none() && unfinished(text, &self.locals);
        Ok(if more { ValidationResult::Incomplete } else { ValidationResult::Valid(None) })
    }
}

impl Completer for Help {
    type Candidate = Pair;
    fn complete(&self, line: &str, pos: usize, _: &Context) -> rustyline::Result<(usize, Vec<Pair>)> {
        let word = |c: char| c.is_alphanumeric() || "_?!:".contains(c);
        let start = |end: usize| line[..end].char_indices().rev().take_while(|(_, c)| word(*c)).last().map_or(end, |(i, _)| i);
        let from = start(pos);
        let before = line[..from].trim_end_matches('&');
        let list = match before.strip_suffix('.') {
            Some(b) => {
                let of = &self.words["of"][&b[start(b.len())..]];
                if of.is_array() && !b[..start(b.len())].ends_with(['.', '@']) { of } else { &self.words["methods"] }
            }
            None => &self.words["names"],
        };
        let pair = |n: &str| Pair { display: n.into(), replacement: n.into() };
        // Without a letter, only the methods of one thing are few enough to show
        if from == pos && before.is_empty() {
            return Ok((pos, vec![]));
        }
        Ok((from, list.as_array().into_iter().flatten().filter_map(|n| n.as_str()).filter(|n| n.starts_with(&line[from..pos])).map(pair).collect()))
    }
}

enum Ask<'a> {
    Exit,
    Help,
    Doc(&'a str),
}

fn command(line: &str) -> Option<Ask<'_>> {
    Some(match line.trim() {
        "exit" | "quit" => Ask::Exit,
        "help" => Ask::Help,
        l => match l.strip_prefix("doc ")?.trim() {
            name if !name.contains([' ', '(', '"']) && !name.starts_with('=') => Ask::Doc(name),
            _ => return None,
        },
    })
}

/// The lines so far, and where the program of the session is kept.
struct Session {
    lines: Vec<String>,
    name: String,
    dir: PathBuf,
    /// Two consoles at the same time do not share their files
    _lock: File,
    help: Help,
}

impl Session {
    fn new() -> Session {
        let root = find_root(&std::env::current_dir().unwrap()).map_or_else(cache, |r| r.join(".hesson"));
        for n in 1.. {
            let name = if n == 1 { "repl".to_string() } else { format!("repl_{n}") };
            let dir = root.join("repl").join(&name);
            let lock = std::fs::create_dir_all(&dir).and_then(|_| File::create(dir.join("lock")));
            let lock = lock.unwrap_or_else(|e| fail(format!("cannot write {}: {e}", dir.display())));
            if lock.try_lock().is_ok() {
                // The journal has what was read and typed
                #[cfg(unix)]
                let _ = std::fs::set_permissions(&dir, std::os::unix::fs::PermissionsExt::from_mode(0o700));
                let s = Session { lines: vec![], name, dir, _lock: lock, help: Help::default() };
                s.forget();
                return s;
            }
        }
        unreachable!()
    }
    fn journal(&self) -> PathBuf {
        self.dir.join("journal")
    }
    fn forget(&self) {
        for f in ["journal", "journal.new", "values"] {
            let _ = std::fs::remove_file(self.dir.join(f));
        }
    }

    fn compile(&self, lines: &[String]) -> Option<Value> {
        let mut c = Command::new(std::env::current_exe().ok()?);
        let mut child = c.args(["repl", STEP]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().ok()?;
        let _ = child.stdin.take()?.write_all(json!({ "lines": lines, "name": self.name }).to_string().as_bytes());
        let out = child.wait_with_output().ok()?;
        if !out.status.success() {
            return None;
        }
        serde_json::from_slice(&out.stdout).ok()
    }

    /// Runs a new line after those before it. False if it went wrong.
    fn add(&mut self, text: &str) -> bool {
        self.lines.push(text.to_string());
        let ok = self.try_last();
        if ok != Some(true) {
            self.lines.pop();
        }
        ok.is_some()
    }
    /// Whether to run the last line again later. None if it failed.
    fn try_last(&mut self) -> Option<bool> {
        let made = self.compile(&self.lines)?;
        let (journal, values) = (self.journal(), self.dir.join("values"));
        let new = self.dir.join("journal.new");
        let _ = std::fs::remove_file(&values);
        let mut c = Command::new(made["program"].as_str()?);
        c.env("HESSON_REPL", &journal).env("HESSON_PLAY", &values);
        if !std::io::stdin().is_terminal() {
            // The rest of the input are lines for us
            c.stdin(Stdio::null());
        }
        let status = c.status();
        // It wrote this last, unless it was stopped or raised an exception
        let done = std::fs::read(&new).is_ok_and(|j| j.ends_with(b"4:done0:"));
        if !done {
            match status {
                Err(e) => eprintln!("cannot start the program: {e}"),
                // Ctrl-C, or a crash
                Ok(s) if s.code().is_none() => println!(),
                _ => {}
            }
            return None;
        }
        let keep = made["keep"] == true;
        if keep {
            let _ = std::fs::rename(&new, &journal);
        }
        show(&made["shown"], &std::fs::read_to_string(&values).unwrap_or_default());
        self.help.words = made["words"].clone();
        self.help.locals = made["locals"].as_array().into_iter().flatten().filter_map(|l| Some(l.as_str()?.into())).collect();
        Some(keep)
    }
}

/// `=> 3 : Int`
fn show(places: &Value, values: &str) {
    let found: Vec<String> = places.as_array().into_iter().flatten().filter_map(|p| {
        let id = format!("{} ", p["at"]);
        let v = values.lines().rev().find_map(|l| l.strip_prefix(&id))?;
        let mut text = String::new();
        let mut cs = v.chars();
        while let Some(c) = cs.next() {
            text.push(match c {
                '\\' => match cs.next() {
                    Some('n') => '\n',
                    Some('r') => '\r',
                    Some(c) => c,
                    None => break,
                },
                c => c,
            });
        }
        let dim = std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none();
        // What goes into an empty list is only known later
        let empty = matches!(text.as_str(), "[]" | "{}");
        Some(match p["type"].as_str().filter(|_| !empty) {
            Some(t) if dim => format!("{text} \x1b[2m: {t}\x1b[0m"),
            Some(t) => format!("{text} : {t}"),
            None => text,
        })
    }).collect();
    if !found.is_empty() {
        println!("=> {}", found.join(", "));
    }
}

pub fn run(file: Option<PathBuf>) {
    // It is meant for the program that runs, which shares the terminal with us
    let _ = ctrlc::set_handler(|| ());
    let typed = std::io::stdin().is_terminal();
    let mut s = Session::new();
    if typed {
        println!("Hesson {}. Type `help` for help, and `exit` to leave.", env!("CARGO_PKG_VERSION"));
    }
    let first = file.map_or(String::new(), |f| {
        let f = f.display().to_string();
        format!("require {:?}", if Path::new(&f).is_absolute() { f } else { format!("./{f}") })
    });
    // Also without a file: then the first line does not have to wait for the library
    if !s.add(&first) {
        s.forget();
        std::process::exit(1);
    }
    let ok = if typed { edit(&mut s) } else { read(&mut s) };
    s.forget();
    if !ok {
        std::process::exit(1);
    }
}

fn answer(s: &mut Session, text: &str) -> Option<bool> {
    match command(text) {
        Some(Ask::Exit) => return None,
        Some(Ask::Help) => println!("{HELP}"),
        Some(Ask::Doc(name)) => {
            let hsn = std::env::current_exe().and_then(|e| Command::new(e).args(["doc", name]).status());
            return Some(hsn.is_ok_and(|s| s.success()));
        }
        None if text.trim().is_empty() => {}
        None => return Some(s.add(text.trim_end())),
    }
    Some(true)
}

fn edit(s: &mut Session) -> bool {
    let config = Config::builder().completion_type(CompletionType::List).auto_add_history(true).build();
    let mut e: Editor<Help, DefaultHistory> = Editor::with_config(config).unwrap_or_else(|e| fail(e));
    let history = cache().join("repl_history");
    let _ = std::fs::create_dir_all(cache());
    let _ = e.load_history(&history);
    loop {
        e.set_helper(Some(Help { locals: s.help.locals.clone(), words: s.help.words.clone() }));
        match e.readline(&format!("{}> ", s.lines.len() + 1)) {
            Ok(text) => {
                if answer(s, &text).is_none() {
                    break;
                }
            }
            // Ctrl-C forgets what was typed
            Err(ReadlineError::Interrupted) => {}
            Err(_) => break,
        }
    }
    let _ = e.save_history(&history);
    true
}

/// Lines from a file or another program.
fn read(s: &mut Session) -> bool {
    let (mut ok, mut text) = (true, String::new());
    for line in std::io::stdin().lock().lines().map_while(Result::ok) {
        text += &line;
        if command(&text).is_none() && unfinished(&text, &s.help.locals) {
            text.push('\n');
            continue;
        }
        match answer(s, &std::mem::take(&mut text)) {
            Some(fine) => ok &= fine,
            None => return ok,
        }
    }
    text.trim().is_empty() && ok || answer(s, &text).unwrap_or(true) && ok
}
