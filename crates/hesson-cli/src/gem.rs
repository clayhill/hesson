//! `hsn build --ruby` and `hsn gem`: Hesson code for Ruby programs.
//!
//! Ruby can call every public method whose parameters have types. This writes a bit of Hesson for
//! each of them, which reads the arguments, calls the method and gives back the result. The
//! compiler then treats it like any other code.
use crate::{fail, project, rustc, stamp, stop};
use hesson_syntax::ast::{Def, ExprKind, Param, TypeExpr, TypeExprKind, Vis};
use hesson_syntax::{parser, Span};
use hesson_typeck::hir::{Class, ClassId, HKind, Program, EXCEPTION, OBJECT};
use hesson_typeck::{check, Input};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

/// What an extension offers, and what it does not.
pub struct Offer {
    /// For `require`
    pub name: String,
    pub methods: Vec<String>,
    pub left: Vec<String>,
}

impl Offer {
    pub fn show(&self) {
        println!("Ruby can call {}", self.methods.join(", "));
        if !self.left.is_empty() {
            println!("Left out:");
            self.left.iter().for_each(|l| println!("  {l}"));
        }
    }
}

struct Writer<'a> {
    p: &'a Program,
    /// Name of the module for methods outside any class
    main: String,
    defs: String,
    start: String,
    methods: Vec<String>,
    left: Vec<(String, String)>,
    /// Methods with types that Ruby cannot use, which the first attempt found out
    skip: &'a HashMap<String, String>,
}

fn camel(s: &str) -> String {
    s.split(['_', '-']).filter(|p| !p.is_empty()).map(|p| p[..1].to_uppercase() + &p[1..]).collect()
}

/// The name for `require` and for the `Init_` function.
pub fn extension_name(entry: &Path) -> String {
    let main = project::package(entry).filter(|(root, _)| hesson_syntax::canonical(entry).is_ok_and(|e| e == root.join("src/main.hsn")));
    let stem = entry.file_stem().unwrap().to_string_lossy().into_owned();
    let n = main.and_then(|(_, p)| p.get("name")?.as_str().map(String::from)).unwrap_or(stem).replace('-', "_");
    if !n.starts_with(|c: char| c.is_ascii_lowercase()) || !n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        fail(format!("`{n}` cannot be the name of a Ruby extension; use lowercase letters, digits and `_`"));
    }
    n
}

