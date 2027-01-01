//! What the compiler found, as JSON. `hesson-web` includes this file too.
use hesson_syntax::{Diag, SourceMap, Span};
use hesson_typeck::notes::{Kind, Note};
use serde_json::{json, Value};

pub fn at(s: Span) -> Value {
    json!([s.file, s.lo, s.hi])
}

pub fn problem(d: &Diag, sm: &SourceMap) -> Value {
    let (span, _) = d.place(sm);
    let notes: Vec<Value> = d.notes.iter().map(|(s, t)| json!({ "at": at(sm.origin(*s)), "text": t })).collect();
    json!({ "at": at(sm.origin(span)), "message": d.msg, "label": d.label, "help": d.help, "notes": notes, "text": d.render(sm, false) })
}

pub fn note(n: &Note) -> Value {
    let kind = match n.kind {
        Kind::Value => 0,
        Kind::Method => 1,
        Kind::Statement => 2,
    };
    json!([kind, at(n.span), n.texts, n.defs.iter().map(|d| at(*d)).collect::<Vec<_>>()])
}

pub fn line(code: &str, at: usize) -> usize {
    code.as_bytes()[..at.min(code.len())].iter().filter(|b| **b == b'\n').count()
}

/// What to show next to each line: the place of the statement, its line, and its types.
/// A method shows what it takes and returns.
pub fn lines(v: &Value, me: Option<usize>, code: &str) -> Vec<Value> {
    let Some(me) = me else { return vec![] };
    let mut all: Vec<(usize, usize, bool, &Value)> = vec![];
    for n in v["notes"].as_array().into_iter().flatten() {
        let at = |i: usize| n[1][i].as_u64().unwrap_or(0) as usize;
        let own = n[0] == 1 && n[3].as_array().is_some_and(|d| d.contains(&n[1]));
        if at(0) == me && (n[0] == 2 || own) {
            all.push((at(1), at(2), own, &n[2]));
        }
    }
    // The longest first, so that what is inside it on the same line can be left out
    all.sort_by_key(|a| (a.0, usize::MAX - a.1));
    let mut out: Vec<Value> = vec![];
    let mut busy: Option<(usize, usize, bool)> = None;
    for (lo, hi, method, texts) in all {
        let l = line(code, lo);
        if busy.is_some_and(|(on, end, m)| on == l && (m || lo < end)) {
            continue;
        }
        busy = Some((l, hi, method));
        out.push(json!({ "id": lo, "line": l, "method": method, "types": texts }));
    }
    out
}
