//! Where the program was when something went wrong, in terms of the `.hsn` files.
//!
//! The standard library can follow the stack and knows the Rust file and line of each call, also
//! of calls that were optimised away. Two tables in the program translate those: one from Rust
//! lines to `.hsn` lines, and one that has the name of the method that starts at a Rust line.
use crate::{Array, Str};
use std::backtrace::Backtrace;
use std::cell::Cell;
use std::panic::Location;
use std::sync::{Arc, OnceLock};

/// A generated file, by its name without `.rs`
pub struct Table {
    pub name: &'static str,
    /// A Rust line, and the file and line it came from. Library code has line 0
    pub lines: &'static [(u32, u32, u32)],
    /// The line that a function starts on, and the name of the method. Without one there is
    /// nothing in it that the author of the program knows
    pub methods: &'static [(u32, &'static str)],
}
pub type Lines = &'static [Table];

/// More stack than this takes too long to follow
const DEEP: usize = 2 << 20;
/// How much of a long trace is shown, from the start and from the end
const FIRST: usize = 30;
const LAST: usize = 10;

pub(crate) static SOURCE: OnceLock<(&'static [&'static str], Lines)> = OnceLock::new();

thread_local! {
    static BASE: Cell<usize> = const { Cell::new(0) };
}

fn depth() -> usize {
    let here = 0u8;
    let here = std::hint::black_box(&here) as *const u8 as usize;
    BASE.with(|b| {
        b.set(b.get().max(here));
        b.get() - here
    })
}

/// At the start of a thread.
pub(crate) fn begin() {
    depth();
    crate::profile::thread();
}

/// A place in the generated code, and how the program got there.
#[derive(Clone)]
pub struct At {
    file: &'static str,
    line: u32,
    stack: Option<Arc<Backtrace>>,
}

#[derive(Clone, PartialEq)]
pub(crate) struct Place {
    /// The number of the file
    pub number: u32,
    pub file: &'static str,
    pub line: u32,
    /// `Account#pay` or `block in Account#pay`, or nothing for the code outside of methods
    pub name: String,
}

impl Place {
    /// As Ruby shows it in `backtrace`
    pub fn ruby(&self) -> String {
        if self.name.is_empty() { format!("{}:{}", self.file, self.line) } else { format!("{}:{}:in `{}'", self.file, self.line, self.name) }
    }
}

impl At {
    pub(crate) const NOWHERE: At = At { file: "", line: 0, stack: None };

    #[track_caller]
    pub(crate) fn caller() -> At {
        At::new(Location::caller())
    }
    pub(crate) fn new(l: &Location<'static>) -> At {
        At { file: l.file(), line: l.line(), stack: (depth() < DEEP).then(|| Arc::new(Backtrace::force_capture())) }
    }

    /// The line itself, and the calls that led to it.
    pub(crate) fn places(&self) -> Vec<Place> {
        let Some((files, tables)) = SOURCE.get() else { return vec![] };
        let first = stem(self.file).and_then(|n| find(tables, n, self.line)).filter(|f| f.1 > 0);
        let mut all = self.stack.as_ref().map(|s| follow(&s.to_string(), files, tables)).unwrap_or_default();
        if let Some((f, line, name)) = first {
            let file = files[f as usize];
            // A call of the library on this line is part of it
            match all.iter().position(|p| p.file == file && p.line == line) {
                Some(i) => drop(all.drain(..i)),
                None => all.insert(0, Place { number: f, file, line, name: name.into() }),
            }
        }
        all
    }

    /// For `backtrace`
    pub fn list(&self) -> Array<Str> {
        Array::from(self.places().iter().map(|p| Str::from(p.ruby())).collect::<Vec<_>>())
    }

    /// Lines to show under the message of an exception.
    pub(crate) fn show(&self) -> String {
        // A method that calls itself is on one line
        let mut all: Vec<(Place, usize)> = vec![];
        for p in self.places() {
            match all.last_mut() {
                Some(l) if l.0 == p => l.1 += 1,
                _ => all.push((p, 1)),
            }
        }
        let mut out = String::new();
        for (i, (p, times)) in all.iter().enumerate() {
            if all.len() > FIRST + LAST + 1 && (FIRST..all.len() - LAST).contains(&i) {
                if i == FIRST {
                    out.push_str(&format!("\n  ... {} more", all.len() - FIRST - LAST));
                }
                continue;
            }
            out.push_str(&format!("\n  at {}:{}", p.file, p.line));
            if !p.name.is_empty() {
                out.push_str(&format!(" in {}", p.name));
            }
            if *times > 1 {
                out.push_str(&format!(" ({times} times)"));
            }
        }
        out
    }
}

