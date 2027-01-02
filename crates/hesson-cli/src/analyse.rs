//! `hsn analyse`: what editors and `hsn play` ask of the compiler.
//!
//! It reads a request as JSON and writes one answer. It runs as a process of its own, so that
//! a check can be stopped halfway, and a crash or a mistake in Hesson.toml ends only that.
use crate::project::Project;
use crate::report::{at, note, problem};
use crate::{color, load, rustc};
use hesson_syntax::{canonical, Diag, SourceMap, Span};
use hesson_typeck::{check, Failure, Input, Probe, Watch};
use serde_json::{json, Value};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::exit;
use std::sync::atomic::{AtomicBool, Ordering};

/// Report errors as JSON
static ACTIVE: AtomicBool = AtomicBool::new(false);

fn files(sm: &SourceMap) -> Vec<Value> {
    sm.files.iter().map(|f| {
        let real = !f.internal && f.expanded_from.is_none();
        json!(real.then(|| canonical(Path::new(&f.name)).unwrap_or_else(|_| f.name.clone().into())))
    }).collect()
}

thread_local! {
    /// Set while `caught` runs
    static CATCHING: Cell<bool> = const { Cell::new(false) };
    static CAUGHT: RefCell<Option<(Diag, SourceMap)>> = const { RefCell::new(None) };
}
struct Stopped;

/// Runs something that may `stop`, and returns the error instead.
pub fn caught<T>(f: impl FnOnce() -> T) -> Result<T, Box<(Diag, SourceMap)>> {
    CATCHING.set(true);
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
    CATCHING.set(false);
    r.map_err(|p| match CAUGHT.take().filter(|_| p.is::<Stopped>()) {
        Some(e) => Box::new(e),
        None => std::panic::resume_unwind(p),
    })
}

/// An error in an answer that is still being made. For the other commands it only prints it.
pub fn stop(d: &Diag, sm: &SourceMap) {
    if CATCHING.get() {
        CAUGHT.set(Some((d.clone(), SourceMap { files: sm.files.clone() })));
        std::panic::resume_unwind(Box::new(Stopped));
    }
    if ACTIVE.load(Ordering::Relaxed) {
        println!("{}", json!({ "files": files(sm), "error": problem(d, sm), "notes": [] }));
        exit(0);
    }
    eprint!("{}", d.render(sm, color()));
}

/// The request is `{"entry": path, "texts": {path: text}, "play": bool}`. The texts are those
/// of files that are being edited, and with `play` the program is also built.
pub fn run() {
    ACTIVE.store(true, Ordering::Relaxed);
    let r: Value = serde_json::from_reader(std::io::stdin().lock()).unwrap_or_default();
    let entry = PathBuf::from(r["entry"].as_str().unwrap_or(""));
    let play = r["play"] == true;
    let texts: HashMap<PathBuf, String> = r["texts"].as_object().into_iter().flatten().filter_map(|(p, t)| Some((p.into(), t.as_str()?.to_string()))).collect();
    let spec = entry.to_string_lossy().ends_with("_spec.hsn");
    let input = |probe: Option<bool>| {
        let l = load(&entry, if spec { std::slice::from_ref(&entry) } else { &[] }, texts.clone());
        let real = canonical(&entry).ok();
        let file = l.sm.files.iter().position(|f| !f.internal && canonical(Path::new(&f.name)).ok() == real).map(|i| i as u32);
        (Input { sm: l.sm, prelude: l.prelude, user: l.user, notes: probe.is_none(), probe: probe.and_then(|sure| Some(Probe { what: Watch::Values(file?), sure })) }, l.requires)
    };
    let (first, requires) = input(None);
    let (p, error) = match check(first) {
        Ok(p) => (p, None),
        Err(Failure { diag, sm, notes }) => {
            let e = problem(&diag, &sm);
            println!("{}", json!({ "files": files(&sm), "error": e, "notes": notes.iter().map(note).collect::<Vec<_>>(), "requires": links(&requires) }));
            return;
        }
    };
    let mut out = json!({ "files": files(&p.sm), "error": error as Option<Value>, "notes": p.notes.iter().map(note).collect::<Vec<_>>(), "requires": links(&requires) });
    if play {
        let rust = hesson_codegen::generate(&p).rust;
        out["rust"] = rustc::pretty(rust.split("pub static FILES").next().unwrap()).into();
        let mut project = Project::of(&entry);
        // Not where `hsn run` builds the same file, perhaps at the same time
        project.name.push_str("_play");
        project.dir.as_mut_os_string().push("_play");
        // Reporting the values must never be the reason that a program does not compile
        let probed = [false, true].into_iter().find_map(|sure| {
            std::panic::catch_unwind(|| check(input(Some(sure)).0).ok()).ok().flatten()
        });
        out["values"] = probed.is_some().into();
        out["program"] = rustc::build(project, &probed.unwrap_or(p), false).display().to_string().into();
    }
    println!("{out}");
}

fn links(r: &[(Span, u32)]) -> Vec<Value> {
    r.iter().map(|(s, f)| json!([at(*s), f])).collect()
}
