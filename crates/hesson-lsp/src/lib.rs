//! The Hesson language server: errors while you type, types on hover, and go to definition.
//!
//! It speaks the Language Server Protocol over stdin and stdout. `hsn lsp` starts it, and it
//! leaves all checking to `hsn analyse`.
mod analysis;
mod text;

use analysis::{Analysis, Problem, Running, Texts};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// How long to wait after a key press before checking
const PAUSE: Duration = Duration::from_millis(150);

enum Event {
    Message(Value),
    /// The answers, or nothing if the check was stopped
    Checked(Option<Vec<Analysis>>),
    End,
}

struct Doc {
    uri: String,
    text: String,
}

struct Server {
    hsn: PathBuf,
    docs: BTreeMap<PathBuf, Doc>,
    now: Vec<Analysis>,
    /// The last answers without an error, by the file that was started from
    good: HashMap<PathBuf, Analysis>,
    /// Files that the editor shows errors for
    marked: HashSet<PathBuf>,
    changed: bool,
    running: Option<Arc<Mutex<Running>>>,
    events: Sender<Event>,
}

fn read(input: &mut impl BufRead) -> Option<Value> {
    let mut length = 0;
    loop {
        let mut line = String::new();
        if input.read_line(&mut line).ok()? == 0 {
            return None;
        }
        let line = line.trim();
        if line.is_empty() {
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

fn send(mut v: Value) {
    v["jsonrpc"] = "2.0".into();
    let body = v.to_string();
    let mut out = std::io::stdout().lock();
    let _ = write!(out, "Content-Length: {}\r\n\r\n{body}", body.len()).and_then(|_| out.flush());
}

/// Runs until the editor is done; returns the exit code. `hsn` is the program to check with.
pub fn serve(hsn: PathBuf) -> i32 {
    let (events, inbox) = channel();
    let from_editor = events.clone();
    std::thread::spawn(move || {
        let mut input = std::io::stdin().lock();
        while let Some(m) = read(&mut input) {
            if from_editor.send(Event::Message(m)).is_err() {
                return;
            }
        }
        let _ = from_editor.send(Event::End);
    });
    let mut s = Server { hsn, docs: BTreeMap::new(), now: vec![], good: HashMap::new(), marked: HashSet::new(), changed: false, running: None, events };
    let mut asked = false;
    loop {
        let waiting = s.changed && s.running.is_none();
        match inbox.recv_timeout(if waiting { PAUSE } else { Duration::from_secs(3600) }) {
            Ok(Event::Message(m)) => match m["method"].as_str() {
                Some("exit") => return s.stop(if asked { 0 } else { 1 }),
                Some("shutdown") => {
                    asked = true;
                    send(json!({ "id": m["id"], "result": null }));
                }
                Some(name) => s.message(name, &m),
                None => {}
            },
            Ok(Event::Checked(answers)) => {
                s.running = None;
                if let Some(a) = answers {
                    s.checked(a);
                }
            }
            Ok(Event::End) | Err(RecvTimeoutError::Disconnected) => return s.stop(1),
            Err(RecvTimeoutError::Timeout) => if waiting {
                s.check();
            },
        }
    }
}

impl Server {
    fn message(&mut self, name: &str, m: &Value) {
        let p = &m["params"];
        let doc = &p["textDocument"];
        let file = doc["uri"].as_str().and_then(text::path);
        let result = match (name, file) {
            ("initialize", _) => json!({
                "capabilities": {
                    "textDocumentSync": { "openClose": true, "change": 1, "save": true },
                    "hoverProvider": true,
                    "definitionProvider": true,
                    "documentFormattingProvider": true,
                },
                "serverInfo": { "name": "hesson-lsp", "version": env!("CARGO_PKG_VERSION") },
            }),
            ("textDocument/didOpen", Some(f)) => {
                let text = doc["text"].as_str().unwrap_or("").to_string();
                self.docs.insert(f, Doc { uri: doc["uri"].as_str().unwrap().into(), text });
                return self.change();
            }
            ("textDocument/didChange", Some(f)) => {
                let text = p["contentChanges"].as_array().and_then(|c| c.last()?["text"].as_str());
                if let (Some(d), Some(t)) = (self.docs.get_mut(&f), text) {
                    d.text = t.into();
                    self.change();
                }
                return;
            }
            ("textDocument/didClose", Some(f)) => {
                self.docs.remove(&f);
                return self.change();
            }
            // Another file that the program uses may have changed
            ("textDocument/didSave" | "workspace/didChangeWatchedFiles", _) => return self.change(),
            ("textDocument/hover", Some(f)) => self.hover(&f, &p["position"]),
            ("textDocument/formatting", Some(f)) => self.format(&f),
            ("textDocument/definition", Some(f)) => self.definition(&f, &p["position"]),
            _ => {
                if !m["id"].is_null() {
                    send(json!({ "id": m["id"], "error": { "code": -32601, "message": format!("{name} is not supported") } }));
                }
                return;
            }
        };
        if !m["id"].is_null() {
            send(json!({ "id": m["id"], "result": result }));
        }
    }

    fn change(&mut self) {
        self.changed = true;
        self.stop_check();
    }

    fn stop_check(&self) {
        if let Some(r) = &self.running {
            let mut r = r.lock().unwrap();
            r.stopped = true;
            if let Some(c) = &mut r.child {
                let _ = c.kill();
            }
        }
    }

    fn stop(&self, code: i32) -> i32 {
        self.stop_check();
        code
    }

    fn check(&mut self) {
        self.changed = false;
        let texts: Texts = Arc::new(self.docs.iter().map(|(p, d)| (p.clone(), d.text.clone())).collect());
        let running = Arc::new(Mutex::new(Running::default()));
        self.running = Some(running.clone());
        let (hsn, events) = (self.hsn.clone(), self.events.clone());
        std::thread::spawn(move || {
            let _ = events.send(Event::Checked(check(&hsn, &texts, &running)));
        });
    }

    fn checked(&mut self, answers: Vec<Analysis>) {
        for old in std::mem::replace(&mut self.now, answers) {
            if old.problem.is_none() {
                self.good.insert(old.entry.clone(), old);
            }
        }
        let mut all: BTreeMap<PathBuf, Vec<Value>> = self.docs.keys().chain(&self.marked).map(|p| (p.clone(), vec![])).collect();
        self.marked.clear();
        for a in &self.now {
            if let Some(p) = &a.problem {
                self.marked.insert(p.path.clone());
                let d = self.diagnostic(a, p);
                let list = all.entry(p.path.clone()).or_default();
                // A program and its specs share files
                if !list.contains(&d) {
                    list.push(d);
                }
            }
        }
        for (p, list) in all {
            send(json!({ "method": "textDocument/publishDiagnostics", "params": { "uri": self.uri(&p), "diagnostics": list } }));
        }
    }

    fn uri(&self, p: &Path) -> String {
        self.docs.get(p).map_or_else(|| text::uri(p), |d| d.uri.clone())
    }

    fn diagnostic(&self, a: &Analysis, p: &Problem) -> Value {
        let notes: Vec<Value> = p.notes.iter().map(|(path, lo, hi, t)| json!({
            "location": { "uri": self.uri(path), "range": range(a.text(path), *lo, *hi) },
            "message": t,
        })).collect();
        json!({ "range": range(a.text(&p.path), p.lo, p.hi), "severity": 1, "source": "hesson", "message": p.message, "relatedInformation": notes })
    }

    /// The answers to look in. After an error the types can be incomplete, so what was known
    /// before the last change comes first; that says nothing about the text that changed.
    fn answers(&self) -> impl Iterator<Item = &Analysis> {
        self.now.iter().flat_map(|a| self.good.get(&a.entry).filter(|_| a.problem.is_some()).into_iter().chain([a]))
    }

    fn place(&self, f: &Path, at: &Value) -> Option<(&str, usize)> {
        let d = self.docs.get(f)?;
        Some((&d.text, text::offset(&d.text, at["line"].as_u64()? as usize, at["character"].as_u64()? as usize)))
    }

    /// Like `hsn fmt`. A file with an error stays as it is; the editor shows the error already.
    fn format(&self, f: &Path) -> Value {
        let Some(d) = self.docs.get(f) else { return Value::Null };
        match hesson_syntax::fmt::format(&d.text) {
            Ok(new) if new != d.text => json!([{ "range": range(&d.text, 0, d.text.len()), "newText": new }]),
            _ => json!([]),
        }
    }

    fn hover(&self, f: &Path, at: &Value) -> Value {
        let Some((now, place)) = self.place(f, at) else { return Value::Null };
        let Some((n, lo, hi)) = self.answers().find_map(|a| a.note(f, now, place)) else { return Value::Null };
        // The first line is code, and what follows is text
        let mut code = vec![];
        let mut rest = String::new();
        for t in &n.texts {
            let (a, b) = t.split_once('\n').unwrap_or((t, ""));
            code.push(a);
            rest.push_str(b);
        }
        let value = format!("```hesson\n{}\n```\n{rest}", code.join("\n"));
        json!({ "contents": { "kind": "markdown", "value": value.trim_end() }, "range": range(now, lo, hi) })
    }

    fn definition(&self, f: &Path, at: &Value) -> Value {
        let Some((now, place)) = self.place(f, at) else { return Value::Null };
        for a in self.answers() {
            let found: Vec<Value> = a.definitions(f, now, place).into_iter().map(|(p, lo, hi)| {
                let old = a.text(&p);
                // It may have moved since
                let new = self.docs.get(&p).map_or(old, |d| &d.text);
                let (lo, hi) = (text::shift(old, new, lo).unwrap_or(lo), text::shift(old, new, hi).unwrap_or(hi));
                json!({ "uri": self.uri(&p), "range": range(new, lo, hi) })
            }).collect();
            if !found.is_empty() {
                return found.into();
            }
        }
        Value::Null
    }
}

fn range(text: &str, lo: usize, hi: usize) -> Value {
    let at = |o| {
        let (line, character) = text::position(text, o);
        json!({ "line": line, "character": character })
    };
    json!({ "start": at(lo), "end": at(hi) })
}

/// Checks the programs that the open files belong to: the project's, a spec, or the file itself.
fn check(hsn: &Path, texts: &Texts, running: &Mutex<Running>) -> Option<Vec<Analysis>> {
    let mut out: Vec<Analysis> = vec![];
    for p in texts.keys().filter(|p| p.extension().is_some_and(|e| e == "hsn")) {
        let spec = p.to_string_lossy().ends_with("_spec.hsn");
        let main = p.ancestors().find(|d| d.join("Hesson.toml").is_file()).map(|d| d.join("src/main.hsn"));
        for entry in main.filter(|m| !spec && m.is_file()).iter().chain([p]) {
            if out.iter().any(|a| a.files.iter().flatten().any(|f| f == p)) {
                break;
            }
            if !out.iter().any(|a| a.entry == *entry) {
                out.push(Analysis::of(hsn, entry, texts, running)?);
            }
        }
    }
    Some(out)
}
