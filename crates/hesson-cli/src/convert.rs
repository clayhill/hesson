//! `hsn convert`: rewrites a Ruby file to Hesson as far as it can, and lists the lines that need
//! a person.
//!
//! First come the rewrites that only need to see the text. Then the compiler checks the result.
//! Some errors can be solved too, such as `<<` on a string; the others go on the list, and the
//! code they are about is left out of the next check, to find what else is wrong.
use crate::ruby_lexer::{blocks, lex, Kind, Tok};
use crate::{analyse, color, fail, load};
use hesson_syntax::{canonical, Diag, SourceMap};
use hesson_typeck::{check, Input};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;
use std::path::Path;

type Edit = (Range<usize>, String);

/// Applies changes that do not overlap. Of two that do, the first wins.
fn apply(text: &str, mut edits: Vec<Edit>) -> String {
    edits.sort_by_key(|e| (e.0.start, e.0.end));
    let (mut out, mut at) = (String::new(), 0);
    for (r, new) in edits {
        if r.start >= at {
            out.push_str(&text[at..r.start]);
            out.push_str(&new);
            at = r.end;
        }
    }
    out + &text[at..]
}

fn line_of(text: &str, at: usize) -> usize {
    text[..at].matches('\n').count() + 1
}
fn line_range(text: &str, at: usize) -> Range<usize> {
    let lo = text[..at].rfind('\n').map_or(0, |i| i + 1);
    lo..text[at..].find('\n').map_or(text.len(), |i| at + i + 1)
}

/// Libraries of Ruby whose classes and methods Hesson always has.
const BUILT_IN: [&str; 7] = ["set", "pp", "time", "English", "rubygems", "bundler/setup", "enumerator"];

/// What only works in a language that decides everything while it runs.
const REPORTED: [(&str, &str); 26] = [
    ("eval", "runs code that is only known when the program runs; write out what it can be, for example with `case`"),
    ("instance_eval", "works with a block in Hesson, but not with a string"),
    ("class_eval", "changes a class while the program runs; define the methods in the class, or write a macro"),
    ("module_eval", "changes a module while the program runs; define the methods in the module, or write a macro"),
    ("binding", "gives access to variables by name, which Hesson does not have"),
    ("define_method", "needs a name that is known in advance; write the methods out, or write a macro that makes them"),
    ("send", "calls a method by a name that is only known when the program runs; use `case` with the names it can be"),
    ("public_send", "calls a method by a name that is only known when the program runs; use `case` with the names it can be"),
    ("__send__", "calls a method by a name that is only known when the program runs; use `case` with the names it can be"),
    ("instance_variable_get", "reads a variable by name; add an `attr_reader`, or keep the values in a hash"),
    ("instance_variable_set", "sets a variable by name; add an `attr_writer`, or keep the values in a hash"),
    ("const_get", "looks up a class by name; use `case`, or a hash from names to blocks that make the object"),
    ("remove_method", "changes a class while the program runs"),
    ("undef_method", "changes a class while the program runs"),
    ("undef", "changes a class while the program runs"),
    ("catch", "is not in Hesson; put the loops in a method and use `return`, or raise an exception"),
    ("throw", "is not in Hesson; put the loops in a method and use `return`, or raise an exception"),
    ("at_exit", "is not in Hesson; put the program in `begin` with an `ensure`"),
    ("defined?", "is not in Hesson; start the variable with nil and ask for that"),
    ("autoload", "is not in Hesson; use `require`, which costs nothing when the program runs"),
    ("fork", "is not in Hesson; use `Thread`, `Parallel` or `Open3`"),
    ("trap", "is not in Hesson"),
    ("refine", "is not in Hesson; reopen the class, or write a method that takes the object"),
    ("callcc", "is not in Hesson"),
    ("BEGIN", "is not in Hesson; put the code at the top of the file"),
    ("END", "is not in Hesson; put the code at the end of the file"),
];
const REPORTED_CONSTS: [(&str, &str); 6] = [
    ("ObjectSpace", "needs a garbage collector, which Hesson does not have"),
    ("Marshal", "is not in Hesson; JSON can store most data"),
    ("YAML", "is not in Hesson yet; JSON is, or use a crate"),
    ("DATA", "is not in Hesson; use a heredoc, or read a file"),
    ("ARGF", "is not in Hesson; use `STDIN`, or read the files in `ARGV`"),
    ("Fiber", "is not in Hesson; use `Thread` and `Queue`"),
];

#[derive(Default)]
struct Problems(BTreeMap<usize, Vec<String>>);
impl Problems {
    fn add(&mut self, line: usize, text: String) {
        let l = self.0.entry(line).or_default();
        if !l.contains(&text) {
            l.push(text);
        }
    }
}

struct Scan<'a> {
    text: &'a str,
    edits: Vec<Edit>,
    /// A name for a match that the file does not use yet
    found: String,
}