impl Writer<'_> {
    fn ours(&self, s: Span) -> bool {
        !self.p.sm.file(self.p.sm.origin(s).file).internal
    }

    /// A type as it can be written outside the class it comes from. None for type parameters.
    fn ty(&self, t: &TypeExpr, scope: &str) -> Option<String> {
        let all = |v: &[TypeExpr]| v.iter().map(|t| self.ty(t, scope)).collect::<Option<Vec<_>>>();
        Some(match &t.kind {
            TypeExprKind::Named(n, a) => {
                let mut at = scope;
                let full = loop {
                    let name = if at.is_empty() { n.clone() } else { format!("{at}::{n}") };
                    if name == "Nil" || self.p.classes.iter().any(|c| c.name == name) {
                        break name;
                    }
                    if at.is_empty() {
                        return None;
                    }
                    at = at.rsplit_once("::").map_or("", |s| s.0);
                };
                if a.is_empty() { full } else { format!("{full}({})", all(a)?.join(", ")) }
            }
            TypeExprKind::Option(t) => format!("({})?", self.ty(t, scope)?),
            TypeExprKind::Union(v) => format!("({})", all(v)?.join(" | ")),
            TypeExprKind::Tuple(v) => format!("{{{}}}", all(v)?.join(", ")),
            TypeExprKind::Proc(a, r) => format!("(({}) -> {})", all(a)?.join(", "), self.ty(r, scope)?),
            TypeExprKind::SelfType => scope.to_string(),
        })
    }

    /// The type of a parameter: written down, or clear from its default or its variable.
    fn param(&self, d: &Def, p: &Param, c: ClassId, scope: &str) -> Option<String> {
        if let Some(t) = &p.ty {
            return self.ty(t, scope);
        }
        let of = |name: &str| {
            let mut at = Some(c);
            while let Some(k) = at {
                let class = &self.p.classes[k];
                if let Some((_, t)) = class.ivar_decls.iter().find(|d| d.0.trim_start_matches('@') == name) {
                    return self.ty(t, &class.name);
                }
                let made = class.defs.iter().filter(|d| d.name == "initialize").flat_map(|d| &d.params).find(|p| p.ivar && p.name == name);
                if let Some(t) = made.and_then(|p| p.ty.as_ref()) {
                    return self.ty(t, &class.name);
                }
                at = class.parent;
            }
            None
        };
        if p.ivar {
            if let Some(t) = of(&p.name) {
                return Some(t);
            }
        }
        // `attr_writer :name`
        if let (Some(n), [body]) = (d.name.strip_suffix('='), &d.body[..]) {
            if matches!(&body.kind, ExprKind::Assign(t, _) if matches!(&t.kind, ExprKind::IVar(v) if v.trim_start_matches('@') == n)) {
                return of(n);
            }
        }
        Some(match p.default.as_ref()?.kind {
            ExprKind::Int(_) => "Int",
            ExprKind::Float(_) => "Float",
            ExprKind::Str(_) => "String",
            ExprKind::Sym(_) => "Symbol",
            ExprKind::Bool(_) => "Bool",
            _ => return None,
        }.into())
    }

    /// `kind`: 0 for a method of the class, 1 for one of its objects, 2 for `initialize`.
    fn method(&mut self, d: &Def, c: ClassId, scope: &str, kind: u8) {
        let class = if c == OBJECT { self.main.clone() } else { self.p.classes[c].name.clone() };
        let label = match kind {
            0 => format!("{class}.{}", d.name),
            1 => format!("{class}#{}", d.name),
            _ => format!("{class}.new"),
        };
        let skipped = self.skip.get(&label).cloned();
        if let Err(why) = skipped.map_or_else(|| self.write(d, c, scope, kind, &class, &label), Err) {
            self.left.push((label, why));
        }
    }

    fn write(&mut self, d: &Def, c: ClassId, scope: &str, kind: u8, class: &str, label: &str) -> Result<(), String> {
        let n = self.methods.len();
        let (mut read, mut names) = (String::new(), vec![]);
        let (mut required, mut splat) = (0, false);
        for p in &d.params {
            if p.rest {
                return Err(format!("it takes any named argument, in `**{}`", p.name));
            }
            let Some(t) = self.param(d, p, c, scope) else {
                return Err(match &p.ty {
                    Some(_) => format!("the type of `{}` does not exist, or has a type parameter", p.name),
                    None => format!("`{}` has no type", p.name),
                });
            };
            if p.splat {
                splat = true;
                read.push_str(&format!("  __rest : Array({t}) = __a.rest\n"));
                continue;
            }
            if splat {
                return Err("it has parameters after the `*` one".into());
            }
            let i = names.len();
            if p.default.is_none() {
                if required < i {
                    return Err("a parameter with a default comes before one without".into());
                }
                required += 1;
                read.push_str(&format!("  __{i} : {t} = __a.take({i})\n"));
            }
            names.push((p.name.clone(), t, p.default.is_some()));
        }
        // The block of Ruby, as one of Hesson
        let mut block = (0, String::new());
        if let Some(b) = &d.block {
            let Some(TypeExprKind::Proc(a, r)) = b.ty.as_ref().map(|t| &t.kind) else {
                return Err("its block has no type, such as `&block : Int -> Nil`".into());
            };
            let unknown = || "the type of its block has a type parameter".to_string();
            let a = a.iter().map(|t| self.ty(t, scope)).collect::<Option<Vec<_>>>().ok_or_else(unknown)?;
            let r = self.ty(r, scope).ok_or_else(unknown)?;
            let xs: Vec<String> = (0..a.len()).map(|i| format!("__x{i}")).collect();
            let (args, spread) = match xs.len() {
                0 => ("[] of Int".into(), true),
                1 => (xs[0].clone(), false),
                _ => (format!("{{{}}}", xs.join(", ")), true),
            };
            let params = if xs.is_empty() { String::new() } else { format!("|{}| ", xs.join(", ")) };
            block = (2, format!(" {{ {params}__r : {r} = __b.call({args}, {spread}); __r }}"));
            read.push_str("  __b = __a.block\n");
        } else if d.yields {
            return Err("its block has no type; add a parameter such as `&block : Int -> Nil`".into());
        }
        if kind == 1 {
            read.push_str(&format!("  __me : {class} = __a.me\n"));
        }
        let op = !d.name.starts_with(|c: char| c.is_alphabetic() || c == '_');
        let call = |given: usize| -> Result<String, String> {
            let mut args: Vec<String> = (0..given).map(|i| format!("__{i}")).collect();
            // Without all of the others there are none for `*`
            if splat && given == names.len() {
                args.push("*__rest".into());
            }
            let list = if args.is_empty() { String::new() } else { format!("({})", args.join(", ")) };
            Ok(match (kind, d.name.as_str()) {
                (2, _) => format!("{class}.new{list}{}", block.1),
                (0, _) if c == OBJECT => format!("{}{list}{}", d.name, block.1),
                (0, _) => format!("{class}.{}{list}{}", d.name, block.1),
                (_, "[]") => format!("__me[{}]", args.join(", ")),
                (_, "-@") => "(-__me)".into(),
                (_, "+@" | "!" | "~" | "[]=") => return Err("operators like this one are not supported yet".into()),
                (_, o) if op => format!("(__me {o} {})", args.join(", ")),
                (_, n) if n.ends_with('=') => format!("(__me.{n} {})", args.join(", ")),
                (_, n) => format!("__me.{n}{list}{}", block.1),
            })
        };
        // The arguments that are left out come last
        let give = if kind == 2 { "keep" } else { "give" };
        let mut body = String::new();
        for k in (required..=names.len()).rev() {
            let pad = if names.len() > required { "    " } else { "  " };
            if names.len() > required {
                body.push_str(&match k {
                    k if k == required => "  else\n".to_string(),
                    k if k == names.len() => format!("  if __a.has?({})\n", k - 1),
                    k => format!("  elsif __a.has?({})\n", k - 1),
                });
            }
            for (i, (_, t, _)) in names.iter().enumerate().take(k).skip(required) {
                body.push_str(&format!("{pad}__{i} : {t} = __a.take({i})\n"));
            }
            body.push_str(&format!("{pad}__a.{give}({})\n", call(k)?));
        }
        if names.len() > required {
            body.push_str("  end\n");
        }
        self.defs.push_str(&format!("def __ruby_{n}(__a : Ruby__) : Nil\n{read}{body}  nil\nend\n"));
        let list: Vec<&str> = names.iter().map(|n| n.0.as_str()).collect();
        self.defs.push_str(&format!(
            "extern def __ruby_def_{n}(work : Ruby__ -> Nil) : Nil = \"rt::ruby::define({n}, rt::entry!({n}), \\\"{class}\\\", \\\"{}\\\", {kind}, \\\"{}\\\", {required}, {splat}, {}, {{work}})\"\n",
            d.name, list.join(" "), block.0
        ));
        self.start.push_str(&format!("__ruby_def_{n}(->(__a : Ruby__) {{ __ruby_{n}(__a) }})\n"));
        self.methods.push(label.into());
        Ok(())
    }

    fn open(&mut self, n: usize, code: String) {
        self.defs.push_str(&format!("extern def __ruby_open_{n} : Nil = \"rt::ruby::{}\"\n", code.replace('"', "\\\"")));
        self.start.push_str(&format!("__ruby_open_{n}\n"));
    }

    fn write_all(&mut self) {
        let p = self.p;
        let exported = |c: &Class| self.ours(c.span) && c.extern_.is_none() && c.params.is_empty() && !c.name.contains("__");
        let mut list: Vec<ClassId> = (0..p.classes.len()).filter(|i| *i != OBJECT && exported(&p.classes[*i])).collect();
        // A class comes after the one it is in, and after its superclass
        let mut done: Vec<ClassId> = vec![];
        while !list.is_empty() {
            let ready = |c: &ClassId| {
                let k = &p.classes[*c];
                let after = |o: ClassId| !list.contains(&o);
                let outer = k.name.rsplit_once("::").and_then(|(o, _)| p.classes.iter().position(|c| c.name == o));
                k.parent.is_none_or(after) && outer.is_none_or(after)
            };
            let Some(i) = list.iter().position(ready) else { break };
            done.push(list.remove(i));
        }
        let mut top: Vec<Rc<Def>> = p.funcs.values().flatten().filter(|d| self.ours(d.span)).cloned().collect();
        top.sort_by_key(|d| (d.span.file, d.span.lo));
        let mut n = 0;
        if !top.is_empty() && !done.iter().any(|c| p.classes[*c].name == self.main) {
            self.open(n, format!("module(\"{}\")", self.main));
            n += 1;
        }
        for &c in &done {
            let k = &p.classes[c];
            if let Some((o, _)) = k.name.rsplit_once("::") {
                if !done.iter().any(|d| p.classes[*d].name == o) {
                    continue;
                }
            }
            if k.module {
                self.open(n, format!("module(\"{}\")", k.name));
            } else {
                let parent = k.parent.filter(|c| *c != OBJECT).map_or("", |c| p.classes[c].name.as_str());
                let error = self.is_error(c);
                let mixed: Vec<&str> = k.includes.iter().map(|i| p.classes[i.0].name.as_str()).filter(|n| matches!(*n, "Comparable" | "Enumerable")).collect();
                self.open(n, format!("class(\"{}\", \"{}\", \"{}\", {})", k.name, parent, mixed.join(" "), !k.abstract_ || error));
            }
            n += 1;
        }
        let public = |d: &Def| d.vis == Vis::Public && !d.name.starts_with("__") && d.name != "method_missing";
        for d in top.iter().filter(|d| public(d)) {
            self.method(d, OBJECT, "", 0);
        }
        for &c in &done {
            let k = &p.classes[c];
            for d in k.sdefs.iter().filter(|d| public(d)) {
                self.method(d, c, &k.name, 0);
            }
            if k.module {
                continue;
            }
            // Ruby makes the exceptions itself, from the message
            if self.is_error(c) {
                continue;
            }
            if !k.abstract_ {
                let mut at = Some(c);
                let made = loop {
                    let Some(i) = at else { break None };
                    if let Some(d) = p.classes[i].defs.iter().rev().find(|d| d.name == "initialize") {
                        break Some((d.clone(), p.classes[i].name.clone()));
                    }
                    at = p.classes[i].parent;
                };
                match made {
                    Some((d, scope)) => self.method(&d, c, &scope, 2),
                    None => {
                        let d = Def { name: "initialize".into(), span: k.span, on_self: false, params: vec![], block: None, ret: None, body: vec![], extern_: None, abstract_: false, vis: Vis::Public, yields: false };
                        self.method(&d, c, &k.name, 2)
                    }
                }
            }
            let mixed = k.includes.iter().map(|i| i.0).filter(|i| self.ours(p.classes[*i].span));
            let from: Vec<ClassId> = mixed.chain([c]).collect();
            let mut seen: HashMap<String, Rc<Def>> = HashMap::new();
            let mut order = vec![];
            for f in from {
                for d in p.classes[f].defs.iter().filter(|d| d.name != "initialize") {
                    if seen.insert(d.name.clone(), d.clone()).is_none() {
                        order.push((d.name.clone(), f));
                    }
                }
            }
            for (name, f) in order {
                let d = seen[&name].clone();
                if public(&d) {
                    self.method(&d, c, &p.classes[f].name, 1);
                }
            }
        }
    }

    fn is_error(&self, mut c: ClassId) -> bool {
        while let Some(p) = self.p.classes[c].parent {
            if p == EXCEPTION {
                return true;
            }
            c = p;
        }
        c == EXCEPTION
    }
}

