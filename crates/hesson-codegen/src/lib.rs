//! Generates Rust from the typed HIR.
//!
//! Output is built as text with position markers, then indented by [`layout`],
//! which also yields the table that maps Rust lines to `.hsn` lines.
mod expr;
mod layout;
mod names;

use expr::BodyGen;
use layout::method;
use hesson_syntax::ast::Def;
use hesson_typeck::cycles::{Cycles, WEAK};
use hesson_typeck::hir::*;
use names::{ident, Names};
use hesson_syntax::Span;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};

/// A generated Rust file.
pub struct Piece {
    /// The module, or `main`
    pub name: String,
    pub rust: String,
    /// Rust line, file index in `SourceMap`, source line; sorted by Rust line
    pub lines: Vec<(u32, u32, u32)>,
    /// The Rust line that a function starts on, and the name of the method
    pub methods: Vec<(u32, String)>,
}

/// What a method is called in a stack trace.
pub fn label(p: &Program, i: &Inst) -> String {
    let Some(d) = &i.def else { return NONE.into() };
    let library = p.sm.file(p.sm.origin(d.span).file).internal;
    if library && !p.profile {
        return NONE.into();
    }
    let mark = if library { "+" } else { "" };
    let owner = i.owner.or(match &i.self_ty {
        Some(Ty::Con(c, _) | Ty::Exact(c, _)) => Some(*c),
        _ => None,
    });
    match owner.filter(|c| *c != OBJECT) {
        Some(c) => format!("{mark}{}{}{}", p.classes[c].name, if i.on_self { "." } else { "#" }, i.name),
        None => format!("{mark}{}", i.name),
    }
}

/// The name in the tables of a function that is not a method of the program
const NONE: &str = "-";

/// Code by the module it goes in: the index of a source file, or `MAIN`
type Module = usize;
const MAIN: Module = usize::MAX;

#[derive(PartialEq, Eq, Hash)]
struct Key {
    def: *const Def,
    self_ty: Option<Ty>,
    on_self: bool,
    args: Vec<Option<Ty>>,
    block: Option<(Option<Vec<Ty>>, Ty)>,
    /// One copy may have been widened by where its result goes
    ret: Ty,
}

/// Where a compiled method lives and what it is called.
#[derive(Clone)]
pub(crate) struct Target {
    pub name: String,
    /// `impl` block it belongs to, if any
    pub owner: Option<String>,
    pub method: bool,
    /// Constructor name for `initialize`
    pub ctor: Option<String>,
}

pub(crate) struct Gen<'a> {
    pub p: &'a Program,
    /// The name of the module for each source file, unless all goes in one file
    modules: Vec<String>,
    canon: HashMap<Key, InstId>,
    targets: HashMap<InstId, Target>,
    /// Index in `Program::objects`
    ivars: HashMap<(ClassId, Vec<Ty>), usize>,
    queue: VecDeque<InstId>,
    fn_names: Names,
    /// Every name a Rust function can start from; local variables must not hide them
    pub fn_bases: HashSet<String>,
    type_names: Names,
    method_names: HashMap<String, Names>,
    objects: HashMap<(ClassId, Vec<Ty>), String>,
    enums: HashMap<(ClassId, Vec<Ty>), String>,
    unions: HashMap<Vec<Ty>, (String, Vec<String>)>,
    types_out: Vec<(Module, String)>,
    /// Index in `impls`
    impl_at: HashMap<(Module, String), usize>,
    impls: Vec<(Module, String, Vec<String>)>,
    fns: Vec<(Module, String)>,
    globals: HashMap<usize, String>,
    globals_out: Vec<(Module, String)>,
    global_ids: HashSet<u32>,
    /// Does the program use `Parallel`? Then classes get code to copy their objects
    pub parallel: bool,
    carried: HashSet<Ty>,
    /// Which classes and blocks can be part of a circle of references
    pub cycles: Cycles,
    /// Types with code for weak references
    faded: HashSet<Ty>,
    /// Types with code to pass them to Ruby
    passed: HashSet<Ty>,
}

/// Everything in one file, with short names: to read.
pub fn generate(p: &Program) -> Piece {
    write(p, vec![]).pop().unwrap()
}

/// A Rust module for each source file. A change in one file leaves most of the others as they
/// are, and `rustc` only compiles those that changed.
pub fn pieces(p: &Program) -> Vec<Piece> {
    let mut names = Names::new(&[LINES]);
    let modules = p.sm.files.iter().map(|f| {
        // Macro output goes with the file that called the macro
        if f.expanded_from.is_some() {
            return String::new();
        }
        let stem = f.name.rsplit(['/', '\\']).next().unwrap().split('.').next().unwrap();
        let stem: String = stem.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
        names.pick(&format!("hsn_{stem}"))
    }).collect();
    write(p, modules)
}

/// The module with the line tables. Most changes move lines, so they have a place of their own.
const LINES: &str = "hsn_lines";