impl<'a> Scan<'a> {
    fn t(&self, t: &Tok) -> &'a str {
        &self.text[t.at.clone()]
    }
    fn edit(&mut self, r: Range<usize>, s: impl Into<String>) {
        self.edits.push((r, s.into()));
    }

    /// Everything that can be done by looking at a few tokens.
    fn words(&mut self, ts: &[Tok]) {
        let text = self.text;
        let is = |i: usize, s: &str| ts.get(i).is_some_and(|t| t.kind != Kind::Str && &text[t.at.clone()] == s);
        let kind = |i: usize| ts.get(i).map(|t| t.kind);
        for (i, t) in ts.iter().enumerate() {
            let s = &text[t.at.clone()];
            let (lo, hi) = (t.at.start, t.at.end);
            let before = |n: usize| i.checked_sub(n).and_then(|i| ts.get(i));
            let after_dot = before(1).is_some_and(|p| matches!(&text[p.at.clone()], "." | "&."));
            match t.kind {
                Kind::Comment => {
                    if s.starts_with("=begin") {
                        // The same number of lines, each with a `#`
                        let body: Vec<String> = s.lines().map(|l| match l {
                            l if l.starts_with("=begin") || l.starts_with("=end") => "#".into(),
                            "" => "#".into(),
                            l => format!("# {l}"),
                        }).collect();
                        self.edit(lo..hi, body.join("\n"));
                    } else if s.starts_with("# frozen_string_literal:") || s.starts_with("# encoding:") || s.starts_with("# -*- coding") || (lo == 0 && s.starts_with("#!")) {
                        let mut r = line_range(text, lo);
                        // And the empty line below it
                        if text[r.end..].starts_with('\n') {
                            r.end += 1;
                        }
                        self.edit(r, "");
                    }
                }
                Kind::Global => match s {
                    "$stderr" | "$stdout" | "$stdin" if is(i + 1, ".") && is(i + 2, "sync") && is(i + 3, "=") => {
                        // Hesson writes at once to a terminal
                        self.edit(line_range(text, lo), "");
                    }
                    "$stderr" => self.edit(lo..hi, "STDERR"),
                    "$stdout" => self.edit(lo..hi, "STDOUT"),
                    "$stdin" => self.edit(lo..hi, "STDIN"),
                    "$0" | "$PROGRAM_NAME" if !is(i + 1, "=") => self.edit(lo..hi, "PROGRAM_NAME"),
                    "$$" => self.edit(lo..hi, "Process.pid"),
                    "$DEBUG" | "$VERBOSE" if !is(i + 1, "=") => self.edit(lo..hi, "false"),
                    _ => {}
                },
                Kind::Const => {
                    let plain = !is(i + 1, "(") && !is(i + 1, "::") && !before(1).is_some_and(|p| matches!(&text[p.at.clone()], "::" | "."));
                    match s {
                        "Integer" | "Fixnum" | "Bignum" if plain => self.edit(lo..hi, "Int"),
                        "Numeric" if plain && ts[..i].iter().rev().take_while(|t| t.kind != Kind::Line).any(|t| self.t(t) == "when") => self.edit(lo..hi, "Int, Float"),
                        "Numeric" if plain => self.edit(lo..hi, "Int | Float"),
                        "STDOUT" | "STDERR" if is(i + 1, ".") && is(i + 2, "sync") && is(i + 3, "=") => self.edit(line_range(text, lo), ""),
                        "String" if plain && is(i + 1, ".") && is(i + 2, "new") => {
                            let end = if is(i + 3, "(") && is(i + 4, ")") { i + 4 } else { i + 2 };
                            if !is(end + 1, "(") && ts.get(end + 1).is_none_or(|t| t.kind != Kind::Str || text[ts[end].at.end..t.at.start].contains('\n')) {
                                self.edit(lo..ts[end].at.end, "\"\"");
                            }
                        }
                        _ => {}
                    }
                }
                Kind::Regex => {
                    // Flags about the encoding, and one for speed
                    let flags = s.len() - s.trim_end_matches(|c: char| c.is_ascii_alphabetic()).len();
                    let flags = hi - flags..hi;
                    let keep: String = text[flags.clone()].chars().filter(|c| !matches!(c, 'o' | 'n' | 'u' | 'e' | 's')).collect();
                    if keep != text[flags.clone()] {
                        self.edit(flags, keep);
                    }
                }
                Kind::Char => {
                    let c = &s[1..];
                    self.edit(lo..hi, if c == "\"" { "\"\\\"\"".into() } else { format!("\"{c}\"") });
                }
                Kind::Heredoc if s.as_bytes().get(2).is_some_and(|c| !matches!(c, b'~' | b'-')) => self.edit(lo + 2..lo + 2, "-"),
                Kind::Str => {
                    // `%w/a b/` and `%|a|`
                    let sign = s.find(|c: char| c != '%' && !c.is_ascii_alphabetic()).unwrap_or(0);
                    if s.starts_with('%') && !s[sign..].starts_with(['(', '[', '{', '<']) {
                        let body = &s[sign + 1..s.len() - 1];
                        if let Some((a, b)) = [('[', ']'), ('(', ')'), ('{', '}')].into_iter().find(|(a, b)| !body.contains([*a, *b])) {
                            self.edit(lo..lo + sign + 1, format!("{}{a}", if sign == 1 { "%Q" } else { &s[..sign] }));
                            self.edit(hi - 1..hi, b);
                        }
                    }
                    let quoted = s.starts_with(['"', '\'']);
                    if quoted && text[hi..].starts_with(':') && !text[hi..].starts_with("::") && before(1).is_some_and(|p| matches!(&text[p.at.clone()], "{" | "," | "(" | "\n")) {
                        let name = &s[1..s.len() - 1];
                        let simple = name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
                        if simple { self.edit(lo..hi, name) } else { self.edit(lo..hi + 1, format!(":{s} =>")) }
                    }
                    if is(i + 1, ".") && is(i + 2, "dup") && ts[i + 2].at.end - hi == 4 {
                        self.edit(hi..hi + 4, "");
                    }
                    if before(1).is_some_and(|p| &text[p.at.clone()] == "+" && p.at.end == lo) && !before(2).is_some_and(|p| p.value) {
                        self.edit(lo - 1..lo, "");
                    }
                }
                Kind::Ident => match s {
                    "require" | "require_relative" if !after_dot && kind(i + 1) == Some(Kind::Str) => {
                        let a = &ts[i + 1];
                        let name = text[a.at.clone()].trim_matches(['"', '\'']);
                        if s == "require_relative" {
                            self.edit(lo..hi, "require");
                            if !name.starts_with('.') {
                                self.edit(a.at.start + 1..a.at.start + 1, "./");
                            }
                        } else if BUILT_IN.contains(&name) {
                            self.edit(line_range(text, lo), "");
                        }
                    }
                    "__method__" => {
                        let d = ts[..i].iter().enumerate().rev().find(|(_, t)| self.t(t) == "def" && t.kind == Kind::Ident).map(|d| d.0);
                        if let Some(d) = d {
                            let n = if is(d + 2, ".") { d + 3 } else { d + 1 };
                            self.edit(lo..hi, format!(":{}", self.t(&ts[n])));
                        }
                    }
                    // These raise in Hesson when there is nothing, and have a `?` for nil
                    "first" | "last" | "shift" | "pop" | "min" | "max" if after_dot && !is(i + 1, "(") && !is(i + 1, "{") && !is(i + 1, "do") && self.may_be_nil(ts, i) => self.edit(hi..hi, "?"),
                    "gets" if !after_dot && is(i + 1, ".") => self.edit(hi..hi, ".to_s"),
                    // For `return @x if defined?(@x)`. Hesson variables start with nil
                    "defined?" if is(i + 1, "(") && kind(i + 2) == Some(Kind::IVar) && is(i + 3, ")") => {
                        self.edit(lo..ts[i + 3].at.end, format!("!{}.nil?", &text[ts[i + 2].at.clone()]));
                    }
                    "defined?" if kind(i + 1) == Some(Kind::IVar) => self.edit(lo..ts[i + 1].at.end, format!("!{}.nil?", &text[ts[i + 1].at.clone()])),
                    // `def Name.method` in `class Name`
                    "def" if kind(i + 1) == Some(Kind::Const) && (is(i + 2, ".") || is(i + 2, "::")) => self.edit(ts[i + 1].at.start..ts[i + 2].at.end, "self."),
                    // `def name= value`
                    "def" if {
                        let n = if is(i + 2, ".") { i + 3 } else { i + 1 };
                        is(n + 1, "=") && ts[n + 1].at.start == ts[n].at.end && kind(n + 2) == Some(Kind::Ident) && is(n + 3, "\n")
                    } => {
                        let n = if is(i + 2, ".") { i + 5 } else { i + 3 };
                        self.edit(ts[n - 1].at.end..ts[n].at.end, format!("({})", &text[ts[n].at.clone()]));
                    }
                    "class" if is(i + 1, "<<") && kind(i + 2) == Some(Kind::Const) => self.edit(ts[i + 2].at.clone(), "self"),
                    "send" | "public_send" | "__send__" if kind(i + 1) == Some(Kind::Symbol) && text[ts[i + 1].at.start + 1..].starts_with(|c: char| c.is_alphabetic()) => {
                        let name = &text[ts[i + 1].at.clone()][1..];
                        if is(i + 2, ",") {
                            self.edit(lo..ts[i + 3].at.start, format!("{name} "));
                        } else {
                            self.edit(lo..ts[i + 1].at.end, name);
                        }
                    }
                    // `x.send(:name, 1)` with a name that is there
                    "send" | "public_send" | "__send__" if is(i + 1, "(") && kind(i + 2) == Some(Kind::Symbol) => {
                        let name = &text[ts[i + 2].at.clone()][1..];
                        if name.starts_with(|c: char| c.is_alphabetic() || c == '_') {
                            if is(i + 3, ",") {
                                self.edit(lo..ts[i + 4].at.start, format!("{name}("));
                            } else if is(i + 3, ")") {
                                self.edit(lo..ts[i + 3].at.end, name);
                            }
                        }
                    }
                    "define_method" if kind(i + 1) == Some(Kind::Symbol) || is(i + 1, "(") && kind(i + 2) == Some(Kind::Symbol) && is(i + 3, ")") => {
                        let (n, mut j) = if is(i + 1, "(") { (i + 2, i + 4) } else { (i + 1, i + 2) };
                        let open = j;
                        let close = blocks(text, ts).get(&open).copied();
                        let Some(close) = close.filter(|_| is(open, "do") || is(open, "{")) else { continue };
                        j += 1;
                        let mut params = String::new();
                        if is(j, "|") {
                            if let Some(e) = (j + 1..ts.len()).find(|e| is(*e, "|")) {
                                params = format!("({})", &text[ts[j].at.end..ts[e].at.start]);
                                j = e + 1;
                            }
                        }
                        let name = text[ts[n].at.clone()][1..].to_string();
                        let first = ts.get(j).map_or(hi, |t| t.at.start);
                        let sep = if is(j, "\n") { "" } else { "; " };
                        self.edit(lo..first, format!("def {name}{params}{sep}"));
                        if is(open, "{") {
                            let c = ts[close].at.clone();
                            let sep = if is(close - 1, "\n") { "" } else { "; " };
                            let from = if sep.is_empty() { c.start } else { ts[close - 1].at.end };
                            self.edit(from..c.end, format!("{sep}end"));
                        }
                    }
                    _ => {}
                },
                Kind::Op if s == "]" && !is(i + 1, "=") && self.index(ts, i) && self.may_be_nil(ts, i) => self.edit(hi..hi, "?"),
                // `first, = list` and `|name,|`
                Kind::Op if s == "," && (is(i + 1, "=") || is(i + 1, "|") && before(2).is_some_and(|p| matches!(&text[p.at.clone()], "|" | ","))) => self.edit(hi..hi, " _"),
                // `a, b = *list`
                Kind::Op if s == "*" && before(1).is_some_and(|p| &text[p.at.clone()] == "=") => self.edit(lo..hi, ""),
                // `::Name`
                Kind::Op if s == "::" && kind(i + 1) == Some(Kind::Const) && before(1).is_none_or(|p| !p.value || p.at.end < lo) => self.edit(lo..hi, ""),
                // `-> x { }`
                Kind::Op if s == "->" && kind(i + 1) == Some(Kind::Ident) && !is(i + 1, "do") => {
                    if let Some(e) = (i + 1..ts.len()).find(|e| is(*e, "{") || is(*e, "do")) {
                        let ps = text[ts[i + 1].at.start..ts[e - 1].at.end].to_string();
                        self.edit(lo..ts[e - 1].at.end, format!("->({ps})"));
                    }
                }
                _ => {}
            }
        }
    }

    /// A variable of the class itself: `@count` in `def self.add` becomes `@@count`, and
    /// `attr_accessor` in `class << self` the methods it stands for.
    fn class_variables(&mut self, all: &[Vec<Tok>]) {
        let (ts, text) = (&all[0], self.text);
        let s = |i: usize| ts.get(i).map_or("", |t| self.t(t));
        let mut around: Vec<(usize, usize)> = blocks(text, ts).into_iter().filter(|(o, _)| matches!(s(*o), "def" | "class" | "module")).collect();
        around.sort();
        let inner = |i: usize| around.iter().rev().find(|(o, c)| *o < i && i < *c).copied();
        let single = |o: usize| s(o) == "class" && s(o + 1) == "<<";
        // Is this token in code that runs for the class?
        let on_class = |i: usize| match inner(i) {
            Some((d, _)) if s(d) == "def" => s(d + 2) == "." || inner(d).is_some_and(|c| single(c.0)),
            Some(_) => true,
            None => false,
        };
        let mut edits = vec![];
        let (mut used, mut set) = (vec![], HashSet::new());
        let owner = |i: usize| around.iter().rev().find(|(o, c)| *o < i && i < *c && s(*o) != "def" && !single(*o)).map(|o| o.0);
        for (n, stream) in all.iter().enumerate() {
            for t in stream.iter().filter(|t| t.kind == Kind::IVar && !self.t(t).starts_with("@@")) {
                let i = if n == 0 { ts.iter().position(|x| x.at == t.at) } else { ts.iter().rposition(|x| x.at.start <= t.at.start) };
                let Some((i, class)) = i.and_then(|i| Some((i, owner(i)?))) else { continue };
                if on_class(i) {
                    edits.push((t.at.start..t.at.start, "@".to_string()));
                    let key = (class, self.t(t)[1..].to_string());
                    if n == 0 && inner(i).is_some_and(|c| s(c.0) != "def") && s(i + 1) == "=" {
                        set.insert(key);
                    } else {
                        used.push(key);
                    }
                }
            }
        }
        for i in 0..ts.len() {
            if !matches!(s(i), "attr_accessor" | "attr_reader" | "attr_writer") || !inner(i).is_some_and(|c| single(c.0)) {
                continue;
            }
            let (mut j, mut names) = (i + 1, vec![]);
            while ts.get(j).is_some_and(|t| t.kind == Kind::Symbol) {
                names.push(s(j)[1..].to_string());
                j += 1 + (s(j + 1) == ",") as usize;
            }
            let Some(class) = owner(i).filter(|_| s(j) == "\n") else { continue };
            let pad = " ".repeat(ts[i].at.start - line_range(text, ts[i].at.start).start);
            let mut lines = vec![];
            for n in names {
                if s(i) != "attr_writer" {
                    lines.push(format!("def {n} = @@{n}"));
                }
                if s(i) != "attr_reader" {
                    lines.push(format!("def {n}=(value)\n{pad}  @@{n} = value\n{pad}end"));
                }
                used.push((class, n));
            }
            edits.push((ts[i].at.start..ts[j - 1].at.end, lines.join(&format!("\n{pad}"))));
        }
        // Each needs a first value in the class
        let mut first: BTreeMap<usize, Vec<String>> = BTreeMap::new();
        for (class, n) in used {
            let list = first.entry(class).or_default();
            if !set.contains(&(class, n.clone())) && !list.contains(&n) {
                list.push(n);
            }
        }
        for (class, names) in first {
            let line = line_range(text, ts[class].at.start);
            let pad = " ".repeat(ts[class].at.start - line.start + 2);
            // `@list ||= []` tells what the value is
            let start = |n: &str| {
                let at = (class..ts.len()).find(|i| s(*i).strip_prefix('@') == Some(n) && s(i + 1) == "||=");
                at.map_or("nil", |i| match (s(i + 2), s(i + 3)) {
                    ("[", "]") => "[]",
                    ("{", "}") => "{}",
                    _ => "nil",
                })
            };
            edits.push((line.end..line.end, names.iter().map(|n| format!("{pad}@@{n} = {}\n", start(n))).collect()));
        }
        self.edits.extend(edits);
    }

    /// `if __FILE__ == $0`: a Hesson program always starts with its own file.
    fn main_guard(&mut self, ts: &[Tok]) {
        let pairs = blocks(self.text, ts);
        for i in 0..ts.len() {
            let w: Vec<&str> = ts[i..].iter().take(5).map(|t| self.t(t)).collect();
            let guard = matches!(w[..], ["if", "__FILE__", "==", "$0" | "$PROGRAM_NAME", "\n"] | ["if", "$0" | "$PROGRAM_NAME", "==", "__FILE__", "\n"]);
            let Some(&end) = pairs.get(&i).filter(|_| guard) else { continue };
            if ts[i..end].iter().any(|t| self.t(t) == "else" && t.depth == ts[i].depth + 1) {
                continue;
            }
            let (head, tail) = (line_range(self.text, ts[i].at.start), line_range(self.text, ts[end].at.start));
            // Not inside text that goes over several lines
            let inside: HashSet<usize> = ts[i..end].iter().filter(|t| t.at.len() > 1 && matches!(t.kind, Kind::Str | Kind::Body))
                .flat_map(|t| line_of(self.text, t.at.start) + (t.kind == Kind::Str) as usize..=line_of(self.text, t.at.end - 1)).collect();
            let mut at = head.end;
            while at < tail.start {
                let l = line_range(self.text, at);
                let pad = self.text[l.clone()].len() - self.text[l.clone()].trim_start_matches(' ').len();
                if !inside.contains(&line_of(self.text, at)) && pad > 0 {
                    self.edit(at..at + pad.min(2), "");
                }
                at = l.end;
            }
            self.edit(head, "");
            self.edit(tail, "");
        }
    }

    /// `$1` and `$~` become a variable with the match.
    fn groups(&mut self, all: &[Vec<Tok>]) {
        let ts = &all[0];
        let pairs = blocks(self.text, ts);
        let mut done: HashSet<usize> = HashSet::new();
        for (s, stream) in all.iter().enumerate() {
            for (i, t) in stream.iter().enumerate() {
                let name = self.t(t);
                if t.kind != Kind::Global || !(name == "$~" || name[1..].parse::<u32>().is_ok_and(|n| n > 0)) {
                    continue;
                }
                // Where it is in the main code, also when it is inside a string
                let at = ts.iter().rposition(|x| x.at.start <= t.at.start).unwrap_or(0);
                let Some(ok) = self.source(ts, &pairs, at) else { continue };
                if !done.contains(&ok.0) {
                    done.insert(ok.0);
                    self.edits.extend(ok.1);
                }
                let m = self.found.clone();
                let asks = |t: Option<&Tok>, words: &[&str]| t.is_some_and(|t| words.contains(&self.t(t)));
                let before = i.checked_sub(1).and_then(|i| stream.get(i));
                let maybe = !asks(stream.get(i + 1), &[".", "==", "!="]) && asks(before, &["if", "unless", "elsif", "&&", "||", "!", "and", "or", "not", "while"]) || asks(stream.get(i + 1), &["||", "&&", "&.", "?", "and", "or"]) || asks(stream.get(i + 2), &["nil?"]);
                let new = if name == "$~" { m } else { format!("{m}[{}]{}", &name[1..], if maybe { "?" } else { "" }) };
                let bare = s > 0 && !self.text[..t.at.start].ends_with(['{', ' ', '(']);
                self.edit(t.at.clone(), if bare { format!("{{{new}}}") } else { new });
            }
        }
    }

    /// The match that a `$1` is about, and how to keep it in a variable.
    fn source(&self, ts: &[Tok], pairs: &HashMap<usize, usize>, at: usize) -> Option<(usize, Vec<Edit>)> {
        let m = &self.found;
        let s = |i: usize| ts.get(i).map_or("", |t| self.t(t));
        // `return $1 if line =~ /x/`
        let end = (at..ts.len()).find(|i| s(*i) == "\n").unwrap_or(ts.len());
        let modifier = (at..end).find(|i| s(*i) == "if").and_then(|i| (i..end).find(|j| s(*j) == "=~"));
        let start = ts[..at].iter().rposition(|t| self.t(t) == "def" && t.kind == Kind::Ident).unwrap_or(0);
        let places = modifier.into_iter().chain((start..at).rev());
        for i in places {
            // The block of a `gsub`
            if matches!(s(i), "gsub" | "sub" | "gsub!" | "sub!") && ts.get(i + 2).is_some_and(|t| t.kind == Kind::Regex) {
                let open = if s(i + 1) == "(" { i + 4 } else { i + 3 };
                if !pairs.get(&open).is_some_and(|c| *c > at) {
                    continue;
                }
                let o = ts[open].at.end;
                let edit = match s(open + 1) {
                    "|" if s(open + 3) == "|" => (ts[open + 2].at.end..ts[open + 2].at.end, format!(", {m}")),
                    "|" => continue,
                    _ => (o..o, format!(" |_, {m}|")),
                };
                return Some((i, vec![edit]));
            }
            if s(i) == "=~" {
                let (lo, hi) = (self.chain_back(ts, i)?, self.chain(ts, i + 1));
                // `/x/ =~ line` is the same
                let left = ts[i - 1].kind == Kind::Regex || ts[i - 1].kind == Kind::Const && ts.get(i + 1).is_some_and(|t| t.kind == Kind::Ident);
                let (of, re) = if left { (i + 1..hi + 1, lo..i) } else { (lo..i, i + 1..hi + 1) };
                let text = |r: Range<usize>| &self.text[ts[r.start].at.start..ts[r.end - 1].at.end];
                let alone = lo > 0 && matches!(s(lo - 1), "if" | "elsif" | "unless" | "while") && matches!(s(hi + 1), "\n" | "then" | "" | ";");
                let new = format!("{m} = {}.match({})", text(of), text(re));
                let new = if alone { new } else { format!("({new})") };
                return Some((i, vec![(ts[lo].at.start..ts[hi].at.end, new)]));
            }
            // `case line` and `when /x/`
            if s(i) == "when" && ts.get(i + 1).is_some_and(|t| t.kind == Kind::Regex) && s(i + 2) == "\n" {
                let case = (0..i).rev().find(|c| s(*c) == "case" && pairs.get(c).is_some_and(|e| *e > i))?;
                let e = (case..i).find(|e| s(*e) == "\n")?;
                if e != case + 2 || ts[case + 1].kind != Kind::Ident && ts[case + 1].kind != Kind::IVar {
                    return None;
                }
                let line = line_range(self.text, ts[i].at.start);
                let pad = " ".repeat(ts[i].at.start - line.start + 2);
                return Some((i, vec![(line.end..line.end, format!("{pad}{m} = {}.match({}).not_nil!\n", s(case + 1), s(i + 1)))]));
            }
        }
        None
    }

    /// Is the `]` at `i` the end of `list[0]`, and not of a list? A hash with a default always
    /// has an answer.
    fn index(&self, ts: &[Tok], i: usize) -> bool {
        let Some(o) = (1..i).rev().find(|o| ts[*o].depth == ts[i].depth && self.t(&ts[*o]) == "[") else { return false };
        let of = &ts[o - 1];
        if !of.value || of.at.end != ts[o].at.start || ts[o..i].iter().any(|t| matches!(self.t(t), "," | ".." | "...")) {
            return false;
        }
        let name = self.t(of);
        !ts.windows(6).any(|w| self.t(&w[0]) == name && matches!(self.t(&w[1]), "=" | "||=") && self.t(&w[2]) == "Hash" && matches!(self.t(&w[5]), "(" | "{" | "do"))
    }

    /// Does the code around `list.first` or `list[0]` expect that it can be nil? `i` is the last token.
    fn may_be_nil(&self, ts: &[Tok], i: usize) -> bool {
        let s = |i: usize| ts.get(i).map_or("", |t| self.t(t));
        if matches!(s(i + 1), "||" | "&&" | "&." | "==" | "!=" | "or" | "and") || s(i + 1) == "." && s(i + 2) == "nil?" {
            return true;
        }
        let ends = ts.get(i + 1).is_none_or(|t| t.kind == Kind::Line || t.kind == Kind::Comment || matches!(s(i + 1), ")" | ";" | "then" | "do"));
        let Some(lo) = self.chain_back(ts, i + 1).and_then(|l| l.checked_sub(1)).filter(|_| ends) else { return false };
        // `x = list.shift` with `case x`, `if x` or `return unless x` on the next line
        if s(lo) == "=" && lo > 0 && s(i + 1) == "\n" && ts[lo - 1].kind == Kind::Ident && (lo < 2 || matches!(s(lo - 2), "\n" | ";" | "|")) {
            let line = (i + 2..ts.len()).take_while(|j| s(*j) != "\n");
            if line.into_iter().any(|j| matches!(s(j), "case" | "if" | "unless" | "!") && s(j + 1) == s(lo - 1) && matches!(s(j + 2), "\n" | "then" | "&&" | "||" | "" | ";")) {
                return true;
            }
        }
        // `include? list.first`, `if list.first`, `case list.shift` and `while x = list.shift`
        let open = if s(lo) == "(" { lo.saturating_sub(1) } else { lo };
        matches!(s(open), "include?" | "if" | "unless" | "while" | "until" | "elsif" | "case" | "!" | "&&" | "||" | "not")
            || s(lo) == "=" && lo > 1 && ts[lo - 1].kind == Kind::Ident && (matches!(s(lo - 2), "if" | "while" | "until" | "elsif") || s(lo - 2) == "(" && lo > 2 && matches!(s(lo - 3), "if" | "while" | "until" | "elsif" | "&&"))
    }

    /// The last token of a value that starts here, such as `a.b(1)[2]`.
    fn chain(&self, ts: &[Tok], mut i: usize) -> usize {
        let s = |i: usize| ts.get(i).map_or("", |t| self.t(t));
        loop {
            if matches!(s(i + 1), "(" | "[") && ts[i + 1].at.start == ts[i].at.end {
                let d = ts[i + 1].depth;
                i = (i + 2..ts.len()).find(|j| ts[*j].depth == d && matches!(s(*j), ")" | "]")).unwrap_or(i + 1);
            } else if matches!(s(i + 1), "." | "&.") {
                i += 2;
            } else {
                return i;
            }
        }
    }
    /// The first token of a value that ends before `i`.
    fn chain_back(&self, ts: &[Tok], i: usize) -> Option<usize> {
        let s = |i: usize| self.t(&ts[i]);
        let mut j = i.checked_sub(1)?;
        loop {
            if matches!(s(j), ")" | "]") {
                let d = ts[j].depth;
                j = (0..j).rev().find(|k| ts[*k].depth == d && matches!(s(*k), "(" | "["))?;
                if j > 0 && ts[j - 1].value && ts[j - 1].at.end == ts[j].at.start {
                    j -= 1;
                    continue;
                }
            }
            if j > 1 && matches!(s(j - 1), "." | "&.") {
                j -= 2;
                continue;
            }
            return ts[j].value.then_some(j).or((s(j) == "(").then_some(j));
        }
    }
}

