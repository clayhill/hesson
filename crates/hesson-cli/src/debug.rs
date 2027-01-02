//! `hsn debug`: runs a program step by step, from the terminal or from an editor.
//!
//! The program is built with a check before each statement (`Checker::stop`), and connects to
//! `hsn` when it starts (`hesson-std/src/debug.rs`).
use crate::project::Project;
use crate::{fail, load, rustc};
use hesson_syntax::{canonical, SourceMap};
use hesson_typeck::hir::{HKind, Program};
use hesson_typeck::{check, Input, Probe, Watch};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::File;
use std::io::{BufRead, BufReader, IsTerminal, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::{Duration, Instant};

type Line = (u32, u32);

struct Built {
    bin: PathBuf,
    sm: SourceMap,
    /// Where the program can stop
    lines: BTreeSet<Line>,
    /// The first line of each method
    methods: BTreeMap<String, Line>,
}

fn build(entry: &Path) -> Built {
    let input = |probe| {
        let l = load(entry, &[], HashMap::new());
        Input { sm: l.sm, prelude: l.prelude, user: l.user, notes: false, probe }
    };
    // Showing variables must never be the reason that a program does not compile
    let usual = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| ()));
    let found = [(false, true), (true, true), (true, false)].into_iter().find_map(|(sure, outer)| {
        std::panic::catch_unwind(|| check(input(Some(Probe { what: Watch::Lines { outer }, sure }))).ok()).ok().flatten()
    });
    std::panic::set_hook(usual);
    let p = found.unwrap_or_else(|| match check(input(None)) {
        Ok(_) => fail("this program cannot be prepared for the debugger; that is a bug in Hesson"),
        Err(e) => crate::stop(&e.diag, &e.sm),
    });
    let mut pr = Project::of(entry);
    pr.name.push_str("_debug");
    pr.dir.as_mut_os_string().push("_debug");
    let bin = rustc::build(pr, &p, false);
    let (lines, methods) = places(&p);
    Built { bin, sm: p.sm, lines, methods }
}

fn places(p: &Program) -> (BTreeSet<Line>, BTreeMap<String, Line>) {
    let (mut lines, mut methods) = (BTreeSet::new(), BTreeMap::new());
    for i in &p.insts {
        let mut first: Option<Line> = None;
        let Some(b) = &i.body else { continue };
        b.expr.walk(&mut |e| if let HKind::Extern { tpl, .. } = &e.kind {
            let at = tpl.strip_prefix("rt::debug::stop(frame__, ").and_then(|t| t.strip_suffix(')')?.split_once(", "));
            if let Some(at) = at.and_then(|(f, l)| Some((f.parse().ok()?, l.parse().ok()?))) {
                lines.insert(at);
                first.get_or_insert(at);
            }
        });
        if let (Some(at), true) = (first, i.def.is_some()) {
            methods.entry(hesson_codegen::label(p, i)).or_insert(at);
        }
    }
    (lines, methods)
}

struct Frame {
    at: Line,
    name: String,
}

struct Stop {
    breakpoint: bool,
    frames: Vec<Frame>,
    vars: Vec<(String, String)>,
}

