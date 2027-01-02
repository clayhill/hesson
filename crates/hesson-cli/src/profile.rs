//! `hsn profile`: where a program spends its time, by method and by line.
//!
//! The program writes down addresses while it runs (`hesson-std/src/profile.rs`). Here they
//! become lines of Rust, and then lines and methods of Hesson.
use crate::project::{cache, Project};
use crate::{analyse, fail, rustc};
use hesson_codegen::Piece;
use hesson_syntax::SourceMap;
use object::{Object, ObjectSymbol};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::process::Command;

/// One function that an address is in.
#[derive(Clone)]
enum Place {
    Mine { file: u32, line: u32, method: String },
    /// A method of the library, or a function of the runtime
    Library(String),
}

struct Names<'a> {
    loader: addr2line::Loader,
    pieces: Vec<Piece>,
    sm: &'a SourceMap,
    /// The directory of the generated code, with a slash at the end
    src: String,
    /// What to take off an address from the running program
    slide: u64,
    seen: HashMap<u64, Vec<Place>>,
}

const MAIN: &str = "main program";

impl Names<'_> {
    /// From the inside out: a function can be part of another after optimising.
    fn places(&mut self, address: u64) -> Vec<Place> {
        if let Some(p) = self.seen.get(&address) {
            return p.clone();
        }
        let mut out = vec![];
        if let Ok(mut frames) = self.loader.find_frames(address.wrapping_sub(self.slide)) {
            while let Ok(Some(f)) = frames.next() {
                let name = f.function.as_ref().and_then(|f| f.demangle().ok()).unwrap_or_default();
                let (file, line) = f.location.as_ref().map_or((None, None), |l| (l.file, l.line));
                out.extend(self.place(&name, &file.unwrap_or("").replace('\\', "/"), line.unwrap_or(0)));
            }
        }
        self.seen.insert(address, out.clone());
        out
    }

    /// Are both in the same function of the finished program?
    fn same(&self, a: u64, b: u64) -> bool {
        let of = |a: u64| self.loader.find_symbol_info(a.wrapping_sub(self.slide)).map(|s| s.address());
        of(a).is_some() && of(a) == of(b)
    }

    fn place(&self, name: &str, file: &str, line: u32) -> Option<Place> {
        if name.starts_with("{closure") && line == 0 {
            return None;
        }
        if let Some(piece) = file.rsplit_once(&self.src).and_then(|(_, f)| self.pieces.iter().find(|p| f.strip_suffix(".rs") == Some(&p.name))) {
            // Rust does not know the line of everything. Then the method is still known
            let start = || piece.rust.lines().position(|l| l.contains(&format!("fn {name}("))).map(|i| i as u32 + 1);
            let rust = if line > 0 { line } else { start()? };
            let (start, method) = &piece.methods[piece.methods.partition_point(|m| m.0 <= rust).checked_sub(1)?];
            // The first line of a function in Rust stands for none of its own in Hesson
            let i = piece.lines.partition_point(|p| p.0 <= rust).saturating_sub(1);
            let &(_, f, l) = piece.lines[i..].iter().find(|p| p.0 >= *start)?;
            return match method.strip_prefix('+') {
                Some(m) => Some(Place::Library(m.into())),
                None if method == "-" || self.sm.file(f).internal => None,
                None => Some(Place::Mine { file: f, line: if line > 0 { l } else { 0 }, method: if method.is_empty() { MAIN.into() } else { method.clone() } }),
            };
        }
        if let Some((_, f)) = file.rsplit_once("/hesson-std/src/") {
            // The ways in and out of the program, and the insides of a function
            if f == "error.rs" || name.starts_with('{') {
                return None;
            }
            let name = name.split('<').next().unwrap();
            return Some(Place::Library(format!("{}::{name}", f.trim_end_matches(".rs").replace("lib", "runtime"))));
        }
        name.starts_with("drop_in_place").then(|| Place::Library("freeing objects".into()))
    }
}