/// The rewrites that only need the text.
fn rewrite(text: &str) -> String {
    let mut text = text.replace("\r\n", "\n");
    let end = if text.starts_with("__END__\n") { Some(0) } else { text.find("\n__END__\n").map(|i| i + 1) };
    if let Some(i) = end {
        let data = text.split_off(i);
        let body = data.split_once('\n').map_or("", |d| d.1);
        let uses = lex(&text).iter().flatten().filter(|t| &text[t.at.clone()] == "DATA").count();
        let known: usize = ["DATA.read", "DATA.each_line", "DATA.readlines"].iter().map(|u| text.matches(u).count()).sum();
        if uses > 0 && uses == known && !body.lines().any(|l| l.trim() == "TEXT") {
            text = text.replace("DATA.readlines", "DATA.lines").replace("DATA.read", "DATA");
            let end = if body.ends_with('\n') { "" } else { "\n" };
            let top = if text.starts_with("#!") { text.find('\n').map_or(0, |n| n + 1) } else { 0 };
            text.insert_str(top, &format!("DATA = <<-'TEXT'\n{body}{end}TEXT\n\n"));
        } else {
            text.extend(data.lines().map(|l| format!("# {l}").trim_end().to_string() + "\n"));
        }
    }
    // Each step sees what the one before it made
    for step in 0..4 {
        let all = lex(&text);
        let used: HashSet<&str> = all.iter().flatten().filter(|t| t.kind == Kind::Ident).map(|t| &text[t.at.clone()]).collect();
        let found = ["m", "found", "match_data", "matched_text"].into_iter().find(|n| !used.contains(n)).unwrap_or("hsn_match").to_string();
        let mut s = Scan { text: &text, edits: vec![], found };
        match step {
            0 => s.groups(&all),
            1 => s.main_guard(&all[0]),
            2 => s.class_variables(&all),
            _ => all.iter().for_each(|ts| s.words(ts)),
        }
        text = apply(&text, s.edits);
    }
    text
}

