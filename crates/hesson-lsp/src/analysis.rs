//! Asks `hsn analyse` about a program and keeps the answer.
use crate::text::shift;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};

pub type Texts = Arc<BTreeMap<PathBuf, String>>;

/// The check that is running, so that it can be stopped when the text changes.
#[derive(Default)]
pub struct Running {
    pub child: Option<Child>,
    pub stopped: bool,
}

/// File, start and end
pub type At = (usize, usize, usize);

pub struct Note {
    pub method: bool,
    pub at: At,
    pub texts: Vec<String>,
    pub defs: Vec<At>,
}

pub struct Problem {
    pub path: PathBuf,
    pub lo: usize,
    pub hi: usize,
    pub message: String,
    pub notes: Vec<(PathBuf, usize, usize, String)>,
}

pub struct Analysis {
    pub entry: PathBuf,
    /// None for the libraries of Hesson and code made by macros
    pub files: Vec<Option<PathBuf>>,
    pub problem: Option<Problem>,
    notes: Vec<Note>,
    requires: Vec<(At, usize)>,
    /// What was checked
    texts: HashMap<PathBuf, String>,
}

fn at(v: &Value) -> At {
    let n = |i: usize| v[i].as_u64().unwrap_or(0) as usize;
    (n(0), n(1), n(2))
}

fn list(v: &Value) -> impl Iterator<Item = &Value> {
    v.as_array().into_iter().flatten()
}

fn string(v: &Value) -> String {
    v.as_str().unwrap_or("").to_string()
}

impl Analysis {
    /// None if it was stopped.
    pub fn of(hsn: &Path, entry: &Path, texts: &Texts, running: &Mutex<Running>) -> Option<Analysis> {
        let mut c = Command::new(hsn);
        c.arg("analyse").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        if let Some(d) = entry.parent() {
            c.current_dir(d);
        }
        let mut child = c.spawn().ok()?;
        let (mut stdin, stdout, stderr) = (child.stdin.take()?, child.stdout.take()?, child.stderr.take()?);
        {
            let mut r = running.lock().unwrap();
            r.child = Some(child);
            if r.stopped {
                r.child.as_mut().map(Child::kill);
            }
        }
        let request = json!({ "entry": entry, "texts": **texts });
        let _ = stdin.write_all(request.to_string().as_bytes());
        drop(stdin);
        let errors = std::thread::spawn(move || std::io::read_to_string(stderr).unwrap_or_default());
        let answer = std::io::read_to_string(stdout).unwrap_or_default();
        let errors = errors.join().unwrap_or_default();
        let mut r = running.lock().unwrap();
        if let Some(mut c) = r.child.take() {
            let _ = c.wait();
        }
        if r.stopped {
            return None;
        }
        drop(r);
        Some(Analysis::read(entry, texts, &answer, &errors))
    }

    fn read(entry: &Path, texts: &Texts, answer: &str, errors: &str) -> Analysis {
        let v: Value = serde_json::from_str(answer).unwrap_or_default();
        let files: Vec<Option<PathBuf>> = list(&v["files"]).map(|f| f.as_str().map(PathBuf::from)).collect();
        let place = |a: At| Some((files.get(a.0)?.clone()?, a.1, a.2));
        let e = &v["error"];
        let problem = if v.is_null() {
            // Something that is not about a place in the program, such as a mistake in Hesson.toml
            let message = errors.trim().trim_start_matches("error: ").to_string();
            Some(Problem { path: entry.into(), lo: 0, hi: 0, message, notes: vec![] })
        } else if e.is_null() {
            None
        } else {
            let (path, lo, hi) = place(at(&e["at"])).unwrap_or((entry.into(), 0, 0));
            let mut message = string(&e["message"]);
            for (key, before) in [("label", ""), ("help", "help: ")] {
                if let Some(t) = e[key].as_str().filter(|t| !t.is_empty()) {
                    message.push_str(&format!("\n{before}{t}"));
                }
            }
            let notes = list(&e["notes"]).filter_map(|n| place(at(&n["at"])).map(|(p, lo, hi)| (p, lo, hi, string(&n["text"])))).collect();
            Some(Problem { path, lo, hi, message, notes })
        };
        let notes = list(&v["notes"]).filter(|n| n[0] != 2).map(|n| Note {
            method: n[0] == 1,
            at: at(&n[1]),
            texts: list(&n[2]).map(string).collect(),
            defs: list(&n[3]).map(at).collect(),
        }).collect();
        let requires = list(&v["requires"]).map(|r| (at(&r[0]), r[1].as_u64().unwrap_or(0) as usize)).collect();
        let read = |p: &PathBuf| Some((p.clone(), texts.get(p).cloned().or_else(|| std::fs::read_to_string(p).ok())?));
        let texts = files.iter().flatten().chain(problem.iter().map(|p| &p.path)).filter_map(read).collect();
        Analysis { entry: entry.into(), files, problem, notes, requires, texts }
    }

    /// The text that offsets in `p` are about.
    pub fn text(&self, p: &Path) -> &str {
        self.texts.get(p).map_or("", |t| t)
    }

    fn file(&self, p: &Path) -> Option<usize> {
        self.files.iter().position(|f| f.as_deref() == Some(p))
    }

    /// The smallest thing with a note at this place in `now`, which may have been edited since
    /// the check, with where that thing is in `now`.
    pub fn note(&self, p: &Path, now: &str, place: usize) -> Option<(&Note, usize, usize)> {
        let (f, old) = (self.file(p)?, self.text(p));
        let o = shift(now, old, place)?;
        let n = self.notes.iter().filter(|n| n.at.0 == f && n.at.1 <= o && o <= n.at.2 && !n.texts.is_empty())
            // The cursor can be right after a word
            .min_by_key(|n| (o == n.at.2, n.at.2 - n.at.1, !n.method))?;
        Some((n, shift(old, now, n.at.1)?, shift(old, now, n.at.2)?))
    }

    /// Where the thing at this place is defined.
    pub fn definitions(&self, p: &Path, now: &str, place: usize) -> Vec<(PathBuf, usize, usize)> {
        let Some(f) = self.file(p) else { return vec![] };
        if let Some(o) = shift(now, self.text(p), place) {
            if let Some((_, to)) = self.requires.iter().find(|((file, lo, hi), _)| *file == f && *lo <= o && o <= *hi) {
                return self.files.get(*to).cloned().flatten().map(|p| (p, 0, 0)).into_iter().collect();
            }
        }
        let Some((n, ..)) = self.note(p, now, place) else { return vec![] };
        n.defs.iter().filter_map(|d| Some((self.files.get(d.0)?.clone()?, d.1, d.2))).collect()
    }
}
