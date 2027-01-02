//! Collects declarations, expands macros and drives inference.
use crate::hir::*;
use crate::notes::{Note, Notes};
use crate::unify::Undo;
use crate::unify::Slot;
use hesson_macro::{Env, TypeInfo, Val};
use hesson_syntax::ast::*;
use hesson_syntax::{parser, Diag, SourceMap, Span};
use crate::trace::Trace;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use ExprKind as K;

/// Why inference of a body stopped.
#[derive(Debug)]
pub enum Stop {
    Err(Diag),
    /// Needs a type that is not known yet
    Stuck(Diag),
    /// A type in this body was widened: infer the body again
    Again,
    /// A type visible elsewhere was widened: infer the whole program again
    Restart,
}
pub type R<T> = Result<T, Stop>;

impl From<Diag> for Stop {
    fn from(d: Diag) -> Self {
        Stop::Err(d)
    }
}

pub fn err<T>(span: Span, msg: impl Into<String>) -> R<T> {
    Err(Stop::Err(Diag::new(span, msg)))
}

pub struct Input {
    pub sm: SourceMap,
    pub prelude: Vec<Vec<Expr>>,
    pub user: Vec<Vec<Expr>>,
    /// Keep the type of every expression
    pub notes: bool,
    /// Add code to the program that tells what it is doing
    pub probe: Option<Probe>,
}

#[derive(Clone, Copy)]
pub struct Probe {
    pub what: Watch,
    /// Leave out values whose type is not completely known at that point. Asking for them
    /// makes the checker guess earlier, and in rare programs it then guesses wrong.
    pub sure: bool,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Watch {
    /// The values of the statements in this file
    Values(u32),
    /// Every statement can stop, and show the variables. Without `outer`, a block that is passed
    /// on shows only its own: `Parallel` does not allow every use of the others
    Lines { outer: bool },
}

/// Why a program cannot be compiled, and what is known about it anyway.
pub struct Failure {
    pub diag: Diag,
    pub sm: SourceMap,
    pub notes: Vec<Note>,
}

pub struct GlobalDef {
    pub name: String,
    pub span: Span,
    pub owner: Option<ClassId>,
    pub ty: Option<TypeExpr>,
    pub value: Expr,
    pub mutable: bool,
}

/// Names of the methods that hold code from a class body
pub const CLASS_BODY: &str = "__class_body";

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum State {
    Running,
    Pending,
    Done,
    /// Made by an attempt that was given up; nothing refers to it
    Dropped,
}
/// A call with a block: where it is, what it calls, and the how-manieth time it is checked.
pub type Site = (Span, *const Def, u32);


pub struct InstState {
    /// Dropped while it was being inferred
    pub orphan: bool,
    /// A `yield` uses what the block returns
    pub empties: Vec<(Span, Ty)>,
    pub block_used: bool,
    /// Names this instance in `ret_over`, so that the next run finds it again
    pub key: String,
    pub state: State,
    /// More than one call uses this
    pub shared: bool,
    /// Methods instantiated for the blocks in this body. A retry uses them again.
    pub sites: HashMap<Site, InstId>,
    pub over: HashMap<Slot, Ty>,
    pub tenv: HashMap<String, Ty>,
    /// Called while still being inferred, so its return type has been used already
    pub ret_used: bool,
    pub why: Option<Diag>,
    pub scope: String,
    pub call: Span,
}

pub struct Obj {
    pub class: ClassId,
    pub args: Vec<Ty>,
    pub ivars: Vec<(String, Ty)>,
}

/// The instances of one method.
#[derive(Default)]
pub struct Insts {
    /// By the types of `self` and the arguments
    pub closed: HashMap<Vec<Option<Ty>>, Vec<InstId>>,
    /// Those with types that are not known yet
    pub open: Vec<InstId>,
}

pub struct Checker {
    pub sm: SourceMap,
    pub classes: Vec<Class>,
    pub by_name: HashMap<String, ClassId>,
    pub funcs: HashMap<String, Vec<Rc<Def>>>,
    pub macros: HashMap<String, Rc<MacroDef>>,
    pub global_defs: Vec<GlobalDef>,
    pub global_names: HashMap<String, usize>,
    pub main_body: Vec<Expr>,
    pub expansions: HashMap<(Span, String), Rc<Vec<Expr>>>,
    pub synthetic: HashMap<String, Rc<Def>>,
    /// Widened types that survive a restart
    pub global_over: HashMap<Slot, Ty>,
    pub ret_over: HashMap<String, Ty>,
    /// Classes a `new` was seen for in this run
    pub created: HashSet<ClassId>,
    /// Classes taken to be never created, and those for which that proved wrong
    pub dead: HashSet<ClassId>,
    pub live: HashSet<ClassId>,
    /// Methods that store blocks whose results have different types
    pub void_blocks: HashSet<*const Def>,
    /// Methods that give their block to another method, which keeps it
    pub keep_blocks: HashSet<*const Def>,
    /// Most parameters that a block stored by a method has
    pub block_arity: HashMap<*const Def, usize>,
    /// Item types that lists passed to constructors need, by parameter
    pub param_over: HashMap<(*const Def, usize), Ty>,
    /// What earlier attempts at a constant found out
    pub global_fx: HashMap<usize, (HashMap<Slot, Ty>, Diag)>,
    /// Methods whose result type was guessed
    pub guessed: Vec<InstId>,
    pub first_problem: Option<Diag>,
    pub param_seen: HashMap<(*const Def, usize), Ty>,
    pub keys: Vec<(ClassId, Vec<Ty>, InstId, InstId)>,

    /// Item types of list and hash literals that turned out to need a wider one
    pub pins: HashMap<Origin, Ty>,
    /// Why each literal was widened, to report if it could not be
    pub pin_why: HashMap<Span, Vec<Diag>>,
    /// Filled in while a program with an error is checked again
    pub trace: Option<Box<Trace>>,
    pub notes: Notes,
    pub probe: Option<Probe>,