/// Words that Hesson has no answer to.
fn report(text: &str, out: &mut Problems) {
    let all = lex(text);
    let own: HashSet<&str> = all[0].windows(2).filter(|w| &text[w[0].at.clone()] == "def").map(|w| &text[w[1].at.clone()]).collect();
    for ts in &all {
        for (i, t) in ts.iter().enumerate() {
            let s = &text[t.at.clone()];
            let line = line_of(text, t.at.start);
            let prev = i.checked_sub(1).map_or("", |i| &text[ts[i].at.clone()]);
            let next = ts.get(i + 1).map_or("", |t| &text[t.at.clone()]);
            match t.kind {
                Kind::Op if s == "*" && matches!(prev, "rescue" | "when") => out.add(line, format!("`{prev} *list` needs to know the list while it compiles; {}", if prev == "when" { "use `if list.include?(x)`" } else { "write the classes out" })),
                Kind::Const if s == "Array" && next == "(" && ts.get(i + 2).is_some_and(|t| t.kind != Kind::Const) => out.add(line, "`Array()` turns anything into a list; Hesson knows the type, so use the list itself, `[x]` or `x || []`".into()),
                Kind::Ident | Kind::Const if prev != "def" && !own.contains(s) => {
                    let list: &[(&str, &str)] = if t.kind == Kind::Const && !matches!(s, "BEGIN" | "END") { &REPORTED_CONSTS } else { &REPORTED };
                    let Some((_, why)) = list.iter().find(|r| r.0 == s) else { continue };
                    // `binding` and `catch` are ordinary names too
                    let called = match s {
                        "binding" => prev != "." && matches!(next, "." | ")"),
                        "catch" | "throw" | "trap" | "refine" | "undef" | "fork" | "eval" => prev != "." && !matches!(next, "=" | "." | ")" | "," | "]") || prev == "." && s == "eval",
                        "instance_eval" | "class_eval" | "module_eval" => s != "instance_eval" || ts.get(i + 1..i + 3).is_some_and(|n| n[0].kind == Kind::Str || next == "(" && !text[n[1].at.clone()].starts_with(['&', ')'])),
                        "BEGIN" | "END" => next == "{",
                        "DATA" => !text.starts_with("DATA = <<") && !text.contains("\nDATA = <<"),
                        _ => true,
                    };
                    if called && next != "=" {
                        out.add(line, format!("`{s}` {why}"));
                    }
                }
                Kind::Global => {
                    let why = match s {
                        "$~" | "$&" | "$`" | "$'" | "$+" => "is about the last match; keep the match in a variable: `if m = text.match(/x/)`".into(),
                        "$!" => "is the current exception; give it a name with `rescue => e`".into(),
                        "$?" => "is the result of the last command; `system` tells if it worked, and `Open3.capture2` gives the status".into(),
                        "$0" | "$PROGRAM_NAME" => "is not in Hesson; write the name of the program".into(),
                        _ if s[1..].parse::<u32>().is_ok() => "is about the last match; keep the match in a variable: `if m = text.match(/x/)`, and then `m[1]`".into(),
                        _ if s[1..].starts_with(|c: char| c.is_alphabetic() || c == '_') => format!("is a global variable, which Hesson does not have; use a class variable such as `@@{}`, or pass the value along", &s[1..]),
                        _ => "is not in Hesson".to_string(),
                    };
                    out.add(line, format!("`{s}` {why}"));
                }
                _ => {}
            }
        }
    }
}