enum Event {
    Stopped(Stop),
    /// The program closed the connection
    End,
    /// From the editor
    Request(Value),
    Output(&'static str, String),
}

struct Session {
    child: Child,
    to: TcpStream,
}

impl Session {
    fn tell(&mut self, text: &str) {
        let _ = writeln!(self.to, "{text}");
    }
    fn code(&mut self) -> i32 {
        self.child.wait().ok().and_then(|s| s.code()).unwrap_or(1)
    }
}

fn plain(text: &str) -> String {
    let mut out = String::new();
    let mut c = text.chars();
    while let Some(x) = c.next() {
        out.push(match x {
            '\\' => match c.next() {
                Some('n') => '\n',
                Some('r') => '\r',
                Some('s') => ' ',
                other => other.unwrap_or('\\'),
            },
            x => x,
        });
    }
    out
}

/// Starts the program. It waits for `go` or `step`.
fn start(b: &Built, args: &[String], piped: bool, events: &Sender<Event>) -> Session {
    let listen = TcpListener::bind("127.0.0.1:0").and_then(|l| {
        l.set_nonblocking(true)?;
        Ok((l.local_addr()?.port(), l))
    });
    let (port, listen) = listen.unwrap_or_else(|e| fail(format!("cannot make a connection for the debugger: {e}")));
    // Another program on this computer must not take the place of this one
    let key: String = (0..2).map(|_| {
        use std::hash::{BuildHasher, Hasher};
        format!("{:016x}", std::hash::RandomState::new().build_hasher().finish())
    }).collect();
    let mut c = Command::new(&b.bin);
    c.args(args).env("HESSON_DEBUG", format!("{port} {key}"));
    if piped {
        c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    }
    let mut child = c.spawn().unwrap_or_else(|e| fail(format!("cannot start {}: {e}", b.bin.display())));
    let begin = Instant::now();
    let to = loop {
        if let Ok((s, _)) = listen.accept() {
            let _ = (s.set_nonblocking(false), s.set_read_timeout(Some(Duration::from_secs(5))));
            // One byte at a time, to leave the rest for the reader
            let mut line = vec![];
            let mut one = [0];
            while line.len() < 64 && (&s).read_exact(&mut one).is_ok() && one[0] != b'\n' {
                line.push(one[0]);
            }
            if line == key.as_bytes() {
                break s;
            }
        }
        if begin.elapsed().as_secs() > 20 || child.try_wait().is_ok_and(|s| s.is_some()) {
            let _ = child.kill();
            fail("the program did not connect to the debugger");
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    let _ = (to.set_read_timeout(None), to.set_nodelay(true));
    let (input, send) = (to.try_clone().unwrap(), events.clone());
    let mut pipes = vec![];
    if piped {
        let (out, err) = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
        for (name, mut from) in [("stdout", Box::new(out) as Box<dyn Read + Send>), ("stderr", Box::new(err))] {
            let send = events.clone();
            pipes.push(std::thread::spawn(move || {
                let (mut buf, mut rest) = ([0; 4096], vec![]);
                while let Ok(n @ 1..) = from.read(&mut buf) {
                    rest.extend_from_slice(&buf[..n]);
                    // A character can be cut in two
                    let end = match std::str::from_utf8(&rest) {
                        Err(e) if e.error_len().is_none() => e.valid_up_to(),
                        _ => rest.len(),
                    };
                    let part: Vec<u8> = rest.drain(..end).collect();
                    let _ = send.send(Event::Output(name, String::from_utf8_lossy(&part).into_owned()));
                }
            }));
        }
    }
    std::thread::spawn(move || {
        let mut now = Stop { breakpoint: false, frames: vec![], vars: vec![] };
        for line in BufReader::new(input).lines().map_while(Result::ok) {
            let w: Vec<&str> = line.splitn(4, ' ').collect();
            match w[..] {
                ["stop", why] => now = Stop { breakpoint: why == "breakpoint", frames: vec![], vars: vec![] },
                ["at", f, l, name] => now.frames.push(Frame { at: (f.parse().unwrap_or(0), l.parse().unwrap_or(0)), name: plain(name) }),
                ["var", name, text] => now.vars.push((plain(name), plain(text))),
                ["ready"] => {
                    let next = Stop { breakpoint: false, frames: vec![], vars: vec![] };
                    let _ = send.send(Event::Stopped(std::mem::replace(&mut now, next)));
                }
                _ => {}
            }
        }
        // What it printed comes first
        pipes.into_iter().for_each(|p| drop(p.join()));
        let _ = send.send(Event::End);
    });
    Session { child, to }
}

impl Built {
    /// The first line at or after `l` where the program can stop.
    fn near(&self, f: u32, l: u32) -> Option<Line> {
        self.lines.range((f, l)..(f + 1, 0)).next().copied()
    }
    fn file(&self, name: &str) -> Option<u32> {
        let ours = || self.sm.files.iter().enumerate().filter(|(_, f)| !f.internal && f.expanded_from.is_none());
        let real = canonical(Path::new(name)).ok();
        let same = ours().find(|(_, f)| real.is_some() && canonical(Path::new(&f.name)).ok() == real);
        // `shop.hsn` for `src/shop.hsn`
        same.or_else(|| ours().find(|(_, f)| Path::new(&f.name).ends_with(name))).map(|(i, _)| i as u32)
    }
}

pub fn run(entry: &Path, args: &[String]) -> ! {
    let b = build(entry);
    let (send, events) = channel();
    let mut s = start(&b, args, false, &send);
    s.tell("step");
    let mut c = Console { b, breaks: vec![], last: String::new(), input: Lines::new() };
    loop {
        match events.recv() {
            Ok(Event::Stopped(at)) => c.stopped(&mut s, &at),
            _ => {
                let code = s.code();
                eprintln!("The program ended{}", if code == 0 { String::new() } else { format!(" with code {code}") });
                std::process::exit(code)
            }
        }
    }
}

enum Lines {
    Terminal(Box<rustyline::DefaultEditor>),
    /// Without a buffer, because the program may read what comes after a command
    Plain(File),
}

impl Lines {
    fn new() -> Lines {
        match std::io::stdin().is_terminal().then(rustyline::DefaultEditor::new) {
            Some(Ok(e)) => Lines::Terminal(Box::new(e)),
            _ => {
                #[cfg(unix)]
                let own = std::os::fd::AsFd::as_fd(&std::io::stdin()).try_clone_to_owned();
                #[cfg(windows)]
                let own = std::os::windows::io::AsHandle::as_handle(&std::io::stdin()).try_clone_to_owned();
                Lines::Plain(own.unwrap_or_else(|e| fail(format!("cannot read the commands: {e}"))).into())
            }
        }
    }
    fn read(&mut self) -> Option<String> {
        match self {
            Lines::Terminal(e) => {
                let l = e.readline("(debug) ").ok()?;
                let _ = e.add_history_entry(&l);
                Some(l)
            }
            Lines::Plain(from) => {
                let mut line = vec![];
                let mut one = [0];
                while from.read(&mut one).is_ok_and(|n| n == 1) {
                    if one[0] == b'\n' {
                        return Some(String::from_utf8_lossy(&line).into_owned());
                    }
                    line.push(one[0]);
                }
                (!line.is_empty()).then(|| String::from_utf8_lossy(&line).into_owned())
            }
        }
    }
}

const HELP: &str = "\
  s, step            go to the next statement, also in a method that is called
  n, next            go to the next statement in this method
  fin, finish        go on until this method returns
  c, continue        go on until a breakpoint
  b, break <place>   stop at a line (12 or shop.hsn:12) or method (Shop#add);
                     without a place, list the breakpoints
  d, delete [n]      remove a breakpoint, or all of them
  v, vars            show the variables
  p <name>           show one variable
  w, where           show the calls that led here
  l, list            show the code around this line
  q, quit            stop the program
Enter does the last command again.";

struct Console {
    b: Built,
    breaks: Vec<Line>,
    last: String,
    input: Lines,
}

impl Console {
    fn name(&self, at: Line) -> String {
        format!("{}:{}", self.b.sm.file(at.0).name, at.1)
    }

    fn stopped(&mut self, s: &mut Session, at: &Stop) {
        let Some(top) = at.frames.first() else { return s.tell("step") };
        let here = top.at;
        let why = if at.breakpoint { "Breakpoint at" } else { "At" };
        let within = if top.name.is_empty() { String::new() } else { format!(" in {}", top.name) };
        println!("{why} {}{within}", self.name(here));
        self.source(here, 1);
        loop {
            let Some(line) = self.input.read() else {
                // Nobody to ask any more
                let _ = s.child.kill();
                std::process::exit(s.code())
            };
            let line = if line.trim().is_empty() { self.last.clone() } else { line.trim().to_string() };
            self.last = line.clone();
            let (word, rest) = line.split_once(' ').map_or((&line[..], ""), |(w, r)| (w, r.trim()));
            match word {
                "" => {}
                "s" | "step" => return s.tell("step"),
                "n" | "next" => return s.tell("next"),
                "fin" | "finish" => return s.tell("finish"),
                "c" | "continue" => return s.tell("go"),
                "q" | "quit" | "exit" => {
                    let _ = s.child.kill();
                    let _ = s.child.wait();
                    std::process::exit(0)
                }
                "b" | "break" if rest.is_empty() => {
                    if self.breaks.is_empty() {
                        println!("There are no breakpoints");
                    }
                    for (i, b) in self.breaks.iter().enumerate() {
                        println!("{}  {}", i + 1, self.name(*b));
                    }
                }
                "b" | "break" => match self.place(rest, here) {
                    Ok(at) => {
                        if !self.breaks.contains(&at) {
                            self.breaks.push(at);
                        }
                        s.tell(&format!("break {} {}", at.0, at.1));
                        println!("It will stop at {}", self.name(at));
                    }
                    Err(why) => println!("{why}"),
                },
                "d" | "delete" => {
                    let gone: Vec<Line> = match rest.parse::<usize>() {
                        Ok(n) if (1..=self.breaks.len()).contains(&n) => vec![self.breaks.remove(n - 1)],
                        _ if rest.is_empty() => std::mem::take(&mut self.breaks),
                        _ => {
                            println!("There is no breakpoint {rest}; `b` lists them");
                            continue;
                        }
                    };
                    for at in gone {
                        s.tell(&format!("clear {} {}", at.0, at.1));
                        println!("It no longer stops at {}", self.name(at));
                    }
                }
                "v" | "vars" => {
                    if at.vars.is_empty() {
                        println!("There are no variables here");
                    }
                    at.vars.iter().for_each(|(n, v)| println!("{n} = {v}"));
                }
                "p" | "print" => match find(at, rest) {
                    Some(v) => println!("{v}"),
                    None => println!("There is no variable `{rest}` here; `v` shows all of them"),
                },
                "w" | "where" | "bt" => {
                    for f in &at.frames {
                        println!("  at {}{}", self.name(f.at), if f.name.is_empty() { String::new() } else { format!(" in {}", f.name) });
                    }
                }
                "l" | "list" => self.source(here, 6),
                "h" | "help" => println!("{HELP}"),
                // A name on its own is most likely a variable
                _ => match find(at, &line) {
                    Some(v) => println!("{v}"),
                    None => println!("I don't know `{line}`; `h` shows what there is"),
                },
            }
        }
    }

    fn source(&self, (f, l): Line, around: usize) {
        let all: Vec<&str> = self.b.sm.file(f).text.lines().collect();
        let l = l as usize;
        let (from, to) = (l.saturating_sub(around).max(1), (l + around).min(all.len()));
        let wide = to.to_string().len();
        for n in from..=to {
            println!("{}", format!("{} {n:wide$} | {}", if n == l { ">" } else { " " }, all[n - 1]).trim_end());
        }
    }

    fn place(&self, text: &str, here: Line) -> Result<Line, String> {
        if let Some(at) = self.b.methods.get(text) {
            return Ok(*at);
        }
        let (file, line) = match text.rsplit_once(':') {
            Some((f, l)) => (self.b.file(f).ok_or(format!("The program has no file {f}"))?, l),
            None => (here.0, text),
        };
        let Ok(line) = line.parse() else {
            let like: Vec<&str> = self.b.methods.keys().filter(|m| m.rsplit(['#', '.']).next() == Some(text)).map(|m| m.as_str()).collect();
            return Err(match like[..] {
                [] => format!("There is no line or method `{text}` in what this program uses"),
                _ => format!("Did you mean {}?", like.join(" or ")),
            });
        };
        self.b.near(file, line).ok_or(format!("There is no code that runs at or after line {line}"))
    }
}

fn find<'a>(at: &'a Stop, name: &str) -> Option<&'a str> {
    let named = |n: &str| at.vars.iter().find(|v| v.0 == n).map(|v| v.1.as_str());
    named(name).or_else(|| named(&format!("@{name}")))
}

// ---- editors ----

fn read(input: &mut impl BufRead) -> Option<Value> {
    let mut length = 0;
    loop {
        let mut line = String::new();
        if input.read_line(&mut line).ok()? == 0 {
            return None;
        }
        if line.trim().is_empty() {
            break;
        }
        if let Some((name, n)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                length = n.trim().parse().ok()?;
            }
        }
    }
    let mut body = vec![];
    input.take(length).read_to_end(&mut body).ok()?;
    Some(serde_json::from_slice(&body).unwrap_or_default())
}

struct Editor {
    seq: u64,
    built: Option<Built>,
    session: Option<Session>,
    at: Option<Stop>,
    args: Vec<String>,
    first: &'static str,
    /// What the editor wants, per file
    breaks: HashMap<u32, Vec<Line>>,
    events: Sender<Event>,
}

/// Speaks the Debug Adapter Protocol over stdin and stdout.
pub fn serve() -> ! {
    let (send, events): (_, Receiver<Event>) = channel();
    let from = send.clone();
    std::thread::spawn(move || {
        let mut input = std::io::stdin().lock();
        while let Some(m) = read(&mut input) {
            if from.send(Event::Request(m)).is_err() {
                return;
            }
        }
        let _ = from.send(Event::Request(json!({ "command": "disconnect" })));
    });
    let mut e = Editor { seq: 0, built: None, session: None, at: None, args: vec![], first: "go", breaks: HashMap::new(), events: send };
    while let Ok(event) = events.recv() {
        match event {
            Event::Request(r) => e.request(&r),
            Event::Output(to, text) => e.event("output", json!({ "category": to, "output": text })),
            Event::Stopped(at) => {
                e.event("stopped", json!({ "reason": if at.breakpoint { "breakpoint" } else { "step" }, "threadId": 1, "allThreadsStopped": true }));
                e.at = Some(at);
            }
            Event::End => {
                let code = e.session.as_mut().map_or(0, |s| s.code());
                e.session = None;
                e.event("exited", json!({ "exitCode": code }));
                e.event("terminated", json!({}));
            }
        }
    }
    std::process::exit(0)
}

impl Editor {
    fn send(&mut self, mut v: Value) {
        self.seq += 1;
        v["seq"] = self.seq.into();
        let body = v.to_string();
        let mut out = std::io::stdout().lock();
        let _ = write!(out, "Content-Length: {}\r\n\r\n{body}", body.len()).and_then(|_| out.flush());
    }
    fn event(&mut self, name: &str, body: Value) {
        self.send(json!({ "type": "event", "event": name, "body": body }));
    }