    // Reset on every restart
    /// Which literal an item type belongs to, by type variable
    pub origins: HashMap<u32, Origin>,
    /// Item types that have to stay the same as another one
    pub links: HashMap<u32, HashSet<u32>>,
    /// Set while checking the arguments of methods that only look something up
    pub looking: bool,
    /// Instances that constants use
    pub global_insts: HashSet<InstId>,
    /// Key types of hash literals
    pub hash_keys: Vec<(Span, Ty)>,
    /// `when` tests, with whether the method may get values that such a test never matches
    pub whens: HashMap<Span, bool>,
    pub subst: Vec<Option<Ty>>,
    /// Set while something is tried out
    pub undo: Option<Undo>,
    /// A type was widened after it had been used. The rest of the round looks for more of those,
    /// and then inference starts over. Errors do not count until it runs without this.
    pub stale: bool,
    pub repinned: bool,
    /// Literals widened since the last `repin`
    pub pinned: Vec<Span>,
    pub progress: usize,
    /// How many type variables there were when this round of `settle` began
    pub round_vars: usize,
    pub round_insts: usize,
    pub insts: Vec<Inst>,
    pub states: Vec<InstState>,
    pub by_def: HashMap<*const Def, Insts>,
    pub objs: Vec<Obj>,
    pub globals: Vec<Global>,
    pub global_state: Vec<Option<State>>,
    pub in_pending: bool,
    /// Pick a default when a type stays ambiguous
    pub force: bool,
    /// The program uses `instance_eval`, so a stored block can get another `self`
    pub rebinds: bool,
    pub depth: usize,
    pub wrap_error: Option<InstId>,
    pub keep_trace: Option<InstId>,
    pub report: Option<InstId>,
}

/// Where a literal is (the call that led to its method, and its own place), and which of its
/// types is meant: 0 and 1 for items, or keys and values; `LIST` for a tuple that is to be a list.
pub type Origin = (Span, Span, u8);
pub const LIST: u8 = 9;

/// Type-check a program.
#[allow(clippy::result_large_err)]
pub fn check(input: Input) -> Result<Program, Failure> {
    let mut c = Checker {
        sm: input.sm,
        classes: vec![],
        by_name: HashMap::new(),
        funcs: HashMap::new(),
        macros: HashMap::new(),
        global_defs: vec![],
        global_names: HashMap::new(),
        main_body: vec![],
        expansions: HashMap::new(),
        synthetic: HashMap::new(),
        global_over: HashMap::new(),
        ret_over: HashMap::new(),
        created: HashSet::new(),
        dead: HashSet::new(),
        live: HashSet::new(),
        void_blocks: HashSet::new(),
        keep_blocks: HashSet::new(),
        block_arity: HashMap::new(),
        param_over: HashMap::new(),
        pins: HashMap::new(),
        pin_why: HashMap::new(),
        trace: None,
        notes: Notes { on: input.notes, ..Notes::default() },
        probe: input.probe,
        origins: HashMap::new(),
        links: HashMap::new(),
        looking: false,
        global_insts: HashSet::new(),
        hash_keys: vec![],
        whens: HashMap::new(),
        param_seen: HashMap::new(),
        first_problem: None,
        guessed: vec![],
        global_fx: HashMap::new(),
        keys: vec![],
        subst: vec![],
        undo: None,
        stale: false,
        repinned: false,
        pinned: vec![],
        progress: 0,
        round_vars: 0,
        round_insts: 0,
        insts: vec![],
        states: vec![],
        by_def: HashMap::new(),
        objs: vec![],
        globals: vec![],
        global_state: vec![],
        in_pending: false,
        force: false,
        rebinds: false,
        depth: 0,
        wrap_error: None,
        keep_trace: None,
        report: None,
    };
    match c.run(input.prelude, input.user) {
        Ok(main) => {
            let p = c.finish(main);
            match p.check_parallel().and_then(|_| p.check_weak()) {
                Ok(()) => Ok(p),
                Err(diag) => Err(Failure { diag, sm: p.sm, notes: p.notes }),
            }
        }
        Err(diag) => {
            let notes = c.finish_notes();
            Err(Failure { diag, sm: c.sm, notes })
        }
    }
}

/// The constructor behind `from_json`, which sets every instance variable.
pub fn reads_json(d: &Def) -> bool {
    d.params.first().is_some_and(|p| p.name == "__json")
}
fn sets_up(d: &Rc<Def>) -> bool {
    d.name == "initialize" && !reads_json(d)
}

impl Checker {
    fn run(&mut self, prelude: Vec<Vec<Expr>>, user: Vec<Vec<Expr>>) -> Result<InstId, Diag> {
        for b in BUILTINS {
            self.new_class(b, Span::default());
        }
        for f in &prelude {
            self.collect(f, None)?;
        }
        self.main_body.clear();
        for f in &user {
            self.collect(f, None)?;
        }
        self.link()?;
        self.rebinds = self.sm.files.iter().any(|f| !f.internal && (f.text.contains("instance_eval") || f.text.contains("instance_exec")));
        match self.settle_program() {
            Ok(main) => Ok(main),
            Err(d) => {
                // Check again, taking notes this time, to say where the problem came from
                self.trace = Some(Box::default());
                (self.global_over, self.ret_over, self.param_over) = Default::default();
                (self.dead, self.live, self.void_blocks, self.block_arity) = Default::default();
                (self.pins, self.pin_why) = Default::default();
                Err(match self.settle_program() {
                    Err(again) if again.msg == d.msg && again.span == d.span => self.explain(again),
                    _ => d,
                })
            }
        }
    }

    fn settle_program(&mut self) -> Result<InstId, Diag> {
        for _ in 0..500 {
            self.trace_reset();
            self.reset();
            match self.infer_program() {
                _ if self.stale => {}
                Ok(main) => return Ok(main),
                Err(Stop::Err(d)) | Err(Stop::Stuck(d)) => {
                    // Trying `[]` as a list of nil is a guess; do not report what follows from it
                    if let Some(p) = self.pin_why.get(&d.span).filter(|_| d.msg.starts_with("expected")) {
                        return Err(p[0].clone());
                    }
                    let guess = !self.guessed.is_empty() || d.msg.contains("Nil") || d.msg.contains("cannot tell");
                    return Err(self.first_problem.take().filter(|_| guess).unwrap_or(d));
                }
                Err(Stop::Restart | Stop::Again) => {}
            }
        }
        Err(Diag::new(Span::default(), "type inference did not settle").help("add type annotations to recursive methods"))
    }

    fn reset(&mut self) {
        self.subst.clear();
        self.undo = None;
        self.notes.bodies.clear();
        self.pinned.clear();
        self.stale = false;
        if std::mem::take(&mut self.repinned) {
            self.global_over.clear();
            self.ret_over.clear();
            self.param_over.clear();
        }
        self.origins.clear();
        self.links.clear();
        self.looking = false;
        self.global_insts.clear();
        self.hash_keys.clear();
        self.insts.clear();
        self.states.clear();
        self.by_def.clear();
        self.objs.clear();
        self.created.clear();
        self.keys.clear();
        self.param_seen.clear();
        self.first_problem = None;
        self.guessed.clear();
        self.global_fx.clear();
        self.globals.clear();
        self.global_state.clear();
        self.in_pending = false;
        self.force = false;
        self.depth = 0;
        self.wrap_error = None;
        self.keep_trace = None;
        self.report = None;
        for i in 0..self.global_defs.len() {
            let ty = match self.global_over.get(&Slot::Global(i)).cloned() {
                Some(t) => self.freshen(&t),
                None => self.fresh(),
            };
            let g = &self.global_defs[i];
            self.globals.push(Global { name: g.name.clone(), ty, mutable: g.mutable, body: None });
            self.global_state.push(None);
        }
    }