/// Changes that an error asks for. None if a person has to look.
fn solve(text: &str, d: &Diag, at: usize) -> Option<Vec<Edit>> {
    // Ruby fills up the fields of a `Struct` with nil
    if let Some((given, wants)) = d.msg.strip_prefix("wrong number of arguments for `initialize`: given ").and_then(|r| r.split_once(", expected ")) {
        let missing = wants.parse::<usize>().ok()?.checked_sub(given.parse().ok()?)?;
        let all = lex(text);
        let ts = &all[0];
        let s = |i: usize| ts.get(i).map_or("", |t| &text[t.at.clone()]);
        let i = (0..ts.len()).find(|i| ts[*i].at.start >= at && ts[*i].kind == Kind::Const && s(i + 1) == "." && s(i + 2) == "new" && s(i + 3) == "(")?;
        if !text.contains(&format!("{} = Struct.new(", s(i))) || given == "0" {
            return None;
        }
        let end = (i + 4..ts.len()).find(|j| ts[*j].depth == ts[i + 3].depth && s(*j) == ")")?;
        return Some(vec![(ts[end].at.start..ts[end].at.start, ", nil".repeat(missing))]);
    }
    let name = d.msg.strip_prefix("undefined method `")?.strip_suffix("` for String")?;
    let all = lex(text);
    let ts = &all[0];
    let s = |i: usize| ts.get(i).map_or("", |t| &text[t.at.clone()]);
    let line = line_range(text, at);
    // The first of these on the line; after that is solved comes the next
    let i = (0..ts.len()).find(|i| ts[*i].at.start >= at && line.contains(&ts[*i].at.start) && s(*i) == name)
        .or_else(|| (0..ts.len()).find(|i| line.contains(&ts[*i].at.start) && s(*i) == name))?;
    // What holds the string: a variable at the start of a statement
    let concat = matches!(name, "concat" | "append");
    let target = if name == "<<" { i.checked_sub(1)? } else { i.checked_sub(2)? };
    let var = s(target);
    let starts = target == 0 || matches!(s(target - 1), "\n" | ";" | "{" | "|" | "then" | "else" | "do");
    if !starts || !matches!(ts[target].kind, Kind::Ident | Kind::IVar) {
        return None;
    }
    // A string that came in as an argument: the caller would not see the change
    if ts[target].kind == Kind::Ident {
        let def = ts[..target].iter().rposition(|t| &text[t.at.clone()] == "def" && t.kind == Kind::Ident);
        let end = def.and_then(|d| (d..ts.len()).find(|j| s(*j) == "\n"));
        if def.zip(end).is_some_and(|(d, e)| (d + 2..e).any(|j| s(j) == var || s(j).trim_end_matches(':') == var)) {
            return None;
        }
        let blocks = blocks(text, ts);
        if blocks.iter().any(|(o, c)| *o < target && target < *c && s(o + 1) == "|" && (o + 2..ts.len()).take_while(|j| s(*j) != "|").any(|j| s(j) == var)) {
            return None;
        }
    }
    let (lo, hi) = (ts[target].at.end, ts[i].at.end);
    let stop = (i..ts.len()).find(|j| ts[*j].depth == ts[i].depth && (matches!(s(*j), "\n" | ";" | "if" | "unless" | "while" | "until") || ts[*j].kind == Kind::Comment) || ts[*j].depth < ts[i].depth).unwrap_or(ts.len());
    if name == "<<" {
        let mut edits = vec![(lo..hi, " +=".to_string())];
        // `s << a << b`
        edits.extend((i + 1..stop).filter(|j| s(*j) == "<<" && ts[*j].depth == ts[i].depth).map(|j| (ts[j].at.clone(), "+".into())));
        return Some(edits);
    }
    if concat && s(i + 1) == "(" {
        let close = (i + 2..ts.len()).find(|j| ts[*j].depth == ts[i + 1].depth && s(*j) == ")")?;
        return Some(vec![(lo..ts[i + 1].at.end, " += ".into()), (ts[close].at.clone(), String::new())]);
    }
    // `s.upcase!`. Its result is nil if nothing changed, so it has to be a statement
    let base = name.strip_suffix('!')?;
    if matches!(s(stop), "if" | "unless") && stop == i {
        return None;
    }
    // A last line that is the result of a method or block is fine: that is rarely used
    Some(vec![(ts[target].at.end..ts[i].at.end, format!(" = {var}.{base}"))])
}

