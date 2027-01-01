//! `hsn doc`: a page about the classes and methods of a program, made from its comments, or
//! the answer to `hsn doc String#center` in the terminal.
use crate::{analyse, fail, project, Loader, LIBS, PRELUDE, REGEXP, SPEC};
use hesson_syntax::ast::{Def, Expr, ExprKind, Vis};
use hesson_syntax::{SourceMap, Span};
use hesson_typeck::hir::{Program, Ty, OBJECT};
use hesson_typeck::{check, Input};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write;
use std::path::{Path, PathBuf};
use std::rc::Rc;

const PAGE: &str = include_str!("doc.html");
/// Tells a page made by this command from one that someone wrote
const MARK: &str = "<meta name=\"generator\" content=\"hsn doc\">";

/// Part of the language, so there is no source with a comment: class, signature, explanation.
const BUILT_IN: &[(&str, &str, &str)] = &[
    ("", "raise(message : String)", "Raises a `RuntimeError`."),
    ("", "raise(error : Exception)", ""),
    ("", "raise(kind, message : String)", "`raise ArgumentError, \"too small\"` is the same as `raise ArgumentError.new(\"too small\")`."),
    ("", "loop(&)", "Runs the block until `break`. The value after `break` is the result."),
    ("", "block_given?", "Did the caller of this method give a block? The compiler knows the answer for each call."),
    ("", "proc(&block)", "A block as a value: `double = proc { |x : Int| x * 2 }`, and then `double.call(4)`. It is the same as `->(x : Int) { x * 2 }`."),
    ("", "lambda(&block)", "The same as `proc`."),
    ("", "format(pattern : String, *values) : String", "Fills in values: `format(\"%05.1f\", 3.14159)` is `\"003.1\"`. `\"%05.1f\" % 3.14159` does the same. The compiler checks the values against the pattern."),
    ("", "require(name : String)", "Loads a file (`require \"./tools\"`), a library of Hesson (`require \"json\"`) or a crate from `Hesson.toml` (`require \"regex\"`)."),
    ("Object", "is_a?(type) : Bool", "Is this an object of the class, or of one below it? After `if x.is_a?(Int)` the compiler knows that `x` is an `Int`."),
    ("Object", "nil? : Bool", "After `unless x.nil?` the compiler knows that `x` is there."),
    ("Object", "not_nil!", "The value without the `?` in its type. Raises a `NilError` if it is nil."),
    ("Object", "class : Class", ""),
    ("Object", "respond_to?(name : Symbol) : Bool", "Does it have this method? For a value of several types, the compiler only keeps the ones that do."),
    ("String", "%(values) : String", "Fills in values: `\"%s is %d\" % [\"Ann\", 41]`. See `format`."),
];

#[derive(Default)]
struct Entry {
    name: String,
    /// One for each version of the method
    signatures: Vec<Signature>,
    text: String,
}

#[derive(Clone, Default, PartialEq)]
struct Signature {
    text: String,
    /// The type of the result, if the compiler worked it out
    found: Option<String>,
}

#[derive(Default)]
struct Section {
    name: String,
    /// `class Circle < Shape`
    head: String,
    text: String,
    /// The library it needs, for `require`
    library: Option<String>,
    /// Classes and modules that have more methods for it
    above: Vec<String>,
    constants: Vec<Entry>,
    macros: Vec<Entry>,
    /// Called on the class, and on its objects
    own: Vec<Entry>,
    methods: Vec<Entry>,
}

impl Section {
    fn is_empty(&self) -> bool {
        self.text.is_empty() && self.lists().iter().all(|l| l.1.is_empty())
    }
    fn lists(&self) -> [(&'static str, &Vec<Entry>, &'static str); 4] {
        [("Constants", &self.constants, "::"), ("Macros", &self.macros, "."), ("Class methods", &self.own, "."), ("Methods", &self.methods, "#")]
    }
}

/// The comment right above a line, without the `#`.
fn comment(sm: &SourceMap, at: Span) -> String {
    let at = sm.origin(at);
    let mut line = sm.line_col(at).0;
    let mut out: Vec<&str> = vec![];
    while line > 1 {
        let Some(t) = sm.line_text(at.file, line - 1).trim_start().strip_prefix('#') else { break };
        if t.starts_with('!') {
            break;
        }
        out.push(t.strip_prefix(' ').unwrap_or(t));
        line -= 1;
    }
    out.reverse();
    tidy(&out)
}