fn write(p: &Program, modules: Vec<String>) -> Vec<Piece> {
    let split = !modules.is_empty();
    let mut g = Gen {
        p,
        modules,
        canon: HashMap::new(),
        targets: HashMap::new(),
        ivars: p.objects.iter().enumerate().map(|(i, o)| ((o.0, o.1.clone()), i)).collect(),
        queue: VecDeque::new(),
        fn_names: Names::new(&["main", "hesson_main", "report", "FILES", "LINES"]),
        fn_bases: p.insts.iter().filter(|_| !split).map(|i| match &i.self_ty {
            None => names::method(&i.name),
            Some(Ty::Con(c, _) | Ty::Exact(c, _)) => format!("{}_{}", ident(&names::snake(&p.classes[*c].name)), names::method(&i.name)),
            Some(_) => String::new(),
        }).collect(),
        type_names: Names::new(names::TYPES),
        method_names: HashMap::new(),
        objects: HashMap::new(),
        enums: HashMap::new(),
        unions: HashMap::new(),
        types_out: vec![],
        impl_at: HashMap::new(),
        impls: vec![],
        fns: vec![],
        globals: HashMap::new(),
        globals_out: vec![],
        global_ids: HashSet::new(),
        parallel: p.uses_parallel(),
        carried: HashSet::new(),
        cycles: Cycles::of(p),
        faded: HashSet::new(),
        passed: HashSet::new(),
    };
    let main = &p.insts[p.main];
    let body = BodyGen::new(&mut g, main.body.as_ref().unwrap(), None, "()".into()).main();
    for i in p.wrap_error.iter().chain(&p.keep_trace) {
        g.target(*i);
    }
    let report = p.report.map(|i| (g.target(i).name, g.ty(&Ty::Con(EXCEPTION, vec![]))));
    let mut start = String::new();
    if p.profile {
        start.push_str("rt::profile::start();\n");
    }
    if p.debug {
        start.push_str("rt::debug::start();\n");
    }
    if let (true, Some((_, t))) = (g.parallel, &report) {
        g.carry(&Ty::Con(EXCEPTION, vec![]));
        start += &format!("rt::parallel::exceptions(|e, m| e.downcast_ref::<{t}>().map(|e| Box::new(rt::parallel::Carry::carry(e, m)) as Box<dyn std::any::Any>));\n");
    }
    if p.ruby.is_some() {
        for b in p.insts.iter().filter(|i| i.name.starts_with("__ruby_")).filter_map(|i| i.body.as_ref()) {
            b.expr.walk(&mut |e| if let HKind::Extern { tpl, args, .. } = &e.kind {
                Program::crossing(tpl, args, &e.ty).into_iter().for_each(|(t, _)| g.pass(t));
            });
        }
    }
    while let Some(i) = g.queue.pop_front() {
        g.function(i);
    }
    const USES: &str = "use hesson_std as rt;\nuse rt::Take as _;\nuse std::rc::Rc;\n\n";
    let mut texts: BTreeMap<Module, String> = BTreeMap::new();
    for (m, t) in &g.types_out {
        let out = texts.entry(*m).or_default();
        out.push_str(t);
        out.push('\n');
    }
    for (m, t, fns) in &g.impls {
        texts.entry(*m).or_default().push_str(&format!("impl {t} {{\n{}}}\n\n", fns.join("\n")));
    }
    for (m, f) in g.globals_out.iter().chain(&g.fns) {
        let out = texts.entry(*m).or_default();
        out.push_str(f);
        out.push('\n');
    }
    let main = texts.remove(&MAIN).unwrap_or_default();
    let mut done: Vec<Piece> = texts.iter().map(|(m, t)| {
        let layout::Laid { rust, lines, methods } = layout::layout(&format!("// Generated by hsn. Do not edit.\n{USES}{t}"), &p.sm);
        Piece { name: g.modules[*m].clone(), rust, lines, methods }
    }).collect();
    let mut out = format!("// Generated by hsn. Do not edit.\n#![allow(warnings, arithmetic_overflow, unconditional_panic)]\n{USES}{main}");
    out.push_str(&format!("{}fn hesson_main() {{\n{start}{body}\n}}\n\n{}\n", method(""), method(NONE)));
    out.push_str(&match report {
        Some((f, t)) => format!("fn report(e: &dyn std::any::Any) -> Option<String> {{\ne.downcast_ref::<{t}>().map(|e| {f}(e.clone()).to_string())\n}}\n\n"),
        None => "fn report(_: &dyn std::any::Any) -> Option<String> {\nNone\n}\n\n".into(),
    });
    let layout::Laid { mut rust, lines, methods } = layout::layout(&out, &p.sm);
    let at = if split { format!("{LINES}::") } else { String::new() };
    rust.push_str(&match &p.ruby {
        Some(n) => format!("#[no_mangle]\npub extern \"C-unwind\" fn Init_{n}() {{\n    rt::ruby::start(hesson_main, {at}FILES, {at}LINES, report)\n}}\n"),
        None => format!("fn main() {{\n    rt::run(hesson_main, {at}FILES, {at}LINES, report)\n}}\n"),
    });
    done.push(Piece { name: "main".into(), rust, lines, methods });
    let files: Vec<String> = p.sm.files.iter().map(|f| format!("{:?}", f.name)).collect();
    let mut tables = format!("pub static FILES: &[&str] = &[{}];\npub static LINES: hesson_std::Lines = &[\n", files.join(", "));
    for d in &done {
        // Library files get line 0, so errors never point into them
        let mut lines: Vec<(u32, u32, u32)> = d.lines.iter().map(|&(a, f, l)| if p.sm.file(f).internal { (a, 0, 0) } else { (a, f, l) }).collect();
        lines.dedup_by_key(|l| (l.1, l.2));
        let used: Vec<String> = lines.iter().map(|(a, f, l)| format!("({a}, {f}, {l})")).collect();
        let methods: Vec<String> = d.methods.iter().map(|(a, n)| format!("({a}, {n:?})")).collect();
        tables.push_str(&format!("hesson_std::stack::Table {{ name: {:?}, lines: &[{}], methods: &[{}] }},\n", d.name, used.join(", "), methods.join(", ")));
    }
    tables.push_str("];\n");
    if split {
        let last = done.last_mut().unwrap();
        last.rust.push_str(&format!("\nmod {LINES};\n"));
        let mods: Vec<String> = texts.keys().map(|m| format!("mod {};\n", g.modules[*m])).collect();
        last.rust.push_str(&mods.concat());
        done.push(Piece { name: LINES.into(), rust: tables, lines: vec![], methods: vec![] });
    } else {
        done.last_mut().unwrap().rust.push_str(&tables);
    }
    done
}