    fn finish(mut self, main: InstId) -> Program {
        let notes = self.finish_notes();
        let mut insts = std::mem::take(&mut self.insts);
        for i in &mut insts {
            i.self_ty = i.self_ty.as_ref().map(|t| self.resolve(t));
            i.args.iter_mut().flatten().for_each(|t| *t = self.resolve(t));
            i.ret = self.resolve(&i.ret);
            if let Some((p, r)) = &mut i.block {
                p.iter_mut().flatten().for_each(|t| *t = self.resolve(t));
                *r = self.resolve(r);
            }
            if let Some(b) = &mut i.body {
                self.resolve_body(b);
            }
        }
        let mut globals = std::mem::take(&mut self.globals);
        for g in &mut globals {
            g.ty = self.resolve(&g.ty);
            if let Some(b) = &mut g.body {
                self.resolve_body(b);
            }
        }
        // Flatten instance variables: one list per object, own class last
        let mut objects = vec![];
        // Looking up variables below can merge records, so list them first
        let all: Vec<_> = self.objs.iter().map(|o| (o.class, o.args.clone())).collect();
        for (class, args) in all {
            if self.classes[class].module || self.classes[class].abstract_ || self.classes[class].extern_.is_some() {
                continue;
            }
            let args: Vec<Ty> = args.iter().map(|t| self.resolve(t)).collect();
            if objects.iter().any(|(c, a, _): &(ClassId, Vec<Ty>, Vec<(String, Ty)>)| *c == class && *a == args) {
                continue;
            }
            let mut ivars: Vec<(String, Ty)> = vec![];
            for n in self.ivar_names(class) {
                if let Ok(t) = self.ivar_ty(class, &args, &n, Span::default()) {
                    ivars.push((n, self.resolve(&t)));
                }
            }
            objects.push((class, args, ivars));
        }
        let mut keys = std::mem::take(&mut self.keys);
        for k in &mut keys {
            k.1 = k.1.iter().map(|t| self.resolve(t)).collect();
        }
        Program {
            keys,
            sm: self.sm,
            classes: self.classes,
            insts,
            globals,
            main,
            objects,
            wrap_error: self.wrap_error,
            keep_trace: self.keep_trace,
            report: self.report,
            profile: false,
            debug: self.probe.is_some_and(|p| matches!(p.what, Watch::Lines { .. })),
            funcs: self.funcs,
            ruby: None,
            notes,
        }
    }

    fn resolve_body(&self, b: &mut Body) {
        for l in &mut b.locals {
            l.ty = self.resolve(&l.ty);
        }
        self.resolve_expr(&mut b.expr);
    }

    fn resolve_expr(&self, e: &mut HExpr) {
        e.ty = self.resolve(&e.ty);
        let blk = |b: &mut HBlock| {
            b.ptys.iter_mut().for_each(|t| *t = self.resolve(t));
            b.ret = self.resolve(&b.ret);
            self.resolve_expr(&mut b.body);
            if let Option::Some((_, a, e)) = &mut b.brk {
                self.resolve_expr(a);
                self.resolve_expr(e);
            }
        };
        let r = |e: &mut HExpr| self.resolve_expr(e);
        use HKind::*;
        match &mut e.kind {
            Nil | Bool(_) | Int(_) | Float(_) | Str(_) | Sym(_) | Local(_) | SelfRef | IVar(_) | Global(_) | Retry => {}
            Concat(v) | Array(v) | Tuple(v) | Block(v) | Yield(v) => v.iter_mut().for_each(r),
            Hash(v) => v.iter_mut().for_each(|(k, v)| { r(k); r(v) }),
            Range(a, b, _) | And(a, b) | Or(a, b) | Same(a, b) => { r(a); r(b) }
            TupleGet(a, _) | SetLocal(_, a) | SetIVar(_, a) | SetGlobal(_, a) | Not(a) | IsSome(a) | Truthy(a) | IsA(a, _) | Some(a)
            | Upcast(a) | Narrow(a, _) | IntToFloat(a) | Return(a) | Break(a) | Next(a) | Raise(a) => r(a),
            Call(_, s, a, b) => {
                if let Option::Some(s) = s { r(s) }
                a.iter_mut().flatten().for_each(r);
                if let Option::Some(b) = b { blk(b) }
            }
            New(_, a, b) => {
                a.iter_mut().flatten().for_each(r);
                if let Option::Some(b) = b { blk(b) }
            }
            Extern { args, block, item, .. } => {
                item.iter_mut().for_each(|t| *t = self.resolve(t));
                args.iter_mut().for_each(|(_, a)| r(a));
                if let Option::Some(b) = block { blk(b) }
            }
            Match(s, arms) => { r(s); arms.iter_mut().for_each(|(_, _, e)| r(e)) }
            Switch(s, arms) => {
                r(s);
                for (t, _, e) in arms {
                    *t = self.resolve(t);
                    r(e);
                }
            }
            If(c, a, b) => { r(c); r(a); r(b) }
            While { cond, body, .. } => { r(cond); r(body) }
            Each { args, block, .. } => { args.iter_mut().for_each(r); blk(block) }
            Lambda { block, .. } => blk(block),
            CallProc(f, a) => { r(f); a.iter_mut().for_each(r) }
            Try { body, else_, handler, ensure, .. } => {
                r(body);
                [else_, handler, ensure].into_iter().flatten().for_each(|e| r(e));
            }
        }
    }

    // ---- collection ----

    fn new_class(&mut self, name: &str, span: Span) -> ClassId {
        let id = self.classes.len();
        self.by_name.insert(name.into(), id);
        self.classes.push(Class {
            name: name.into(),
            span,
            params: vec![],
            superclass: None,
            parent: if id == OBJECT { None } else { Some(OBJECT) },
            includes: vec![],
            module: false,
            abstract_: false,
            extern_: None,
            defs: vec![],
            sdefs: vec![],
            extend_self: false,
            macros: HashMap::new(),
            ivar_decls: vec![],
            ivar_inits: vec![],
            children: vec![],
            mentions: vec![],
            assigns: HashSet::new(),
        });
        id
    }

    /// Find a class or constant name as seen from inside `scope` (`A::B`).
    pub fn lookup_name<T: Copy>(&self, scope: &str, name: &str, map: impl Fn(&str) -> Option<T>) -> Option<T> {
        let mut s = scope;
        loop {
            let full = if s.is_empty() { name.to_string() } else { format!("{s}::{name}") };
            if let Some(x) = map(&full) {
                return Some(x);
            }
            if s.is_empty() {
                return None;
            }
            s = s.rfind("::").map_or("", |i| &s[..i]);
        }
    }

    pub fn find_class(&self, scope: &str, name: &str) -> Option<ClassId> {
        self.lookup_name(scope, name, |n| self.by_name.get(n).copied())
    }

    fn collect(&mut self, items: &[Expr], class: Option<ClassId>) -> Result<(), Diag> {
        let mut mode = (Vis::Public, false);
        for e in items {
            self.collect_item(e, class, &mut mode)?;
        }
        Ok(())
    }