fn tidy(lines: &[&str]) -> String {
    let lines: Vec<&str> = lines.iter().copied().filter(|l| !l.starts_with("----")).collect();
    lines.join("\n").trim_matches('\n').trim_end().to_string()
}

/// The comment that a file starts with.
fn intro(text: &str) -> String {
    let lines: Vec<&str> = text.lines().skip_while(|l| l.starts_with("#!")).map_while(|l| l.strip_prefix('#')).map(|l| l.strip_prefix(' ').unwrap_or(l)).collect();
    tidy(&lines)
}

/// What a definition says from its name up to its body: `add(a, b : Int = 1) : Int`.
fn signature(text: &str) -> String {
    let (mut depth, mut out, mut quote, mut last) = (0, String::new(), None, ' ');
    for (i, c) in text.char_indices() {
        if let Some(q) = quote {
            if c == q && last != '\\' {
                quote = None;
            }
        } else {
            match c {
                '"' | '\'' => quote = Some(c),
                '(' | '[' | '{' => depth += 1,
                ')' | ']' | '}' => depth -= 1,
                '\n' | ';' if depth <= 0 => break,
                // The body, and not `name=` or `==`
                '=' if depth <= 0 && last == ' ' && text[i + 1..].starts_with([' ', '\n']) => break,
                '#' if depth <= 0 && last == ' ' => break,
                _ => {}
            }
        }
        if c.is_whitespace() {
            if !out.ends_with([' ', '(']) {
                out.push(' ');
            }
        } else if c != '@' || quote.is_some() {
            out.push(c);
        }
        last = c;
    }
    out.trim_end().replace(" )", ")").replace(",)", ")")
}

/// A type as the error messages write it.
fn show(p: &Program, t: &Ty) -> Option<String> {
    let all = |v: &[Ty]| v.iter().map(|t| show(p, t)).collect::<Option<Vec<_>>>();
    Some(match t {
        Ty::Var(_) | Ty::Void | Ty::Never | Ty::Meta(_) => return None,
        Ty::Nil => "Nil".into(),
        Ty::Con(c, _) | Ty::Exact(c, _) if p.classes[*c].name.starts_with("__") || p.classes[*c].name.ends_with("__") => return None,
        Ty::Con(c, a) | Ty::Exact(c, a) if a.is_empty() => p.classes[*c].name.clone(),
        Ty::Con(c, a) | Ty::Exact(c, a) => format!("{}({})", p.classes[*c].name, all(a)?.join(", ")),
        Ty::Opt(t) => match &**t {
            Ty::Union(_) | Ty::Proc(..) => format!("({})?", show(p, t)?),
            t => format!("{}?", show(p, t)?),
        },
        Ty::Union(a) => all(a)?.join(" | "),
        Ty::Tuple(a) => format!("{{{}}}", all(a)?.join(", ")),
        Ty::Proc(a, r) => format!("({}) -> {}", all(a)?.join(", "), show(p, r)?),
    })
}

struct Maker<'a> {
    p: &'a Program,
    /// Files to describe, with the library they are
    files: HashMap<u32, Option<String>>,
    /// The results that the compiler worked out, by where the method is
    results: HashMap<Span, HashSet<Option<String>>>,
    sections: BTreeMap<String, Section>,
}