#[derive(Default)]
struct Node {
    time: u64,
    library: bool,
    inner: BTreeMap<String, Node>,
}

impl Node {
    fn json(&self, name: &str) -> Value {
        let mut all: Vec<_> = self.inner.iter().collect();
        all.sort_by_key(|(_, n)| std::cmp::Reverse(n.time));
        json!([name, self.time / 1000, self.library as u8, all.iter().map(|(n, i)| i.json(n)).collect::<Vec<_>>()])
    }
    /// One line for each list of calls, as other tools for flame graphs read it.
    fn folded(&self, path: &str, out: &mut String) {
        let own = self.time - self.inner.values().map(|n| n.time).sum::<u64>();
        if own >= 1000 && !path.is_empty() {
            out.push_str(&format!("{path} {}\n", own / 1000));
        }
        for (n, i) in &self.inner {
            i.folded(&if path.is_empty() { n.clone() } else { format!("{path};{n}") }, out);
        }
    }
}

pub fn run(entry: &Path, args: &[String], out: Option<String>) -> ! {
    if !cfg!(any(target_os = "macos", target_os = "linux")) {
        fail("`hsn profile` works on macOS and Linux only");
    }
    let mut p = analyse(entry, &[]);
    p.profile = true;
    let pr = Project::of(entry).profiled();
    let bin = rustc::build(pr.clone(), &p, true);
    let data = cache().join(format!("profile-{}", std::process::id()));
    let _ = std::fs::create_dir_all(cache());
    // Ctrl-C is for the program, and ends the measuring
    let _ = ctrlc::set_handler(|| ());
    let status = Command::new(&bin).args(args).env("HESSON_PROFILE", &data).status();
    let status = status.unwrap_or_else(|e| fail(format!("cannot start {}: {e}", bin.display())));
    let words = std::fs::read(&data).unwrap_or_default();
    let _ = std::fs::remove_file(&data);
    let words: Vec<u64> = words.as_chunks().0.iter().map(|c| u64::from_le_bytes(*c)).collect();
    if words.is_empty() {
        fail("the program ended before it could write its profile");
    }
    let start = std::fs::read(&bin).ok().and_then(|b| {
        let f = object::File::parse(&*b).ok()?;
        let at = f.symbols().find(|s| s.name().is_ok_and(|n| n.trim_start_matches('_') == "hesson_profile_start"))?.address();
        Some(at)
    });
    let loader = addr2line::Loader::new(&bin).unwrap_or_else(|e| fail(format!("cannot read the line numbers of {}: {e}", bin.display())));
    let dir = pr.dir.file_name().unwrap().to_string_lossy().into_owned();
    let slide = words[0].wrapping_sub(start.unwrap_or_else(|| fail("the program has no names to compare the profile with")));
    let mut names = Names { loader, pieces: hesson_codegen::pieces(&p), sm: &p.sm, src: format!("{dir}/src/"), slide, seen: HashMap::new() };

    let mut total = Node::default();
    let (mut samples, mut at) = (0, 1);
    let mut methods: HashMap<String, (u64, u64)> = HashMap::new();
    let mut lines: HashMap<(u32, u32), u64> = HashMap::new();
    let mut library: HashMap<String, u64> = HashMap::new();
    while at + 2 <= words.len() {
        let (time, n) = (words[at], words[at + 1] as usize);
        let calls = &words[at + 2..(at + 2 + n).min(words.len())];
        at += n + 2;
        samples += 1;
        let mut places = calls.first().map_or(vec![], |a| names.places(*a));
        // The second is a guess at the caller, for a function that says nothing about itself
        let known = !places.is_empty() || calls.len() > 2 && names.same(calls[1], calls[2]);
        let rest = &calls[if known { 2 } else { 1 }.min(calls.len())..];
        // A call returns to the instruction after it, which can be on another line
        rest.iter().for_each(|a| places.extend(names.places(a.saturating_sub(1))));
        // What is around the program itself says nothing
        let end = places.iter().rposition(|p| matches!(p, Place::Mine { .. })).map_or(places.len(), |i| i + 1);
        let places = &places[..end];
        let first = places.iter().position(|p| matches!(p, Place::Mine { .. }));
        total.time += time;
        if let Some(i) = first {
            if let Place::Mine { file, line, method } = &places[i] {
                methods.entry(method.clone()).or_default().0 += time;
                if *line > 0 {
                    *lines.entry((*file, *line)).or_default() += time;
                }
            }
            if let Some(Place::Library(n)) = i.checked_sub(1).map(|i| &places[i]) {
                *library.entry(n.clone()).or_default() += time;
            }
        }
        let mut seen = HashSet::new();
        let mut node = &mut total;
        let mut last = "";
        for p in places.iter().rev() {
            let (name, lib) = match p {
                Place::Mine { method, .. } => (method, false),
                Place::Library(n) => (n, true),
            };
            if !lib && seen.insert(name) {
                methods.entry(name.clone()).or_default().1 += time;
            }
            // A block and the method around it, or a method that calls itself
            if name != last {
                node = node.inner.entry(name.clone()).or_default();
                node.library = lib;
                node.time += time;
                last = name;
            }
        }
    }
    match out {
        Some(f) => {
            let text = if f.ends_with(".html") {
                let data = total.json("everything").to_string().replace('<', "\\u003c");
                include_str!("profile.html").replace("NAME", &entry.file_name().unwrap().to_string_lossy()).replace("DATA", &data)
            } else {
                let mut t = String::new();
                total.folded("", &mut t);
                t
            };
            if let Err(e) = std::fs::write(&f, text) {
                fail(format!("cannot write {f}: {e}"));
            }
            eprintln!("\nWrote {f}");
        }
        None => report(&p.sm, total.time, samples, methods, lines, library),
    }
    std::process::exit(status.code().unwrap_or(1))
}

