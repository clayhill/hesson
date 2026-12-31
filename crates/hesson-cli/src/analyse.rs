//! `hsn analyse`: what editors and `hsn play` ask of the compiler.
//!
//! It reads a request as JSON and writes one answer. It runs as a process of its own, so that
//! a check can be stopped halfway, and a crash or a mistake in Hesson.toml ends only that.
use crate::project::Project;
use crate::{color, load, rustc};
use hesson_syntax::{Diag, SourceMap, Span};
use hesson_typeck::notes::{Kind, Note};
use hesson_typeck::{check, Failure, Input, Probe};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::exit;
use std::sync::atomic::{AtomicBool, Ordering};

/// Report errors as JSON
static ACTIVE: AtomicBool = AtomicBool::new(false);

fn at(s: Span) -> Value {
    json!([s.file, s.lo, s.hi])
}

fn files(sm: &SourceMap) -> Vec<Value> {
    sm.files.iter().map(|f| {
        let real = !f.internal && f.expanded_from.is_none();
        json!(real.then(|| Path::new(&f.name).canonicalize().unwrap_or_else(|_| f.name.clone().into())))
    }).collect()
}

fn problem(d: &Diag, sm: &SourceMap) -> Value {
    let (span, _) = d.place(sm);
    let notes: Vec<Value> = d.notes.iter().map(|(s, t)| json!({ "at": at(sm.origin(*s)), "text": t })).collect();
    json!({ "at": at(sm.origin(span)), "message": d.msg, "label": d.label, "help": d.help, "notes": notes, "text": d.render(sm, false) })
}

fn note(n: &Note) -> Value {
    let kind = match n.kind {
        Kind::Value => 0,
        Kind::Method => 1,
        Kind::Statement => 2,
    };
    json!([kind, at(n.span), n.texts, n.defs.iter().map(|d| at(*d)).collect::<Vec<_>>()])
}

/// An error in an answer that is still being made. Does nothing for the other commands.
pub fn stop(d: &Diag, sm: &SourceMap) {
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
        let real = entry.canonicalize().ok();
        let file = l.sm.files.iter().position(|f| !f.internal && Path::new(&f.name).canonicalize().ok() == real).map(|i| i as u32);
        (Input { sm: l.sm, prelude: l.prelude, user: l.user, notes: probe.is_none(), probe: probe.and_then(|sure| Some(Probe { file: file?, sure })) }, l.requires)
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
        project.name.push_str("_play");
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