/// Checks the program, adds the code for Ruby, and checks that.
pub fn analyse(entry: &Path) -> (Program, Offer) {
    let first = crate::analyse(entry, &[]);
    let name = extension_name(entry);
    let mut skip = HashMap::new();
    loop {
        let mut w = Writer { p: &first, main: camel(&name), defs: String::new(), start: String::new(), methods: vec![], left: vec![], skip: &skip };
        w.write_all();
        let left: Vec<String> = w.left.iter().map(|(m, why)| format!("{m}: {why}")).collect();
        if w.methods.is_empty() {
            let list: String = left.iter().map(|l| format!("\n  {l}")).collect();
            fail(format!("there is nothing in {} that Ruby can call; give the parameters of a method types{list}", entry.display()));
        }
        let text = format!("{}{}", w.defs, w.start);
        let methods = w.methods;
        let mut l = crate::load(entry, &[], HashMap::new());
        l.library("ruby");
        let f = l.sm.add("<ruby methods>", &text, true, None);
        let ast = parser::parse_file(&l.sm, f).unwrap_or_else(|d| stop(&d, &l.sm));
        l.user.push(ast);
        let mut p = match check(Input { sm: l.sm, prelude: l.prelude, user: l.user, notes: false, probe: None }) {
            Ok(p) => p,
            Err(e) => stop(&e.diag, &e.sm),
        };
        let bad: Vec<(String, String)> = methods.iter().enumerate().filter_map(|(n, m)| Some((m.clone(), unusable(&p, n)?))).collect();
        if bad.is_empty() {
            p.ruby = Some(name.clone());
            return (p, Offer { name, methods, left });
        }
        skip.extend(bad);
    }
}