impl Maker<'_> {
    fn ours(&self, s: Span) -> bool {
        self.files.contains_key(&self.p.sm.origin(s).file)
    }

    fn section(&mut self, name: &str) -> &mut Section {
        self.sections.entry(name.into()).or_insert_with(|| Section { name: name.into(), ..Section::default() })
    }

    /// Adds a version of something to what has its name already.
    fn put(list: &mut Vec<Entry>, name: &str, s: Signature, text: String) {
        if let Some(e) = list.iter_mut().find(|e| e.name == name) {
            if !e.signatures.contains(&s) {
                e.signatures.push(s);
            }
            if !text.is_empty() && !e.text.contains(&text) {
                e.text = format!("{}\n\n{text}", e.text).trim_start().into();
            }
        } else {
            list.push(Entry { name: name.into(), signatures: vec![s], text });
        }
    }

    fn def(&self, d: &Rc<Def>, class: Option<&str>) -> Option<(String, Signature, String)> {
        if d.name.starts_with("__") || d.vis != Vis::Public || !self.ours(d.span) {
            return None;
        }
        let sm = &self.p.sm;
        let all = &sm.file(d.span.file).text;
        let from = &all[d.span.lo as usize..];
        let shown = d.name.trim_end_matches("-@");
        // The span can start at `def`. An alias has another name than the method it points at
        let start = from.find('\n').map_or(from, |n| &from[..n]).find(shown).filter(|_| !shown.is_empty()).map(|i| i + shown.len());
        let rest = match start {
            Some(i) => signature(&from[i..]),
            None => signature(&all[d.span.hi as usize..]),
        };
        let new = d.name == "initialize";
        let name = if new { "new" } else { &d.name };
        let found = match &d.ret {
            Some(_) => None,
            None if new || d.name.ends_with('=') => None,
            None => self.results.get(&d.span).filter(|r| r.len() == 1).and_then(|r| r.iter().next().cloned().flatten()),
        };
        let text = match class {
            Some(c) if new => format!("{c}.new{rest}"),
            Some(c) if d.on_self => format!("{c}.{name}{rest}"),
            _ => format!("{name}{rest}"),
        };
        Some((name.into(), Signature { text, found }, comment(sm, d.span)))
    }

    /// Constants, macros and the comments of classes, which only the source has.
    fn source(&mut self, body: &[Expr], outer: &str) {
        for e in body {
            match &e.kind {
                ExprKind::Class(c) if self.ours(c.span) => {
                    let name = if outer.is_empty() { c.name.clone() } else { format!("{outer}::{}", c.name) };
                    let text = comment(&self.p.sm, e.span);
                    if let Some(s) = self.sections.get_mut(&name).filter(|s| s.text.is_empty()) {
                        s.text = text;
                    }
                    self.source(&c.body, &name);
                }
                ExprKind::Assign(t, v) => {
                    let ExprKind::Const(n) = &t.kind else { continue };
                    let value = self.p.sm.text(v.span);
                    let mut short: String = value.lines().next().unwrap_or("").chars().take(70).collect();
                    if short.len() < value.len() {
                        short.push_str(" ...");
                    }
                    let (s, text) = (Signature { text: if value.contains("__") { n.clone() } else { format!("{n} = {short}") }, found: None }, comment(&self.p.sm, e.span));
                    if !n.starts_with("__") && self.ours(e.span) {
                        Self::put(&mut self.section(outer).constants, n, s, text);
                    }
                }
                ExprKind::Macro(m) if !m.name.starts_with("__") && self.ours(m.span) && !matches!(m.name.as_str(), "inherited" | "included" | "method_missing" | "finished" | "method_added") => {
                    let f = &self.p.sm.file(e.span.file).text[e.span.lo as usize..];
                    let rest = f.split_once(&m.name).map_or("", |r| r.1);
                    let (s, text) = (Signature { text: format!("{}{}", m.name, signature(rest)), found: None }, comment(&self.p.sm, e.span));
                    Self::put(&mut self.section(outer).macros, &m.name, s, text);
                }
                _ => {}
            }
        }
    }

    fn classes(&mut self) {
        for c in &self.p.classes {
            if c.name.split("::").any(|n| n.starts_with("__") || n.ends_with("__")) {
                continue;
            }
            let mut s = Section { name: c.name.clone(), ..Section::default() };
            let own = self.ours(c.span);
            for (list, defs) in [(&mut s.own, &c.sdefs), (&mut s.methods, &c.defs)] {
                for d in defs {
                    if c.module && d.name == "initialize" || c.abstract_ && d.name == "initialize" {
                        continue;
                    }
                    if let Some((n, sig, text)) = self.def(d, Some(&c.name)).filter(|_| d.name != "initialize") {
                        Self::put(list, &n, sig, text);
                    }
                }
            }
            for d in c.defs.iter().filter(|d| d.name == "initialize" && !c.module && !c.abstract_) {
                if let Some((n, sig, text)) = self.def(d, Some(&c.name)) {
                    Self::put(&mut s.own, &n, sig, text);
                }
            }
            if let Some(i) = s.own.iter().position(|e| e.name == "new") {
                let new = s.own.remove(i);
                s.own.insert(0, new);
            }
            let bare = s.is_empty();
            if bare && !own {
                continue;
            }
            let params = if c.params.is_empty() { String::new() } else { format!("({})", c.params.join(", ")) };
            let parent = c.parent.filter(|p| *p != OBJECT).map(|p| self.p.classes[p].name.clone());
            s.head = format!("{}{} {}{params}", if c.abstract_ { "abstract " } else { "" }, if c.module { "module" } else { "class" }, c.name);
            if let Some(p) = parent.as_ref().filter(|_| own) {
                write!(s.head, " < {p}").unwrap();
            }
            s.above = parent.into_iter().chain(c.includes.iter().map(|i| self.p.classes[i.0].name.clone())).filter(|n| !n.contains("__")).collect();
            if own {
                s.text = comment(&self.p.sm, c.span);
                s.library = self.files[&self.p.sm.origin(c.span).file].clone();
            }
            self.sections.insert(c.name.clone(), s);
        }
    }

    fn top(&mut self) {
        let mut defs: Vec<&Rc<Def>> = self.p.funcs.values().flatten().collect();
        defs.sort_by_key(|d| (d.span.file, d.span.lo));
        let found: Vec<_> = defs.into_iter().filter_map(|d| self.def(d, None)).collect();
        for (n, sig, text) in found {
            Self::put(&mut self.section("").methods, &n, sig, text);
        }
    }
}