/// For `caller`: everything but the line it is on.
#[track_caller]
pub fn calls() -> Array<Str> {
    let all = At::caller().places();
    Array::from(all.iter().skip(1).map(|p| Str::from(p.ruby())).collect::<Vec<_>>())
}

/// The name of a generated file.
fn stem(path: &str) -> Option<&str> {
    path.rsplit(['/', '\\']).next()?.strip_suffix(".rs")
}

fn find(tables: Lines, name: &str, rust: u32) -> Option<(u32, u32, &'static str)> {
    let t = tables.iter().find(|t| t.name == name)?;
    let method = t.methods.partition_point(|m| m.0 <= rust).checked_sub(1).map_or("", |i| t.methods[i].1);
    let (_, f, l) = *t.lines.get(t.lines.partition_point(|l| l.0 <= rust).checked_sub(1)?)?;
    Some((f, if method == NONE { 0 } else { l }, method))
}

/// The name of a function that is not a method of the program
pub const NONE: &str = "-";

/// `path:line:column`, or `path:line` as on Windows, where the path can have a `:` too.
fn place(at: &str) -> (&str, Option<u32>) {
    let cut = |t: &'_ str| t.rsplit_once(':').and_then(|(p, n)| Some((p.len(), n.parse::<u32>().ok()?)));
    let Some((end, last)) = cut(at) else { return (at, None) };
    match cut(&at[..end]) {
        Some((end, line)) => (&at[..end], Some(line)),
        None => (&at[..end], Some(last)),
    }
}

/// Reads the text of a backtrace: `3: name`, and under it `at path:line:column`.
pub(crate) fn follow(text: &str, files: &[&'static str], tables: Lines) -> Vec<Place> {
    let mut out: Vec<Place> = vec![];
    // The last place in the program, and whether it is in a closure
    let mut now: Option<(Place, bool)> = None;
    let mut closure = false;
    // Does that closure belong to `begin`, or to a call that `break` can end? It is part of the
    // method then, which comes next. `None` until that is known
    let mut part: Option<bool> = None;
    let mut done = |now: Option<(Place, bool)>| if let Some((mut p, closure)) = now.filter(|n| n.0.line > 0) {
        if closure && !p.name.is_empty() {
            p.name.insert_str(0, "block in ");
        }
        out.push(p);
    };
    for l in text.lines() {
        let l = l.trim();
        let Some(at) = l.strip_prefix("at ") else {
            closure = l.contains("{closure") || l.contains("{{closure") || l.contains("closure$");
            continue;
        };
        let (path, line) = place(at);
        let path = path.replace('\\', "/");
        let found = path.contains("/src/").then(|| stem(&path)).flatten().filter(|_| !path.contains("/registry/") && !path.contains("/library/"));
        match found.and_then(|n| find(tables, n, line?)) {
            Some((f, line, name)) => {
                if let (Some((_, c)), Some(true)) = (&mut now, part) {
                    *c = closure;
                } else {
                    done(now.replace((Place { number: f, file: files[f as usize], line, name: if name == NONE { String::new() } else { name.into() } }, closure)));
                }
                part = None;
            }
            // Code of the standard library around it says nothing
            None if path.contains("/library/") || path.starts_with("/rustc/") => {}
            None => {
                part.get_or_insert(path.ends_with("src/error.rs") && now.as_ref().is_some_and(|n| n.1));
            }
        }
    }
    done(now);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places() {
        assert_eq!(place("/a/src/main.rs:12:5"), ("/a/src/main.rs", Some(12)));
        assert_eq!(place(r"C:\a\src\main.rs:12"), (r"C:\a\src\main.rs", Some(12)));
        assert_eq!(place(r".\src\main.rs:12"), (r".\src\main.rs", Some(12)));
        assert_eq!(place(r"C:\a\main.rs"), (r"C:\a\main.rs", None));
    }

    /// As Windows writes it: no columns, and its own names for closures.
    #[test]
    fn windows() {
        static TABLES: &[Table] = &[Table { name: "hsn_main", lines: &[(1, 0, 3), (10, 0, 7), (20, 0, 9)], methods: &[(1, "Account#pay"), (20, "")] }];
        let text = r"   0: std::backtrace::Backtrace::force_capture
             at /rustc/abc\library\std\src\backtrace.rs:313
   1: program::hsn_main::impl$0::pay::closure$0
             at C:\cache\scripts\x\src\hsn_main.rs:11
   2: program::hsn_main::hesson_main
             at C:\cache\scripts\x\src\hsn_main.rs:21
   3: BaseThreadInitThunk";
        let got: Vec<String> = follow(text, &["a.hsn"], TABLES).iter().map(Place::ruby).collect();
        assert_eq!(got, ["a.hsn:7:in `block in Account#pay'", "a.hsn:9"]);
    }
}