/// Checks the text as if it were in the file.
fn examine(path: &Path, text: &str) -> Result<hesson_typeck::hir::Program, Box<(Diag, SourceMap)>> {
    let real = canonical(path).unwrap_or_else(|e| fail(format!("cannot read {}: {e}", path.display())));
    let l = analyse::caught(|| load(path, &[], HashMap::from([(real, text.to_string())])))?;
    check(Input { sm: l.sm, prelude: l.prelude, user: l.user, notes: false, probe: None }).map_err(|e| Box::new((e.diag, e.sm)))
}

/// The lines around an error that the next check should do without: the inside of a method, or
/// else a whole statement. With the lines, whether it is a method.
fn region(text: &str, at: usize) -> (Range<usize>, bool) {
    let all = lex(text);
    let ts = &all[0];
    let pairs = blocks(text, ts);
    let line = |i: usize| line_of(text, ts[i].at.start);
    let here = line_of(text, at);
    let around = |want: &dyn Fn(&str) -> bool| {
        pairs.iter().filter(|(o, c)| want(&text[ts[**o].at.clone()]) && line(**o) <= here && here <= line(**c)).min_by_key(|(o, c)| line(**c) - line(**o)).map(|(o, c)| line(*o)..line(*c) + 1)
    };
    if let Some(r) = around(&|s| s == "def").filter(|r| r.len() > 2 && r.start < here && here + 1 < r.end) {
        return (r.start + 1..r.end - 1, true);
    }
    // `class A < B` with a `B` that is not there
    if let Some(r) = around(&|s| matches!(s, "class" | "module")).filter(|r| r.start == here) {
        return (r, false);
    }
    // The largest construct here that is not a class
    let mut r = here..here + 1;
    loop {
        let bigger = pairs.iter().filter(|(o, _)| !matches!(&text[ts[**o].at.clone()], "class" | "module"))
            .map(|(o, c)| line(*o)..line(*c) + 1).find(|p| p.start < r.end && r.start < p.end && (p.start < r.start || p.end > r.end));
        match bigger {
            Some(p) => r = p.start.min(r.start)..p.end.max(r.end),
            None => break,
        }
    }
    // A statement that goes on below, or started above
    let mut on: HashSet<usize> = HashSet::new();
    let mut open: Vec<usize> = vec![];
    for (i, t) in ts.iter().enumerate() {
        let s = &text[t.at.clone()];
        if t.kind == Kind::Op && matches!(s, "(" | "[") {
            open.push(line(i));
        } else if t.kind == Kind::Op && matches!(s, ")" | "]") {
            if let Some(o) = open.pop().filter(|o| *o < line(i)) {
                on.extend(o..line(i));
            }
        } else if t.kind == Kind::Line {
            let last = ts[..i].last().filter(|p| !p.value && p.kind != Kind::Line && p.kind != Kind::Comment);
            let goes_on = last.is_some_and(|p| matches!(&text[p.at.clone()], "if" | "unless" | "and" | "or" | "not" | "," | "=" | "&&" | "||" | "+" | "-" | "*" | "?" | ":" | "==" | "<<" | "=>" | "+=" | "||=") || p.kind == Kind::Label);
            let below = ts[i + 1..].iter().find(|t| t.kind != Kind::Line && t.kind != Kind::Comment).is_some_and(|t| matches!(&text[t.at.clone()], "." | "&."));
            if goes_on || below {
                on.insert(line(i));
            }
        } else if text[..t.at.start].ends_with(".\n") || i > 0 && text[ts[i - 1].at.end..t.at.start].contains('\n') {
            on.extend(line(i - 1)..line(i));
        }
    }
    while on.contains(&(r.end - 1)) {
        r.end += 1;
    }
    while r.start > 1 && on.contains(&(r.start - 1)) {
        r.start -= 1;
    }
    // Text over several lines
    for t in ts.iter().filter(|t| matches!(t.kind, Kind::Str | Kind::Body)) {
        let (a, b) = (line_of(text, t.at.start), line_of(text, t.at.end - 1));
        if a < r.end && r.start <= b {
            r = r.start.min(a)..r.end.max(b + 1);
        }
    }
    (r, false)
}