    fn collect_item(&mut self, e: &Expr, class: Option<ClassId>, mode: &mut (Vis, bool)) -> Result<(), Diag> {
        let scope = class.map_or(String::new(), |c| self.classes[c].name.clone());
        match &e.kind {
            K::Class(d) => {
                let full = if scope.is_empty() { d.name.clone() } else { format!("{scope}::{}", d.name) };
                let known = self.by_name.get(&full).copied();
                let other = match full.as_str() {
                    "Integer" => "Int",
                    "TrueClass" | "FalseClass" => "Bool",
                    "NilClass" => "Nil",
                    _ => "",
                };
                if known.is_none() && !other.is_empty() && d.superclass.is_none() && !d.module {
                    return Err(Diag::new(d.span, format!("`{full}` is called `{other}` in Hesson")).help(format!("write `class {other}` to add methods to it")));
                }
                let id = known.unwrap_or_else(|| self.new_class(&full, d.span));
                if let (Some(_), Some(s), Some(old)) = (known, &d.superclass, &self.classes[id].superclass) {
                    if self.sm.text(s.span) != self.sm.text(old.span) {
                        return Err(Diag::new(s.span, format!("superclass of `{full}` does not match its earlier definition")));
                    }
                }
                let c = &mut self.classes[id];
                c.module |= d.module;
                c.abstract_ |= d.abstract_;
                if !d.params.is_empty() {
                    c.params = d.params.clone();
                }
                if d.extern_.is_some() {
                    c.extern_ = d.extern_.clone();
                }
                let first_super = c.superclass.is_none() && d.superclass.is_some();
                if first_super {
                    c.superclass = d.superclass.clone();
                }
                if let (true, Some(s)) = (first_super, &d.superclass) {
                    let TypeExprKind::Named(n, _) = &s.kind else {
                        return Err(Diag::new(s.span, "expected a class name"));
                    };
                    let Some(p) = self.find_class(&full, n) else {
                        return Err(Diag::new(s.span, format!("undefined class `{n}`")));
                    };
                    if (p < EXCEPTION && p != OBJECT) || self.classes[p].module || self.classes[p].extern_.is_some() {
                        return Err(Diag::new(s.span, format!("`{n}` cannot be inherited from")));
                    }
                    if self.ancestors(p).contains(&id) {
                        return Err(Diag::new(s.span, "a class cannot inherit from itself"));
                    }
                    self.classes[id].parent = Some(p);
                    if p != OBJECT {
                        self.classes[p].children.push(id);
                    }
                }
                self.collect(&d.body, Some(id))?;
                if first_super {
                    let p = self.classes[id].parent.unwrap();
                    self.hook(p, "inherited", id, d.span)?;
                }
            }
            K::Def(d) => {
                let mut d = d.clone();
                if class.is_some_and(|c| self.classes[c].extend_self) && !d.on_self {
                    self.add_def(Rc::new(Def { on_self: true, ..(*d).clone() }), class);
                }
                if mode.0 != Vis::Public && !d.on_self {
                    Rc::make_mut(&mut d).vis = mode.0;
                }
                if mode.1 {
                    self.add_def(Rc::new(Def { on_self: true, vis: Vis::Public, ..(*d).clone() }), class);
                }
                self.add_def(d, class);
            }
            K::Private(None) => mode.0 = Vis::Private,
            K::Private(Some(d)) => {
                let mut p = (Vis::Private, false);
                self.collect_item(d, class, &mut p)?;
            }
            K::Macro(m) => {
                match class {
                    Some(c) => self.classes[c].macros.insert(m.name.clone(), m.clone()),
                    None => self.macros.insert(m.name.clone(), m.clone()),
                };
            }
            K::Block(b) if !b.is_empty() && b.iter().all(|e| matches!(e.kind, K::Include(_) | K::Class(_) | K::Def(_))) => {
                for e in b {
                    self.collect_item(e, class, mode)?;
                }
            }
            K::Include(t) => {
                let Some(c) = class else {
                    return Err(Diag::new(e.span, "`include` only works inside a class or module"));
                };
                let TypeExprKind::Named(n, _) = &t.kind else {
                    return Err(Diag::new(t.span, "expected a module name"));
                };
                match self.find_class(&scope, n) {
                    Some(m) if self.classes[m].module => {
                        if !self.classes[c].includes.iter().any(|(x, _)| *x == m) {
                            self.classes[c].includes.push((m, t.clone()));
                            self.classes[m].children.push(c);
                            self.hook(m, "included", c, e.span)?;
                        }
                    }
                    Some(_) => return Err(Diag::new(t.span, format!("`{n}` is a class, not a module"))),
                    None => return Err(Diag::new(t.span, format!("undefined module `{n}`"))),
                }
            }
            K::Require(_) => {}
            K::Assign(t, v) if matches!(t.kind, K::Const(_)) => {
                let K::Const(n) = &t.kind else { unreachable!() };
                self.add_global(n, &scope, class, None, v, false, t.span)?;
            }
            K::Assign(t, v) if class.is_some() && matches!(t.kind, K::CVar(_)) => {
                let K::CVar(n) = &t.kind else { unreachable!() };
                self.add_global(&format!("@@{n}"), &scope, class, None, v, true, t.span)?;
            }
            K::Declare(t, ty, Some(v)) if class.is_some() && matches!(t.kind, K::CVar(_)) => {
                let K::CVar(n) = &t.kind else { unreachable!() };
                self.add_global(&format!("@@{n}"), &scope, class, Some(ty.clone()), v, true, t.span)?;
            }
            K::Assign(t, v) if class.is_some() && matches!(t.kind, K::IVar(_)) => {
                let K::IVar(n) = &t.kind else { unreachable!() };
                self.add_ivar_init(class.unwrap(), n, v);
            }
            K::Declare(t, ty, v) if class.is_some() && matches!(t.kind, K::IVar(_)) => {
                let K::IVar(n) = &t.kind else { unreachable!() };
                let c = class.unwrap();
                self.classes[c].ivar_decls.push((n.clone(), ty.clone()));
                self.mention(c, n);
                if let Some(v) = v {
                    self.add_ivar_init(c, n, v);
                }
            }
            K::MacroCode(s) => {
                let info = class.map(|c| self.type_info(c, &[]));
                let code = self.expand_code(*s, info, HashMap::new(), &[])?;
                self.collect(&code, class)?;
            }
            K::Call(c) if c.recv.is_none() && c.name == "alias_method" && self.find_macro("alias_method", class).is_none() => {
                let [K::Sym(new), K::Sym(old)] = &c.args.iter().map(|a| a.value.kind.clone()).collect::<Vec<_>>()[..] else {
                    return Err(Diag::new(e.span, "`alias_method` takes two symbols: the new name and the old one"));
                };
                let found: Vec<Rc<Def>> = match class {
                    Some(c) => self.ancestors(c).into_iter().map(|a| self.classes[a].defs.iter().filter(|d| d.name == *old).cloned().collect::<Vec<_>>()).find(|v| !v.is_empty()).unwrap_or_default(),
                    None => self.funcs.get(old).cloned().unwrap_or_default(),
                };
                if found.is_empty() {
                    return Err(Diag::new(e.span, format!("there is no method `{old}` to alias")));
                }
                for d in found {
                    self.add_def(Rc::new(Def { name: new.clone(), ..(*d).clone() }), class);
                }
            }
            K::Ident(n) if class.is_some() && matches!(n.as_str(), "public" | "protected" | "module_function") => match n.as_str() {
                "public" => mode.0 = Vis::Public,
                "protected" => mode.0 = Vis::Protected,
                _ => mode.1 = true,
            },
            // `protected :a, :b`, `extend self` and the like
            K::Call(c) if class.is_some() && c.recv.is_none() && matches!(c.name.as_str(), "public" | "protected" | "private" | "private_class_method" | "module_function" | "extend") => {
                let class = class.unwrap();
                for a in &c.args {
                    self.modify(class, &c.name, &a.value)?;
                }
            }
            // A macro call that defines things
            K::Call(_) | K::Ident(_) => {
                let (name, args, block): (&str, &[Arg], _) = match &e.kind {
                    K::Call(c) if c.recv.is_none() => (&c.name, &c.args, c.block.as_ref()),
                    K::Ident(n) => (n, &[], None),
                    _ => ("", &[], None),
                };
                match self.find_macro(name, class) {
                    Some(m) => {
                        let mut locals = vec![];
                        assigned_names(&self.main_body, &mut locals);
                        let info = class.map(|c| self.type_info(c, &[]));
                        let code = self.expand_macro(&m, args, block, e.span, info, &locals)?;
                        self.collect(&code, class)?;
                    }
                    None if class.is_some_and(|c| self.runs_in_class(c, name)) => self.class_code(class.unwrap(), e),
                    None if class.is_some() => {
                        return Err(Diag::new(e.span, format!("undefined macro or class method `{name}`"))
                            .help(match closest(name, self.class_words(class.unwrap()).iter().map(|s| s.as_str())) {
                                Some(n) => format!("did you mean `{n}`?"),
                                None => "a class body can call macros, class methods and functions that are defined above it".into(),
                            }));
                    }
                    None => self.main_body.push(e.clone()),
                }
            }
            // `self.table = "people"`, `@@count += 1`
            K::Assign(t, _) | K::OpAssign(t, _, _) if class.is_some() && matches!(t.kind, K::Call(_) | K::CVar(_)) => self.class_code(class.unwrap(), e),
            _ if class.is_some() => {
                return Err(Diag::new(e.span, "code in a class body must be a definition or a call").help("put this in a class method and call that here"));
            }
            _ => self.main_body.push(e.clone()),
        }
        Ok(())
    }