/// Why Ruby cannot use a method, if it has a type that only Hesson knows.
fn unusable(p: &Program, n: usize) -> Option<String> {
    let inst = p.insts.iter().find(|i| i.name == format!("__ruby_{n}"))?;
    let mut bad = None;
    inst.body.as_ref()?.expr.walk(&mut |e| {
        if let HKind::Extern { tpl, args, .. } = &e.kind {
            for (t, what) in Program::crossing(tpl, args, &e.ty) {
                bad = bad.take().or_else(|| p.not_ruby(t).map(|why| format!("{what} is {why}, which Ruby cannot use")));
            }
        }
    });
    bad
}

pub fn suffix(target: Option<&str>) -> &'static str {
    let mac = target.map_or(cfg!(target_os = "macos"), |t| t.contains("apple"));
    if mac { "bundle" } else { "so" }
}

/// Builds the extension, and returns where it is.
pub fn build(entry: &Path, release: bool, target: Option<String>) -> (PathBuf, Offer) {
    if cfg!(windows) || target.as_ref().is_some_and(|t| t.contains("windows")) {
        fail("extensions of Ruby cannot be built for Windows yet");
    }
    if target.as_ref().is_some_and(|t| t.contains("linux")) {
        fail("an extension for Linux has to be built on Linux, because it uses the C library of Ruby");
    }
    let (p, offer) = analyse(entry);
    let pr = project::Project { triple: target, ..project::Project::of(entry) };
    // In a folder of its own, next to that of the program
    let name = format!("{}_ruby", pr.name);
    let pr = project::Project { dir: pr.dir.with_file_name(&name), name, ruby: true, ..pr };
    let _ = stamp::fresh(&pr, release);
    (rustc::build(pr, &p, release), offer)
}