/// The text without what is known to be wrong, with the same number of lines.
fn without(text: &str, bad: &[(Range<usize>, bool)]) -> String {
    text.lines().enumerate().map(|(i, l)| {
        let n = i + 1;
        match bad.iter().find(|b| b.0.contains(&n)) {
            Some((r, true)) if r.start == n => "raise \"\"\n".to_string(),
            Some(_) => "\n".into(),
            None => format!("{l}\n"),
        }
    }).collect()
}

/// Names that code gives a meaning. If that is left out, errors about them mean nothing.
fn given(text: &str, out: &mut HashSet<String>) {
    for ts in lex(text) {
        out.extend(ts.iter().filter(|t| matches!(t.kind, Kind::Ident | Kind::Const | Kind::IVar)).map(|t| text[t.at.clone()].to_string()));
    }
}

/// Variables and constants that code gives a value, or changes. Without that code, what the
/// compiler says about their types is not worth much.
fn changed(text: &str, part: &str, out: &mut HashSet<String>) {
    let sets = |s: &str, ts: &[Tok], i: usize| {
        ts.get(i + 1).is_some_and(|t| matches!(&s[t.at.clone()], "=" | "||=" | "+=" | "-=" | "&&=" | "*=") || &s[t.at.clone()] == "," && ts[i].kind != Kind::Const)
    };
    let all = lex(text);
    let variables: HashSet<&str> = all.iter().flat_map(|ts| (0..ts.len()).filter(|i| matches!(ts[*i].kind, Kind::Ident | Kind::IVar | Kind::Const) && sets(text, ts, *i)).map(|i| &text[ts[i].at.clone()])).collect();
    for ts in lex(part) {
        for (i, t) in ts.iter().enumerate() {
            let s = &part[t.at.clone()];
            let starts = i == 0 || matches!(&part[ts[i - 1].at.clone()], "\n" | ";" | "do" | "|" | "{" | "then");
            if variables.contains(s) && (starts || sets(part, &ts, i)) {
                out.insert(s.to_string());
            }
        }
    }
}

/// Statements outside methods that call a method which was left out.
fn callers(text: &str, bad: &[(Range<usize>, bool)]) -> Vec<(Range<usize>, bool)> {
    let all = lex(text);
    let ts = &all[0];
    let s = |t: &Tok| &text[t.at.clone()];
    let line = |t: &Tok| line_of(text, t.at.start);
    let names: HashSet<&str> = bad.iter().filter(|b| b.1).filter_map(|b| {
        let d = ts.iter().rposition(|t| s(t) == "def" && line(t) < b.0.start)?;
        Some(s(ts.get(if ts.get(d + 2).is_some_and(|t| s(t) == ".") { d + 3 } else { d + 1 })?))
    }).collect();
    let inside: Vec<Range<usize>> = blocks(text, ts).iter().filter(|(o, _)| matches!(s(&ts[**o]), "def" | "class" | "module")).map(|(o, c)| *o..*c).collect();
    let mut out: Vec<(Range<usize>, bool)> = vec![];
    for (i, t) in ts.iter().enumerate() {
        if t.kind == Kind::Ident && names.contains(s(t)) && !inside.iter().any(|r| r.contains(&i)) {
            let r = region(text, t.at.start);
            if !out.contains(&r) {
                out.push(r);
            }
        }
    }
    out
}

fn explain(d: &Diag, name: &str, line: &str) -> String {
    if let Some(file) = d.msg.strip_prefix("cannot find ").and_then(|f| f.strip_suffix(".hsn")) {
        if line.contains("\"./") || line.contains("'./") || line.contains("\"../") || line.contains("'../") {
            return format!("this file has to be converted too: `hsn convert {file}.rb`");
        }
        if d.help.is_none() {
            return "this is part of a gem or of Ruby itself, which Hesson cannot use; look for a crate that does the same".into();
        }
        let help = d.help.as_deref().and_then(|h| h.split_once("; ")).map_or("", |h| h.1);
        let file = file.rsplit('/').next().unwrap_or(file);
        return format!("`{file}` is not a library of Hesson; {help}");
    }
    if name.ends_with('!') && d.msg.ends_with("for String") || d.msg == "undefined method `<<` for String" {
        return "strings never change in Hesson; return the new text from this method, and assign it where it is called".into();
    }
    format!("{}{}", d.msg, d.help.as_ref().map_or(String::new(), |h| format!("; {h}")))
}