    /// Is this call in a class body one to a class method or function?
    fn runs_in_class(&self, c: ClassId, name: &str) -> bool {
        name.is_empty() || matches!(name, "raise" | "format" | "printf") || self.funcs.contains_key(name)
            || self.ancestors(c).into_iter().any(|a| self.classes[a].sdefs.iter().any(|d| d.name == name))
    }

    fn class_words(&self, c: ClassId) -> Vec<String> {
        let all = self.ancestors(c).into_iter().flat_map(|a| self.classes[a].sdefs.iter().map(|d| d.name.clone()).chain(self.classes[a].macros.keys().cloned()));
        all.chain(self.macros.keys().cloned()).filter(|n| !n.starts_with("__")).collect()
    }

    /// Code in a class body that runs when the program gets there, with the class as `self`.
    fn class_code(&mut self, c: ClassId, e: &Expr) {
        let name = format!("{CLASS_BODY}{}", self.main_body.len());
        let d = Def {
            name: name.clone(),
            span: e.span,
            on_self: true,
            params: vec![],
            block: None,
            ret: Some(TypeExpr { kind: TypeExprKind::Named("Nil".into(), vec![]), span: e.span }),
            body: vec![e.clone()],
            extern_: None,
            abstract_: false,
            vis: Vis::Public,
            yields: false,
        };
        self.add_def(Rc::new(d), Some(c));
        let on = Expr::new(K::Const(self.classes[c].name.clone()), e.span);
        self.main_body.push(Expr::new(K::Call(Box::new(Call { recv: Some(on), name, name_span: e.span, args: vec![], block: None, safe: false })), e.span));
    }

    /// The variable behind `@name` in a class method. Every class has its own, which starts as nil.
    pub fn class_ivar(&mut self, c: ClassId, n: &str, sp: Span) -> usize {
        let name = format!("{}::@{n}", self.classes[c].name);
        if let Some(g) = self.global_names.get(&name) {
            return *g;
        }
        let g = self.global_defs.len();
        self.global_names.insert(name.clone(), g);
        self.global_defs.push(GlobalDef { name: name.clone(), span: sp, owner: Some(c), ty: None, value: Expr::new(K::Nil, sp), mutable: true });
        let ty = self.fresh();
        self.globals.push(Global { name, ty, mutable: true, body: None });
        self.global_state.push(None);
        g
    }

    /// Change how methods that already exist can be called.
    fn modify(&mut self, class: ClassId, how: &str, what: &Expr) -> Result<(), Diag> {
        let scope = self.classes[class].name.clone();
        let on_self = |d: &Rc<Def>| Rc::new(Def { on_self: true, vis: Vis::Public, ..(**d).clone() });
        match (&what.kind, how) {
            (K::SelfRef, "extend") => {
                for d in self.classes[class].defs.clone() {
                    self.add_def(on_self(&d), Some(class));
                }
                self.classes[class].extend_self = true;
            }
            (K::Const(n), "extend") => {
                let Some(m) = self.find_class(&scope, n).filter(|m| self.classes[*m].module) else {
                    return Err(Diag::new(what.span, format!("undefined module `{n}`")));
                };
                for k in self.ancestors(m) {
                    for d in if self.classes[k].module { self.classes[k].defs.clone() } else { vec![] } {
                        self.add_def(on_self(&d), Some(class));
                    }
                }
            }
            (K::Def(d), "protected" | "public") => {
                let vis = if how == "public" { Vis::Public } else { Vis::Protected };
                self.add_def(Rc::new(Def { vis, ..(**d).clone() }), Some(class));
            }
            (K::Def(d), "private_class_method") if d.on_self => self.add_def(Rc::new(Def { vis: Vis::Private, ..(**d).clone() }), Some(class)),
            (K::Def(d), "module_function") => {
                self.add_def(d.clone(), Some(class));
                self.add_def(on_self(d), Some(class));
            }
            (K::Sym(n), _) if how != "extend" => {
                let k = &mut self.classes[class];
                let list = if how == "private_class_method" { &mut k.sdefs } else { &mut k.defs };
                let mut found = vec![];
                for d in list.iter_mut().filter(|d| d.name == *n) {
                    match how {
                        "module_function" => {}
                        "public" => Rc::make_mut(d).vis = Vis::Public,
                        "protected" => Rc::make_mut(d).vis = Vis::Protected,
                        _ => Rc::make_mut(d).vis = Vis::Private,
                    }
                    found.push(d.clone());
                }
                if found.is_empty() {
                    return Err(Diag::new(what.span, format!("there is no method `{n}` here yet")));
                }
                if how == "module_function" {
                    for d in found {
                        self.add_def(on_self(&d), Some(class));
                    }
                }
            }
            _ => return Err(Diag::new(what.span, format!("`{how}` cannot be used with this"))),
        }
        Ok(())
    }