/// Everything that can be described in these files.
fn sections(p: &Program, trees: &[Vec<Expr>], files: HashMap<u32, Option<String>>) -> Vec<Section> {
    let mut results: HashMap<Span, HashSet<Option<String>>> = HashMap::new();
    for i in p.insts.iter().filter(|i| i.body.is_some()) {
        if let Some(d) = &i.def {
            results.entry(d.span).or_default().insert(show(p, &i.ret));
        }
    }
    let mut m = Maker { p, files, results, sections: BTreeMap::new() };
    m.classes();
    m.top();
    trees.iter().for_each(|t| m.source(t, ""));
    // The comment at the top of a file is about its first class, if that has none
    for (f, lib) in m.files.clone() {
        let first = p.classes.iter().filter(|c| c.span.file == f && !c.name.contains("::") && lib.is_some()).min_by_key(|c| c.span.lo);
        if let Some(s) = first.and_then(|c| m.sections.get_mut(&c.name)).filter(|s| s.text.is_empty()) {
            s.text = intro(&p.sm.file(f).text);
            // It starts with the `require`, which the page shows by itself
            if let Some(rest) = s.text.strip_prefix(&format!("`require \"{}\"`", lib.as_deref().unwrap_or(""))) {
                let rest = rest.trim_start_matches([':', ' ', '\n']);
                let mut c = rest.chars();
                s.text = c.next().map_or(String::new(), |a| a.to_uppercase().collect::<String>() + c.as_str());
            }
        }
    }
    if let Some(s) = m.sections.get_mut("") {
        s.head = "Methods and macros for everywhere".into();
    }
    m.sections.into_values().filter(|s| !(s.is_empty() && s.head.is_empty())).collect()
}

fn checked(l: Loader) -> (Program, Vec<Vec<Expr>>) {
    let trees: Vec<Vec<Expr>> = l.prelude.iter().chain(&l.user).cloned().collect();
    match check(Input { sm: l.sm, prelude: l.prelude, user: l.user, notes: false, probe: None }) {
        Ok(p) => (p, trees),
        Err(e) => {
            analyse::stop(&e.diag, &e.sm);
            std::process::exit(1)
        }
    }
}