impl Gen<'_> {
    fn split(&self) -> bool {
        !self.modules.is_empty()
    }

    /// How code in any module refers to `name`.
    fn path(&self, m: Module, name: &str) -> String {
        if m == MAIN { name.into() } else { format!("crate::{}::{name}", self.modules[m]) }
    }

    fn module_of(&self, s: Span) -> Option<Module> {
        let f = self.p.sm.origin(s).file;
        (!self.p.sm.file(f).internal).then_some(f as usize)
    }

    /// Where library code for these types goes: with the first class of the program among them.
    fn home(&self, ts: &[&Ty]) -> Option<Module> {
        ts.iter().find_map(|t| match t {
            Ty::Con(c, a) | Ty::Exact(c, a) => self.module_of(self.p.classes[*c].span).or_else(|| self.home(&a.iter().collect::<Vec<_>>())),
            Ty::Opt(t) | Ty::Meta(t) => self.home(&[t]),
            Ty::Tuple(a) | Ty::Union(a) => self.home(&a.iter().collect::<Vec<_>>()),
            Ty::Proc(a, r) => self.home(&a.iter().chain([&**r]).collect::<Vec<_>>()),
            _ => None,
        })
    }

    fn module(&self, at: Span, ts: &[&Ty]) -> Module {
        if !self.split() {
            return MAIN;
        }
        self.module_of(at).or_else(|| self.home(ts)).unwrap_or(self.p.sm.origin(at).file as usize)
    }

    /// `base`, or with pieces a name that does not depend on what else is in the program.
    fn stable(&self, base: String, i: &Inst) -> String {
        if !self.split() {
            return base;
        }
        let show = |t: &Ty| self.type_name(t);
        let mut h = DefaultHasher::new();
        (i.owner.map(|c| &self.p.classes[c].name), i.self_ty.as_ref().map(show), i.on_self, show(&i.ret)).hash(&mut h);
        i.args.iter().map(|a| a.as_ref().map(show)).collect::<Vec<_>>().hash(&mut h);
        i.block.as_ref().map(|(p, r)| (p.iter().flatten().map(show).collect::<Vec<_>>(), show(r))).hash(&mut h);
        format!("{base}_{:06x}", h.finish() & 0xff_ffff)
    }

    fn inst_module(&self, i: &Inst) -> Module {
        let ts: Vec<&Ty> = i.self_ty.iter().chain(i.args.iter().flatten()).chain(i.block.iter().flat_map(|(p, r)| p.iter().flatten().chain([r]))).chain([&i.ret]).collect();
        self.module(i.def.as_ref().map_or(Span::default(), |d| d.span), &ts)
    }

    /// The generated function for an instance, scheduling it if it is new.
    pub fn target(&mut self, id: InstId) -> Target {
        let i = &self.p.insts[id];
        let key = Key {
            def: i.def.as_ref().map_or(std::ptr::null(), std::rc::Rc::as_ptr),
            self_ty: i.self_ty.clone(),
            on_self: i.on_self,
            args: i.args.clone(),
            block: i.block.clone(),
            ret: i.ret.clone(),
        };
        let id = *self.canon.entry(key).or_insert(id);
        if let Some(t) = self.targets.get(&id) {
            return t.clone();
        }
        let base = names::method(&i.name);
        let m = self.inst_module(i);
        let owner = match &i.self_ty {
            Some(Ty::Con(c, a) | Ty::Exact(c, a)) if self.is_struct(*c) => Some(self.object(*c, a)),
            _ => None,
        };
        // Writing out the class can ask for this same method, if it is its `==` or `hash`
        if let Some(t) = self.targets.get(&id) {
            return t.clone();
        }
        let t = match (&owner, &i.self_ty) {
            (Some(o), _) => {
                let (base, new) = (self.stable(base, i), self.stable("new".into(), i));
                let names = self.method_names.entry(o.clone()).or_insert_with(|| Names::new(names::METHODS));
                let ctor = (i.name == "initialize" && !i.on_self).then(|| if new == "new" { names.pick("new_").trim_end_matches('_').to_string() } else { names.pick(&new) });
                let ctor = ctor.map(|c| if c == "new" { c } else { c.replace("new__", "new_") });
                Target { name: names.pick(&base), owner, method: !i.on_self, ctor }
            }
            (None, Some(Ty::Con(c, _) | Ty::Exact(c, _))) => {
                let c = ident(&names::snake(&self.p.classes[*c].name));
                let n = self.stable(format!("{c}_{base}"), i);
                let n = self.fn_names.pick(&n);
                Target { name: self.path(m, &n), owner: None, method: false, ctor: None }
            }
            _ => {
                let n = self.stable(base, i);
                let n = self.fn_names.pick(&n);
                Target { name: self.path(m, &n), owner: None, method: false, ctor: None }
            }
        };
        self.targets.insert(id, t.clone());
        self.queue.push_back(id);
        t
    }

    fn is_struct(&self, c: ClassId) -> bool {
        c >= EXCEPTION && self.p.classes[c].extern_.is_none() && !self.p.classes[c].module && !self.p.classes[c].abstract_
    }

    fn function(&mut self, id: InstId) {
        let i = &self.p.insts[id];
        let t = self.targets[&id].clone();
        let m = self.inst_module(i);
        let Some(body) = &i.body else {
            panic!("`{}` was never inferred", i.name);
        };
        // The self parameter of functions on built-in types is called `this`
        let me = if t.method { Some("self".to_string()) } else if i.self_ty.is_some() && !i.on_self { Some("this".to_string()) } else { None };
        let ret = if i.ret == Ty::Never { "!".to_string() } else { self.ty(&i.ret) };
        let mut params = vec![];
        let mut names = vec![];
        match (&i.self_ty, &me) {
            (_, Some(m)) if m == "self" => params.push("&self".to_string()),
            (Some(t), Some(m)) => params.push(format!("{m}: &{}", self.ty(t))),
            _ => {}
        }
        let mut b = BodyGen::new(self, body, me, if i.ret == Ty::Never { "()".into() } else { ret.clone() });
        for l in &i.params {
            let (decl, name) = b.param(*l);
            params.push(decl);
            names.push(name);
        }
        let text = b.function(&i.ret);
        let mut generic_args = names.clone();
        if let Some((ps, r)) = &i.block {
            let ps: Vec<String> = ps.iter().flatten().map(|t| self.ty(t)).collect();
            let r = self.ty(r);
            params.push(format!("blk: &mut dyn FnMut({}) -> {r}", ps.join(", ")));
            generic_args.push("blk".into());
        }
        let internal = i.def.as_ref().is_some_and(|d| self.p.sm.file(self.p.sm.origin(d.span).file).internal);
        let mut attrs = String::new();
        if internal {
            attrs.push_str("#[track_caller]\n");
        }
        if i.block.is_some() {
            attrs.push_str("#[inline]\n");
        }
        let arrow = if ret == "()" { String::new() } else { format!(" -> {ret}") };
        let label = method(&label(self.p, i));
        let mut f = format!("{label}{attrs}pub fn {}({}){arrow} {{\n{text}\n}}\n", bare(&t.name), params.join(", "));
        if let (Some(c), Some(o)) = (&t.ctor, &t.owner) {
            // Strip `mut` and `&self` from the signature for the constructor
            let ps: Vec<String> = params[1..].iter().map(|p| p.trim_start_matches("mut ").to_string()).collect();
            f = format!("{}{attrs}pub fn {c}({}) -> {o} {{\nlet this = {o}::alloc();\nthis.{}({});\nthis\n}}\n\n{f}", method(NONE), ps.join(", "), t.name, generic_args.join(", "));
        }
        match &t.owner {
            Some(o) => match self.impl_at.get(&(m, o.clone())) {
                Some(&x) => self.impls[x].2.push(f),
                None => {
                    self.impl_at.insert((m, o.clone()), self.impls.len());
                    self.impls.push((m, o.clone(), vec![f]));
                }
            },
            None => self.fns.push((m, f)),
        }
    }

    // ---- types ----

    pub fn ty(&mut self, t: &Ty) -> String {
        match t {
            Ty::Var(_) | Ty::Nil | Ty::Void | Ty::Never | Ty::Meta(_) => "()".into(),
            Ty::Opt(t) => format!("Option<{}>", self.ty(t)),
            Ty::Tuple(v) => {
                let v: Vec<String> = v.iter().map(|t| self.ty(t)).collect();
                format!("({}{})", v.join(", "), if v.len() == 1 { "," } else { "" })
            }
            Ty::Proc(a, r) => {
                let a = if a.first().is_some_and(|t| self.no_self(t)) { &a[1..] } else { a };
                let a: Vec<String> = a.iter().map(|t| self.ty(t)).collect();
                format!("Rc<dyn Fn({}) -> {}>", a.join(", "), self.ty(r))
            }
            Ty::Con(c, a) => match *c {
                INT => "i64".into(),
                FLOAT => "f64".into(),
                BOOL => "bool".into(),
                STR => "rt::Str".into(),
                SYM => "rt::Sym".into(),
                RANGE => "rt::Range".into(),
                ARRAY => format!("rt::Array<{}>", self.ty(&a[0])),
                HASH => format!("rt::Hash<{}, {}>", self.ty(&a[0]), self.ty(&a[1])),
                c if self.p.classes[c].name == "Self__" => self.ty(&a[0]),
                c if self.p.classes[c].name == WEAK => {
                    self.fade(&a[0]);
                    format!("rt::Weak<{}>", self.ty(&a[0]))
                }
                c => match &self.p.classes[c].extern_ {
                    Some(e) => e.clone(),
                    None if self.p.is_poly(c) => self.enum_(c, a),
                    None => self.object(c, a),
                },
            },
            Ty::Exact(c, a) => self.object(*c, a),
            Ty::Union(v) => self.union(v).0,
        }
    }

    pub fn copy(&self, t: &Ty) -> bool {
        match t {
            Ty::Var(_) | Ty::Nil | Ty::Void | Ty::Never | Ty::Meta(_) => true,
            Ty::Opt(t) => self.copy(t),
            Ty::Tuple(v) => v.iter().all(|t| self.copy(t)),
            Ty::Con(c, _) => matches!(*c, INT | FLOAT | BOOL | SYM | RANGE),
            _ => false,
        }
    }

    /// The `self` of a block that never gets another one.
    pub fn no_self(&self, t: &Ty) -> bool {
        matches!(t, Ty::Con(c, a) if a.first() == Some(&Ty::Nil) && self.p.classes[*c].name == "Self__")
    }

    fn class_name(&mut self, c: ClassId, args: &[Ty], suffix: &str) -> String {
        let mut n = self.p.classes[c].name.replace("::", "");
        for a in args {
            n.push('_');
            n.extend(without_paths(&self.ty(a)).replace("rt::", "").chars().map(|c| if c.is_alphanumeric() { c } else { '_' }));
        }
        let n = n.trim_end_matches('_').to_string();
        self.type_names.pick(&format!("{n}{suffix}"))
    }

    fn object(&mut self, c: ClassId, args: &[Ty]) -> String {
        if let Some(n) = self.objects.get(&(c, args.to_vec())) {
            return n.clone();
        }
        let name = self.class_name(c, args, if self.p.is_poly(c) { "Base" } else { "" });
        let m = self.module(self.p.classes[c].span, &args.iter().collect::<Vec<_>>());
        let path = self.path(m, &name);
        self.objects.insert((c, args.to_vec()), path.clone());
        let public = if self.split() { "pub " } else { "" };
        let slot = self.types_out.len();
        self.types_out.push((m, String::new()));
        let ivars = self.ivars.get(&(c, args.to_vec())).map(|i| self.p.objects[*i].2.clone()).unwrap_or_default();
        let (mut fields, mut init) = (String::new(), String::new());
        for (n, t) in &ivars {
            let kind = if self.copy(t) { "rt::Plain" } else { "rt::Field" };
            let n = ident(n);
            fields.push_str(&format!("{public}{n}: {kind}<{}>,\n", self.ty(t)));
            let v = if matches!(t, Ty::Opt(_)) { "new(None)" } else if *t == Ty::Nil { "new(())" } else { "unset()" };
            init.push_str(&format!("{n}: {kind}::{v},\n"));
        }
        let mut node = String::new();
        let mut new = format!("{name}(Rc::new({name}Data {{\n{init}}}))");
        if let Some(ring) = self.cycles.object(c, args) {
            let (mut trace, mut clear) = (String::new(), String::new());
            for (n, t) in &ivars {
                if let Some(s) = self.tracer(t, ring) {
                    let n = ident(n);
                    trace.push_str(&format!("self.{n}.trace(t, |x, t| {{\n{s}\n}});\n"));
                    clear.push_str(&format!("self.{n}.clear();\n"));
                }
            }
            fields.push_str(&format!("{public}heap__: rt::heap::Link,\n"));
            new = format!("let new = Rc::new({name}Data {{\n{init}heap__: rt::heap::Link::new(),\n}});\nrt::heap::add(&new);\n{name}(new)");
            node = format!("\nimpl rt::heap::Node for {name}Data {{\nfn link(&self) -> &rt::heap::Link {{\n&self.heap__\n}}\n\nfn trace(&self, t: &mut rt::heap::Trace) {{\n{trace}}}\n\nfn clear(&self) {{\n{clear}}}\n}}\n");
        }
        let key = self.p.keys.iter().find(|k| k.0 == c && k.1 == args).map(|k| (k.2, k.3));
        let compare = match key {
            None => format!("rt::reference!({name}, {name}Data);"),
            Some((h, e)) => {
                let (h, eq) = (self.target(h).name, self.target(e).name);
                let to = self.p.insts[e].args[0].clone().unwrap();
                let me = if self.p.is_poly(c) { Ty::Exact(c, args.to_vec()) } else { Ty::Con(c, args.to_vec()) };
                let body = self.p.insts[e].body.as_ref().unwrap();
                let other = BodyGen::new(self, body, None, "()".into()).convert("other.clone()".into(), &me, &to, true);
                format!("rt::reference!({name}, {name}Data, |this, other| this.{eq}({other}), |this| this.{h}());")
            }
        };
        self.types_out[slot].1 = format!(
            "#[derive(Clone)]\npub struct {name}({public}Rc<{name}Data>);\n\npub struct {name}Data {{\n{fields}}}\n\n{compare}\n\nimpl {name} {{\n{public}fn alloc() -> {name} {{\n{new}\n}}\n}}\n{node}"
        );
        path
    }

    fn enum_(&mut self, c: ClassId, args: &[Ty]) -> String {
        if let Some(n) = self.enums.get(&(c, args.to_vec())) {
            return n.clone();
        }
        let name = self.class_name(c, args, "");
        let m = self.module(self.p.classes[c].span, &args.iter().collect::<Vec<_>>());
        let path = self.path(m, &name);
        self.enums.insert((c, args.to_vec()), path.clone());
        let slot = self.types_out.len();
        self.types_out.push((m, String::new()));
        let mut vs = String::new();
        for d in self.p.concrete(c) {
            let a = if self.p.classes[d].params.len() == args.len() { args } else { &[] };
            let t = if self.is_struct(d) { self.object(d, a) } else { self.ty(&Ty::Con(d, a.to_vec())) };
            vs.push_str(&format!("{}({t}),\n", self.variant(d)));
        }
        self.types_out[slot].1 = format!("#[derive(Clone, PartialEq, Eq, Hash)]\npub enum {name} {{\n{vs}}}\n");
        path
    }

    /// The enum for a union, and the names of its variants.
    pub fn union(&mut self, ts: &[Ty]) -> (String, Vec<String>) {
        if let Some(n) = self.unions.get(ts) {
            return n.clone();
        }
        let short: Vec<String> = ts.iter().map(|t| self.short(t)).collect();
        let mut names = Names::new(&[]);
        let variants: Vec<String> = short.iter().map(|s| names.pick(s)).collect();
        let name = if short.len() > 4 { format!("{}OrOther", short[..3].join("Or")) } else { short.join("Or") };
        let name = self.type_names.pick(&name);
        let m = self.module(Span::default(), &ts.iter().collect::<Vec<_>>());
        let path = self.path(m, &name);
        self.unions.insert(ts.to_vec(), (path.clone(), variants.clone()));
        let slot = self.types_out.len();
        self.types_out.push((m, String::new()));
        let body: String = ts.iter().zip(&variants).map(|(t, v)| format!("{v}({}),\n", self.ty(t))).collect();
        let mut derive = "Clone".to_string();
        if ts.iter().all(|t| holds(t, &|t| !matches!(t, Ty::Proc(..)))) {
            derive += ", PartialEq";
            if ts.iter().all(|t| holds(t, &|t| !t.is(FLOAT))) {
                derive += ", Eq, Hash";
            }
        }
        self.types_out[slot].1 = format!("#[derive({derive})]\npub enum {name} {{\n{body}}}\n");
        // Lets `[name, 3, nil]` go to a crate that takes values of any simple type
        let simple = |t: &Ty| *t == Ty::Nil || [INT, FLOAT, STR, BOOL, SYM].iter().any(|c| t.is(*c));
        if ts.iter().all(simple) {
            let arms: String = variants.iter().map(|v| format!("{name}::{v}(v) => v.scalar(), ")).collect();
            self.types_out[slot].1 += &format!("impl rt::ToScalar for {name} {{ fn scalar(&self) -> rt::Scalar {{ match self {{ {arms}}} }} }}\n");
        }
        (path, variants)
    }

    /// Code that shows every reference from `x` to something in the same circle of types, if
    /// there can be any.
    pub fn tracer(&mut self, t: &Ty, ring: usize) -> Option<String> {
        if !self.cycles.leads(self.p, t, ring) {
            return None;
        }
        let arms = |path: &str, arms: Vec<(String, String)>| {
            let arms: String = arms.iter().map(|(v, s)| format!("{path}::{v}(x) => {{\n{s}\n}}\n")).collect();
            format!("match x {{\n{arms}_ => {{}}\n}}")
        };
        Some(match t {
            Ty::Opt(t) => format!("if let Some(x) = x {{\n{}\n}}", self.tracer(t, ring)?),
            Ty::Tuple(v) => {
                let parts: Vec<String> = v.iter().enumerate().filter_map(|(i, t)| Some(format!("{{\nlet x = &x.{i};\n{}\n}}", self.tracer(t, ring)?))).collect();
                parts.join("\n")
            }
            Ty::Union(v) => {
                let (path, names) = self.union(v);
                let all = v.iter().zip(names).filter_map(|(t, n)| Some((n, self.tracer(t, ring)?))).collect();
                arms(&path, all)
            }
            Ty::Proc(..) => "t.block(x);".into(),
            Ty::Con(ARRAY, a) => format!("x.trace(t, |x, t| {{\n{}\n}});", self.tracer(&a[0], ring).unwrap_or_default()),
            Ty::Con(HASH, a) => {
                let (k, v) = (self.tracer(&a[0], ring).unwrap_or_default(), self.tracer(&a[1], ring).unwrap_or_default());
                let b = Ty::Proc(vec![t.clone(), a[0].clone()], Box::new(a[1].clone()));
                let b = if self.cycles.block(self.p, &b) == Some(ring) { "t.block(x)" } else { "()" };
                format!("x.trace(t, |x, t| {{\n{k}\n}}, |x, t| {{\n{v}\n}}, |t, x| {b});")
            }
            Ty::Con(c, a) if self.p.classes[*c].name == "Self__" => return self.tracer(&a[0], ring),
            Ty::Con(c, a) if self.p.is_poly(*c) => {
                let path = self.enum_(*c, a);
                let mut all = vec![];
                for d in self.p.concrete(*c).into_iter().filter(|d| self.is_struct(*d)).collect::<Vec<_>>() {
                    let a = if self.p.classes[d].params.len() == a.len() { a.clone() } else { vec![] };
                    if let Some(s) = self.tracer(&Ty::Exact(d, a), ring) {
                        all.push((self.variant(d), s));
                    }
                }
                arms(&path, all)
            }
            _ => "t.object(&x.heap__);".into(),
        })
    }

    /// Makes sure that there can be weak references to values of this type.
    fn fade(&mut self, t: &Ty) {
        if !self.faded.insert(t.clone()) {
            return;
        }
        let (path, options, m) = match t {
            Ty::Union(v) => {
                v.iter().for_each(|t| self.fade(t));
                let (path, names) = self.union(v);
                let options: Vec<(String, String)> = v.iter().map(|t| self.ty(t)).zip(names).collect();
                (path, options, self.module(Span::default(), &v.iter().collect::<Vec<_>>()))
            }
            Ty::Con(c, a) if *c >= EXCEPTION && self.p.is_poly(*c) => {
                let path = self.enum_(*c, a);
                let mut options = vec![];
                for d in self.p.concrete(*c).into_iter().filter(|d| self.is_struct(*d)).collect::<Vec<_>>() {
                    let a = if self.p.classes[d].params.len() == a.len() { a.clone() } else { vec![] };
                    options.push((self.object(d, &a), self.variant(d)));
                }
                (path, options, self.module(self.p.classes[*c].span, &a.iter().collect::<Vec<_>>()))
            }
            _ => return,
        };
        let name = bare(&path);
        let weak = self.type_names.pick(&format!("{name}Weak"));
        let list: String = options.iter().map(|(t, v)| format!("{v}(<{t} as rt::heap::Fade>::Weak),\n")).collect();
        let fade: String = options.iter().map(|(_, v)| format!("{name}::{v}(x) => {weak}::{v}(rt::heap::Fade::fade(x)),\n")).collect();
        let back: String = options.iter().map(|(_, v)| format!("{weak}::{v}(x) => {name}::{v}(rt::heap::Fade::back(x)?),\n")).collect();
        self.fns.push((m, format!("#[derive(Clone)]\npub enum {weak} {{\n{list}}}\n\nimpl rt::heap::Fade for {name} {{\ntype Weak = {weak};\n\nfn fade(&self) -> {weak} {{\nmatch self {{\n{fade}}}\n}}\n\nfn back(w: &{weak}) -> Option<Self> {{\nSome(match w {{\n{back}}})\n}}\n}}\n")));
    }

    /// Makes sure that values of this type can be copied for `Parallel`.
    pub fn carry(&mut self, t: &Ty) {
        if !self.carried.insert(t.clone()) {
            return;
        }
        match t {
            Ty::Opt(t) => self.carry(t),
            Ty::Tuple(v) => v.iter().for_each(|t| self.carry(t)),
            Ty::Union(v) => {
                v.iter().for_each(|t| self.carry(t));
                let (path, variants) = self.union(v);
                let m = self.module(Span::default(), &v.iter().collect::<Vec<_>>());
                self.carry_enum(m, &path, &variants);
            }
            Ty::Con(c, a) if *c < EXCEPTION || self.p.classes[*c].name == "Self__" => a.iter().for_each(|t| self.carry(t)),
            Ty::Con(c, _) if self.p.classes[*c].extern_.is_some() => {}
            Ty::Con(c, a) if self.p.is_poly(*c) => {
                let path = self.enum_(*c, a);
                let all = self.p.concrete(*c);
                for d in &all {
                    let a = if self.p.classes[*d].params.len() == a.len() { a.clone() } else { vec![] };
                    self.carry(&if self.is_struct(*d) { Ty::Exact(*d, a) } else { Ty::Con(*d, a) });
                }
                let variants: Vec<String> = all.iter().map(|d| self.variant(*d)).collect();
                let m = self.module(self.p.classes[*c].span, &a.iter().collect::<Vec<_>>());
                self.carry_enum(m, &path, &variants);
            }
            Ty::Con(c, a) | Ty::Exact(c, a) => {
                // `Con` and `Exact` are one type for a class without subclasses
                if !self.carried.insert(if matches!(t, Ty::Con(..)) { Ty::Exact(*c, a.clone()) } else { Ty::Con(*c, a.clone()) }) && !self.p.is_poly(*c) {
                    return;
                }
                let path = self.object(*c, a);
                let ivars = self.ivars.get(&(*c, a.clone())).map(|i| self.p.objects[*i].2.clone()).unwrap_or_default();
                let mut fields = String::new();
                for (n, t) in &ivars {
                    // Only an exception or a constant gets here with something else in it, and
                    // that stays behind
                    if self.p.not_data(t).is_none() {
                        self.carry(t);
                        let n = ident(n);
                        fields.push_str(&format!("new.{n}.carry_from(&self.{n}, m);\n"));
                    }
                }
                let m = self.module(self.p.classes[*c].span, &a.iter().collect::<Vec<_>>());
                let name = bare(&path);
                self.fns.push((m, format!("impl rt::parallel::Carry for {name} {{\nfn carry(&self, m: &mut rt::parallel::Memo) -> Self {{\nlet id = Rc::as_ptr(&self.0) as *const () as usize;\nif let Some(v) = m.get(id) {{\nreturn v;\n}}\nlet new = {name}::alloc();\nm.put(id, new.clone());\n{fields}new\n}}\n}}\n")));
            }
            _ => {}
        }
    }

    fn carry_enum(&mut self, m: Module, path: &str, variants: &[String]) {
        let name = bare(path);
        let arms: String = variants.iter().map(|v| format!("{name}::{v}(v) => {name}::{v}(rt::parallel::Carry::carry(v, m)),\n")).collect();
        self.fns.push((m, format!("impl rt::parallel::Carry for {name} {{\nfn carry(&self, m: &mut rt::parallel::Memo) -> Self {{\nmatch self {{\n{arms}}}\n}}\n}}\n")));
    }

    /// Makes sure that values of this type can go to Ruby and back.
    fn pass(&mut self, t: &Ty) {
        if !self.passed.insert(t.clone()) {
            return;
        }
        match t {
            Ty::Opt(t) => self.pass(t),
            Ty::Tuple(v) => v.iter().for_each(|t| self.pass(t)),
            Ty::Union(v) => {
                v.iter().for_each(|t| self.pass(t));
                let (path, variants) = self.union(v);
                let m = self.module(Span::default(), &v.iter().collect::<Vec<_>>());
                let options: Vec<(String, String)> = v.iter().map(|t| self.ty(t)).zip(variants).collect();
                self.pass_enum(m, &path, &options, None);
            }
            Ty::Con(c, a) if *c < EXCEPTION => a.iter().for_each(|t| self.pass(t)),
            Ty::Con(c, a) if self.p.is_poly(*c) => {
                let path = self.enum_(*c, a);
                let mut options = vec![];
                for d in self.p.concrete(*c) {
                    let t = if self.is_struct(d) { Ty::Exact(d, a.clone()) } else { Ty::Con(d, a.clone()) };
                    self.pass(&t);
                    let path = if self.is_struct(d) { self.object(d, a) } else { self.ty(&t) };
                    options.push((path, self.variant(d)));
                }
                let m = self.module(self.p.classes[*c].span, &[]);
                self.pass_enum(m, &path, &options, Some(self.p.classes[*c].name.clone()));
            }
            Ty::Con(c, a) | Ty::Exact(c, a) => {
                if !self.passed.insert(if matches!(t, Ty::Con(..)) { Ty::Exact(*c, a.clone()) } else { Ty::Con(*c, a.clone()) }) && !self.p.is_poly(*c) {
                    return;
                }
                let path = self.object(*c, a);
                let m = self.module(self.p.classes[*c].span, &[]);
                let (name, class) = (bare(&path), &self.p.classes[*c].name);
                self.fns.push((m, format!("rt::ruby_object!({name}, {class:?});\n")));
            }
            _ => {}
        }
    }

    /// `options`: the type and name of each variant
    fn pass_enum(&mut self, m: Module, path: &str, options: &[(String, String)], class: Option<String>) {
        let name = bare(path);
        let list: Vec<String> = options.iter().map(|(t, v)| format!("{v}({t})")).collect();
        let class = class.map_or(String::new(), |c| format!("{c:?}"));
        self.fns.push((m, format!("rt::ruby_enum!({name}, [{class}], {});\n", list.join(", "))));
    }

    /// A type as the program would write it.
    pub fn type_name(&self, t: &Ty) -> String {
        let all = |v: &[Ty], sep: &str| v.iter().map(|t| self.type_name(t)).collect::<Vec<_>>().join(sep);
        match t {
            Ty::Con(c, a) | Ty::Exact(c, a) if a.is_empty() => self.p.classes[*c].name.clone(),
            Ty::Con(c, a) | Ty::Exact(c, a) => format!("{}({})", self.p.classes[*c].name, all(a, ", ")),
            Ty::Union(v) => all(v, " | "),
            Ty::Tuple(v) => format!("{{{}}}", all(v, ", ")),
            Ty::Opt(t) => format!("{}?", self.type_name(t)),
            Ty::Proc(a, r) => format!("({}) -> {}", all(a, ", "), self.type_name(r)),
            _ => "Nil".into(),
        }
    }

    /// `IntArray` for `Array(Int)`: part of a name
    fn short(&self, t: &Ty) -> String {
        match t {
            Ty::Con(ARRAY, a) => format!("{}Array", self.short(&a[0])),
            Ty::Con(HASH, _) => "Hash".into(),
            Ty::Con(c, _) | Ty::Exact(c, _) => self.variant(*c),
            Ty::Tuple(_) => "Tuple".into(),
            Ty::Proc(..) => "Proc".into(),
            Ty::Opt(t) => format!("Maybe{}", self.short(t)),
            Ty::Union(_) => "Mixed".into(),
            _ => "Nil".into(),
        }
    }

    pub fn variant(&self, c: ClassId) -> String {
        self.p.classes[c].name.replace("::", "")
    }

    // ---- constants and class variables ----

    pub fn global(&mut self, g: usize) -> String {
        if let Some(n) = self.globals.get(&g) {
            return n.clone();
        }
        let d = &self.p.globals[g];
        let name = self.fn_names.pick(&names::constant(&d.name));
        let body = d.body.as_ref().unwrap();
        let m = self.module(body.expr.span, &[&d.ty]);
        let path = self.path(m, &name);
        self.globals.insert(g, path.clone());
        let public = if self.split() { "pub " } else { "" };
        let t = self.ty(&d.ty);
        let text = BodyGen::new(self, body, None, "()".into()).function(&d.ty);
        let (t, v) = if d.mutable { (format!("rt::Shared<{t}>"), format!("rt::Shared::new({{\n{text}\n}})")) } else { (t, format!("{{\n{text}\n}}")) };
        let copy = if self.parallel && self.p.not_data(&d.ty).is_none() {
            self.carry(&d.ty);
            "Some(|v, m| rt::parallel::Carry::carry(v, m))"
        } else {
            "None"
        };
        // A number that stays the same when the program changes elsewhere
        let mut h = DefaultHasher::new();
        d.name.hash(&mut h);
        let mut id = h.finish() as u32;
        while !self.global_ids.insert(id) {
            id = id.wrapping_add(1);
        }
        self.globals_out.push((m, format!("{}thread_local!({public}static {name}: rt::Slot<{t}> = const {{ rt::Slot::new({id}, || {v}, {copy}) }});\n", method(""))));
        path
    }

}

/// Does `f` hold for `t` and every built-in type inside it? Objects compare by themselves.
fn holds(t: &Ty, f: &dyn Fn(&Ty) -> bool) -> bool {
    f(t) && match t {
        Ty::Con(ARRAY | HASH, a) | Ty::Tuple(a) | Ty::Union(a) => a.iter().all(|t| holds(t, f)),
        Ty::Opt(t) => holds(t, f),
        _ => true,
    }
}

fn bare(path: &str) -> &str {
    path.rsplit("::").next().unwrap()
}

/// `rt::Array<crate::hsn_shop::Item>` without `crate::hsn_shop::`
fn without_paths(t: &str) -> String {
    let mut parts = t.split("crate::");
    let mut out = parts.next().unwrap().to_string();
    for p in parts {
        out.push_str(p.split_once("::").map_or(p, |x| x.1));
    }
    out
}