    fn hook(&mut self, from: ClassId, name: &str, on: ClassId, at: Span) -> Result<(), Diag> {
        let m = self.ancestors(from).into_iter().find_map(|a| self.classes[a].macros.get(name).cloned());
        if let Some(m) = m {
            let info = self.type_info(on, &[]);
            let code = self.expand_macro(&m, &[], None, at, Some(info), &[])?;
            self.collect(&code, Some(on))?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn add_global(&mut self, n: &str, scope: &str, owner: Option<ClassId>, ty: Option<TypeExpr>, v: &Expr, mutable: bool, span: Span) -> Result<(), Diag> {
        let full = if scope.is_empty() { n.to_string() } else { format!("{scope}::{n}") };
        if !mutable && self.global_names.contains_key(&full) {
            return Err(Diag::new(span, format!("constant `{full}` is already defined")));
        }
        self.global_names.insert(full.clone(), self.global_defs.len());
        self.global_defs.push(GlobalDef { name: full, span, owner, ty, value: v.clone(), mutable });
        Ok(())
    }

    fn add_ivar_init(&mut self, c: ClassId, n: &str, v: &Expr) {
        self.mention(c, n);
        self.classes[c].assigns.insert(n.into());
        self.classes[c].ivar_inits.push((n.into(), v.clone()));
    }

    fn mention(&mut self, c: ClassId, n: &str) {
        if !self.classes[c].mentions.iter().any(|m| m == n) {
            self.classes[c].mentions.push(n.into());
        }
    }

    fn add_def(&mut self, d: Rc<Def>, class: Option<ClassId>) {
        if let Some(c) = class {
            for p in d.params.iter().filter(|p| p.ivar) {
                self.mention(c, &p.name);
                self.classes[c].assigns.insert(p.name.clone());
            }
            let (mut used, mut set) = (vec![], vec![]);
            for e in &d.body {
                e.walk(&mut |e| match &e.kind {
                    K::IVar(n) => used.push(n.clone()),
                    K::Assign(t, _) | K::OpAssign(t, _, _) | K::Declare(t, _, _) => if let K::IVar(n) = &t.kind { set.push(n.clone()) },
                    K::MultiAssign(ts, _) => ts.iter().for_each(|t| if let K::IVar(n) = &t.kind { set.push(n.clone()) }),
                    _ => {}
                });
            }
            // `@name` in a class method belongs to the class itself
            if !d.on_self {
                for n in used {
                    self.mention(c, &n);
                }
                self.classes[c].assigns.extend(set);
            }
        }
        let sm = &self.sm;
        let sig = |d: &Def| {
            let p: Vec<String> = d.params.iter().map(|p| p.ty.as_ref().map_or("_".into(), |t| sm.text(t.span).to_string())).collect();
            (p, d.yields || d.block.is_some())
        };
        let same = |o: &Rc<Def>| o.name == d.name && sig(o) == sig(&d);
        let list = match class {
            Some(c) if d.on_self => &mut self.classes[c].sdefs,
            Some(c) => &mut self.classes[c].defs,
            None => self.funcs.entry(d.name.clone()).or_default(),
        };
        // A later definition with the same signature replaces the earlier one
        match list.iter().position(same) {
            Some(i) => list[i] = d,
            None => list.push(d),
        }
    }

    fn link(&mut self) -> Result<(), Diag> {
        // A subclass of a class with type parameters must fix or repeat them
        for c in 0..self.classes.len() {
            if let Some(s) = self.classes[c].superclass.clone() {
                let p = self.classes[c].parent.unwrap();
                let n = if let TypeExprKind::Named(_, a) = &s.kind { a.len() } else { 0 };
                if n != self.classes[p].params.len() {
                    return Err(Diag::new(s.span, format!("`{}` takes {} type argument(s)", self.classes[p].name, self.classes[p].params.len())));
                }
            }
        }
        Ok(())
    }

    // ---- macros ----

    pub fn find_macro(&self, name: &str, class: Option<ClassId>) -> Option<Rc<MacroDef>> {
        let own = class.and_then(|c| self.ancestors(c).into_iter().find_map(|a| self.classes[a].macros.get(name).cloned()));
        own.or_else(|| self.macros.get(name).cloned())
    }

    pub fn type_info(&mut self, c: ClassId, args: &[Ty]) -> TypeInfo {
        let mut ivars = vec![];
        for n in self.ivar_names(c) {
            // Prefer the written type; otherwise whatever is known so far
            let decl = self.ancestors(c).into_iter().find_map(|a| self.classes[a].ivar_decls.iter().find(|d| d.0 == n).map(|d| self.sm.text(d.1.span).to_string()));
            let ty = decl.or_else(|| {
                let o = self.objs.iter().find(|o| o.class == self.ivar_owner(c, &n) && (args.is_empty() || o.args.len() != args.len() || o.args == args))?;
                let t = &o.ivars.iter().find(|i| i.0 == n)?.1;
                (!self.has_vars(t)).then(|| self.show(t))
            });
            let set = |d: &&Rc<Def>| d.name == "initialize" && !reads_json(d);
            let param = self.ancestors(c).into_iter().find_map(|a| self.classes[a].defs.iter().filter(set).find_map(|d| d.params.iter().find(|p| p.ivar && p.name == n).cloned()));
            let ty = ty.or_else(|| param.as_ref()?.ty.as_ref().map(|t| self.sm.text(t.span).to_string()));
            let init = self.ancestors(c).into_iter().find_map(|a| self.classes[a].ivar_inits.iter().find(|i| i.0 == n).map(|i| i.1.span));
            let value = init.or_else(|| param?.default.map(|d| d.span)).map(|s| self.sm.text(s).to_string());
            ivars.push((n, ty, value));
        }
        let mut methods = vec![];
        for a in self.ancestors(c).into_iter().filter(|a| *a != OBJECT) {
            for d in &self.classes[a].defs {
                if !methods.contains(&d.name) {
                    methods.push(d.name.clone());
                }
            }
        }
        TypeInfo {
            name: self.classes[c].name.clone(),
            superclass: self.classes[c].parent.filter(|p| *p != OBJECT).map(|p| self.classes[p].name.clone()),
            ivars,
            methods,
            subclasses: self.classes[c].children.iter().map(|c| self.classes[*c].name.clone()).collect(),
            abstract_: self.classes[c].abstract_,
        }
    }

    pub fn expand_macro(&mut self, m: &MacroDef, args: &[Arg], block: Option<&Block>, at: Span, info: Option<TypeInfo>, locals: &[String]) -> Result<Rc<Vec<Expr>>, Diag> {
        let vars = hesson_macro::bind(&self.sm, m, args, block, at)?;
        self.expand_at(m.body, at, info, vars, locals, &m.name)
    }

    pub fn expand_code(&mut self, code: Span, info: Option<TypeInfo>, vars: HashMap<String, Val>, locals: &[String]) -> Result<Rc<Vec<Expr>>, Diag> {
        self.expand_at(code, code, info, vars, locals, "macro code")
    }

    fn expand_at(&mut self, body: Span, at: Span, info: Option<TypeInfo>, vars: HashMap<String, Val>, locals: &[String], what: &str) -> Result<Rc<Vec<Expr>>, Diag> {
        let key = (at, format!("{what} {}", info.as_ref().map_or("", |i| &i.name)));
        // While collecting, a class can still grow, so only reuse code during inference
        if !self.insts.is_empty() {
            if let Some(e) = self.expansions.get(&key) {
                return Ok(e.clone());
            }
        }
        let mut depth = 0;
        let mut s = at;
        while let Some(p) = self.sm.file(s.file).expanded_from {
            depth += 1;
            s = p;
        }
        if depth > 60 {
            return Err(Diag::new(at, "this macro expands forever"));
        }
        let mut env = Env { vars, type_: info.map(Rc::new) };
        let text = hesson_macro::expand(&self.sm, body, &mut env).map_err(|d| {
            if d.for_caller && body != at {
                Diag::new(at, d.msg)
            } else if d.span == at {
                d
            } else {
                with_trace(d, at, "this macro")
            }
        })?;
        let internal = self.sm.file(at.file).internal;
        let f = self.sm.add(&format!("<{what}>"), &text, internal, Some(at));
        let e = Rc::new(parser::parse_with_locals(&self.sm, f, locals)?);
        self.expansions.insert(key, e.clone());
        Ok(e)
    }

    // ---- instance variables ----

    pub fn ivar_names(&self, c: ClassId) -> Vec<String> {
        let mut out: Vec<String> = vec![];
        for a in self.ancestors(c).into_iter().rev() {
            for n in &self.classes[a].mentions {
                if !out.contains(n) {
                    out.push(n.clone());
                }
            }
        }
        out
    }

    /// The topmost class that uses `@name`; subclasses share its type.
    pub fn ivar_owner(&self, c: ClassId, name: &str) -> ClassId {
        let mut owner = c;
        let mut p = Some(c);
        while let Some(x) = p {
            if self.classes[x].mentions.iter().any(|m| m == name) {
                owner = x;
            }
            p = self.classes[x].parent;
        }
        owner
    }

    /// Instance variables that every `initialize` of `c` sets.
    pub fn init_assigns(&self, c: ClassId) -> HashSet<String> {
        let anc = self.ancestors(c);
        let mut out: HashSet<String> = anc.iter().flat_map(|a| self.classes[*a].ivar_inits.iter().map(|i| i.0.clone())).collect();
        if let Some(i) = anc.iter().position(|a| self.classes[*a].defs.iter().any(sets_up)) {
            out.extend(self.init_from(&anc[i..]));
        } else if anc.iter().any(|a| self.classes[*a].defs.iter().any(|d| reads_json(d))) {
            // Only `from_json` creates this
            out.extend(self.ivar_names(c));
        }
        out
    }

    fn init_from(&self, anc: &[ClassId]) -> HashSet<String> {
        let mut result: Option<HashSet<String>> = None;
        let Some(i) = anc.iter().position(|a| self.classes[*a].defs.iter().any(sets_up)) else {
            return HashSet::new();
        };
        for d in self.classes[anc[i]].defs.iter().filter(|d| sets_up(d)) {
            let mut s: HashSet<String> = d.params.iter().filter(|p| p.ivar).map(|p| p.name.clone()).collect();
            self.definite(&d.body, &anc[i + 1..], &mut s);
            result = Some(match result {
                None => s,
                Some(r) => r.intersection(&s).cloned().collect(),
            });
        }
        result.unwrap_or_default()
    }

    /// Adds the variables that `body` assigns on every path.
    fn definite(&self, body: &[Expr], up: &[ClassId], out: &mut HashSet<String>) {
        for e in body {
            match &e.kind {
                K::Assign(t, v) => {
                    self.definite(std::slice::from_ref(v), up, out);
                    if let K::IVar(n) = &t.kind {
                        out.insert(n.clone());
                    }
                }
                K::Declare(t, _, Some(_)) => {
                    if let K::IVar(n) = &t.kind {
                        out.insert(n.clone());
                    }
                }
                K::MultiAssign(ts, _) => ts.iter().for_each(|t| if let K::IVar(n) = &t.kind { out.insert(n.clone()); }),
                K::Super(_) => out.extend(self.init_from(up)),
                K::Block(b) => self.definite(b, up, out),
                K::Begin(b) if b.rescues.is_empty() => self.definite(&b.body, up, out),
                K::If(_, a, b) => {
                    let (mut x, mut y) = (out.clone(), out.clone());
                    self.definite(a, up, &mut x);
                    self.definite(b, up, &mut y);
                    let leaves = |b: &[Expr]| b.last().is_some_and(|e| match &e.kind {
                        K::Return(_) => true,
                        K::Call(c) => c.recv.is_none() && c.name == "raise",
                        _ => false,
                    });
                    *out = if leaves(a) { y } else if leaves(b) { x } else { x.intersection(&y).cloned().collect() };
                }
                K::Case(_, whens, Some(els)) => {
                    let mut acc = out.clone();
                    self.definite(els, up, &mut acc);
                    for w in whens {
                        let mut x = out.clone();
                        self.definite(&w.body, up, &mut x);
                        acc = acc.intersection(&x).cloned().collect();
                    }
                    *out = acc;
                }
                _ => {}
            }
        }
    }

    /// The object record for `class(args)`, merging records whose arguments became equal.
    pub fn obj(&mut self, class: ClassId, args: &[Ty]) -> usize {
        let own = args.to_vec();
        let args: Vec<Ty> = args.iter().map(|t| self.resolve(t)).collect();
        let mut hits = vec![];
        for i in 0..self.objs.len() {
            if self.objs[i].class == class && self.objs[i].args.iter().map(|t| self.resolve(t)).eq(args.iter().cloned()) {
                hits.push(i);
            }
        }
        let Some(&first) = hits.first() else {
            self.objs.push(Obj { class, args: own, ivars: vec![] });
            return self.objs.len() - 1;
        };
        for (a, b) in self.objs[first].args.clone().iter().zip(&own) {
            self.follow(a, b);
        }
        for i in hits.into_iter().skip(1).rev() {
            let o = self.objs.remove(i);
            for (n, t) in o.ivars {
                match self.objs[first].ivars.iter().find(|x| x.0 == n).map(|x| x.1.clone()) {
                    Some(u) => {
                        self.unify(&t, &u);
                    }
                    None => self.objs[first].ivars.push((n, t)),
                }
            }
        }
        first
    }

    pub fn ivar_ty(&mut self, class: ClassId, args: &[Ty], name: &str, span: Span) -> R<Ty> {
        let owner = self.ivar_owner(class, name);
        let oargs = self.ancestor_args(class, args, owner).unwrap_or_default();
        let o = self.obj(owner, &oargs);
        if let Some((_, t)) = self.objs[o].ivars.iter().find(|i| i.0 == name) {
            return Ok(t.clone());
        }
        // Written type, possibly in an included module
        for (a, aargs) in self.mro(class, args) {
            if let Some((_, te)) = self.classes[a].ivar_decls.iter().find(|d| d.0 == name).cloned() {
                let mut tenv = self.class_tenv(a, &aargs);
                let scope = self.classes[a].name.clone();
                let t = self.resolve_type(&te, &scope, &mut tenv, false)?;
                if !matches!(self.shallow(&t), Ty::Opt(_)) && self.is_new_able(class) && !self.init_assigns(class).contains(name) {
                    return Err(Stop::Err(Diag::new(te.span, format!("`@{name}` is not set when a `{}` is created", self.classes[class].name))
                        .help("assign it on every path through `initialize`, give it a default here, or make its type optional with `?`")));
                }
                let o = self.obj(owner, &oargs);
                self.objs[o].ivars.push((name.into(), t.clone()));
                return Ok(t);
            }
        }
        let family = concrete(&self.classes, owner);
        let up = self.ancestors(class);
        if !family.iter().chain(&up).any(|c| self.classes[*c].assigns.contains(name)
            || self.ancestors(*c).iter().any(|a| self.classes[*a].assigns.contains(name)))
        {
            return Err(Stop::Err(Diag::new(span, format!("`@{name}` is never assigned")).help("check the spelling, or assign it in `initialize`")));
        }
        let key = Slot::IVar(self.show(&Ty::Con(owner, oargs.clone())), name.into());
        let t = if let Some(t) = self.global_over.get(&key).cloned() {
            self.freshen(&t)
        } else if family.iter().all(|c| self.init_assigns(*c).contains(name)) {
            self.fresh()
        } else {
            let v = self.fresh();
            Ty::opt(v)
        };
        self.objs[o].ivars.push((name.into(), t.clone()));
        Ok(t)
    }

    fn is_new_able(&self, c: ClassId) -> bool {
        !self.classes[c].module && !self.classes[c].abstract_
    }

    // ---- types ----

    /// Method resolution order with type arguments filled in.
    pub fn mro(&mut self, c: ClassId, args: &[Ty]) -> Vec<(ClassId, Vec<Ty>)> {
        let mut out = vec![(c, args.to_vec())];
        let mut tenv = self.class_tenv(c, args);
        let scope = self.classes[c].name.clone();
        for (m, te) in self.classes[c].includes.clone().into_iter().rev() {
            let margs = match &te.kind {
                TypeExprKind::Named(_, a) if a.len() == self.classes[m].params.len() => {
                    a.iter().map(|t| self.resolve_type(t, &scope, &mut tenv, false).unwrap_or(Ty::Nil)).collect()
                }
                _ => vec![],
            };
            out.extend(self.mro(m, &margs));
        }
        if let Some(p) = self.classes[c].parent {
            let pargs: Vec<Ty> = match self.classes[c].superclass.clone().map(|s| s.kind) {
                Some(TypeExprKind::Named(_, a)) => a.iter().map(|t| self.resolve_type(t, &scope, &mut tenv, false).unwrap_or(Ty::Nil)).collect(),
                _ => vec![],
            };
            out.extend(self.mro(p, &pargs));
        }
        // Modules also list Object, which has to come after the parent class
        let mut seen = HashSet::new();
        out.retain(|(k, _)| *k != OBJECT && seen.insert(*k));
        out.push((OBJECT, vec![]));
        out
    }

    pub fn class_tenv(&self, c: ClassId, args: &[Ty]) -> HashMap<String, Ty> {
        self.classes[c].params.iter().cloned().zip(args.iter().cloned()).collect()
    }

    /// Turn a written type into a type. With `free`, unknown one-letter names
    /// become type parameters of the method.
    pub fn resolve_type(&mut self, t: &TypeExpr, scope: &str, tenv: &mut HashMap<String, Ty>, free: bool) -> R<Ty> {
        Ok(match &t.kind {
            TypeExprKind::Option(a) => Ty::opt(self.resolve_type(a, scope, tenv, free)?),
            TypeExprKind::Union(a) => {
                let mut t = Ty::Never;
                for x in a {
                    let x = self.resolve_type(x, scope, tenv, free)?;
                    t = self.join(&t, &x).unwrap_or(x);
                }
                t
            }
            TypeExprKind::Tuple(a) => Ty::Tuple(a.iter().map(|t| self.resolve_type(t, scope, tenv, free)).collect::<R<_>>()?),
            TypeExprKind::Proc(a, r) => {
                let a = a.iter().map(|t| self.resolve_type(t, scope, tenv, free)).collect::<R<_>>()?;
                Ty::Proc(a, Box::new(self.resolve_type(r, scope, tenv, free)?))
            }
            TypeExprKind::SelfType => match tenv.get("self") {
                Some(Ty::Exact(c, a)) => Ty::Con(*c, a.clone()),
                Some(t) => t.clone(),
                None => return err(t.span, "`self` is not a type here"),
            },
            TypeExprKind::Named(n, args) => {
                if let Some(t) = tenv.get(n) {
                    return Ok(t.clone());
                }
                if n == "Nil" || n == "Never" {
                    return Ok(if n == "Nil" { Ty::Nil } else { Ty::Never });
                }
                // `is_a?(Proc)`: any proc
                if n == "Proc" && free {
                    return Ok(Ty::Proc(vec![Ty::Void], Box::new(Ty::Void)));
                }
                let args = args.iter().map(|t| self.resolve_type(t, scope, tenv, free)).collect::<R<Vec<_>>>()?;
                // A program's class `T` must not capture the `T` of the core library
                let own = !(n.len() == 1 && self.sm.file(t.span.file).internal);
                let Some(c) = (if own { self.find_class(scope, n) } else { None }) else {
                    if free && n.len() == 1 {
                        let v = self.fresh();
                        tenv.insert(n.clone(), v.clone());
                        return Ok(v);
                    }
                    let mut d = Diag::new(t.span, format!("undefined type `{n}`"));
                    if let Some(s) = closest(n, self.by_name.keys().map(|s| s.as_str())) {
                        d = d.help(format!("did you mean `{s}`?"));
                    }
                    return Err(Stop::Err(d));
                };
                let want = self.classes[c].params.len();
                if args.len() != want {
                    if args.is_empty() && free {
                        return Ok(Ty::Con(c, (0..want).map(|_| self.fresh()).collect()));
                    }
                    return err(t.span, format!("`{n}` takes {want} type argument(s), such as `{n}({})`", vec!["Int"; want.max(1)].join(", ")));
                }
                if self.notes.on {
                    let at = Span { hi: t.span.lo + n.len() as u32, ..t.span };
                    self.notes.classes.insert((at, c));
                }
                if c == OBJECT {
                    return err(t.span, "`Object` cannot be used as a type");
                }
                Ty::Con(c, args)
            }
        })
    }
}

pub fn with_trace(mut d: Diag, at: Span, what: &str) -> Diag {
    if d.trace.len() < 12 {
        d.trace.push((at, what.into()));
    }
    d
}

/// The candidate with the smallest edit distance, if it is close enough.
pub fn closest<'a>(name: &str, all: impl Iterator<Item = &'a str>) -> Option<String> {
    // `/` is not a typing mistake for `*`
    if !name.contains(|c: char| c.is_alphanumeric()) {
        return None;
    }
    let dist = |a: &str, b: &str| {
        let b: Vec<char> = b.chars().collect();
        let mut row: Vec<usize> = (0..=b.len()).collect();
        for (i, c) in a.chars().enumerate() {
            let mut prev = row[0];
            row[0] = i + 1;
            for j in 0..b.len() {
                let cur = row[j + 1];
                row[j + 1] = (prev + (c != b[j]) as usize).min(cur + 1).min(row[j] + 1);
                prev = cur;
            }
        }
        row[b.len()]
    };
    all.filter(|s| !s.starts_with("__") && *s != name)
        .map(|s| {
            // Swapped letters count as one mistake
            let letters = |s: &str| {
                let mut v: Vec<char> = s.chars().collect();
                v.sort();
                v
            };
            let d = dist(name, s);
            (if d == 2 && letters(name) == letters(s) { 1 } else { d }, s)
        })
        .filter(|(d, s)| *d <= (name.len().min(s.len()) / 3).max(1))
        .min()
        .map(|(_, s)| s.to_string())
}