/// The classes and methods that come with Hesson.
fn library() -> Vec<Section> {
    let mut l = Loader::default();
    let ast = l.internal("<prelude>", PRELUDE);
    l.prelude.push(ast);
    for (n, _) in LIBS.iter().filter(|l| l.0 != "ruby") {
        l.library(n);
    }
    for (n, text) in [("<regexp>", REGEXP), ("<spec>", SPEC)] {
        let ast = l.internal(n, text);
        l.prelude.push(ast);
    }
    let (p, trees) = checked(l);
    let files = p.sm.files.iter().enumerate().filter(|(_, f)| f.internal && f.name.starts_with('<') && f.name != "<spec>").map(|(i, f)| {
        let n = f.name.trim_matches(['<', '>']);
        (i as u32, LIBS.iter().any(|l| l.0 == n).then(|| n.to_string()))
    }).collect();
    let mut all = sections(&p, &trees, files);
    for (class, sig, text) in BUILT_IN {
        let Some(s) = all.iter_mut().find(|s| s.name == *class) else { continue };
        let name = sig.split(['(', ' ']).next().unwrap_or(sig);
        Maker::put(&mut s.methods, name, Signature { text: sig.to_string(), found: None }, text.to_string());
    }
    all
}

/// The program and the files it requires.
fn program(entry: &Path) -> Vec<Section> {
    let l = crate::load(entry, &[], HashMap::new());
    let (p, trees) = checked(l);
    let files = p.sm.files.iter().enumerate().filter(|(_, f)| !f.internal && f.expanded_from.is_none() && f.name.ends_with(".hsn") && !f.name.contains("/bindings/")).map(|(i, _)| (i as u32, None)).collect();
    sections(&p, &trees, files)
}

// ---- in the terminal ----

/// `hsn doc String#center`
fn look_up(name: &str, sections: &[Section]) -> bool {
    let bold = |s: &str| if std::io::IsTerminal::is_terminal(&std::io::stdout()) && std::env::var_os("NO_COLOR").is_none() { format!("\x1b[1m{s}\x1b[0m") } else { s.into() };
    let indent = |t: &str| t.lines().map(|l| if l.is_empty() { "\n".into() } else { format!("  {l}\n") }).collect::<String>();
    if let Some(s) = sections.iter().find(|s| s.name == name) {
        println!("{}", bold(&s.head));
        if let Some(l) = &s.library {
            println!("require \"{l}\"");
        }
        if !s.text.is_empty() {
            print!("\n{}", indent(&s.text));
        }
        for (title, list, _) in s.lists().iter().filter(|l| !l.1.is_empty()) {
            println!("\n{title}:");
            let mut line = String::new();
            for e in list.iter() {
                if line.len() + e.name.len() > 84 {
                    println!("  {}", line.trim_end());
                    line.clear();
                }
                line += &e.name;
                line += "  ";
            }
            println!("  {}", line.trim_end());
        }
        if !s.above.is_empty() {
            println!("\nMore in {}", s.above.join(", "));
        }
        println!("\n`hsn doc {name}{}` tells more about one of them.", s.lists().iter().rev().find(|l| !l.1.is_empty()).map_or(String::new(), |l| format!("{}{}", l.2, l.1[0].name)));
        return true;
    }
    // `String#center`, `File.read`, or `center` in any class
    let (class, method) = match name.find(['#', '.']).filter(|i| *i > 0 && name.starts_with(|c: char| c.is_ascii_uppercase())) {
        Some(i) => (Some((&name[..i], &name[i..i + 1])), &name[i + 1..]),
        None => match name.rsplit_once("::") {
            Some((c, n)) => (Some((c, "::")), n),
            None => (None, name),
        },
    };
    // A method can come from a class above, such as `Array#each_slice` from Enumerable
    let mut classes: Vec<&str> = class.iter().map(|c| c.0).collect();
    let mut i = 0;
    while i < classes.len() {
        if let Some(s) = sections.iter().find(|s| s.name == classes[i]) {
            classes.extend(s.above.iter().map(|a| a.as_str()).filter(|a| !classes.contains(a)).collect::<Vec<_>>());
        }
        i += 1;
    }
    if class.is_some() && !classes.contains(&"Object") {
        classes.push("Object");
    }
    let mut found = false;
    let places: Vec<&Section> = if class.is_some() { classes.iter().filter_map(|c| sections.iter().find(|s| s.name == *c)).collect() } else { sections.iter().collect() };
    for s in places {
        for (_, list, sign) in s.lists() {
            for e in list.iter().filter(|e| e.name == method && class.is_none_or(|c| c.1 == sign || c.1 == "." && sign == "#")) {
                if found {
                    println!();
                }
                for v in &e.signatures {
                    let place = if s.name.is_empty() || sign == "." && v.text.starts_with(&s.name) { String::new() } else { format!("{}{sign}", s.name) };
                    println!("{}{}", bold(&format!("{place}{}", v.text)), v.found.as_ref().map_or(String::new(), |f| format!(" : {f}")));
                }
                if let Some(l) = &s.library {
                    println!("  require \"{l}\"");
                }
                if !e.text.is_empty() {
                    print!("\n{}", indent(&e.text));
                }
                found = true;
            }
        }
        if found && class.is_some() {
            break;
        }
    }
    found
}