/// Copies a build to where the user wants it. The old file is removed first: macOS refuses to
/// load a library that was overwritten while a program had it open.
pub fn place(from: &Path, to: &Path) {
    if to.is_file() {
        let _ = std::fs::remove_file(to);
    }
    if let Err(e) = std::fs::copy(from, to) {
        fail(format!("cannot write {}: {e}", to.display()));
    }
}

/// Text as Ruby writes it.
fn quoted(s: &str) -> String {
    format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'"))
}

/// How RubyGems calls the system that this builds for.
fn platform(target: Option<&str>) -> String {
    let host = || {
        let o = std::process::Command::new("rustc").arg("-vV").output().ok().and_then(|o| String::from_utf8(o.stdout).ok());
        o.and_then(|o| o.lines().find_map(|l| l.strip_prefix("host: ").map(String::from))).unwrap_or_else(|| fail("cannot run `rustc`; try `hsn setup`"))
    };
    let t = target.map_or_else(host, String::from);
    let cpu = t.split('-').next().unwrap_or("");
    match t.as_str() {
        t if t.contains("apple") => format!("{}-darwin", if cpu == "aarch64" { "arm64" } else { cpu }),
        t if t.ends_with("musl") => format!("{cpu}-linux-musl"),
        _ => format!("{cpu}-linux"),
    }
}