/// To standard error, because the output of the program can go to a file.
fn report(sm: &SourceMap, all: u64, samples: usize, methods: HashMap<String, (u64, u64)>, lines: HashMap<(u32, u32), u64>, library: HashMap<String, u64>) {
    const SHOWN: usize = 12;
    if samples == 0 {
        eprintln!("\nThe program took too little time to measure");
        return;
    }
    let part = |t: u64| t as f64 * 100.0 / all as f64;
    eprintln!("\n{:.2} s of processor time, in {samples} samples", all as f64 / 1e9);
    let mut m: Vec<_> = methods.into_iter().collect();
    m.sort_by(|a, b| (b.1, &a.0).cmp(&(a.1, &b.0)));
    eprintln!("\n   self   total  method");
    for (n, (own, with)) in m.iter().take(SHOWN).filter(|x| part(x.1 .1) >= 0.1) {
        eprintln!("{:6.1}% {:6.1}%  {n}", part(*own), part(*with));
    }
    let mut l: Vec<_> = lines.into_iter().collect();
    l.sort_by(|a, b| (b.1, a.0).cmp(&(a.1, b.0)));
    eprintln!("\n   time  line");
    for ((f, n), t) in l.iter().take(SHOWN).filter(|x| part(x.1) >= 1.0) {
        let at = format!("{}:{n}", sm.file(*f).name);
        eprintln!("{:6.1}%  {at:<20}  {}", part(*t), sm.line_text(*f, *n as usize).trim());
    }
    let mut b: Vec<_> = library.into_iter().filter(|x| part(x.1) >= 1.0).collect();
    b.sort_by(|a, b| (b.1, &a.0).cmp(&(a.1, &b.0)));
    if !b.is_empty() {
        eprintln!("\n   time  in the library, called from those lines");
        for (n, t) in b.iter().take(SHOWN) {
            eprintln!("{:6.1}%  {n}", part(*t));
        }
    }
}