/// Names that look like what was asked for.
fn near(name: &str, sections: &[Section]) -> Vec<String> {
    let want = name.rsplit(['#', '.', ':']).next().unwrap_or(name).to_lowercase();
    let mut all: Vec<String> = vec![];
    for s in sections {
        if s.name.to_lowercase().contains(&want) && !s.name.is_empty() {
            all.push(s.name.clone());
        }
        for (_, list, sign) in s.lists() {
            all.extend(list.iter().filter(|e| want.len() > 2 && e.name.to_lowercase().contains(&want)).map(|e| if s.name.is_empty() { e.name.clone() } else { format!("{}{sign}{}", s.name, e.name) }));
        }
    }
    all.sort_by_key(|n| n.len());
    all.truncate(8);
    all
}

// ---- as a page ----

fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// `code`, **bold**, *slanted* and [links](to) within a paragraph.
fn inline(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(c) = rest.chars().next() {
        let pair = |mark: &str| rest.strip_prefix(mark).and_then(|r| r.find(mark).filter(|i| *i > 0 && !r.starts_with(' ') && !r[..*i].ends_with(' ')).map(|i| (&r[..i], &r[i + mark.len()..])));
        if c == '`' {
            if let Some((a, b)) = rest[1..].split_once('`') {
                write!(out, "<code>{}</code>", escape(a)).unwrap();
                rest = b;
                continue;
            }
        } else if let Some((a, b)) = pair("**") {
            write!(out, "<strong>{}</strong>", inline(a)).unwrap();
            rest = b;
            continue;
        } else if let Some((a, b)) = (c == '*').then(|| pair("*")).flatten() {
            write!(out, "<em>{}</em>", inline(a)).unwrap();
            rest = b;
            continue;
        } else if c == '[' {
            let link = rest[1..].split_once("](").and_then(|(a, b)| b.split_once(')').map(|(to, b)| (a, to, b)));
            if let Some((a, to, b)) = link.filter(|(a, to, _)| !a.contains(['[', ']']) && (to.starts_with("https://") || to.starts_with("http://") || to.starts_with('#'))) {
                write!(out, "<a href=\"{}\">{}</a>", escape(to), inline(a)).unwrap();
                rest = b;
                continue;
            } else if let Some((a, _, b)) = link.filter(|(a, _, _)| !a.contains(['[', ']'])) {
                // A file next to the README is not next to this page
                out += &inline(a);
                rest = b;
                continue;
            }
        }
        out += &escape(&rest[..c.len_utf8()]);
        rest = &rest[c.len_utf8()..];
    }
    out
}