/// `hsn gem`: the extension as a gem that needs no compiler to install.
pub fn pack(entry: &Path, target: Option<String>) {
    let (root, package) = project::package(entry).map_or((None, toml::Table::new()), |(r, p)| (Some(r), p));
    let text = |k: &str| package.get(k).and_then(|v| v.as_str()).map(String::from);
    let on = platform(target.as_deref());
    let (lib, offer) = build(entry, true, target.clone());
    let name = text("name").filter(|n| n.replace('-', "_") == offer.name).unwrap_or(offer.name.clone());
    let version = text("version").unwrap_or("0.1.0".into());
    let authors: Vec<String> = match package.get("authors") {
        Some(toml::Value::Array(a)) => a.iter().filter_map(|a| a.as_str()).map(quoted).collect(),
        _ => vec![],
    };
    // RubyGems wants at least one
    let authors = if authors.is_empty() { vec![quoted(&format!("The authors of {name}"))] } else { authors };
    let summary = text("description").unwrap_or(format!("{name}, written in Hesson"));

    let dir = lib.with_file_name(format!("{}-gem", offer.name));
    let _ = std::fs::remove_dir_all(&dir);
    let write = |p: &str, text: String| std::fs::write(dir.join(p), text).unwrap_or_else(|e| fail(format!("cannot write {}: {e}", dir.join(p).display())));
    std::fs::create_dir_all(dir.join("lib")).unwrap_or_else(|e| fail(format!("cannot write {}: {e}", dir.display())));
    let file = format!("lib/{}.{}", offer.name, suffix(target.as_deref()));
    place(&lib, &dir.join(&file));
    let mut files = vec![quoted(&file)];
    if name != offer.name {
        // Bundler requires a gem by its own name
        write(&format!("lib/{name}.rb"), format!("require {}\n", quoted(&offer.name)));
        files.push(quoted(&format!("lib/{name}.rb")));
    }
    for f in root.iter().flat_map(|r| std::fs::read_dir(r).into_iter().flatten().flatten()) {
        let n = f.file_name().to_string_lossy().into_owned();
        if (n.starts_with("README") || n.starts_with("LICENSE")) && f.path().is_file() {
            place(&f.path(), &dir.join(&n));
            files.push(quoted(&n));
        }
    }
    let mut spec = format!(
        "Gem::Specification.new do |s|\n  s.name = {}\n  s.version = {}\n  s.platform = {}\n  s.summary = {}\n  s.authors = [{}]\n  s.files = [{}]\n  s.required_ruby_version = '>= 2.6'\n",
        quoted(&name), quoted(&version), quoted(&on), quoted(&summary), authors.join(", "), files.join(", ")
    );
    for (key, to) in [("license", "license"), ("homepage", "homepage")] {
        if let Some(v) = text(key) {
            spec.push_str(&format!("  s.{to} = {}\n", quoted(&v)));
        }
    }
    write("gem.gemspec", spec + "end\n");
    let o = match std::process::Command::new("gem").args(["build", "gem.gemspec"]).current_dir(&dir).output() {
        Ok(o) => o,
        Err(e) => fail(format!("cannot run `gem`, which comes with Ruby: {e}")),
    };
    if !o.status.success() {
        fail(format!("`gem build` failed\n{}", String::from_utf8_lossy(&o.stderr).trim_end()));
    }
    let made = std::fs::read_dir(&dir).into_iter().flatten().flatten().map(|f| f.path()).find(|p| p.extension().is_some_and(|e| e == "gem"));
    let made = made.unwrap_or_else(|| fail("`gem build` did not write a gem"));
    let to = PathBuf::from(made.file_name().unwrap());
    place(&made, &to);
    println!("Built {}", to.display());
    offer.show();
}