    fn request(&mut self, r: &Value) {
        let command = r["command"].as_str().unwrap_or("");
        let answer = self.answer(command, &r["arguments"]);
        let (ok, body) = match &answer {
            Ok(b) => (true, b.clone()),
            Err(why) => (false, json!({ "error": { "id": 1, "format": why, "showUser": true } })),
        };
        let mut v = json!({ "type": "response", "request_seq": r["seq"], "success": ok, "command": command, "body": body });
        if let Err(why) = answer {
            v["message"] = why.into();
        }
        self.send(v);
        match command {
            // Breakpoints only make sense for a program that is there
            "launch" if ok => self.event("initialized", json!({})),
            "disconnect" | "terminate" => {
                if let Some(s) = &mut self.session {
                    let _ = s.child.kill();
                    let _ = s.child.wait();
                }
                if command == "disconnect" {
                    std::process::exit(0);
                }
            }
            _ => {}
        }
    }

    fn resume(&mut self, how: &str) -> Result<Value, String> {
        self.at = None;
        self.session.as_mut().ok_or("the program does not run")?.tell(how);
        Ok(json!({ "allThreadsContinued": true }))
    }

    fn answer(&mut self, command: &str, a: &Value) -> Result<Value, String> {
        Ok(match command {
            "initialize" => json!({ "supportsConfigurationDoneRequest": true, "supportsEvaluateForHovers": true, "supportsTerminateRequest": true }),
            "launch" => {
                if let Some(d) = a["cwd"].as_str() {
                    std::env::set_current_dir(d).map_err(|e| format!("cannot go to {d}: {e}"))?;
                }
                let file = a["program"].as_str().map(PathBuf::from).or_else(|| crate::project::main_file(&crate::project::find_root(&std::env::current_dir().ok()?)?));
                let file = file.ok_or("give the .hsn file to run in `program`")?;
                // Mistakes in the program are for the editor, and they end `hsn`
                let check = std::env::current_exe().and_then(|me| Command::new(me).arg("check").arg(&file).env("NO_COLOR", "1").stdin(Stdio::null()).output()).map_err(|e| e.to_string())?;
                if !check.status.success() {
                    self.event("output", json!({ "category": "stderr", "output": String::from_utf8_lossy(&check.stderr) }));
                    return Err("the program has an error".into());
                }
                self.args = a["args"].as_array().into_iter().flatten().filter_map(|a| Some(a.as_str()?.to_string())).collect();
                if a["stopOnEntry"] == true {
                    self.first = "step";
                }
                self.built = Some(build(&file));
                json!({})
            }
            "setBreakpoints" => {
                let b = self.built.as_ref().ok_or("start the program first")?;
                let f = b.file(a["source"]["path"].as_str().unwrap_or(""));
                let wanted: Vec<Option<Line>> = a["breakpoints"].as_array().into_iter().flatten().map(|w| b.near(f?, w["line"].as_u64()? as u32)).collect();
                if let Some(f) = f {
                    let new: Vec<Line> = wanted.iter().flatten().copied().collect();
                    let old = self.breaks.insert(f, new.clone()).unwrap_or_default();
                    if let Some(s) = &mut self.session {
                        old.iter().filter(|o| !new.contains(o)).for_each(|(f, l)| s.tell(&format!("clear {f} {l}")));
                        new.iter().for_each(|(f, l)| s.tell(&format!("break {f} {l}")));
                    }
                }
                json!({ "breakpoints": wanted.iter().map(|w| match w {
                    Some((_, l)) => json!({ "verified": true, "line": l }),
                    None => json!({ "verified": false, "message": "no code that runs" }),
                }).collect::<Vec<_>>() })
            }
            "configurationDone" => {
                let b = self.built.as_ref().ok_or("start the program first")?;
                let mut s = start(b, &self.args, true, &self.events);
                for (f, l) in self.breaks.values().flatten() {
                    s.tell(&format!("break {f} {l}"));
                }
                s.tell(self.first);
                self.session = Some(s);
                json!({})
            }
            "threads" => json!({ "threads": [{ "id": 1, "name": "main" }] }),
            "stackTrace" => {
                let frames = self.at.iter().flat_map(|a| &a.frames).enumerate().map(|(i, f)| {
                    let path = PathBuf::from(self.built.as_ref().map_or("", |b| &b.sm.file(f.at.0).name));
                    let path = canonical(&path).unwrap_or(path);
                    json!({ "id": i + 1, "name": if f.name.is_empty() { "main program" } else { &f.name }, "line": f.at.1, "column": 1,
                        "source": { "name": path.file_name().map(|n| n.to_string_lossy()), "path": path } })
                }).collect::<Vec<_>>();
                json!({ "totalFrames": frames.len(), "stackFrames": frames })
            }
            // The variables of the other calls are not known
            "scopes" if a["frameId"] == 1 => json!({ "scopes": [{ "name": "Variables", "variablesReference": 1, "expensive": false }] }),
            "scopes" => json!({ "scopes": [] }),
            "variables" => json!({ "variables": self.at.iter().flat_map(|a| &a.vars).map(|(n, v)| json!({ "name": n, "value": v, "variablesReference": 0 })).collect::<Vec<_>>() }),
            "evaluate" => {
                let name = a["expression"].as_str().unwrap_or("").trim();
                let v = self.at.as_ref().and_then(|at| find(at, name));
                json!({ "result": v.ok_or(format!("there is no variable `{name}` here"))?, "variablesReference": 0 })
            }
            "continue" => self.resume("go")?,
            "next" => self.resume("next")?,
            "stepIn" => self.resume("step")?,
            "stepOut" => self.resume("finish")?,
            "pause" => self.session.as_mut().map(|s| s.tell("pause")).map(|_| json!({})).ok_or("the program does not run")?,
            "disconnect" | "terminate" | "setExceptionBreakpoints" => json!({}),
            c => return Err(format!("hsn does not know `{c}`")),
        })
    }
}