/// The part of Markdown that comments use. HTML in it is shown as text.
fn markdown(text: &str, level: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let mut out = String::new();
    let mut i = 0;
    let bullet = |l: &str| {
        let t = l.trim_start();
        let n = t.find(". ").filter(|n| *n > 0 && t[..*n].bytes().all(|b| b.is_ascii_digit()));
        t.strip_prefix("- ").or_else(|| t.strip_prefix("* ")).map(|r| (false, r.to_string())).or_else(|| n.map(|n| (true, t[n + 2..].to_string())))
    };
    while i < lines.len() {
        let l = lines[i];
        if l.trim().is_empty() {
            i += 1;
        } else if let Some(lang) = l.trim_start().strip_prefix("```") {
            let end = (i + 1..lines.len()).find(|j| lines[*j].trim_start().starts_with("```")).unwrap_or(lines.len());
            let kind = if matches!(lang.trim(), "" | "ruby" | "hesson" | "hsn") { " class=\"code\"" } else { "" };
            writeln!(out, "<pre{kind}><code>{}</code></pre>", escape(&lines[i + 1..end].join("\n"))).unwrap();
            i = end + 1;
        } else if l.starts_with("    ") {
            let end = (i..lines.len()).find(|j| !lines[*j].starts_with("    ") && !lines[*j].trim().is_empty()).unwrap_or(lines.len());
            let code: Vec<&str> = lines[i..end].iter().map(|l| l.get(4..).unwrap_or("")).collect();
            writeln!(out, "<pre class=\"code\"><code>{}</code></pre>", escape(code.join("\n").trim_end())).unwrap();
            i = end;
        } else if l.starts_with('#') && l.trim_start_matches('#').starts_with(' ') {
            let n = (l.len() - l.trim_start_matches('#').len() + level).min(6);
            writeln!(out, "<h{n}>{}</h{n}>", inline(l.trim_start_matches('#').trim())).unwrap();
            i += 1;
        } else if let Some((numbers, _)) = bullet(l) {
            let tag = if numbers { "ol" } else { "ul" };
            writeln!(out, "<{tag}>").unwrap();
            while i < lines.len() {
                let Some((_, mut item)) = bullet(lines[i]) else { break };
                i += 1;
                while i < lines.len() && !lines[i].trim().is_empty() && bullet(lines[i]).is_none() {
                    item = format!("{item} {}", lines[i].trim());
                    i += 1;
                }
                writeln!(out, "<li>{}</li>", inline(&item)).unwrap();
            }
            writeln!(out, "</{tag}>").unwrap();
        } else {
            let end = (i + 1..lines.len()).find(|j| lines[*j].trim().is_empty() || lines[*j].trim_start().starts_with("```") || bullet(lines[*j]).is_some()).unwrap_or(lines.len());
            writeln!(out, "<p>{}</p>", inline(&lines[i..end].iter().map(|l| l.trim()).collect::<Vec<_>>().join(" "))).unwrap();
            i = end;
        }
    }
    out
}

/// Types in a signature link to their class.
fn linked(s: &str, known: &HashSet<&str>) -> String {
    let mut out = String::new();
    let mut word = String::new();
    let mut quoted = false;
    for c in s.chars().chain(['\n']) {
        if c.is_alphanumeric() || c == '_' || c == ':' && word.starts_with(|c: char| c.is_uppercase()) && !word.ends_with("::") && !quoted {
            word.push(c);
            continue;
        }
        let (name, tail) = if word.ends_with(':') { (word.trim_end_matches(':'), ":") } else { (word.as_str(), "") };
        if !quoted && known.contains(name) && !name.is_empty() {
            write!(out, "<a href=\"#{0}\">{0}</a>{tail}", escape(name)).unwrap();
        } else {
            out += &escape(&word);
        }
        word.clear();
        quoted ^= c == '"';
        if c != '\n' {
            out += &escape(&c.to_string());
        }
    }
    out
}

fn page(title: &str, intro: &str, sections: &[Section]) -> String {
    let known: HashSet<&str> = sections.iter().map(|s| s.name.as_str()).collect();
    let (mut menu, mut body) = (String::new(), String::new());
    if !intro.is_empty() {
        writeln!(body, "<div class=\"intro\">\n{}</div>", markdown(intro, 1)).unwrap();
    }
    for s in sections {
        let id = if s.name.is_empty() { "everywhere" } else { &s.name };
        let shown = if s.name.is_empty() { "Everywhere" } else { &s.name };
        writeln!(menu, "<li><a href=\"#{0}\">{1}</a></li>", escape(id), escape(shown)).unwrap();
        writeln!(body, "<section>\n<h2 id=\"{}\">{}</h2>", escape(id), linked_head(&s.head, &s.name, &known)).unwrap();
        if let Some(l) = &s.library {
            writeln!(body, "<p class=\"needs\"><code>require \"{}\"</code></p>", escape(l)).unwrap();
        }
        body += &markdown(&s.text, 2);
        for (title, list, sign) in s.lists().iter().filter(|l| !l.1.is_empty()) {
            if !s.name.is_empty() {
                writeln!(body, "<h3>{title}</h3>").unwrap();
            }
            writeln!(body, "<dl>").unwrap();
            for e in list.iter() {
                let anchor = format!("{}{sign}{}", s.name, e.name);
                for (i, v) in e.signatures.iter().enumerate() {
                    let found = v.found.as_ref().map_or(String::new(), |f| format!("<span class=\"found\" title=\"Worked out by the compiler\"> : {}</span>", linked(f, &known)));
                    let id = if i == 0 { format!(" id=\"{}\"", escape(&anchor)) } else { String::new() };
                    writeln!(body, "<dt{id} data-name=\"{}\"><code>{}{found}</code></dt>", escape(&anchor.to_lowercase()), linked(&v.text, &known)).unwrap();
                }
                if !e.text.is_empty() {
                    writeln!(body, "<dd>\n{}</dd>", markdown(&e.text, 3)).unwrap();
                }
            }
            writeln!(body, "</dl>").unwrap();
        }
        let above: Vec<String> = s.above.iter().map(|a| if known.contains(a.as_str()) { format!("<a href=\"#{0}\">{0}</a>", escape(a)) } else { format!("<code>{}</code>", escape(a)) }).collect();
        if !above.is_empty() {
            writeln!(body, "<p class=\"above\">More methods in {}</p>", above.join(", ")).unwrap();
        }
        writeln!(body, "</section>").unwrap();
    }
    PAGE.replace("<!-- mark -->", MARK).replace("{{title}}", &escape(title)).replace("{{menu}}", &menu).replace("{{body}}", &body)
}