/// `hsn convert app.rb`
pub fn run(file: &str, out: Option<String>) {
    let path = Path::new(file);
    if path.is_dir() {
        fail(format!("{file} is a folder; `hsn convert` takes one file at a time"));
    }
    let bytes = std::fs::read(path).unwrap_or_else(|e| fail(format!("cannot read {file}: {e}")));
    let source = String::from_utf8(bytes).unwrap_or_else(|_| fail(format!("{file} is not UTF-8 text")));
    if path.extension().is_some_and(|e| e == "hsn") {
        fail(format!("{file} is a Hesson file already"));
    }
    let out = out.map_or_else(|| path.with_extension("hsn"), Into::into);
    if out.exists() {
        fail(format!("{} exists already; remove it, or choose another name with `-o`", out.display()));
    }
    let mut text = rewrite(&source);
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    // The compiler looks for other files next to this one
    if let Err(e) = std::fs::write(&out, &text) {
        fail(format!("cannot write {}: {e}", out.display()));
    }
    let mut problems = Problems::default();
    report(&text, &mut problems);
    let mut tainted: HashSet<String> = HashSet::new();
    let (mut bad, mut gone): (Vec<(Range<usize>, bool)>, HashSet<String>) = (vec![], HashSet::new());
    let lines: Vec<&str> = text.lines().collect();
    for line in problems.0.keys() {
        let at: usize = lines[..line - 1].iter().map(|l| l.len() + 1).sum();
        let (r, method) = region(&text, at);
        let part = lines[r.start - 1..(r.end - 1).min(lines.len())].join("\n");
        given(&part, &mut gone);
        changed(&text, &part, &mut tainted);
        bad.push((r, method));
    }
    let mut program = None;
    let mut more = true;
    let mut calls: Vec<(Range<usize>, bool)> = vec![];
    for _ in 0..300 {
        let (d, sm) = *match examine(&out, &without(&text, &[&calls[..], &bad].concat())) {
            Ok(p) => {
                // What comes after a call of a method that was left out was not checked
                let new = callers(&text, &bad);
                if !bad.is_empty() && new != calls {
                    for r in &new {
                        let part: Vec<&str> = text.lines().skip(r.0.start - 1).take(r.0.len()).collect();
                        given(&part.join("\n"), &mut gone);
                    }
                    calls = new;
                    continue;
                }
                program = Some(p);
                more = false;
                break;
            }
            Err(e) => e,
        };
        let span = sm.origin(d.place(&sm).0);
        let ours = canonical(Path::new(&sm.file(span.file).name)).ok() == canonical(&out).ok();
        if !ours {
            problems.add(1, format!("{} has an error: {}", sm.file(span.file).name, d.msg));
            break;
        }
        let (line, column) = sm.line_col(span);
        let start: usize = text.lines().take(line - 1).map(|l| l.len() + 1).sum();
        let at = text[start.min(text.len())..].char_indices().nth(column - 1).map_or(text.len(), |c| start + c.0);
        if let Some(edits) = solve(&text, &d, at) {
            text = apply(&text, edits);
            continue;
        }
        let quoted = d.msg.split('`').nth(1).unwrap_or("").to_string();
        let here = text.lines().nth(line - 1).unwrap_or("");
        let uses_gone = lex(here).iter().flatten().any(|t| tainted.contains(&here[t.at.clone()]));
        let echo = uses_gone || d.msg.contains("Never") || d.msg.starts_with("undefined ") && !d.msg.contains("` for ") && gone.contains(&quoted);
        if !echo {
            problems.add(line, explain(&d, &quoted, text.lines().nth(line - 1).unwrap_or("")));
        }
        let (r, method) = region(&text, at);
        if bad.iter().any(|b| b.0 == r) {
            break;
        }
        let part = text.lines().skip(r.start - 1).take(r.len()).collect::<Vec<_>>().join("\n");
        given(&part, &mut gone);
        changed(&text, &part, &mut tainted);
        bad.push((r, method));
    }
    if let Err(e) = std::fs::write(&out, &text) {
        fail(format!("cannot write {}: {e}", out.display()));
    }
    show(&out, &text, &problems, more);
    if let Some(p) = program {
        unused(&p, &out, bad.is_empty());
    }
    if can_raise(&text) {
        println!("\nWhere `list[9]`, `hash[:x]`, `first` or `shift` finds nothing, Ruby gives nil and Hesson raises an error.\nWrite `list[9]?`, `hash[:x]?`, `first?` or `shift?` where the program counts on nil.");
    }
}

/// Where the program stops in Hesson and goes on with nil in Ruby.
fn can_raise(text: &str) -> bool {
    let all = lex(text);
    let scan = Scan { text, edits: vec![], found: String::new() };
    all.iter().any(|ts| (1..ts.len()).any(|i| {
        let next = ts.get(i + 1).map_or("", |t| scan.t(t));
        match scan.t(&ts[i]) {
            "first" | "last" | "shift" | "pop" | "min" | "max" => matches!(scan.t(&ts[i - 1]), "." | "&.") && !matches!(next, "?" | "(" | "="),
            "]" => !matches!(next, "?" | "=" | "+=" | "||=") && !text[ts[i].at.end..].starts_with('?') && scan.index(ts, i),
            _ => false,
        }
    }))
}

fn show(out: &Path, text: &str, problems: &Problems, more: bool) {
    let name = out.display();
    println!("Wrote {name}");
    let n = problems.0.len();
    if n == 0 {
        return;
    }
    println!("\n{}", if n == 1 { "One line needs your attention:".to_string() } else { format!("{n} lines need your attention:") });
    let bold = if color() { ("\x1b[1m", "\x1b[0m") } else { ("", "") };
    let lines: Vec<&str> = text.lines().collect();
    for (line, why) in &problems.0 {
        println!("\n{}{name}:{line}{}  {}", bold.0, bold.1, lines.get(line - 1).unwrap_or(&"").trim());
        why.iter().for_each(|w| println!("  {w}"));
    }
    println!("\nAfter you changed these, `hsn check {name}` tells if there is more{}.", if more { ", because not everything could be checked" } else { "" });
}

/// Methods that nothing in the file calls have not been checked.
fn unused(p: &hesson_typeck::hir::Program, out: &Path, complete: bool) {
    let ours = |s: hesson_syntax::Span| canonical(Path::new(&p.sm.file(p.sm.origin(s).file).name)).ok() == canonical(out).ok();
    let used: HashSet<_> = p.insts.iter().filter_map(|i| i.def.as_ref()).map(|d| d.span).collect();
    let mut list: Vec<(u32, String)> = vec![];
    for d in p.funcs.values().flatten() {
        list.push((d.span.lo, d.name.clone()));
    }
    for c in &p.classes {
        list.extend(c.sdefs.iter().filter(|d| ours(d.span) && !used.contains(&d.span)).map(|d| (d.span.lo, format!("{}.{}", c.name, d.name))));
        list.extend(c.defs.iter().filter(|d| ours(d.span) && !used.contains(&d.span) && d.name != "initialize").map(|d| (d.span.lo, format!("{}#{}", c.name, d.name))));
    }
    let free: HashSet<u32> = p.funcs.values().flatten().filter(|d| ours(d.span) && !used.contains(&d.span)).map(|d| d.span.lo).collect();
    list.retain(|(lo, n)| n.contains(['.', '#']) || free.contains(lo));
    list.sort();
    list.dedup();
    if complete && list.is_empty() {
        println!("It has no errors. `hsn run {}` runs it.", out.display());
    } else if complete {
        println!("The code that runs has no errors.");
    }
    if !list.is_empty() && complete {
        let names: Vec<&str> = list.iter().take(8).map(|l| l.1.as_str()).collect();
        let rest = if list.len() > 8 { format!(" and {} more", list.len() - 8) } else { String::new() };
        println!("\nNothing in this file calls {}{rest}.\nHesson checks a method when something calls it, or when you give its parameters types.", names.join(", "));
    }
}