fn linked_head(head: &str, name: &str, known: &HashSet<&str>) -> String {
    match head.split_once(" < ") {
        Some((a, b)) => format!("{} &lt; {}", escape(a), linked(b, known)),
        None if name.is_empty() => escape(head),
        None => escape(head),
    }
}

/// `hsn doc [file | name]`
pub fn run(what: Option<String>, out: Option<String>, of_library: bool) {
    let file = what.as_ref().filter(|w| w.ends_with(".hsn"));
    if let (Some(name), None) = (&what, file) {
        // The program's own classes first
        let own = project::find_root(&std::env::current_dir().unwrap()).map(|r| r.join("src/main.hsn")).filter(|f| f.is_file());
        let own = own.map(|f| program(&f)).unwrap_or_default();
        if look_up(name, &own) {
            return;
        }
        let all = library();
        if look_up(name, &all) {
            return;
        }
        let near = [near(name, &own), near(name, &all)].concat();
        let more = if near.is_empty() { String::new() } else { format!("; there is {}", near.join(", ")) };
        fail(format!("nothing is called `{name}`{more}"));
    }
    let (title, intro, sections, to) = if of_library {
        ("The Hesson library".into(), String::new(), library(), "library.html".to_string())
    } else {
        let entry = crate::entry(what.clone());
        let found = project::package(&entry);
        let name = found.as_ref().and_then(|(_, p)| p.get("name")?.as_str().map(String::from));
        let stem = entry.file_stem().unwrap().to_string_lossy().to_string();
        let readme = match (&what, &found) {
            (None, Some((root, _))) => std::fs::read_to_string(root.join("README.md")).unwrap_or_default(),
            _ => self::intro(&std::fs::read_to_string(&entry).unwrap_or_default()),
        };
        let to = if what.is_none() { "doc/index.html".into() } else { format!("{stem}.html") };
        (name.filter(|_| what.is_none()).unwrap_or(stem), readme, program(&entry), to)
    };
    let to = PathBuf::from(out.unwrap_or(to));
    if std::fs::read_to_string(&to).is_ok_and(|t| !t.contains(MARK)) {
        fail(format!("{} exists already and was not made by `hsn doc`; choose another name with `-o`", to.display()));
    }
    if let Some(d) = to.parent().filter(|d| !d.as_os_str().is_empty()) {
        if let Err(e) = std::fs::create_dir_all(d) {
            fail(format!("cannot make {}: {e}", d.display()));
        }
    }
    if let Err(e) = std::fs::write(&to, page(&title, &intro, &sections)) {
        fail(format!("cannot write {}: {e}", to.display()));
    }
    let (classes, methods): (usize, usize) = (sections.iter().filter(|s| !s.name.is_empty()).count(), sections.iter().map(|s| s.own.len() + s.methods.len()).sum());
    println!("Wrote {}: {classes} {}, {methods} {}", to.display(), if classes == 1 { "class or module" } else { "classes and modules" }, if methods == 1 { "method" } else { "methods" });
}
