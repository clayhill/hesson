//! Inference of bodies: expressions, local variables and flow typing.
use crate::calls::seq;
use crate::hir::*;
use crate::notes::{Fact, Facts, Kind};
use crate::program::{closest, err, with_trace, Checker, InstState, Origin, State, Stop, LIST, R};
use crate::unify::Slot;
use hesson_syntax::ast::*;
use hesson_syntax::{Diag, Span};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use ExprKind as K;

const PATHS: LocalId = 1 << (usize::BITS - 4);

/// What the surrounding code does with a value.
#[derive(Clone, Copy)]
pub enum Want<'a> {
    /// Nothing
    Void,
    Any,
    /// Probably stores it in a place of this type
    Ty(&'a Ty),
    /// Returns it from the method
    Tail,
}

#[derive(Clone, Default)]
pub struct Flow {
    pub assigned: HashSet<LocalId>,
    /// Locals known to have a more specific type here
    pub narrow: HashMap<LocalId, Ty>,
    pub dead: bool,
}

pub struct Scope {
    pub vars: HashMap<String, LocalId>,
    pub id: usize,
    pub cdepth: usize,
}

pub enum FrameKind {
    Loop,
    /// Return type of the block
    Block(Ty),
    Lambda(Ty),
}

pub struct Frame {
    pub kind: FrameKind,
    pub span: Span,
    pub scope: usize,
    /// Local that carries the value of `break value`
    pub brk: Option<LocalId>,
    pub breaks: bool,
    /// Some `break` has no value
    pub plain: bool,
    /// `loop`: a plain `break` yields nil
    pub endless: bool,
    /// What must still be known at the end of each round
    pub held: Vec<(LocalId, Ty)>,
}

pub struct Retries {
    pub cdepth: usize,
    pub held: Vec<(LocalId, Ty)>,
    pub span: Span,
    pub scope: usize,
}

pub struct LocalInfo {
    span: Span,
    path: Vec<u32>,
    nest: Vec<u32>,
    cdepth: usize,
    lambda: usize,
    annotated: bool,
}

/// State while inferring one body.
pub struct Fx {
    /// Expressions such as `@left` or `node.parent` that a condition was about. Number `i`
    /// stands in `Flow::narrow` as `PATHS + i`.
    paths: Vec<String>,
    /// `[]` and `{}` without a type, and the type they got
    empties: Vec<(Span, Ty)>,
    /// `case @shape` works on a copy: facts about the copy also hold for the original
    copy_of: HashMap<LocalId, LocalId>,
    /// Do not apply what is known about the next expression
    pub raw: bool,
    /// The next call may return nil, because the code around it checks for that
    pub lenient: bool,
    /// Variables that the body checks for nil somewhere
    tested: HashSet<String>,
    /// Variables that are the subject of a `case`
    cased: HashSet<String>,
    pub inst: Option<InstId>,
    pub locals: Vec<Local>,
    pub info: Vec<LocalInfo>,
    pub scopes: Vec<Scope>,
    pub flow: Flow,
    path: Vec<u32>,
    nest: Vec<u32>,
    next: u32,
    counts: HashMap<String, usize>,
    pub cdepth: usize,
    pub frames: Vec<Frame>,
    pub lambdas: Vec<(Vec<LocalId>, bool)>,
    pub self_ty: Option<Ty>,
    pub on_self: bool,
    /// In a block with a `self` of its own
    pub rebound: bool,
    pub class: Option<ClassId>,
    pub scope: String,
    pub tenv: HashMap<String, Ty>,
    pub def: Option<Rc<Def>>,
    pub over: HashMap<Slot, Ty>,
    pub ret: Ty,
    /// Variables that have a name in the source
    pub named: Vec<LocalId>,
    pub notes: Facts,
    pub exc: Vec<LocalId>,
    /// Every `begin` with a `retry`: how many closures it is in, and what must still be
    /// known when it starts over
    pub retries: Vec<Retries>,
    /// The next expression is a statement, so it may declare variables in place
    stmt: bool,
    /// Where `hsn debug` could stop last
    pub line: Option<(u32, usize)>,
    /// The `if` whose missing branch comes next
    gap: Span,
    /// Block calls of the previous attempt, and of this one
    pub old_sites: HashMap<crate::program::Site, InstId>,
    pub sites: HashMap<crate::program::Site, InstId>,
}

pub struct Cond {
    pub h: HExpr,
    pub yes: Vec<(LocalId, Ty)>,
    pub no: Vec<(LocalId, Ty)>,
    pub known: Option<bool>,
}

pub fn hx(kind: HKind, ty: Ty, span: Span) -> HExpr {
    HExpr { kind, ty, span }
}
pub fn hnil(span: Span) -> HExpr {
    hx(HKind::Nil, Ty::Nil, span)
}
fn bx(h: HExpr) -> Box<HExpr> {
    Box::new(h)
}

/// Can this be evaluated twice without anyone noticing?
pub fn simple(h: &HExpr) -> bool {
    match &h.kind {
        HKind::Nil | HKind::Bool(_) | HKind::Int(_) | HKind::Float(_) | HKind::Str(_) | HKind::Sym(_) | HKind::Local(_) | HKind::SelfRef => true,
        HKind::Narrow(a, true) | HKind::Upcast(a) | HKind::Some(a) => simple(a),
        _ => false,
    }
}

impl Checker {
    pub fn new_fx(&mut self, inst: Option<InstId>, over: HashMap<Slot, Ty>, ret: Ty) -> Fx {
        Fx {
            paths: vec![],
            empties: vec![],
            copy_of: HashMap::new(),
            raw: false,
            lenient: false,
            tested: HashSet::new(),
            cased: HashSet::new(),
            inst,
            named: vec![],
            notes: Facts::new(),
            locals: vec![],
            info: vec![],
            scopes: vec![Scope { vars: HashMap::new(), id: 0, cdepth: 0 }],
            flow: Flow::default(),
            path: vec![],
            nest: vec![],
            next: 1,
            counts: HashMap::new(),
            cdepth: 0,
            frames: vec![],
            lambdas: vec![],
            self_ty: None,
            on_self: false,
            rebound: false,
            class: None,
            scope: String::new(),
            tenv: HashMap::new(),
            def: None,
            over,
            ret,
            exc: vec![],
            retries: vec![],
            stmt: false,
            line: None,
            gap: Span::default(),
            old_sites: HashMap::new(),
            sites: HashMap::new(),
        }
    }

    /// Forget instances that only an abandoned attempt used.
    pub fn drop_sites(&mut self, sites: HashMap<crate::program::Site, InstId>) {
        for i in sites.into_values() {
            if !self.states[i].shared && matches!(self.states[i].state, State::Pending | State::Done) {
                self.states[i].state = State::Dropped;
                let inner = std::mem::take(&mut self.states[i].sites);
                self.drop_sites(inner);
            } else if !self.states[i].shared && self.states[i].state == State::Running {
                self.states[i].orphan = true;
            }
        }
    }

    /// Forget instances with open types that several abandoned attempts shared.
    fn drop_unused(&mut self) -> bool {
        let used: HashSet<InstId> = self.states.iter().filter(|s| s.state != State::Dropped).flat_map(|s| s.sites.values().copied()).collect();
        let mut any = false;
        for i in 0..self.insts.len() {
            let open = self.insts[i].self_ty.iter().chain(self.insts[i].args.iter().flatten()).any(|t| self.has_vars(t));
            if self.states[i].shared && self.states[i].state == State::Pending && open && !used.contains(&i) && !self.global_insts.contains(&i) {
                self.states[i].state = State::Dropped;
                any = true;
            }
        }
        any
    }

    // ---- driving ----

    pub fn infer_program(&mut self) -> R<InstId> {
        let main = self.insts.len();
        self.add_inst(Inst {
            name: "main".into(),
            def: None,
            self_ty: None,
            on_self: false,
            owner: None,
            args: vec![],
            params: vec![],
            block: None,
            ret: Ty::Nil,
            body: None,
        }, HashMap::new(), String::new(), Span::default());
        self.infer_inst(main)?;
        self.settle()?;
        // Methods that are still waiting may make sense once ambiguities get a default.
        // Take the newest first: what it settles can make the others clear by themselves.
        while self.pending() > 0 {
            if self.stale {
                return Err(Stop::Restart);
            }
            self.force = true;
            let waiting: Vec<InstId> = (0..self.insts.len()).rev().filter(|i| self.states[*i].state == State::Pending).collect();
            let mut settled = false;
            for i in waiting {
                if self.states[i].state == State::Pending {
                    self.infer_inst(i)?;
                    settled |= self.states[i].state == State::Done;
                }
                if settled {
                    break;
                }
            }
            self.force = false;
            if !settled && self.drop_unused() {
                self.settle()?;
                continue;
            }
            if !settled {
                // The types of a class that is never created may be unknowable. Its methods
                // cannot run either, so start over without them.
                let idle = (0..self.insts.len()).filter(|i| self.states[*i].state == State::Pending).find_map(|i| match self.insts[i].self_ty {
                    Some(Ty::Con(c, _) | Ty::Exact(c, _)) if !self.insts[i].on_self && c > EXCEPTION && !self.created.contains(&c) && !self.live.contains(&c) => Some(c),
                    _ => None,
                });
                // `def depth = 1 + (kids.map(&:depth).max || 0)`: nothing but the call of itself is
                // unclear, so go by the rest of the expression
                let guess = (0..self.insts.len()).filter(|i| self.states[*i].state == State::Pending && self.states[*i].ret_used).find_map(|i| {
                    let d = self.insts[i].def.clone()?;
                    let open = matches!(self.shallow(&self.insts[i].ret), Ty::Var(_)) && !self.guessed.contains(&i);
                    guess_type(&d.body).filter(|_| open).map(|t| (i, t))
                });
                if let Some((i, t)) = guess {
                    if self.first_problem.is_none() {
                        self.first_problem = Some(self.problem());
                    }
                    self.guessed.push(i);
                    let ret = self.insts[i].ret.clone();
                    self.unify(&ret, &t);
                    self.settle()?;
                    continue;
                }
                // Nothing says what `[]` or `{}` would hold, so it stays empty and any type will do.
                // Should that not work out after all, then the first problem is the one to report.
                let empty = [State::Pending, State::Done].iter().find_map(|state| {
                    (0..self.insts.len()).filter(|i| self.states[*i].state == *state).find_map(|i| {
                        let (sp, t) = self.states[i].empties.iter().find(|(sp, t)| self.has_vars(t) && !self.states[i].over.contains_key(&Slot::Here(*sp, 7)))?;
                        Some((i, *sp, t.clone()))
                    })
                });
                if idle.is_none_or(|c| self.dead.contains(&c)) {
                    if let Some((i, sp, t)) = empty {
                        if self.first_problem.is_none() {
                            self.first_problem = Some(Diag::new(sp, "cannot tell what this would hold, because nothing is ever put in it")
                                .help("write the type down, for example `[] of Int` or `{} of String => Int`"));
                        }
                        self.states[i].over.insert(Slot::Here(sp, 7), Ty::Nil);
                        if let (State::Done, Ty::Tuple(parts)) = (self.states[i].state, t) {
                            for t in parts.iter().filter(|t| matches!(self.shallow(t), Ty::Var(_))).cloned().collect::<Vec<_>>() {
                                self.unify(&t, &Ty::Nil);
                            }
                        }
                        self.settle()?;
                        continue;
                    }
                }
                if idle.is_some_and(|c| self.dead.insert(c)) {
                    return Err(Stop::Restart);
                }
                break;
            }
            self.settle()?;
        }
        if self.pending() > 0 {
            return Err(Stop::Err(self.problem()));
        }
        if let Some((_, d)) = self.global_fx.values().next() {
            return Err(Stop::Err(d.clone()));
        }
        self.check_hash_keys()?;
        self.key_methods()?;
        Ok(main)
    }

    /// Why inference cannot go on.
    fn problem(&self) -> Diag {
        // Usually a recursive method whose result depends on its own result
        let own = |d: &Rc<Def>| !self.sm.file(self.sm.origin(d.span).file).internal;
        let rec: Vec<Rc<Def>> = (0..self.insts.len())
            .filter(|&i| self.states[i].state == State::Pending && self.states[i].ret_used)
            .filter_map(|i| self.insts[i].def.clone().filter(|d| d.ret.is_none()))
            .collect();
        // `max` waits for its own result only because the method that called it does
        let caller = || (0..self.insts.len())
            .filter(|&i| self.states[i].state != State::Dropped && matches!(self.shallow(&self.insts[i].ret), Ty::Var(_)))
            .filter_map(|i| self.insts[i].def.clone())
            .find(|d| d.ret.is_none() && own(d));
        let caller = if rec.is_empty() || rec.iter().any(own) { None } else { caller() };
        if let Some(f) = rec.iter().find(|d| own(d)).or(caller.as_ref()).or(rec.first()) {
            return Diag::new(f.span, format!("cannot tell what `{}` returns, because that depends on its own result", f.name))
                .help(format!("write the type down, for example `def {} : Int`", self.signature(f)));
        }
        self.states.iter().find(|s| s.state == State::Pending).and_then(|s| s.why.clone()).unwrap()
    }

    /// Compile `hash` and `==` of classes that define `hash`, for use as hash keys.
    fn key_methods(&mut self) -> R<()> {
        let mut i = 0;
        while i < self.objs.len() {
            let (c, a) = (self.objs[i].class, self.objs[i].args.clone());
            i += 1;
            if self.classes[c].module || self.classes[c].abstract_ || self.dead.contains(&c) || !self.created.contains(&c) {
                continue;
            }
            let sp = match self.find_defs(c, &a, "hash", false).first() {
                Some(d) if d.0.params.is_empty() && !self.find_defs(c, &a, "==", false).is_empty() => d.0.span,
                _ => continue,
            };
            let mut fx = self.new_fx(None, HashMap::new(), Ty::Nil);
            let me = if self.is_poly(c) { Ty::Exact(c, a.clone()) } else { Ty::Con(c, a.clone()) };
            let recv = hx(HKind::SelfRef, me, sp);
            let h = self.call_done(&mut fx, recv.clone(), "hash", vec![], true, sp, sp)?;
            let h = self.coerce(h, &Ty::int())?;
            let e = self.call_done(&mut fx, recv, "==", vec![hx(HKind::SelfRef, Ty::Con(c, a.clone()), sp)], true, sp, sp)?;
            let e = self.coerce(e, &Ty::bool())?;
            if let (HKind::Call(h, ..), HKind::Call(e, ..)) = (h.kind, e.kind) {
                self.keys.push((c, a, h, e));
            }
        }
        self.settle()
    }

    fn check_hash_keys(&mut self) -> R<()> {
        let mut all = std::mem::take(&mut self.hash_keys);
        for i in 0..self.insts.len() {
            if let Some(Ty::Con(HASH, a)) = &self.insts[i].self_ty {
                all.push((self.states[i].call, a[0].clone()));
            }
        }
        for (s, k) in all {
            let k = self.resolve(&k);
            if k.members().iter().any(|k| k.is(FLOAT) || matches!(k, Ty::Proc(..))) {
                return err(s, format!("{} cannot be used as a hash key", self.show(&k)));
            }
        }
        Ok(())
    }

    fn settle(&mut self) -> R<()> {
        loop {
            self.round_vars = self.subst.len();
            self.round_insts = self.insts.len();
            let before = (self.progress, self.pending(), self.global_fx.len());
            self.run_pending()?;
            for g in self.global_fx.keys().copied().collect::<Vec<_>>() {
                self.global(g, Span::default())?;
            }
            if (self.progress, self.pending(), self.global_fx.len()) == before {
                return Ok(());
            }
        }
    }

    fn pending(&self) -> usize {
        self.states.iter().filter(|s| s.state == State::Pending).count()
    }

    pub fn add_inst(&mut self, i: Inst, tenv: HashMap<String, Ty>, scope: String, call: Span) -> InstId {
        self.insts.push(i);
        self.states.push(InstState { orphan: false, empties: vec![], block_used: false, key: String::new(), state: State::Pending, sites: HashMap::new(), shared: false, over: HashMap::new(), tenv, ret_used: false, why: None, scope, call });
        self.insts.len() - 1
    }

    pub fn run_pending(&mut self) -> R<()> {
        if self.in_pending {
            return Ok(());
        }
        self.in_pending = true;
        for i in 0..self.insts.len() {
            if self.states[i].state == State::Pending {
                if let Err(e) = self.infer_inst(i) {
                    self.in_pending = false;
                    return Err(e);
                }
            }
        }
        self.in_pending = false;
        Ok(())
    }

    pub fn infer_inst(&mut self, id: InstId) -> R<()> {
        let call = self.states[id].call;
        if self.depth > 120 {
            return Err(Stop::Err(Diag::new(call, format!("calls to `{}` keep producing new types", self.insts[id].name))
                .help("a recursive method is probably called with an ever-growing type; annotate its parameters")));
        }
        self.states[id].state = State::Running;
        self.depth += 1;
        let mut tries = 0;
        let r = loop {
            tries += 1;
            match self.infer_body(id) {
                Err(Stop::Again) if tries < 200 => {}
                r => break r,
            }
        };
        self.depth -= 1;
        match r {
            Ok(b) => {
                self.insts[id].body = Some(b);
                self.states[id].state = State::Done;
                if id < self.round_insts {
                    self.progress += 1;
                }
                Ok(())
            }
            Err(Stop::Stuck(d)) => {
                self.states[id].state = State::Pending;
                self.states[id].why = Some(d);
                if self.states[id].orphan {
                    self.drop_sites(HashMap::from([((Span::default(), std::ptr::null(), 0), id)]));
                }
                Ok(())
            }
            Err(Stop::Err(d)) if id != 0 && !self.insts[id].name.starts_with(crate::program::CLASS_BODY) => {
                self.trace_within(call, id);
                Err(Stop::Err(with_trace(d, call, &format!("`{}`", self.insts[id].name))))
            }
            Err(e) => Err(e),
        }
    }

    fn infer_body(&mut self, id: InstId) -> R<Body> {
        let def = self.insts[id].def.clone();
        if let Some(t) = self.states[id].over.get(&Slot::Ret).cloned() {
            self.insts[id].ret = t;
        }
        let ret = self.insts[id].ret.clone();
        let over = std::mem::take(&mut self.states[id].over);
        let mut fx = self.new_fx(Some(id), over, ret);
        fx.self_ty = self.insts[id].self_ty.clone();
        fx.on_self = self.insts[id].on_self;
        fx.class = self.insts[id].owner;
        fx.scope = self.states[id].scope.clone();
        fx.tenv = self.states[id].tenv.clone();
        fx.def = def.clone();
        fx.old_sites = std::mem::take(&mut self.states[id].sites);
        let r = match &def {
            None => {
                let body = std::mem::take(&mut self.main_body);
                fx.count(&body);
                let r = self.stmts(&mut fx, &body, Want::Void);
                self.main_body = body;
                r
            }
            Some(d) => self.def_body(&mut fx, id, d),
        };
        self.states[id].over = std::mem::take(&mut fx.over);
        self.states[id].empties = std::mem::take(&mut fx.empties);
        let old = std::mem::take(&mut fx.old_sites);
        self.drop_sites(old);
        let sites = std::mem::take(&mut fx.sites);
        if !matches!(r, Err(Stop::Again)) {
            self.keep_notes(&mut fx, false, id);
        }
        if matches!(r, Err(Stop::Again)) {
            // Types are about to widen, so these may be wrong now
            self.states[id].over.retain(|k, _| !matches!(k, Slot::Here(_, 8)));
            self.drop_sites(sites);
        } else {
            self.states[id].sites = sites;
        }
        let expr = r?;
        Ok(Body { locals: fx.locals, expr })
    }

    fn def_body(&mut self, fx: &mut Fx, id: InstId, d: &Rc<Def>) -> R<HExpr> {
        fx.count(&d.body);
        let mut out = vec![];
        let mut params = vec![];
        let args = self.insts[id].args.clone();
        // Class-level defaults run before the outermost `initialize`
        if let (true, Some(Ty::Con(c, a) | Ty::Exact(c, a))) = (d.name == "initialize" && !d.on_self, fx.self_ty.clone()) {
            if self.find_defs(c, &a, "initialize", false).first().is_none_or(|f| Rc::ptr_eq(&f.0, d)) {
                for anc in self.ancestors(c).into_iter().rev() {
                    for (n, v) in self.classes[anc].ivar_inits.clone() {
                        let t = self.ivar_ty(c, &a, &n, v.span)?;
                        let h = self.ex(fx, &v, Want::Ty(&t))?;
                        out.push(self.set_ivar(fx, &n, h, v.span)?);
                    }
                }
            }
        }
        for (p, a) in d.params.iter().zip(&args) {
            let annot = match &p.ty {
                Some(t) if a.is_none() => {
                    let mut tenv = std::mem::take(&mut fx.tenv);
                    let r = self.resolve_type(t, &fx.scope, &mut tenv, true);
                    fx.tenv = tenv;
                    Some(r?)
                }
                _ => None,
            };
            let over = fx.over.get(&Slot::Here(p.span, 0)).cloned();
            let mut value = None;
            let local = match a {
                Some(t) => {
                    let l = fx.add_local(&p.name, t.clone(), p.span);
                    fx.locals[l].param = true;
                    fx.locals[l].mutated = fx.counts.get(&p.name).copied().unwrap_or(0) > 0;
                    fx.flow.assigned.insert(l);
                    params.push(l);
                    if over.is_some() {
                        fx.locals[l].mutated = false;
                        value = Some(fx.read(l, p.span));
                    }
                    l
                }
                None => {
                    let e = p.default.as_ref().expect("callers check that a default exists");
                    let want = annot.clone();
                    let mut h = self.ex(fx, e, want.as_ref().map_or(Want::Any, Want::Ty))?;
                    if let Some(t) = &annot {
                        h = self.as_class(fx, h, Some(t))?;
                        h = self.coerce(h, t)?;
                    }
                    self.trace_default(fx, p.span, &h);
                    value = Some(h);
                    usize::MAX
                }
            };
            let mut local = local;
            if let Some(h) = value {
                let ty = match over {
                    Some(t) => self.freshen(&t),
                    None => h.ty.clone(),
                };
                let h = self.coerce(h, &ty)?;
                local = fx.add_local(&p.name, ty, p.span);
                fx.locals[local].mutated = fx.counts.get(&p.name).copied().unwrap_or(0) > 0;
                fx.flow.assigned.insert(local);
                out.push(hx(HKind::SetLocal(local, bx(h)), Ty::Nil, p.span));
            }
            if p.ty.is_some() {
                fx.info[local].annotated = true;
            }
            if p.ivar {
                let h = fx.read(local, p.span);
                out.push(self.set_ivar(fx, &p.name, h, p.span)?);
            }
        }
        if let (Some(b), Some(Some(t))) = (d.block.as_ref().filter(|_| self.keeps_block(d)), args.get(d.params.len())) {
            let l = fx.add_local(&b.name, t.clone(), d.span);
            fx.locals[l].param = true;
            fx.flow.assigned.insert(l);
            params.push(l);
        }
        self.insts[id].params = params;
        // Without a written type, nil can come from an earlier attempt that did not get further
        let open = d.ret.is_none() && (d.yields || d.block.is_some());
        let void = !open && matches!(self.shallow(&fx.ret), Ty::Nil);
        let h = if self.shallow(&fx.ret) == Ty::Never {
            self.stmts(fx, &d.body, Want::Void)?
        } else {
            self.stmts(fx, &d.body, if void { Want::Void } else { Want::Tail })?
        };
        // A body that never returns normally still needs a return type
        if h.ty == Ty::Never {
            if let Ty::Var(_) = self.shallow(&fx.ret) {
                if d.ret.is_none() {
                    self.unify(&fx.ret.clone(), &Ty::Never);
                }
            }
        }
        if out.is_empty() {
            return Ok(h);
        }
        let ty = h.ty.clone();
        out.push(h);
        Ok(hx(HKind::Block(out), ty, d.span))
    }

    /// The type of something whose methods or shape matter right now.
    pub fn known(&mut self, t: &Ty, span: Span) -> R<Ty> {
        let r = self.shallow(t);
        if !matches!(r, Ty::Var(_)) {
            return Ok(r);
        }
        self.run_pending()?;
        match self.shallow(t) {
            Ty::Var(_) => Err(Stop::Stuck(Diag::new(span, "cannot tell what type this is yet")
                .help("add a type annotation, for example `x : Int`, `[] of Int` or `{} of String => Int`"))),
            r => Ok(r),
        }
    }

    /// Store `h` in a place of type `target`, widening the place if needed.
    pub fn flow_into(&mut self, fx: &mut Fx, h: HExpr, target: &Ty, slot: Slot) -> R<HExpr> {
        self.trace_store(fx, &slot, &h);
        let (ty, span) = (h.ty.clone(), h.span);
        // An unknown type must not become nil just because the place starts out as nil
        if matches!(self.shallow(&ty), Ty::Var(_)) && matches!(self.shallow(target), Ty::Nil | Ty::Opt(_)) {
            match self.known(&ty, span) {
                // A block that never gives a value
                Err(Stop::Stuck(_)) if self.force && matches!(h.kind, HKind::Yield(_)) => {
                    self.unify(&ty, &Ty::Nil);
                }
                r => {
                    r?;
                }
            }
        }
        // `yield if ready`: nil must not become the type of what the block gives, nor must
        // the value of any other branch
        if let (false, Ty::Var(v)) = (matches!(self.shallow(&ty), Ty::Var(_)), self.shallow(target)) {
            let block = fx.inst.and_then(|i| self.insts[i].block.as_ref()).map(|b| b.1.clone());
            if block.is_some_and(|b| matches!(self.shallow(&b), Ty::Var(w) if w == v)) {
                match self.known(target, span) {
                    Err(Stop::Stuck(_)) if self.force => {}
                    r => {
                        r?;
                    }
                }
            }
        }
        let h = match self.try_coerce(h, target) {
            Ok(h) => return Ok(h),
            Err(h) => h,
        };
        if self.even_out(&ty, target, true) {
            self.repin(None);
            return Ok(self.pretend(h, target));
        }
        let t = self.resolve(target);
        let j = if t.is(INT) && self.shallow(&ty).is(FLOAT) { Some(Ty::float()) } else { self.join(&t, &ty) };
        let j = j.map(|j| self.resolve(&j)).filter(|j| *j != t);
        let Some(j) = j else {
            return Err(self.mismatch(&ty, target, span));
        };
        match slot {
            Slot::Ret => {
                let id = fx.inst.unwrap();
                if self.states[id].ret_used {
                    let key = self.states[id].key.clone();
                    self.ret_over.insert(key, j);
                    self.stale = true;
                    return Ok(self.pretend(h, target));
                }
                fx.over.insert(slot, j);
                Err(Stop::Again)
            }
            Slot::Here(..) => {
                fx.over.insert(slot, j);
                Err(Stop::Again)
            }
            _ => {
                self.global_over.insert(slot, j);
                self.stale = true;
                Ok(self.pretend(h, target))
            }
        }
    }

    pub fn inst_key(&self, id: InstId) -> String {
        let i = &self.insts[id];
        let d = i.def.as_ref().map_or(Span::default(), |d| d.span);
        let args: Vec<String> = i.args.iter().map(|a| a.as_ref().map_or("-".into(), |t| self.show(t))).collect();
        // With unknown types only the place of the call tells instances apart
        let open = i.args.iter().chain([&i.self_ty]).flatten().any(|t| self.has_vars(t));
        let at = if open { format!("{:?} ", self.states[id].call) } else { String::new() };
        format!("{at}{d:?} {} {}", i.self_ty.as_ref().map_or(String::new(), |t| self.show(t)), args.join(","))
    }

    // ---- statements ----

    pub fn stmts(&mut self, fx: &mut Fx, body: &[Expr], w: Want) -> R<HExpr> {
        let gap = std::mem::take(&mut fx.gap);
        let span = body.first().map_or(gap, |e| e.span.to(body.last().unwrap().span));
        let Some((last, init)) = body.split_last() else {
            return self.leaf(fx, hnil(span), w);
        };
        let id = fx.uid();
        fx.path.push(id);
        let mut out = vec![];
        let mut run = |s: &mut Self, fx: &mut Fx| -> R<()> {
            for (i, e) in init.iter().enumerate() {
                out.extend(s.stop(fx, e.span)?);
                fx.stmt = true;
                match s.ex(fx, e, Want::Void) {
                    Err(Stop::Stuck(d)) => {
                        s.look_ahead(fx, &body[i..])?;
                        return Err(Stop::Stuck(d));
                    }
                    r => {
                        let h = r?;
                        s.note_statement(fx, e, &h);
                        out.push(s.probe(fx, e, h)?);
                    }
                }
                if fx.flow.dead {
                    return Ok(());
                }
            }
            out.extend(s.stop(fx, last.span)?);
            fx.stmt = true;
            let h = s.ex(fx, last, w)?;
            s.note_statement(fx, last, &h);
            out.push(s.probe(fx, last, h)?);
            Ok(())
        };
        let line = fx.line;
        let r = run(self, fx);
        fx.line = line;
        fx.path.pop();
        r?;
        if out.len() == 1 {
            return Ok(out.pop().unwrap());
        }
        let ty = out.last().unwrap().ty.clone();
        Ok(hx(HKind::Block(out), ty, span))
    }

    /// The first statement of `body` needs a type that is not known yet. The ones after it may
    /// tell, as in `list.on_add { |x| x.go }; list.add(1)`, so check them for what they reveal.
    fn look_ahead(&mut self, fx: &mut Fx, body: &[Expr]) -> R<()> {
        // Variables set by a statement that did not work out cannot be relied on
        let mut unsure = vec![];
        assigned_names(&body[..1], &mut unsure);
        self.declare_anyway(fx, &body[0], &mut unsure);
        self.look_inside(fx, &body[0], &unsure)?;
        self.look_over(fx, &body[1..], unsure)
    }

    /// Check the parts of a statement that failed, such as the branches of an `if`.
    fn look_inside(&mut self, fx: &mut Fx, e: &Expr, unsure: &[String]) -> R<()> {
        let mut unsure = unsure.to_vec();
        // What the condition tells about these variables is not known here
        let names = |e: &Expr, out: &mut Vec<String>| e.walk(&mut |e| if let K::Ident(n) = &e.kind { out.push(n.clone()) });
        let mut parts: Vec<&[Expr]> = vec![];
        match &e.kind {
            K::If(c, a, b) => {
                names(c, &mut unsure);
                parts.extend([&a[..], &b[..]]);
            }
            K::While { cond, body, .. } => {
                names(cond, &mut unsure);
                parts.push(body);
            }
            K::Case(s, whens, els) => {
                s.iter().for_each(|s| names(s, &mut unsure));
                parts.extend(whens.iter().map(|w| &w.body[..]));
                parts.extend(els.as_deref());
            }
            K::Block(b) => parts.push(b),
            K::Begin(b) => parts.push(&b.body),
            K::Assign(_, v) => return self.look_inside(fx, v, &unsure),
            K::Call(c) => if let Some(b) = &c.block {
                fn pat(p: &Pat, out: &mut Vec<String>) {
                    match p {
                        Pat::Name(n, _) => out.push(n.clone()),
                        Pat::Tuple(v) => v.iter().for_each(|p| pat(p, out)),
                    }
                }
                b.params.iter().for_each(|p| pat(&p.0, &mut unsure));
                parts.push(&b.body);
            },
            _ => {}
        }
        for p in parts {
            let flow = fx.flow.clone();
            // Variables of the block must not be visible after it
            let vars = fx.scopes.last().unwrap().vars.clone();
            let r = self.look_over(fx, p, unsure.clone());
            fx.scopes.last_mut().unwrap().vars = vars;
            fx.flow = flow;
            r?;
        }
        Ok(())
    }

    fn look_over(&mut self, fx: &mut Fx, body: &[Expr], mut unsure: Vec<String>) -> R<()> {
        for e in body {
            // Leaving a block that is not really being checked means nothing
            let (mut uses, mut leaves) = (false, false);
            e.walk(&mut |e| match &e.kind {
                K::Ident(n) => uses |= unsure.contains(n),
                K::Break(_) | K::Next(_) => leaves = true,
                _ => {}
            });
            if uses || leaves {
                self.look_inside(fx, e, &unsure)?;
                assigned_names(std::slice::from_ref(e), &mut unsure);
                continue;
            }
            fx.stmt = true;
            if !self.attempt(fx, &mut |s, fx| s.ex(fx, e, Want::Void))? {
                self.look_inside(fx, e, &unsure)?;
                assigned_names(std::slice::from_ref(e), &mut unsure);
                self.declare_anyway(fx, e, &mut unsure);
            }
        }
        Ok(())
    }

    /// The type of `v` as far as it is clear without all of its parts.
    fn rough(&mut self, fx: &Fx, over: &HashMap<Slot, Ty>, v: &Expr) -> Option<Ty> {
        match &v.kind {
            // In `memo = Hash.new { ... }` only the block is unclear; that `memo` is a Hash is not
            K::Call(c) => self.made(fx, c.name_span),
            // Calls of a proc tell what its parameters are
            K::Lambda(_) => over.get(&Slot::Here(v.span, 8)).cloned(),
            // `{ add: ->(a, b) { a + b } }`
            K::Hash(items, None) if !items.is_empty() => {
                let key = match items[0].0.kind {
                    K::Sym(_) => Ty::Con(self.by_name["Symbol"], vec![]),
                    K::Str(_) => Ty::str(),
                    K::Int(_) => Ty::int(),
                    _ => return None,
                };
                let v = self.rough_all(fx, over, items.iter().map(|i| &i.1))?;
                Some(Ty::Con(HASH, vec![key, v]))
            }
            K::Array(items, None) if !items.is_empty() => self.rough_all(fx, over, items.iter()).map(Ty::array),
            _ => None,
        }
    }

    fn rough_all<'e>(&mut self, fx: &Fx, over: &HashMap<Slot, Ty>, items: impl Iterator<Item = &'e Expr>) -> Option<Ty> {
        let mut all: Option<Ty> = None;
        for e in items.filter(|e| matches!(e.kind, K::Lambda(_))) {
            // Lambdas that were not reached yet have no type so far
            let Some(t) = self.rough(fx, over, e) else { continue };
            match &all {
                Some(a) => {
                    let a = a.clone();
                    self.unify(&a, &t);
                }
                None => all = Some(t),
            }
        }
        all
    }

    /// The type of a variable can be clear even if its value did not work out.
    fn declare_anyway(&mut self, fx: &mut Fx, e: &Expr, unsure: &mut Vec<String>) {
        let K::Assign(t, v) = &e.kind else { return };
        let K::Ident(n) = &t.kind else { return };
        let over = std::mem::take(&mut fx.over);
        let ty = self.rough(fx, &over, v);
        fx.over = over;
        if let (Some(l), K::Lambda(_)) = (fx.find(n), &v.kind) {
            // A lambda that calls itself is declared before it is checked
            fx.flow.assigned.insert(l);
            unsure.retain(|u| u != n);
        }
        if let (Some(ty), None) = (ty, fx.find(n)) {
            let l = fx.add_local(n, ty, t.span);
            fx.flow.assigned.insert(l);
            unsure.retain(|u| u != n);
        }
    }

    /// Check something only for what it reveals about types. Did it work out?
    pub fn attempt(&mut self, fx: &mut Fx, f: &mut dyn FnMut(&mut Self, &mut Fx) -> R<HExpr>) -> R<bool> {
            let (insts, was) = (self.insts.len(), self.states.iter().map(|s| s.state).collect::<Vec<_>>());
            let globals = self.global_state.clone();
            let depths = (fx.scopes.len(), fx.frames.len(), fx.path.len(), fx.nest.len(), fx.lambdas.len(), fx.exc.len(), fx.cdepth);
            match f(self, fx) {
                Ok(_) => return Ok(true),
                Err(s @ (Stop::Restart | Stop::Again)) => return Err(s),
                Err(_) => {}
            }
            fx.scopes.truncate(depths.0);
            fx.frames.truncate(depths.1);
            fx.path.truncate(depths.2);
            fx.nest.truncate(depths.3);
            fx.lambdas.truncate(depths.4);
            fx.exc.truncate(depths.5);
            fx.cdepth = depths.6;
            fx.flow.dead = false;
            for (i, s) in self.states.iter_mut().enumerate() {
                if i >= insts && s.state != State::Done {
                    s.state = State::Dropped;
                } else if i < insts && s.state == State::Running && was[i] != State::Running {
                    s.state = State::Pending;
                }
            }
            self.global_state = globals;
            Ok(false)
    }

    /// What the call named at `at` returns, even if its block did not work out.
    pub fn made(&self, fx: &Fx, at: Span) -> Option<Ty> {
        let (_, i) = fx.sites.iter().find(|(k, _)| k.0 == at)?;
        let t = match &self.insts[*i] {
            i if i.name == "initialize" => self.value_ty(i.self_ty.as_ref()?),
            i => self.shallow(&i.ret),
        };
        matches!(t, Ty::Con(..) | Ty::Proc(..)).then_some(t)
    }

    /// Finish an expression that has no sub-branches in tail position.
    fn leaf(&mut self, fx: &mut Fx, h: HExpr, w: Want) -> R<HExpr> {
        if self.shallow(&h.ty) == Ty::Never {
            fx.flow.dead = true;
            return Ok(h);
        }
        match w {
            Want::Tail => {
                let ret = fx.ret.clone();
                self.as_ret(fx, h, &ret)
            }
            _ => Ok(h),
        }
    }

    fn as_ret(&mut self, fx: &mut Fx, h: HExpr, ret: &Ty) -> R<HExpr> {
        let annotated = fx.def.as_ref().is_some_and(|d| d.ret.is_some());
        if annotated { self.coerce(h, ret) } else { self.flow_into(fx, h, ret, Slot::Ret) }
    }

    pub fn ex(&mut self, fx: &mut Fx, e: &Expr, w: Want) -> R<HExpr> {
        let h = self.ex0(fx, e, w)?;
        self.trace_expr(fx, e, &h);
        self.note_expr(fx, e, &h);
        Ok(h)
    }

    fn ex0(&mut self, fx: &mut Fx, e: &Expr, w: Want) -> R<HExpr> {
        let stmt = std::mem::take(&mut fx.stmt);
        let raw = std::mem::take(&mut fx.raw);
        match &e.kind {
            K::If(c, a, b) => {
                let c = self.cond(fx, c)?;
                self.if_(fx, c, a, b, w, e.span)
            }
            K::Block(b) => self.stmts(fx, b, w),
            K::Begin(b) if b.rescues.is_empty() && b.ensure.is_none() => self.stmts(fx, &b.body, w),
            K::Case(s, whens, els) => self.case(fx, s.as_deref(), whens, els.as_deref(), w, e.span),
            K::And(a, b) if matches!(w, Want::Void) => {
                let c = self.cond(fx, a)?;
                self.if_(fx, c, std::slice::from_ref(b), &[], w, e.span)
            }
            K::Or(a, b) if matches!(w, Want::Void) => {
                let c = self.cond(fx, a)?;
                self.if_(fx, c, &[], std::slice::from_ref(b), w, e.span)
            }
            _ => {
                let ret = fx.ret.clone();
                let hint = match w {
                    Want::Tail => Want::Ty(&ret),
                    w => w,
                };
                fx.lenient = raw;
                let mut h = self.ex1(fx, e, hint, stmt)?;
                if !raw && fx.flow.narrow.keys().any(|k| *k >= PATHS) {
                    let known = self.path(fx, e).and_then(|p| fx.flow.narrow.get(&p).cloned());
                    if let Some(t) = known.filter(|t| *t != h.ty) {
                        // A method called in between may have changed it, so check when it runs.
                        // Ruby would raise at the same place.
                        h = hx(HKind::Narrow(bx(h), false), t, e.span);
                    }
                }
                self.leaf(fx, h, w)
            }
        }
    }

    pub fn val(&mut self, fx: &mut Fx, e: &Expr) -> R<HExpr> {
        self.ex(fx, e, Want::Any)
    }

    fn ex1(&mut self, fx: &mut Fx, e: &Expr, w: Want, stmt: bool) -> R<HExpr> {
        let sp = e.span;
        let lenient = std::mem::replace(&mut fx.lenient, false);
        if lenient && matches!(e.kind, K::Call(_)) {
            fx.lenient = true;
        }
        let want = if let Want::Ty(t) = w { Some(self.shallow(t)) } else { None };
        // `x : Array(Int)? = []`
        let want = match want {
            Some(Ty::Opt(t)) => Some(self.shallow(&t)),
            w => w,
        };
        Ok(match &e.kind {
            K::Nil => hnil(sp),
            K::Bool(b) => hx(HKind::Bool(*b), Ty::bool(), sp),
            K::Int(i) => hx(HKind::Int(*i), Ty::int(), sp),
            K::Float(f) => hx(HKind::Float(*f), Ty::float(), sp),
            K::Str(s) => hx(HKind::Str(s.clone()), Ty::str(), sp),
            K::Sym(s) => hx(HKind::Sym(s.clone()), Ty::sym(), sp),
            K::Interp(parts) => {
                let mut v = vec![];
                for p in parts {
                    v.push(match p {
                        StrPart::Lit(s) => hx(HKind::Str(s.clone()), Ty::str(), sp),
                        StrPart::Code(c) => {
                            let h = self.val(fx, c)?;
                            self.make_str(fx, h, false)?
                        }
                    });
                }
                hx(HKind::Concat(v), Ty::str(), sp)
            }
            K::Splat(_) => return err(sp, "`*` only works in an array literal or an argument list"),
            K::Array(items, of) if items.iter().any(|i| matches!(i.kind, K::Splat(_))) => {
                let of = match of {
                    Some(t) => Some(self.type_in(fx, t)?),
                    None => None,
                };
                return self.array_splat(fx, items, of, want, sp);
            }
            // `["a", 1]` where a pair is expected
            K::Array(items, None) if matches!(&want, Some(Ty::Tuple(t)) if t.len() == items.len()) && !self.pins.contains_key(&self.origin(fx, sp, LIST)) => {
                return self.ex(fx, &Expr::new(K::Tuple(items.clone()), sp), w);
            }
            K::Array(items, of) => {
                let at = self.origin(fx, sp, 0);
                let list = self.pins.get(&self.origin(fx, sp, LIST)).cloned();
                let elem = match (of, &want, &list) {
                    (Some(t), ..) => self.type_in(fx, t)?,
                    (None, Some(Ty::Con(ARRAY, a)), None) => self.item_var(at, Some(&a[0])),
                    (_, _, Some(t)) => self.item_var(at, Some(&t.clone())),
                    _ => self.item_var(at, None),
                };
                if items.is_empty() && of.is_none() {
                    self.empty_literal(fx, std::slice::from_ref(&elem), sp);
                }
                let mut hs = vec![];
                for i in items {
                    hs.push(self.ex(fx, i, Want::Ty(&elem))?);
                }
                let fixed = of.is_some() || !matches!(self.shallow(&elem), Ty::Var(_));
                if !fixed && hs.len() > 1 && !self.force {
                    // Items of different types make a tuple, so guessing that they agree could be wrong
                    for h in &hs {
                        self.known(&h.ty, h.span)?;
                    }
                }
                // Rust tuples stop at 12 items
                let short = hs.len() <= 12 && !matches!(&want, Some(Ty::Con(ARRAY, _)));
                if !fixed && short && self.mixed(&hs) {
                    let at = self.origin(fx, sp, LIST);
                    let t = hs.iter().map(|h| {
                        let t = self.value_ty(&h.ty);
                        self.item_var(at, Some(&t))
                    }).collect();
                    return Ok(hx(HKind::Tuple(hs), Ty::Tuple(t), sp));
                }
                let hs = self.same_type(hs, &elem, fixed, "array items")?;
                hx(HKind::Array(hs), Ty::array(elem), sp)
            }
            K::Hash(items, of) => {
                let (kat, vat) = (self.origin(fx, sp, 0), self.origin(fx, sp, 1));
                let (k, v) = match (of, &want) {
                    (Some((k, v)), _) => (self.type_in(fx, k)?, self.type_in(fx, v)?),
                    (None, Some(Ty::Con(HASH, a))) => (self.item_var(kat, Some(&a[0])), self.item_var(vat, Some(&a[1]))),
                    _ => (self.item_var(kat, None), self.item_var(vat, None)),
                };
                self.hash_keys.push((sp, k.clone()));
                if items.is_empty() && of.is_none() {
                    self.empty_literal(fx, &[k.clone(), v.clone()], sp);
                }
                let (mut ks, mut vs) = (vec![], vec![]);
                for (a, b) in items {
                    ks.push(self.ex(fx, a, Want::Ty(&k))?);
                    vs.push(self.ex(fx, b, Want::Ty(&v))?);
                }
                let known = |s: &Self, t: &Ty| !matches!(s.shallow(t), Ty::Var(_));
                let (kk, kv) = (known(self, &k), known(self, &v));
                let ks = self.same_type(ks, &k, kk, "hash keys")?;
                let vs = self.same_type(vs, &v, kv, "hash values")?;
                hx(HKind::Hash(ks.into_iter().zip(vs).collect()), Ty::Con(HASH, vec![k, v]), sp)
            }
            K::Tuple(items) => {
                let ws = match &want {
                    Some(Ty::Tuple(t)) if t.len() == items.len() => t.iter().cloned().map(Some).collect(),
                    _ => vec![None; items.len()],
                };
                let mut hs = vec![];
                for (i, w) in items.iter().zip(&ws) {
                    hs.push(self.ex(fx, i, w.as_ref().map_or(Want::Any, Want::Ty))?);
                }
                let t = hs.iter().map(|h| self.value_ty(&h.ty)).collect();
                hx(HKind::Tuple(hs), Ty::Tuple(t), sp)
            }
            K::Range(Some(a), Some(b), excl) if !matches!((&a.kind, &b.kind), (K::Int(_), K::Int(_))) => {
                let (x, y) = (self.val(fx, a)?, self.val(fx, b)?);
                let name = match (self.known(&x.ty, a.span)?, self.known(&y.ty, b.span)?) {
                    (s, t) if s.is(STR) && t.is(STR) => "StringRange",
                    (s, t) if (s.is(FLOAT) || t.is(FLOAT)) && (s.is(FLOAT) || s.is(INT)) && (t.is(FLOAT) || t.is(INT)) => if s.is(INT) { "MixedRange" } else { "FloatRange" },
                    _ => {
                        let (x, y) = (self.coerce(x, &Ty::int())?, self.coerce(y, &Ty::int())?);
                        return Ok(hx(HKind::Range(bx(x), bx(y), *excl), Ty::Con(RANGE, vec![]), sp));
                    }
                };
                let c = self.by_name[name];
                let excl = hx(HKind::Bool(*excl), Ty::bool(), sp);
                return self.call_done(fx, hnil_meta(Ty::Con(c, vec![]), sp), "new", vec![x, y, excl], false, sp, sp);
            }
            K::Range(a, b, excl) => {
                let mut end = |s: &mut Self, e: &Option<Box<Expr>>, d: i64| -> R<HExpr> {
                    match e {
                        None => Ok(hx(HKind::Int(d), Ty::int(), sp)),
                        Some(e) => {
                            let h = s.val(fx, e)?;
                            s.coerce(h, &Ty::int())
                        }
                    }
                };
                let a = end(self, a, 0)?;
                let excl = *excl && b.is_some();
                let b = end(self, b, i64::MAX)?;
                hx(HKind::Range(bx(a), bx(b), excl), Ty::Con(RANGE, vec![]), sp)
            }
            K::Ident(n) => match fx.find(n) {
                Some(l) => self.read_local(fx, l, sp)?,
                None => return self.call_name(fx, n, sp, &[], None, w, sp),
            },
            K::IVar(n) if fx.on_self => {
                let g = self.class_var(fx, n, sp)?;
                self.global(g, sp)?
            }
            K::IVar(n) => {
                let (c, a) = self.self_class(fx, sp, n)?;
                let t = self.ivar_ty(c, &a, n, sp)?;
                fx.use_self();
                hx(HKind::IVar(n.clone()), t, sp)
            }
            K::CVar(n) => {
                let g = self.cvar(fx, n, sp)?;
                self.global(g, sp)?
            }
            K::Const(n) => self.const_(fx, n, sp)?,
            K::Generic(t) => {
                let t = self.type_in(fx, t)?;
                hnil_meta(t, sp)
            }
            K::SelfRef => self.self_val(fx, sp)?,
            K::Assign(t, v) => {
                // `while item = list.pop`
                fx.lenient = lenient;
                return self.assign(fx, t, v, w, stmt, sp);
            }
            K::OpAssign(t, op, v) => return self.op_assign(fx, t, op, v, w, stmt, sp),
            K::MultiAssign(ts, vs) => return self.multi_assign(fx, ts, vs, stmt, sp),
            K::Declare(t, ty, v) => {
                let ty = self.type_in(fx, ty)?;
                let K::Ident(n) = &t.kind else {
                    return err(sp, "declare instance variables in the class body");
                };
                if fx.scopes.last().unwrap().vars.contains_key(n) && fx.find(n).is_some_and(|l| fx.info[l].span != t.span) {
                    return err(t.span, format!("`{n}` is already defined"));
                }
                let h = match v {
                    Some(v) => {
                        let h = self.ex(fx, v, Want::Ty(&ty))?;
                        Some(self.coerce(h, &ty)?)
                    }
                    None => None,
                };
                let opt = matches!(self.shallow(&ty), Ty::Opt(_));
                let l = fx.add_local(n, ty, t.span);
                fx.info[l].annotated = true;
                match h {
                    Some(h) => {
                        fx.locals[l].hoisted = !stmt;
                        fx.flow.assigned.insert(l);
                        hx(HKind::SetLocal(l, bx(h)), Ty::Nil, sp)
                    }
                    None => {
                        fx.locals[l].hoisted = true;
                        fx.locals[l].init_nil = opt;
                        if opt {
                            fx.flow.assigned.insert(l);
                        }
                        hnil(sp)
                    }
                }
            }
            K::Call(c) => return self.call(fx, c, w, sp),
            K::Super(args) => return self.super_(fx, args.as_deref(), sp),
            K::And(a, b) => self.and(fx, a, b, w, sp)?,
            K::Or(a, b) => self.or(fx, a, b, w, sp)?,
            K::Not(_) | K::IsA(..) => {
                let c = self.cond(fx, e)?;
                match c.known {
                    Some(k) if simple(&c.h) => hx(HKind::Bool(k), Ty::bool(), sp),
                    _ => c.h,
                }
            }
            K::As(a, t) => {
                let h = self.val(fx, a)?;
                if self.is_json(&h.ty) {
                    let name = format!("__json{}", t.span.lo);
                    if let Some(e) = self.json_as(fx, &name, t)? {
                        let l = fx.new_local("json", h.ty.clone(), sp);
                        fx.flow.assigned.insert(l);
                        fx.scopes.last_mut().unwrap().vars.insert(name, l);
                        let put = hx(HKind::SetLocal(l, bx(h)), Ty::Nil, sp);
                        let r = self.ex(fx, &e, w)?;
                        return Ok(seq(Some(put), r));
                    }
                }
                let t = self.type_in(fx, t)?;
                let src = self.known(&h.ty, sp)?;
                let mut inner = src.clone();
                if let Ty::Opt(x) = &src {
                    inner = self.known(x, sp)?;
                }
                match (&inner, &t) {
                    _ if self.fits(&src, &t, false, false) => self.coerce(h, &t)?,
                    (Ty::Con(c, _), Ty::Con(d, _)) if self.ancestors(*d).contains(c) => hx(HKind::Narrow(bx(h), false), t, sp),
                    _ if self.fits(&inner, &t, true, false) => hx(HKind::Narrow(bx(h), false), t, sp),
                    (Ty::Union(ts), _) if ts.iter().any(|m| self.fits(m, &t, false, false) || self.fits(&t, m, false, false)) => hx(HKind::Narrow(bx(h), false), t, sp),
                    _ => return err(sp, format!("{} can never be {}", self.show(&src), self.show(&t))),
                }
            }
            K::While { cond, body, do_while } => self.while_(fx, cond, body, *do_while, sp)?,
            K::Begin(b) if b.retry => {
                let mut names = vec![];
                assigned_names(std::slice::from_ref(e), &mut names);
                let held = self.assume(fx, &names, sp);
                let id = fx.uid();
                fx.nest.push(id);
                fx.retries.push(Retries { cdepth: fx.cdepth, held: held.clone(), span: sp, scope: fx.scopes.last().unwrap().id });
                let r = self.try_(fx, b, w, sp);
                fx.retries.pop();
                fx.nest.pop();
                if let (Err(Stop::Err(_)), false) = (&r, held.is_empty()) {
                    // The error may come from the assumption
                    fx.over.insert(Slot::Here(sp, 6), Ty::Nil);
                    return Err(Stop::Again);
                }
                r?
            }
            K::Retry => {
                let Some((depth, held, s)) = fx.retries.last().map(|r| (r.cdepth, r.held.clone(), r.span)) else {
                    return err(sp, "`retry` only works in a `rescue`");
                };
                if depth != fx.cdepth {
                    return err(sp, "`retry` cannot be used in a block or a `begin` inside the `rescue`");
                }
                self.still(fx, &held, s)?;
                hx(HKind::Retry, Ty::Never, sp)
            }
            K::Begin(b) => self.try_(fx, b, w, sp)?,
            K::Return(v) => {
                let lam = fx.frames.iter().rev().find_map(|f| if let FrameKind::Lambda(t) = &f.kind { Some((t.clone(), f.span)) } else { None });
                let ret = lam.as_ref().map_or(fx.ret.clone(), |l| l.0.clone());
                let h = match v {
                    Some(v) => self.ex(fx, v, Want::Ty(&ret))?,
                    None => hnil(sp),
                };
                if h.ty == Ty::Never {
                    return Ok(h);
                }
                if fx.inst.is_none() {
                    return err(sp, "`return` cannot be used here");
                }
                let h = match lam {
                    Some((_, s)) => {
                        self.may_be_nil(&h, &ret);
                        self.flow_into(fx, h, &ret, Slot::Here(s, 3))?
                    }
                    None if fx.def.is_none() => {
                        if v.is_some() {
                            return err(sp, "top-level code cannot return a value").map_err(|e| help(e, "use `exit(code)` to set the exit status"));
                        }
                        h
                    }
                    None => self.as_ret(fx, h, &ret)?,
                };
                hx(HKind::Return(bx(h)), Ty::Never, sp)
            }
            K::Break(v) => {
                let Some(i) = fx.frames.len().checked_sub(1).filter(|i| !matches!(fx.frames[*i].kind, FrameKind::Lambda(_))) else {
                    return err(sp, "`break` only works inside a loop or a block");
                };
                fx.frames[i].breaks = true;
                let (held, s) = (fx.frames[i].held.clone(), fx.frames[i].span);
                self.still(fx, &held, s)?;
                let brk = hx(HKind::Break(bx(hnil(sp))), Ty::Never, sp);
                let v = v.as_deref().filter(|v| !matches!(v.kind, K::Nil));
                let (span, endless) = (fx.frames[i].span, fx.frames[i].endless);
                let slot = Slot::Here(span, 1);
                if v.is_none() {
                    fx.frames[i].plain = true;
                }
                // A plain `break` only matters if another one carries a value
                if v.is_none() && !(endless && fx.over.contains_key(&slot)) {
                    if let (Some(l), true) = (fx.frames[i].brk, endless) {
                        let t = Ty::opt(self.resolve(&fx.locals[l].ty));
                        fx.over.insert(slot, t);
                        return Err(Stop::Again);
                    }
                    return Ok(brk);
                }
                let l = match fx.frames[i].brk {
                    Some(l) => l,
                    None => {
                        let t = match fx.over.get(&slot).cloned() {
                            Some(t) => self.freshen(&t),
                            None => self.fresh(),
                        };
                        // `loop` only ends with a break; other loops can also finish, giving nil
                        let l = fx.new_local("broke", if endless { t } else { Ty::opt(t) }, sp);
                        fx.locals[l].hoisted = true;
                        fx.locals[l].slot = endless;
                        fx.locals[l].init_nil = !endless;
                        fx.locals[l].read_nested = true;
                        fx.locals[l].scope = fx.frames[i].scope;
                        fx.frames[i].brk = Some(l);
                        l
                    }
                };
                let mut t = fx.locals[l].ty.clone();
                if let (Ty::Opt(x), false) = (&t, endless) {
                    t = (**x).clone();
                }
                let h = match v {
                    Some(v) => self.ex(fx, v, Want::Ty(&t))?,
                    None => hnil(sp),
                };
                if endless && fx.frames[i].plain && v.is_some() && !matches!(self.shallow(&t), Ty::Opt(_)) {
                    let j = Ty::opt(self.resolve(&h.ty));
                    fx.over.insert(slot, j);
                    return Err(Stop::Again);
                }
                let mut h = self.flow_into(fx, h, &t, slot)?;
                if !endless && !matches!(self.shallow(&t), Ty::Opt(_)) {
                    h = hx(HKind::Some(bx(h)), Ty::opt(t), sp);
                }
                hx(HKind::Block(vec![hx(HKind::SetLocal(l, bx(h)), Ty::Nil, sp), brk]), Ty::Never, sp)
            }
            K::Next(v) => {
                let Some(f) = fx.frames.last() else {
                    return err(sp, "`next` only works inside a loop or a block");
                };
                let s = f.span;
                let held = f.held.clone();
                self.still(fx, &held, s)?;
                let f = fx.frames.last().unwrap();
                let t = match &f.kind {
                    FrameKind::Loop => None,
                    FrameKind::Block(t) | FrameKind::Lambda(t) => Some(t.clone()),
                };
                let h = match v {
                    Some(v) => self.ex(fx, v, t.as_ref().map_or(Want::Any, Want::Ty))?,
                    None => hnil(sp),
                };
                let h = match t {
                    Some(t) => {
                        self.may_be_nil(&h, &t);
                        self.flow_into(fx, h, &t, Slot::Here(s, 3))?
                    }
                    None => hnil(sp),
                };
                hx(HKind::Next(bx(h)), Ty::Never, sp)
            }
            K::Yield(args) => {
                // A block that is kept is an ordinary variable
                let kept = fx.def.as_ref().filter(|d| self.keeps_block(d)).and_then(|d| d.block.as_ref()).map(|b| b.name.clone());
                if let Some(n) = kept.filter(|n| !n.is_empty() && !fx.lambdas.is_empty() && fx.find(n).is_some()) {
                    let f = self.val(fx, &Expr::new(K::Ident(n), e.span))?;
                    let mut out = vec![];
                    for a in args {
                        out.push(self.val(fx, a)?);
                    }
                    return self.call_proc(f, out, e.span);
                }
                let mut hs = vec![];
                for a in args {
                    hs.push(self.val(fx, a)?);
                }
                self.uses_block(fx, w);
                self.yield_(fx, hs, sp)?
            }
            K::Lambda(b) => {
                let n = b.params.len();
                let (ptys, ret) = match &want {
                    Some(Ty::Proc(p, r)) if p.len() == n => (p.clone(), (**r).clone()),
                    _ => {
                        // Keep the same unknowns between attempts, so that what they turn into is not lost
                        let slot = Slot::Here(sp, 8);
                        if !fx.over.contains_key(&slot) {
                            let p = (0..n).map(|_| self.fresh()).collect();
                            let t = Ty::Proc(p, Box::new(self.fresh()));
                            fx.over.insert(slot.clone(), t);
                        }
                        let Ty::Proc(p, r) = fx.over[&slot].clone() else { unreachable!() };
                        (p, *r)
                    }
                };
                self.lambda(fx, b, ptys, ret)?
            }
            K::MacroCode(s) => {
                let info = self.fx_type_info(fx);
                let locals: Vec<String> = fx.scopes.iter().flat_map(|s| s.vars.keys().cloned()).collect();
                let code = self.expand_code(*s, info, HashMap::new(), &locals)?;
                return self.stmts(fx, &code, w);
            }
            K::Def(_) | K::Class(_) | K::Macro(_) | K::Include(_) | K::Private(_) => return err(sp, "definitions are not allowed here"),
            K::Require(_) => hnil(sp),
            K::If(..) | K::Block(_) | K::Case(..) => unreachable!("handled by `ex`"),
        })
    }

    /// `[a, *list, b]`: append to a new array piece by piece.
    fn array_splat(&mut self, fx: &mut Fx, items: &[Expr], of: Option<Ty>, want: Option<Ty>, sp: Span) -> R<HExpr> {
        let slot = Slot::Here(sp, 7);
        let elem = match (of, &want, fx.over.get(&slot).cloned()) {
            (Some(t), ..) => t,
            (_, Some(Ty::Con(ARRAY, a)), _) if !matches!(self.shallow(&a[0]), Ty::Var(_)) => a[0].clone(),
            (_, _, Some(t)) => self.freshen(&t),
            _ => self.fresh(),
        };
        let mut parts = vec![];
        for i in items {
            let (h, t) = match &i.kind {
                K::Splat(e) => {
                    let mut h = self.val(fx, e)?;
                    let mut t = self.known(&h.ty, e.span)?;
                    if !t.is(ARRAY) {
                        h = self.call_done(fx, h, "to_a", vec![], false, e.span, e.span)?;
                        t = self.known(&h.ty, e.span)?;
                    }
                    let Ty::Con(ARRAY, a) = t else {
                        return err(e.span, format!("cannot spread {} into an array", self.show(&t)));
                    };
                    (h, a[0].clone())
                }
                _ => {
                    let h = self.ex(fx, i, Want::Ty(&elem))?;
                    let t = self.value_ty(&h.ty);
                    (h, t)
                }
            };
            let now = self.resolve(&elem);
            let Some(j) = self.join_values(&now, &t)?.map(|j| self.resolve(&j)) else {
                return err(i.span, format!("array items must have one type, but this mixes {} and {}", self.show(&now), self.show(&t)));
            };
            if !matches!(now, Ty::Var(_)) && j != self.resolve(&now) {
                fx.over.insert(slot, j);
                return Err(Stop::Again);
            }
            parts.push((h, t));
        }
        let name = format!("__list{}", sp.lo);
        let l = fx.new_local("list", Ty::array(elem), sp);
        fx.locals[l].read_nested = true;
        fx.flow.assigned.insert(l);
        fx.scopes.last_mut().unwrap().vars.insert(name.clone(), l);
        let id = |n: &str| Expr::new(K::Ident(n.into()), sp);
        let mut out = vec![hx(HKind::SetLocal(l, bx(hx(HKind::Array(vec![]), fx.locals[l].ty.clone(), sp))), Ty::Nil, sp)];
        for (i, (h, t)) in items.iter().zip(parts) {
            if let K::Splat(_) = i.kind {
                let arg = Arg { name: None, splat: false, value: id("__item") };
                let push = Call { recv: Some(id(&name)), name: "<<".into(), name_span: sp, args: vec![arg], block: None, safe: false };
                let b = Block { params: vec![(Pat::Name("__item".into(), sp), None)], body: vec![Expr::new(K::Call(Box::new(push)), sp)], forward: None, span: i.span };
                out.push(self.each(fx, LoopKind::Array, vec![h], &[t], &b, sp)?);
            } else {
                let list = fx.read(l, sp);
                let r = self.call_done(fx, list, "<<", vec![h], false, sp, sp)?;
                out.push(hx(HKind::Block(vec![r, hnil(sp)]), Ty::Nil, sp));
            }
        }
        let r = fx.read(l, sp);
        let ty = r.ty.clone();
        out.push(r);
        Ok(hx(HKind::Block(out), ty, sp))
    }

    pub fn fx_type_info(&mut self, fx: &Fx) -> Option<hesson_macro::TypeInfo> {
        match fx.self_ty.clone() {
            Some(Ty::Con(c, a) | Ty::Exact(c, a)) => Some(self.type_info(c, &a)),
            _ => fx.class.map(|c| self.type_info(c, &[])),
        }
    }

    pub fn type_in(&mut self, fx: &mut Fx, t: &TypeExpr) -> R<Ty> {
        self.type_open(fx, t, false)
    }

    /// With `free`, `Array` alone means an array of anything.
    fn type_open(&mut self, fx: &mut Fx, t: &TypeExpr, free: bool) -> R<Ty> {
        let mut tenv = std::mem::take(&mut fx.tenv);
        if let Some(t) = &fx.self_ty {
            tenv.insert("self".into(), t.clone());
        }
        let r = self.resolve_type(t, &fx.scope, &mut tenv, free);
        fx.tenv = tenv;
        r
    }

    /// `self` as an ordinary type, without the "exactly" marker.
    pub fn value_ty(&self, t: &Ty) -> Ty {
        match self.shallow(t) {
            Ty::Exact(c, a) => Ty::Con(c, a),
            t => t,
        }
    }

    /// Names the literal at `sp`, so that its item type can be widened later.
    pub fn origin(&self, fx: &Fx, sp: Span, part: u8) -> Origin {
        (fx.inst.map_or(Span::default(), |i| self.states[i].call), sp, part)
    }

    /// Do these values have no type in common? Binds no variables.
    pub fn mixed(&mut self, hs: &[HExpr]) -> bool {
        self.try_out(|s| s.mixed_items(hs))
    }

    fn mixed_items(&mut self, hs: &[HExpr]) -> bool {
        let mut acc = Ty::Never;
        let mut ok = true;
        for h in hs {
            let t = self.value_ty(&h.ty);
            let number = |a: &Ty, b: &Ty| a.is(INT) && b.is(FLOAT);
            if number(&acc, &t) || number(&t, &acc) {
                acc = Ty::float();
                continue;
            }
            match self.join_same(&acc, &t) {
                Some(j) => acc = j,
                None => ok = false,
            }
        }
        !ok
    }

    pub fn same_type(&mut self, hs: Vec<HExpr>, t: &Ty, fixed: bool, what: &str) -> R<Vec<HExpr>> {
        if !fixed {
            let mut acc: Option<Ty> = None;
            for h in &hs {
                let ht = self.value_ty(&h.ty);
                acc = Some(match acc {
                    None => ht,
                    Some(a) if (a.is(INT) && ht.is(FLOAT)) || (a.is(FLOAT) && ht.is(INT)) => Ty::float(),
                    Some(a) => match self.join_values(&a, &ht)? {
                        Some(j) => j,
                        None => {
                            return Err(Stop::Err(Diag::new(h.span, format!("{what} must have one type, but this mixes {} and {}", self.show(&a), self.show(&ht)))
                                .label(format!("this is {}", self.show(&ht)))
                                .help("use a tuple `{a, b}` for a fixed group of different types")));
                        }
                    },
                });
            }
            if let Some(a) = acc {
                self.unify(t, &a);
            }
        }
        hs.into_iter().map(|h| self.coerce(h, t)).collect()
    }

    // ---- local variables ----

    fn read_local(&mut self, fx: &mut Fx, l: LocalId, sp: Span) -> R<HExpr> {
        // As in Ruby, a variable that was not set on the way here is nil
        if !fx.flow.assigned.contains(&l) && !fx.locals[l].init_nil {
            if fx.info[l].annotated {
                return err(sp, format!("`{}` might not have a value here", fx.locals[l].name));
            }
            fx.over.insert(Slot::Here(fx.info[l].span, 9), Ty::Nil);
            return Err(Stop::Again);
        }
        Ok(fx.read(l, sp))
    }

    fn local_for(&mut self, fx: &mut Fx, n: &str, span: Span, stmt: bool) -> LocalId {
        if let Some(l) = fx.find(n) {
            fx.touch(l);
            return l;
        }
        let ty = match fx.over.get(&Slot::Here(span, 0)).cloned() {
            Some(t) => self.freshen(&t),
            None => self.fresh(),
        };
        let nil = fx.over.contains_key(&Slot::Here(span, 9));
        let l = fx.add_local(n, if nil { Ty::opt(ty) } else { ty }, span);
        fx.locals[l].hoisted = !stmt || nil;
        fx.locals[l].init_nil = nil;
        l
    }

    /// Type to expect when assigning to `t`, if it is already known.
    fn target_ty(&mut self, fx: &mut Fx, t: &Expr) -> R<Option<Ty>> {
        Ok(match &t.kind {
            K::Ident(n) => match fx.find(n) {
                Some(l) => Some(fx.locals[l].ty.clone()),
                None => fx.over.get(&Slot::Here(t.span, 0)).cloned().map(|t| self.freshen(&t)),
            },
            K::IVar(n) if fx.on_self => {
                let g = self.class_var(fx, n, t.span)?;
                Some(self.global(g, t.span)?.ty)
            }
            K::IVar(n) => {
                let (c, a) = self.self_class(fx, t.span, n)?;
                Some(self.ivar_ty(c, &a, n, t.span)?)
            }
            _ => None,
        })
    }

    fn assign(&mut self, fx: &mut Fx, t: &Expr, v: &Expr, w: Want, stmt: bool, sp: Span) -> R<HExpr> {
        if let K::Call(_) = &t.kind {
            fx.lenient = false;
            return self.assign_call(fx, t, v, w, sp);
        }
        let lenient = std::mem::take(&mut fx.lenient);
        // `fib = ->(n) { ... fib.(n - 1) ... }`: the lambda can call itself
        if let (K::Ident(n), K::Lambda(b)) = (&t.kind, &v.kind) {
            let mut inside = false;
            for e in &b.body {
                e.walk(&mut |e| inside |= matches!(&e.kind, K::Ident(m) if m == n) || matches!(&e.kind, K::Call(c) if c.recv.is_none() && c.name == *n));
            }
            if inside && fx.find(n).is_none() {
                let slot = Slot::Here(v.span, 8);
                let ty = match fx.over.get(&slot) {
                    Some(t) => t.clone(),
                    None => {
                        let p = b.params.iter().map(|_| self.fresh()).collect();
                        let t = Ty::Proc(p, Box::new(self.fresh()));
                        fx.over.insert(slot, t.clone());
                        t
                    }
                };
                let l = fx.add_local(n, ty, t.span);
                fx.locals[l].hoisted = true;
                fx.locals[l].mutated = true;
                fx.locals[l].slot = true;
                fx.flow.assigned.insert(l);
            }
        }
        let want = self.target_ty(fx, t)?;
        // `item = list.pop` followed by `return unless item` expects nil too
        let checked = matches!(&t.kind, K::Ident(n) if fx.tested.contains(n));
        fx.raw = (lenient || checked) && matches!(v.kind, K::Call(_));
        let h = self.ex(fx, v, want.as_ref().map_or(Want::Any, Want::Ty))?;
        if self.shallow(&h.ty) == Ty::Never {
            return Ok(h);
        }
        let r = self.assign_value(fx, t, h, w, stmt, sp)?;
        self.note_target(fx, t);
        Ok(r)
    }

    /// Assign to a variable; the value of the expression is the right-hand side.
    fn assign_value(&mut self, fx: &mut Fx, t: &Expr, h: HExpr, w: Want, stmt: bool, sp: Span) -> R<HExpr> {
        let void = matches!(w, Want::Void);
        match &t.kind {
            K::Ident(n) => {
                let set = self.set_local(fx, n, t.span, h, stmt, sp)?;
                if void {
                    return Ok(set);
                }
                let l = fx.find(n).unwrap();
                let v = fx.read(l, sp);
                let ty = v.ty.clone();
                Ok(hx(HKind::Block(vec![set, v]), ty, sp))
            }
            K::IVar(n) => {
                if void {
                    return self.set_ivar(fx, n, h, sp);
                }
                self.keep(fx, h, |s, fx, h| s.set_ivar(fx, n, h, sp))
            }
            K::CVar(n) => {
                let g = self.cvar(fx, n, sp)?;
                self.global(g, sp)?;
                let ty = self.globals[g].ty.clone();
                let set = |s: &mut Self, fx: &mut Fx, h| {
                    let h = s.flow_into(fx, h, &ty, Slot::Global(g))?;
                    Ok(hx(HKind::SetGlobal(g, bx(h)), Ty::Nil, sp))
                };
                if void { set(self, fx, h) } else { self.keep(fx, h, set) }
            }
            K::Const(_) => err(t.span, "constants can only be assigned at the top level or in a class body"),
            K::Call(c) => {
                let recv = self.val(fx, c.recv.as_ref().unwrap())?;
                let mut args = vec![];
                for a in &c.args {
                    args.push(self.val(fx, &a.value)?);
                }
                args.push(h);
                let name = if c.name == "[]" { "[]=".to_string() } else { format!("{}=", c.name) };
                let own = matches!(c.recv.as_ref().unwrap().kind, K::SelfRef);
                let mut r = self.call_done(fx, recv, &name, args, own, sp, c.name_span)?;
                if r.ty != Ty::Never {
                    r = hx(HKind::Block(vec![r, hnil(sp)]), Ty::Nil, sp);
                }
                Ok(r)
            }
            _ => err(t.span, "cannot assign to this"),
        }
    }

    /// Evaluate `h` once, run `f` on it, and return it.
    fn keep(&mut self, fx: &mut Fx, h: HExpr, f: impl FnOnce(&mut Self, &mut Fx, HExpr) -> R<HExpr>) -> R<HExpr> {
        let sp = h.span;
        let (set, v) = self.temp(fx, h);
        let run = f(self, fx, v.clone())?;
        let ty = v.ty.clone();
        Ok(hx(HKind::Block(set.into_iter().chain([run, v]).collect()), ty, sp))
    }

    /// Bind a value to a temporary.
    pub fn copy(&mut self, fx: &mut Fx, h: HExpr) -> (Option<HExpr>, HExpr) {
        let sp = h.span;
        let l = fx.new_local("%t", h.ty.clone(), sp);
        fx.flow.assigned.insert(l);
        let r = fx.read(l, sp);
        (Some(hx(HKind::SetLocal(l, bx(h)), Ty::Nil, sp)), r)
    }

    /// Bind a value to a temporary unless it is cheap and safe to repeat.
    pub fn temp(&mut self, fx: &mut Fx, h: HExpr) -> (Option<HExpr>, HExpr) {
        if simple(&h) {
            return (None, h);
        }
        let sp = h.span;
        let l = fx.new_local("%t", self.value_ty(&h.ty), sp);
        fx.flow.assigned.insert(l);
        fx.locals[l].read_nested = true;
        let v = hx(HKind::Local(l), fx.locals[l].ty.clone(), sp);
        fx.locals[l].reads = 2;
        (Some(hx(HKind::SetLocal(l, bx(h)), Ty::Nil, sp)), v)
    }

    fn set_local(&mut self, fx: &mut Fx, n: &str, nspan: Span, h: HExpr, stmt: bool, sp: Span) -> R<HExpr> {
        let l = self.local_for(fx, n, nspan, stmt);
        let ty = fx.locals[l].ty.clone();
        let src = self.shallow(plain_ty(&h));
        let h = if fx.info[l].annotated && !fx.over.contains_key(&Slot::Here(fx.info[l].span, 0)) {
            self.coerce(h, &ty)?
        } else {
            let sp0 = fx.info[l].span;
            // `x` was read before being set: only the value type is widened
            let target = match (&ty, fx.locals[l].init_nil, &src) {
                (Ty::Opt(t), true, s) if !matches!(s, Ty::Opt(_) | Ty::Nil) => {
                    let h = self.flow_into(fx, h, t, Slot::Here(sp0, 0))?;
                    return Ok(self.finish_set(fx, l, hx(HKind::Some(bx(h)), ty.clone(), sp), &src, sp));
                }
                _ => ty.clone(),
            };
            self.flow_into(fx, h, &target, Slot::Here(sp0, 0))?
        };
        Ok(self.finish_set(fx, l, h, &src, sp))
    }

    fn finish_set(&mut self, fx: &mut Fx, l: LocalId, h: HExpr, src: &Ty, sp: Span) -> HExpr {
        if !fx.flow.assigned.contains(&l) && fx.cdepth > fx.info[l].cdepth {
            fx.locals[l].slot = true;
        }
        fx.flow.assigned.insert(l);
        fx.flow.narrow.remove(&l);
        fx.changed(&format!("#{l};"));
        if let Some(t) = self.after_set(&fx.locals[l].ty.clone(), src) {
            fx.flow.narrow.insert(l, t);
        }
        hx(HKind::SetLocal(l, bx(h)), Ty::Nil, sp)
    }

    /// What is known about a variable of type `ty` right after it was given a `src`.
    fn after_set(&mut self, ty: &Ty, src: &Ty) -> Option<Ty> {
        let ty = self.shallow(ty);
        let (inner, nil) = if let Ty::Opt(t) = &ty { (self.shallow(t), true) } else { (ty.clone(), false) };
        match (&inner, src) {
            (_, Ty::Nil | Ty::Var(_) | Ty::Never) => None,
            (Ty::Union(ts), _) => {
                let src = self.value_ty(src);
                let s = if let Ty::Opt(t) = &src { self.shallow(t) } else { src.clone() };
                let ms: Vec<Ty> = s.members().iter().map(|m| self.resolve(m)).collect();
                let hit: Vec<Ty> = ts.iter().filter(|t| ms.contains(&self.resolve(t))).cloned().collect();
                if hit.len() < ms.len() {
                    // Stored as something else, such as a superclass
                    return (nil && !matches!(src, Ty::Opt(_))).then_some(inner);
                }
                let t = Ty::union(hit);
                let t = if let Ty::Opt(_) = src { Ty::opt(t) } else { t };
                (t != ty).then_some(t)
            }
            (_, Ty::Opt(_)) => None,
            _ => nil.then_some(inner),
        }
    }

    pub fn set_ivar(&mut self, fx: &mut Fx, n: &str, h: HExpr, sp: Span) -> R<HExpr> {
        if fx.on_self {
            let g = self.class_var(fx, n, sp)?;
            self.global(g, sp)?;
            let t = self.globals[g].ty.clone();
            let src = self.shallow(plain_ty(&h));
            let h = self.flow_into(fx, h, &t, Slot::Global(g))?;
            self.ivar_set(fx, n, &t, &src, sp);
            return Ok(hx(HKind::SetGlobal(g, bx(h)), Ty::Nil, sp));
        }
        let (c, a) = self.self_class(fx, sp, n)?;
        let t = self.ivar_ty(c, &a, n, sp)?;
        fx.use_self();
        let src = self.shallow(plain_ty(&h));
        let declared = self.ancestors(c).into_iter().any(|x| self.classes[x].ivar_decls.iter().any(|d| d.0 == n));
        let h = if declared {
            self.coerce(h, &t)?
        } else {
            let key = self.ivar_slot(c, &a, n);
            self.flow_into(fx, h, &t, key)?
        };
        self.ivar_set(fx, n, &t, &src, sp);
        Ok(hx(HKind::SetIVar(n.into(), bx(h)), Ty::Nil, sp))
    }

    /// What is known about `@n` of type `t` after it was given a `src`.
    fn ivar_set(&mut self, fx: &mut Fx, n: &str, t: &Ty, src: &Ty, sp: Span) {
        fx.changed(&format!("@{n};"));
        fx.changed(&format!(".{n};"));
        if let Some(t) = self.after_set(t, src) {
            if let Some(p) = self.path(fx, &Expr::new(K::IVar(n.into()), sp)) {
                fx.flow.narrow.insert(p, t);
            }
        }
    }

    /// `@name` in a class method.
    fn class_var(&mut self, fx: &Fx, n: &str, sp: Span) -> R<usize> {
        match &fx.self_ty {
            Some(Ty::Con(c, _) | Ty::Exact(c, _)) => Ok(self.class_ivar(*c, n, sp)),
            _ => err(sp, format!("`@{n}` can only be used in a method")),
        }
    }

    fn assign_call(&mut self, fx: &mut Fx, t: &Expr, v: &Expr, w: Want, sp: Span) -> R<HExpr> {
        let K::Call(c) = &t.kind else { unreachable!() };
        let recv = self.val(fx, c.recv.as_ref().unwrap())?;
        let mut args = vec![];
        for a in &c.args {
            args.push(self.val(fx, &a.value)?);
        }
        // `hash[k] = []` and `array[i] = nil` should see the element type
        let hint = match (self.shallow(&recv.ty), c.name.as_str()) {
            (Ty::Con(ARRAY | HASH, a), "[]") => a.last().cloned(),
            _ => None,
        };
        let h = self.ex(fx, v, hint.as_ref().map_or(Want::Any, Want::Ty))?;
        let name = if c.name == "[]" { "[]=".to_string() } else { format!("{}=", c.name) };
        let own = matches!(c.recv.as_ref().unwrap().kind, K::SelfRef);
        let (set, h) = if let Want::Void = w { (None, h) } else { self.temp(fx, h) };
        args.push(h.clone());
        let r = if c.safe {
            self.safe_nav(fx, recv, sp, &mut |s, fx, r| s.call_done(fx, r, &name, args.clone(), false, sp, c.name_span))?
        } else {
            self.call_done(fx, recv, &name, args, own, sp, c.name_span)?
        };
        fx.changed(&format!(".{};", c.name));
        fx.changed(&format!("@{};", c.name));
        let last = if let Want::Void = w { hnil(sp) } else { h };
        let ty = last.ty.clone();
        Ok(hx(HKind::Block(set.into_iter().chain([r, last]).collect()), ty, sp))
    }

    #[allow(clippy::too_many_arguments)]
    fn op_assign(&mut self, fx: &mut Fx, t: &Expr, op: &str, v: &Expr, w: Want, stmt: bool, sp: Span) -> R<HExpr> {
        // Evaluate the receiver and index of `a.b[i] += 1` once
        let mut pre = vec![];
        let t = &match &t.kind {
            K::Call(c) => {
                let mut c = (**c).clone();
                let mut hold = |s: &mut Self, fx: &mut Fx, e: &mut Expr| -> R<()> {
                    if matches!(e.kind, K::Ident(_) | K::SelfRef | K::Int(_) | K::Str(_) | K::Sym(_) | K::IVar(_) | K::Const(_)) {
                        return Ok(());
                    }
                    let h = s.val(fx, e)?;
                    let n = format!("__{}_{}", e.span.lo, e.span.hi);
                    let l = fx.new_local("%t", s.value_ty(&h.ty), e.span);
                    fx.flow.assigned.insert(l);
                    fx.scopes.last_mut().unwrap().vars.insert(n.clone(), l);
                    pre.push(hx(HKind::SetLocal(l, bx(h)), Ty::Nil, e.span));
                    e.kind = K::Ident(n);
                    Ok(())
                };
                hold(self, fx, c.recv.as_mut().unwrap())?;
                for a in &mut c.args {
                    hold(self, fx, &mut a.value)?;
                }
                Expr::new(K::Call(Box::new(c)), t.span)
            }
            K::Ident(n) if fx.find(n).is_none() => {
                // In a loop, the variable may have a value from the round before
                let scope = fx.scopes.last().unwrap().id;
                let again = fx.frames.iter().any(|f| matches!(f.kind, FrameKind::Loop) && f.scope == scope) || fx.retries.iter().any(|r| r.scope == scope);
                if op == "||" && again {
                    fx.over.insert(Slot::Here(t.span, 9), Ty::Nil);
                    let l = self.local_for(fx, n, t.span, false);
                    fx.locals[l].mutated = true;
                    return self.op_assign(fx, t, op, v, w, stmt, sp);
                }
                if op == "||" {
                    return self.assign(fx, t, v, w, stmt, sp);
                }
                return err(t.span, format!("`{n}` has no value yet"));
            }
            _ => t.clone(),
        };
        // `hash[key] ||= value` must not raise when the key is missing
        let read = match &t.kind {
            K::Call(c) if c.name == "[]" && op == "||" => {
                let mut c = (**c).clone();
                if self.sm.file(self.sm.origin(c.name_span).file).internal {
                    c.name = "[]?".into();
                }
                Expr::new(K::Call(Box::new(c)), t.span)
            }
            _ => t.clone(),
        };
        let set = |v: Expr| Expr::new(K::Assign(Box::new(t.clone()), Box::new(v)), sp);
        let h = match op {
            // `a ||= b` is `a || (a = b)`
            "||" => {
                let e = Expr::new(K::Or(Box::new(read), Box::new(set(v.clone()))), sp);
                self.ex(fx, &e, w)?
            }
            "&&" => {
                let e = Expr::new(K::And(Box::new(read), Box::new(set(v.clone()))), sp);
                self.ex(fx, &e, w)?
            }
            _ => {
                let arg = Arg { name: None, splat: false, value: v.clone() };
                let call = Call { recv: Some(read), name: op.into(), name_span: sp, args: vec![arg], block: None, safe: false };
                let e = set(Expr::new(K::Call(Box::new(call)), sp));
                fx.stmt = stmt && pre.is_empty();
                self.ex(fx, &e, w)?
            }
        };
        if pre.is_empty() {
            return Ok(h);
        }
        let ty = h.ty.clone();
        pre.push(h);
        Ok(hx(HKind::Block(pre), ty, sp))
    }

    fn multi_assign(&mut self, fx: &mut Fx, ts: &[Expr], vs: &[Expr], stmt: bool, sp: Span) -> R<HExpr> {
        let mut out = vec![];
        let mut vals = vec![];
        if let [v] = vs {
            let h = self.val(fx, v)?;
            let ty = self.known(&h.ty, v.span)?;
            let (set, h) = self.temp(fx, h);
            out.extend(set);
            for (i, t) in ts.iter().enumerate() {
                // `name, filter = text.split("|")`, where the rest checks whether there is a filter
                let maybe = i > 0 && matches!(&t.kind, K::Ident(n) if fx.tested.contains(n) || fx.cased.contains(n));
                vals.push(if maybe && matches!(ty, Ty::Con(ARRAY, _)) {
                    let idx = hx(HKind::Int(i as i64), Ty::int(), v.span);
                    self.call_done(fx, h.clone(), "[]?", vec![idx], false, v.span, v.span)?
                } else {
                    self.item(fx, &h, &ty, i, ts.len(), v.span)?
                });
            }
        } else {
            if ts.len() != vs.len() {
                return err(sp, format!("{} variables but {} values", ts.len(), vs.len()));
            }
            for (t, v) in ts.iter().zip(vs) {
                let want = self.target_ty(fx, t)?;
                let h = self.ex(fx, v, want.as_ref().map_or(Want::Any, Want::Ty))?;
                // Always copy: `a, b = b, a` reads and writes the same variables
                let mut from = &h;
                while let HKind::Narrow(x, _) | HKind::Upcast(x) | HKind::Some(x) = &from.kind {
                    from = x;
                }
                let (set, h) = if let HKind::Local(_) = from.kind { self.copy(fx, h) } else { self.temp(fx, h) };
                out.extend(set);
                vals.push(h);
            }
        }
        for (t, h) in ts.iter().zip(vals) {
            out.push(self.assign_value(fx, t, h, Want::Void, stmt, t.span)?);
            self.note_target(fx, t);
        }
        Ok(hx(HKind::Block(out), Ty::Nil, sp))
    }

    /// The `i`th of `n` parts when `h` is taken apart.
    pub fn item(&mut self, fx: &mut Fx, h: &HExpr, ty: &Ty, i: usize, n: usize, sp: Span) -> R<HExpr> {
        match ty {
            Ty::Tuple(ts) => {
                if n > ts.len() {
                    return err(sp, format!("{} has {} items, not {n}", self.show(ty), ts.len()));
                }
                Ok(hx(HKind::TupleGet(bx(h.clone()), i), ts[i].clone(), sp))
            }
            Ty::Con(ARRAY, _) => {
                let idx = hx(HKind::Int(i as i64), Ty::int(), sp);
                self.call_done(fx, h.clone(), "[]", vec![idx], false, sp, sp)
            }
            Ty::Opt(_) => err(sp, format!("cannot take {} apart, because it can be nil", self.show(ty)))
                .map_err(|e| help(e, "assign it to one variable and check that with `if` first")),
            _ => err(sp, format!("cannot take {} apart into {n} variables", self.show(ty))),
        }
    }

    // ---- conditions and flow ----

    pub fn truthy(&mut self, h: HExpr) -> R<(HExpr, Option<bool>)> {
        let sp = h.span;
        let constant = |h: HExpr, b: bool| {
            let v = hx(HKind::Bool(b), Ty::bool(), sp);
            if simple(&h) { v } else { hx(HKind::Block(vec![h, v]), Ty::bool(), sp) }
        };
        Ok(match self.known(&h.ty, sp)? {
            Ty::Con(BOOL, _) => {
                let k = if let HKind::Bool(b) = h.kind { Some(b) } else { None };
                (h, k)
            }
            Ty::Opt(t) if self.shallow(&t).is(BOOL) => {
                let eq = hx(HKind::Some(bx(hx(HKind::Bool(true), Ty::bool(), sp))), Ty::opt(Ty::bool()), sp);
                (hx(HKind::Same(bx(h), bx(eq)), Ty::bool(), sp), None)
            }
            Ty::Opt(t) if self.shallow(&t).members().iter().any(|t| t.is(BOOL)) => (hx(HKind::Truthy(bx(h)), Ty::bool(), sp), None),
            Ty::Union(ts) if ts.iter().any(|t| t.is(BOOL)) => (hx(HKind::Truthy(bx(h)), Ty::bool(), sp), None),
            Ty::Opt(_) => (hx(HKind::IsSome(bx(h)), Ty::bool(), sp), None),
            Ty::Nil => (constant(h, false), Some(false)),
            Ty::Never => (h, None),
            _ => (constant(h, true), Some(true)),
        })
    }

    /// The number of an expression that gives the same value each time unless something changes it:
    /// `@left`, `node.parent`, `@cells[i]`.
    fn path(&self, fx: &mut Fx, e: &Expr) -> Option<LocalId> {
        fn text(s: &Checker, fx: &Fx, e: &Expr) -> Option<String> {
            Some(match &e.kind {
                K::SelfRef => "self".into(),
                K::IVar(n) => format!("@{n};"),
                K::Ident(n) => match fx.find(n) {
                    Some(l) => format!("#{l};"),
                    None if fx.self_ty.is_some() && !n.ends_with(['?', '!']) && !s.funcs.contains_key(n) => format!("self.{n};"),
                    None => return None,
                },
                K::Call(c) if !c.safe && c.block.is_none() => {
                    let r = text(s, fx, c.recv.as_ref()?)?;
                    match (&c.args[..], c.name.as_str()) {
                        ([], n) if n.starts_with(|c: char| c.is_alphabetic() || c == '_') && !n.ends_with(['?', '!']) => format!("{r}.{n};"),
                        ([a], "[]" | "[]?") if a.name.is_none() && !a.splat => {
                            let i = match &a.value.kind {
                                K::Int(i) => i.to_string(),
                                K::Str(s) => format!("{s:?}"),
                                K::Sym(s) => format!(":{s}"),
                                _ => text(s, fx, &a.value)?,
                            };
                            format!("{r}.[];{}<{i}>", c.name)
                        }
                        _ => return None,
                    }
                }
                _ => return None,
            })
        }
        if matches!(&e.kind, K::SelfRef) || matches!(&e.kind, K::Ident(n) if fx.find(n).is_some()) {
            return None;
        }
        let t = text(self, fx, e)?;
        let i = fx.paths.iter().position(|p| *p == t).unwrap_or_else(|| {
            fx.paths.push(t);
            fx.paths.len() - 1
        });
        Some(PATHS + i)
    }

    /// The local a condition is about, if any, with its current type.
    fn subject(&self, fx: &mut Fx, e: &Expr) -> Option<(LocalId, Ty)> {
        match &e.kind {
            // Other names are attributes of the object itself: `return error if error`
            K::Ident(n) if fx.find(n).is_some() => fx.find(n).map(|l| (l, self.shallow(fx.flow.narrow.get(&l).unwrap_or(&fx.locals[l].ty)))),
            K::Assign(t, _) => self.subject(fx, t),
            K::Block(b) if b.len() == 1 => self.subject(fx, &b[0]),
            _ => self.path(fx, e).map(|p| (p, Ty::Nil)),
        }
    }

    pub fn cond(&mut self, fx: &mut Fx, e: &Expr) -> R<Cond> {
        let sp = e.span;
        match &e.kind {
            K::Not(a) => {
                let c = self.cond(fx, a)?;
                let h = if let HKind::Not(x) = c.h.kind { *x } else { hx(HKind::Not(bx(c.h)), Ty::bool(), sp) };
                Ok(Cond { h, yes: c.no, no: c.yes, known: c.known.map(|k| !k) })
            }
            K::And(a, b) | K::Or(a, b) => {
                let and = matches!(e.kind, K::And(..));
                let mut a = self.cond(fx, a)?;
                if a.known == Some(!and) {
                    return Ok(a);
                }
                let base = fx.flow.clone();
                fx.facts(if and { &a.yes } else { &a.no });
                let b = self.cond(fx, b)?;
                // `b` might not run, so only what held before still holds
                let assigned = fx.flow.assigned.intersection(&base.assigned).cloned().collect();
                fx.flow = Flow { assigned, narrow: fx.flow.narrow.iter().filter(|(k, v)| base.narrow.get(k) == Some(v)).map(|(k, v)| (*k, v.clone())).collect(), dead: false };
                if a.known == Some(and) && simple(&a.h) {
                    return Ok(b);
                }
                let k = if a.known == Some(and) { b.known } else { b.known.filter(|k| *k != and) };
                let (yes, no) = if and {
                    let no = self.either(&a.no, &b.no);
                    a.yes.extend(b.yes);
                    (a.yes, no)
                } else {
                    let yes = self.either(&a.yes, &b.yes);
                    a.no.extend(b.no);
                    (yes, a.no)
                };
                let h = if and { HKind::And(bx(a.h), bx(b.h)) } else { HKind::Or(bx(a.h), bx(b.h)) };
                Ok(Cond { h: hx(h, Ty::bool(), sp), yes, no, known: k })
            }
            K::Block(b) if b.len() == 1 => self.cond(fx, &b[0]),
            K::Call(c) if c.name == "nil?" && c.recv.is_some() && c.args.is_empty() => self.nil_test(fx, c.recv.as_ref().unwrap(), sp),
            K::Call(c) if c.name == "==" && matches!(c.args[0].value.kind, K::Nil) => self.nil_test(fx, c.recv.as_ref().unwrap(), sp),
            // `x.respond_to?(:each)` tells which types of a union are left
            K::Call(c) if c.name == "respond_to?" && c.recv.is_some() && matches!(c.args[..], [Arg { value: Expr { kind: K::Sym(_), .. }, .. }]) => {
                let r = c.recv.as_ref().unwrap();
                let v = self.val(fx, r)?;
                let (Ty::Union(ts), Some((l, _))) = (self.known(&v.ty, sp)?, self.subject(fx, r)) else {
                    let h = self.val(fx, e)?;
                    let (h, known) = self.truthy(h)?;
                    return Ok(Cond { h, yes: vec![], no: vec![], known });
                };
                let K::Sym(n) = &c.args[0].value.kind else { unreachable!() };
                let (mut yes, mut no) = (vec![], vec![]);
                for t in &ts {
                    let has = match t {
                        Ty::Con(c, a) => !self.find_defs(*c, a, n, false).is_empty(),
                        Ty::Tuple(_) => !self.find_defs(ARRAY, &[Ty::Nil], n, false).is_empty(),
                        Ty::Proc(..) => n == "call",
                        _ => false,
                    };
                    if has { yes.push(t.clone()) } else { no.push(t.clone()) }
                }
                let known = if yes.is_empty() { Some(false) } else if no.is_empty() { Some(true) } else { None };
                let h = self.dispatch_union(fx, v, &ts, sp, &mut |_, _, x| Ok(hx(HKind::Bool(yes.contains(&x.ty)), Ty::bool(), sp)))?;
                let fact = |v: Vec<Ty>| if v.is_empty() { vec![] } else { vec![(l, Ty::union(v))] };
                Ok(Cond { h: if let Some(k) = known { hx(HKind::Bool(k), Ty::bool(), sp) } else { h }, yes: fact(yes), no: fact(no), known })
            }
            K::Call(c) if c.name == "block_given?" && c.recv.is_none() => self.block_given(fx, sp),
            K::Ident(n) if n == "block_given?" => self.block_given(fx, sp),
            K::IsA(a, t) => {
                fx.raw = true;
                let h = self.val(fx, a)?;
                let subj = self.subject(fx, a);
                let t = self.type_open(fx, t, true)?;
                let ty = self.known(&h.ty, sp)?;
                let mut yes = vec![];
                let mut no = vec![];
                let (h, known) = self.is_a(fx, h, &ty, &t, sp)?;
                if let Some((l, _)) = subj {
                    // Narrow to whichever of the two is more specific
                    let inner = if let Ty::Opt(x) = &ty { self.shallow(x) } else { ty.clone() };
                    let target = match (&inner, &t) {
                        (Ty::Con(c, _) | Ty::Exact(c, _), Ty::Con(d, _)) if self.ancestors(*c).contains(d) => inner.clone(),
                        _ => t.clone(),
                    };
                    let nil = matches!(ty, Ty::Opt(_));
                    if let (Ty::Union(ts), true) = (&inner, t != Ty::Nil) {
                        let (mut a, mut b) = (vec![], vec![]);
                        for m in ts {
                            let it = hx(HKind::Local(usize::MAX), m.clone(), sp);
                            let t = self.freshen(&t);
                            match self.is_a(fx, it, m, &t, sp)?.1 {
                                Some(true) => a.push(m.clone()),
                                Some(false) => b.push(m.clone()),
                                None => {
                                    a.push(t.clone());
                                    b.push(m.clone());
                                }
                            }
                        }
                        if !a.is_empty() {
                            yes.push((l, Ty::union(a)));
                        }
                        if !b.is_empty() || nil {
                            let rest = Ty::union(b);
                            no.push((l, if nil { if rest == Ty::Never { Ty::Nil } else { Ty::opt(rest) } } else { rest }));
                        }
                    } else if let Ty::Tuple(_) | Ty::Proc(..) = &inner {
                        // A mixed list stays what it is
                        if nil {
                            yes.push((l, inner.clone()));
                        }
                    } else if t != Ty::Nil {
                        yes.push((l, target));
                    }
                    if let (Ty::Opt(x), Ty::Nil) = (&ty, &t) {
                        no.push((l, (**x).clone()));
                    }
                }
                Ok(Cond { h, yes, no, known })
            }
            _ => {
                fx.raw = true;
                let h = self.val(fx, e)?;
                let ty = self.shallow(&h.ty);
                let (h, known) = self.truthy(h)?;
                let mut yes = vec![];
                if let (Some((l, _)), Ty::Opt(t)) = (self.subject(fx, e), ty) {
                    yes.push((l, *t));
                }
                Ok(Cond { h, yes, no: vec![], known })
            }
        }
    }

    /// One of two sets of facts holds: what they say about the same variable, taken together.
    fn either(&mut self, a: &[(LocalId, Ty)], b: &[(LocalId, Ty)]) -> Vec<(LocalId, Ty)> {
        let mut out = vec![];
        for (l, t) in a {
            if let Some((_, u)) = b.iter().find(|x| x.0 == *l) {
                if matches!((t, u), (Ty::Nil, _) | (_, Ty::Nil)) {
                    continue;
                }
                out.extend(self.join(t, u).map(|j| (*l, j)));
            }
        }
        out
    }

    fn nil_test(&mut self, fx: &mut Fx, e: &Expr, sp: Span) -> R<Cond> {
        fx.raw = true;
        let h = self.val(fx, e)?;
        let subj = self.subject(fx, e);
        let ty = self.known(&h.ty, sp)?;
        let nil = hnil(sp);
        let known = match ty {
            Ty::Opt(_) => None,
            Ty::Nil => Some(true),
            _ => Some(false),
        };
        let h = self.make_eq(fx, h, nil, sp)?;
        let no = match (subj, ty) {
            (Some((l, _)), Ty::Opt(t)) => vec![(l, *t)],
            _ => vec![],
        };
        Ok(Cond { h, yes: vec![], no, known })
    }

    fn block_given(&mut self, fx: &mut Fx, sp: Span) -> R<Cond> {
        let given = match (&fx.def, fx.inst) {
            (Some(d), Some(i)) => match &d.block {
                Some(b) if fx.def.as_ref().is_some_and(|d| self.keeps_block(d)) => fx.find(&b.name).is_some_and(|l| self.shallow(&fx.locals[l].ty) != Ty::Nil),
                _ => self.insts[i].block.is_some(),
            },
            _ => false,
        };
        Ok(Cond { h: hx(HKind::Bool(given), Ty::bool(), sp), yes: vec![], no: vec![], known: Some(given) })
    }

    /// Is a value of type `ty` a `t`? Decided at compile time where possible.
    fn is_a(&mut self, fx: &mut Fx, h: HExpr, ty: &Ty, t: &Ty, sp: Span) -> R<(HExpr, Option<bool>)> {
        let lit = |h: HExpr, b: bool| {
            let v = hx(HKind::Bool(b), Ty::bool(), sp);
            (if simple(&h) { v } else { hx(HKind::Block(vec![h, v]), Ty::bool(), sp) }, Some(b))
        };
        Ok(match (ty, t) {
            (Ty::Opt(_), Ty::Nil) => (hx(HKind::Not(bx(hx(HKind::IsSome(bx(h)), Ty::bool(), sp))), Ty::bool(), sp), None),
            (Ty::Opt(x), _) => {
                let x = self.known(x, sp)?;
                let (set, h) = self.temp(fx, h);
                let inner = hx(HKind::Narrow(bx(h.clone()), true), x.clone(), sp);
                let (test, k) = self.is_a(fx, inner, &x, t, sp)?;
                if k == Some(false) {
                    return Ok(lit(h, false));
                }
                let some = hx(HKind::IsSome(bx(h)), Ty::bool(), sp);
                let r = if k == Some(true) { some } else { hx(HKind::And(bx(some), bx(test)), Ty::bool(), sp) };
                (match set {
                    Some(s) => hx(HKind::Block(vec![s, r]), Ty::bool(), sp),
                    None => r,
                }, None)
            }
            (Ty::Union(ts), _) => {
                let mut known = vec![];
                let t = t.clone();
                let test = self.dispatch_union(fx, h.clone(), ts, sp, &mut |s, fx, x| {
                    let ty = s.shallow(&x.ty);
                    let u = s.freshen(&t);
                    let (h, k) = s.is_a(fx, x, &ty, &u, sp)?;
                    known.push(k);
                    Ok(h)
                })?;
                match known[0] {
                    Some(b) if known.iter().all(|k| *k == Some(b)) => lit(h, b),
                    _ => (test, None),
                }
            }
            (_, Ty::Proc(_, r)) if **r == Ty::Void => lit(h, matches!(ty, Ty::Proc(..))),
            // A mixed list is a list too
            (Ty::Tuple(_), Ty::Con(ARRAY, b)) if matches!(self.shallow(&b[0]), Ty::Var(_)) => lit(h, true),
            (Ty::Con(c, a) | Ty::Exact(c, a), Ty::Con(d, b)) => {
                // `is_a?(Array)`: any item type
                if c == d {
                    for (x, y) in a.iter().zip(b).filter(|(_, y)| matches!(y, Ty::Var(_))) {
                        self.unify(y, x);
                    }
                }
                let from = if let Ty::Exact(..) = ty { vec![*c] } else { concrete(&self.classes, *c) };
                let to = concrete(&self.classes, *d);
                let hit: Vec<ClassId> = from.iter().copied().filter(|x| to.contains(x)).collect();
                if from.len() == hit.len() {
                    if c == d && !self.fits(&Ty::Con(*c, a.clone()), &Ty::Con(*d, b.clone()), true, false) {
                        return Ok(lit(h, false));
                    }
                    lit(h, true)
                } else if hit.is_empty() {
                    lit(h, false)
                } else {
                    (hx(HKind::IsA(bx(h), hit), Ty::bool(), sp), None)
                }
            }
            _ => {
                let b = self.fits(ty, t, true, false);
                lit(h, b)
            }
        })
    }

    /// `body` never runs. Variables that are only set there exist and are nil, as in Ruby.
    fn skip(&mut self, fx: &mut Fx, body: &[Expr]) {
        let mut names = vec![];
        let mut target = |t: &Expr| if let K::Ident(n) = &t.kind { names.push((n.clone(), t.span)) };
        for e in body {
            e.walk(&mut |e| match &e.kind {
                K::Assign(t, _) | K::OpAssign(t, _, _) | K::Declare(t, _, _) => target(t),
                K::MultiAssign(ts, _) => ts.iter().for_each(&mut target),
                _ => {}
            });
        }
        for (n, sp) in names {
            if fx.find(&n).is_none() {
                let ty = match fx.over.get(&Slot::Here(sp, 0)).cloned() {
                    Some(t) => Ty::opt(self.freshen(&t)),
                    None => Ty::Nil,
                };
                let l = fx.add_local(&n, ty, sp);
                fx.locals[l].hoisted = true;
                fx.locals[l].init_nil = true;
            }
        }
    }

    fn if_(&mut self, fx: &mut Fx, c: Cond, a: &[Expr], b: &[Expr], w: Want, sp: Span) -> R<HExpr> {
        if let Some(k) = c.known {
            fx.facts(if k { &c.yes } else { &c.no });
            self.skip(fx, if k { b } else { a });
            let h = self.stmts(fx, if k { a } else { b }, w)?;
            if simple(&c.h) {
                return Ok(h);
            }
            let ty = h.ty.clone();
            return Ok(hx(HKind::Block(vec![c.h, h]), ty, sp));
        }
        let base = fx.flow.clone();
        let branch = |s: &mut Self, fx: &mut Fx, yes: bool| -> R<(HExpr, Flow)> {
            fx.flow = base.clone();
            fx.facts(if yes { &c.yes } else { &c.no });
            if (if yes { a } else { b }).is_empty() {
                fx.gap = sp;
            }
            let mut h = s.stmts(fx, if yes { a } else { b }, w)?;
            if (if yes { a } else { b }).is_empty() {
                h.span = sp;
            }
            Ok((h, std::mem::take(&mut fx.flow)))
        };
        let (a, b) = match branch(self, fx, true) {
            // A recursive call may need the type of the other branch first
            Err(Stop::Stuck(_)) => {
                let y = branch(self, fx, false)?;
                (branch(self, fx, true)?, y)
            }
            r => {
                let x = r?;
                let y = match (branch(self, fx, false), w) {
                    // `h[n] = n < 2 ? n : h[n - 1] + h[n - 2]`: go by the branch that is clear
                    (Err(Stop::Stuck(_)), Want::Ty(t)) if self.force && matches!(self.shallow(t), Ty::Var(_)) && matches!(self.shallow(&x.0.ty), Ty::Con(..)) => {
                        self.unify(t, &x.0.ty);
                        branch(self, fx, false)?
                    }
                    (r, _) => r?,
                };
                (x, y)
            }
        };
        fx.flow = merge(a.1, b.1);
        let (a, b) = (a.0, b.0);
        let (a, b, ty) = self.unite(a, b, w, sp)?;
        Ok(hx(HKind::If(bx(c.h), bx(a), bx(b)), ty, sp))
    }

    /// A value of unknown type may turn out to be nil itself, so next to nil it has to be known.
    fn beside_nil(&mut self, a: &Ty, at: Span, b: &Ty, bt: Span) -> R<()> {
        for (x, s, y) in [(a, at, b), (b, bt, a)] {
            let (Ty::Var(v), Ty::Nil | Ty::Opt(_)) = (self.shallow(x), self.shallow(y)) else { continue };
            // `a || nil` with the same unknown on both sides says nothing new
            if matches!(self.shallow(y), Ty::Opt(t) if matches!(self.shallow(&t), Ty::Var(w) if w != v)) {
                continue;
            }
            match self.known(x, s) {
                // `try { raise "no" }`: a block that never gives a value
                Err(Stop::Stuck(_)) if self.force => {
                    self.unify(x, &Ty::Nil);
                }
                r => {
                    r?;
                }
            }
        }
        Ok(())
    }

    /// Give two alternative values one type.
    fn unite(&mut self, a: HExpr, b: HExpr, w: Want, sp: Span) -> R<(HExpr, HExpr, Ty)> {
        let never = |h: &HExpr| h.ty == Ty::Never;
        if never(&a) && never(&b) {
            return Ok((a, b, Ty::Never));
        }
        match w {
            Want::Void => return Ok((a, b, Ty::Nil)),
            Want::Tail => {
                let t = if never(&a) { b.ty.clone() } else { a.ty.clone() };
                return Ok((a, b, t));
            }
            _ => {}
        }
        let (ta, tb) = (self.value_ty(&a.ty), self.value_ty(&b.ty));
        let lit = |h: &HExpr| matches!(h.kind, HKind::Int(_));
        let t = if ta.is(INT) && tb.is(FLOAT) && lit(&a) || tb.is(INT) && ta.is(FLOAT) && lit(&b) {
            Ty::float()
        } else {
            self.beside_nil(&ta, a.span, &tb, b.span)?;
            match self.join_values(&ta, &tb)? {
                Some(t) => t,
                None => {
                    return Err(Stop::Err(Diag::new(sp, format!("the branches give different types: {} and {}", self.show(&ta), self.show(&tb)))
                        .help("make both branches return the same type")));
                }
            }
        };
        let a = self.coerce(a, &t)?;
        let b = self.coerce(b, &t)?;
        Ok((a, b, t))
    }

    fn and(&mut self, fx: &mut Fx, a: &Expr, b: &Expr, w: Want, sp: Span) -> R<HExpr> {
        let base = fx.flow.clone();
        let (mut h, mut set, mut c) = self.tested(fx, a)?;
        // `alive = grid[y][x] && n == 2` is a Bool: as a value, an index outside the array raises
        if let (K::Call(call), Ty::Opt(t)) = (&a.kind, self.shallow(&h.ty)) {
            if call.name == "[]" && self.shallow(&t).is(BOOL) {
                fx.flow = base.clone();
                let from = self.val(fx, call.recv.as_ref().unwrap())?;
                if matches!(self.value_ty(&from.ty), Ty::Con(ARRAY, _)) {
                    fx.flow = base.clone();
                    h = self.val(fx, a)?;
                    if self.shallow(&h.ty).is(BOOL) {
                        let (t, known) = self.truthy(h.clone())?;
                        (set, c) = (None, Cond { h: t, yes: vec![], no: vec![], known });
                    } else {
                        fx.flow = base.clone();
                        (h, set, c) = self.tested(fx, a)?;
                    }
                }
            }
        }
        fx.facts(&c.yes);
        let rhs = self.ex(fx, b, w)?;
        let ty = self.shallow(&h.ty);
        let after = std::mem::take(&mut fx.flow);
        fx.flow = merge(after, base);
        if c.known == Some(true) {
            let t = rhs.ty.clone();
            return Ok(hx(HKind::Block(set.into_iter().chain([rhs]).collect()), t, sp));
        }
        if ty.is(BOOL) && self.shallow(&rhs.ty).is(BOOL) {
            return Ok(hx(HKind::And(bx(c.h), bx(rhs)), Ty::bool(), sp));
        }
        // The value when `a` is falsy: false or nil
        let no = match &ty {
            Ty::Con(BOOL, _) => hx(HKind::Bool(false), Ty::bool(), sp),
            Ty::Opt(t) if self.shallow(t).members().iter().any(|t| t.is(BOOL)) => h.clone(),
            Ty::Union(_) => h.clone(),
            _ => hnil(sp),
        };
        let (x, y, t) = self.unite(rhs, no, Want::Any, sp)?;
        let r = hx(HKind::If(bx(c.h), bx(x), bx(y)), t.clone(), sp);
        Ok(hx(HKind::Block(set.into_iter().chain([r]).collect()), t, sp))
    }

    fn or(&mut self, fx: &mut Fx, a: &Expr, b: &Expr, w: Want, sp: Span) -> R<HExpr> {
        let (h, set, c) = self.tested(fx, a)?;
        let ty = self.shallow(&h.ty);
        if c.known == Some(true) {
            let t = h.ty.clone();
            return Ok(hx(HKind::Block(set.into_iter().chain([h]).collect()), t, sp));
        }
        let base = fx.flow.clone();
        fx.facts(&c.no);
        let hint = if let Ty::Opt(t) = &ty { (**t).clone() } else { ty.clone() };
        let w = if let Ty::Nil = ty { w } else { Want::Ty(&hint) };
        let rhs = self.ex(fx, b, w)?;
        // Afterwards either `a` held or `b` ran
        let after = std::mem::take(&mut fx.flow);
        fx.flow = base;
        fx.facts(&c.yes);
        let yes = std::mem::take(&mut fx.flow);
        fx.flow = merge(yes, after);
        if ty.is(BOOL) && self.shallow(&rhs.ty).is(BOOL) {
            return Ok(hx(HKind::Or(bx(c.h), bx(rhs)), Ty::bool(), sp));
        }
        if c.known == Some(false) {
            let t = rhs.ty.clone();
            return Ok(hx(HKind::Block(set.into_iter().chain([rhs]).collect()), t, sp));
        }
        let yes = match ty {
            Ty::Opt(t) => hx(HKind::Narrow(bx(h), true), *t, sp),
            // `h` was already evaluated as the condition
            Ty::Con(BOOL, _) => hx(HKind::Bool(true), Ty::bool(), sp),
            _ => h,
        };
        let (x, y, t) = self.unite(yes, rhs, Want::Any, sp)?;
        let r = hx(HKind::If(bx(c.h), bx(x), bx(y)), t.clone(), sp);
        Ok(hx(HKind::Block(set.into_iter().chain([r]).collect()), t, sp))
    }

    /// Evaluate a value that is both tested and used.
    fn tested(&mut self, fx: &mut Fx, e: &Expr) -> R<(HExpr, Option<HExpr>, Cond)> {
        // Conditions such as `x.nil?` still narrow
        if matches!(e.kind, K::Not(_) | K::IsA(..) | K::And(..) | K::Or(..)) || matches!(&e.kind, K::Call(c) if c.name == "nil?" || c.name == "==") {
            let save = (fx.flow.clone(), fx.locals.len());
            let c = self.cond(fx, e)?;
            // Only when the condition itself is the value
            let v = if let K::And(..) | K::Or(..) = e.kind {
                fx.flow = save.0;
                self.val(fx, e)?
            } else {
                c.h.clone()
            };
            if self.shallow(&v.ty).is(BOOL) {
                return Ok((v, None, c));
            }
            let (set, h) = self.temp(fx, v);
            let (t, known) = self.truthy(h.clone())?;
            return Ok((h, set, Cond { h: t, yes: c.yes, no: c.no, known }));
        }
        fx.raw = true;
        let h = self.val(fx, e)?;
        let subj = self.subject(fx, e);
        let ty = self.known(&h.ty, e.span)?;
        let (set, h) = if ty.is(BOOL) { (None, h) } else { self.temp(fx, h) };
        let (t, known) = self.truthy(h.clone())?;
        let yes = match (subj, ty) {
            (Some((l, _)), Ty::Opt(t)) => vec![(l, *t)],
            _ => vec![],
        };
        Ok((h, set, Cond { h: t, yes, no: vec![], known }))
    }

    fn case(&mut self, fx: &mut Fx, subj: Option<&Expr>, whens: &[When], els: Option<&[Expr]>, w: Want, sp: Span) -> R<HExpr> {
        let mut pre = None;
        let mut ident = None;
        if let Some(s) = subj {
            let h = self.val(fx, s)?;
            if h.ty == Ty::Never {
                return self.leaf(fx, h, w);
            }
            let name = match &s.kind {
                K::Ident(n) if fx.find(n).is_some() => n.clone(),
                K::Assign(t, _) if matches!(t.kind, K::Ident(_)) => {
                    pre = Some(h);
                    let K::Ident(n) = &t.kind else { unreachable!() };
                    n.clone()
                }
                _ => {
                    let n = format!("__case{}", s.span.lo);
                    let l = fx.new_local("subject", self.value_ty(&h.ty), s.span);
                    fx.flow.assigned.insert(l);
                    fx.scopes.last_mut().unwrap().vars.insert(n.clone(), l);
                    pre = Some(hx(HKind::SetLocal(l, bx(h)), Ty::Nil, s.span));
                    if let Some(p) = self.path(fx, s) {
                        fx.copy_of.insert(l, p);
                    }
                    n
                }
            };
            ident = Some(Expr::new(K::Ident(name), s.span));
        }
        // All subclasses covered: the missing `else` cannot be reached
        let mut fallback: Vec<Expr> = els.map(|e| e.to_vec()).unwrap_or_default();
        if let (None, Some(id)) = (els, &ident) {
            let l = if let K::Ident(n) = &id.kind { fx.find(n).unwrap() } else { unreachable!() };
            let t = self.shallow(fx.flow.narrow.get(&l).unwrap_or(&fx.locals[l].ty));
            let (t, mut nil) = if let Ty::Opt(t) = t { (self.shallow(&t), false) } else { (t, true) };
            let mut covered = HashSet::new();
            let mut bools = HashSet::new();
            for c in whens.iter().flat_map(|w| &w.conds) {
                match &c.kind {
                    K::Const(n) if n == "Nil" => nil = true,
                    K::Nil => nil = true,
                    K::Const(n) if n == "Proc" => {
                        covered.insert(usize::MAX);
                    }
                    K::Const(n) => covered.extend(self.find_class(&fx.scope, n).map(|c| concrete(&self.classes, c)).unwrap_or_default()),
                    K::Bool(b) => {
                        bools.insert(*b);
                    }
                    _ => {}
                }
            }
            let all = match t {
                Ty::Con(BOOL, _) => bools.len() == 2,
                Ty::Con(c, _) => concrete(&self.classes, c).iter().all(|c| covered.contains(c)),
                Ty::Union(ts) => ts.iter().all(|t| match t {
                    Ty::Con(c, _) => concrete(&self.classes, *c).iter().all(|c| covered.contains(c)),
                    Ty::Tuple(_) => covered.contains(&ARRAY),
                    Ty::Proc(..) => covered.contains(&usize::MAX),
                    _ => false,
                }),
                _ => false,
            };
            if all && nil {
                let arg = Arg { name: None, splat: false, value: Expr::new(K::Str("unreachable case".into()), sp) };
                fallback = vec![Expr::new(K::Call(Box::new(Call { recv: None, name: "raise".into(), name_span: sp, args: vec![arg], block: None, safe: false })), sp)];
            }
        }
        let mut chain = fallback;
        for wh in whens.iter().rev() {
            let mut test: Option<Expr> = None;
            for c in &wh.conds {
                let t = self.when_test(fx, ident.as_ref(), c)?;
                test = Some(match test {
                    None => t,
                    Some(a) => Expr::new(K::Or(Box::new(a), Box::new(t)), c.span),
                });
            }
            chain = vec![Expr::new(K::If(Box::new(test.unwrap()), wh.body.clone(), chain), sp)];
        }
        let h = self.ex(fx, &chain[0], w)?;
        Ok(match pre {
            None => h,
            Some(p) => {
                let ty = h.ty.clone();
                hx(HKind::Block(vec![p, h]), ty, sp)
            }
        })
    }

    fn is_json(&self, t: &Ty) -> bool {
        matches!(self.shallow(t), Ty::Con(c, _) if self.classes[c].name == "JSON::Value" && self.sm.file(self.classes[c].span.file).internal)
    }

    /// `json.as(Array(Book))`: the code that reads such a value from the JSON in variable `v`.
    fn json_as(&mut self, fx: &mut Fx, v: &str, t: &TypeExpr) -> R<Option<Expr>> {
        let sp = t.span;
        let var = |n: &str| Expr::new(K::Ident(n.into()), sp);
        let call = |recv: Expr, name: &str, args: Vec<Expr>, block: Option<Block>| {
            let args = args.into_iter().map(|value| Arg { name: None, splat: false, value }).collect();
            Expr::new(K::Call(Box::new(Call { recv: Some(recv), name: name.into(), name_span: sp, args, block, safe: false })), sp)
        };
        // `map { |x| x.as(T) }`
        let each = |recv: Expr, name: &str, t: &TypeExpr| {
            let x = format!("__item{}", t.span.lo);
            let body = vec![Expr::new(K::As(Box::new(var(&x)), t.clone()), sp)];
            call(recv, name, vec![], Some(Block { params: vec![(Pat::Name(x, sp), None)], body, forward: None, span: sp }))
        };
        if let TypeExprKind::Option(t) = &t.kind {
            let read = Expr::new(K::As(Box::new(var(v)), (**t).clone()), sp);
            return Ok(Some(Expr::new(K::If(Box::new(call(var(v), "null?", vec![], None)), vec![Expr::new(K::Nil, sp)], vec![read]), sp)));
        }
        let ty = self.type_in(fx, t)?;
        if self.is_json(&ty) {
            return Ok(None);
        }
        let args = if let TypeExprKind::Named(_, a) = &t.kind { &a[..] } else { &[] };
        Ok(Some(match (&ty, args) {
            (Ty::Con(INT, _), _) => call(var(v), "as_i", vec![], None),
            (Ty::Con(FLOAT, _), _) => call(var(v), "as_f", vec![], None),
            (Ty::Con(BOOL, _), _) => call(var(v), "as_bool", vec![], None),
            (Ty::Con(STR, _), _) => call(var(v), "as_s", vec![], None),
            (Ty::Con(SYM, _), _) => call(call(var(v), "as_s", vec![], None), "to_sym", vec![], None),
            (Ty::Con(ARRAY, _), [t]) => each(call(var(v), "as_a", vec![], None), "map", t),
            (Ty::Con(HASH, k), [_, t]) if self.shallow(&k[0]).is(STR) => each(call(var(v), "as_h", vec![], None), "transform_values", t),
            (Ty::Con(c, _), _) if !self.find_defs(*c, &[], "from_json", true).is_empty() => {
                let class = if let (TypeExprKind::Named(n, _), []) = (&t.kind, args) { K::Const(n.clone()) } else { K::Generic(t.clone()) };
                call(Expr::new(class, sp), "from_json", vec![var(v)], None)
            }
            _ => return Err(Stop::Err(Diag::new(sp, format!("cannot read {} from JSON", self.show(&ty)))
                .help("this works for texts, numbers, booleans, arrays, hashes with String keys, and classes that `include JSON::Serializable`"))),
        }))
    }

    fn when_test(&mut self, fx: &Fx, s: Option<&Expr>, c: &Expr) -> R<Expr> {
        let Some(s) = s else { return Ok(c.clone()) };
        let generic = fx.def.as_ref().is_some_and(|d| d.params.iter().any(|p| p.ty.is_none()));
        self.whens.insert(c.span, generic);
        let call = |recv: &Expr, name: &str, arg: &Expr| {
            let arg = Arg { name: None, splat: false, value: arg.clone() };
            K::Call(Box::new(Call { recv: Some(recv.clone()), name: name.into(), name_span: c.span, args: vec![arg], block: None, safe: false }))
        };
        let named = |n: &str| TypeExpr { kind: TypeExprKind::Named(n.into(), vec![]), span: c.span };
        let kind = match &c.kind {
            K::Const(n) if n == "Nil" || n == "Proc" => K::IsA(Box::new(s.clone()), named(n)),
            K::Const(n) => match self.find_class(&fx.scope, n) {
                Some(_) => K::IsA(Box::new(s.clone()), named(n)),
                None if self.pattern(fx, c).is_some() => call(c, "===", s),
                None => call(s, "==", c),
            },
            K::Generic(t) => K::IsA(Box::new(s.clone()), t.clone()),
            K::Range(..) => call(c, "includes?", s),
            _ if self.pattern(fx, c).is_some() => call(c, "===", s),
            _ => call(s, "==", c),
        };
        Ok(Expr::new(kind, c.span))
    }

    /// `cur = cur.next while cur.next`: what is known about `cur` before the loop also holds in
    /// it if every way back to the start leaves it true. Assume so, and start over if it does not.
    fn assume(&mut self, fx: &mut Fx, names: &[String], sp: Span) -> Vec<(LocalId, Ty)> {
        let known = fx.flow.narrow.clone();
        fx.forget(names);
        if fx.over.contains_key(&Slot::Here(sp, 6)) {
            return vec![];
        }
        let held: Vec<_> = known.into_iter().filter(|(l, _)| *l < PATHS && !fx.flow.narrow.contains_key(l)).collect();
        fx.flow.narrow.extend(held.iter().cloned());
        held
    }

    fn still(&mut self, fx: &mut Fx, held: &[(LocalId, Ty)], sp: Span) -> R<()> {
        if fx.flow.dead || held.iter().all(|(l, t)| fx.flow.narrow.get(l) == Some(t)) {
            return Ok(());
        }
        fx.over.insert(Slot::Here(sp, 6), Ty::Nil);
        Err(Stop::Again)
    }

    fn while_(&mut self, fx: &mut Fx, cond: &Expr, body: &[Expr], do_while: bool, sp: Span) -> R<HExpr> {
        let mut names = vec![];
        assigned_names(body, &mut names);
        assigned_names(std::slice::from_ref(cond), &mut names);
        let held = self.assume(fx, &names, sp);
        let r = self.while_loop(fx, cond, body, do_while, sp, &names, &held);
        if let (Err(Stop::Err(_)), false) = (&r, held.is_empty()) {
            // The error may come from the assumption
            fx.over.insert(Slot::Here(sp, 6), Ty::Nil);
            return Err(Stop::Again);
        }
        r
    }

    #[allow(clippy::too_many_arguments)]
    fn while_loop(&mut self, fx: &mut Fx, cond: &Expr, body: &[Expr], do_while: bool, sp: Span, names: &[String], held: &[(LocalId, Ty)]) -> R<HExpr> {
        let id = fx.uid();
        fx.nest.push(id);
        let base = fx.flow.clone();
        let mut c = None;
        if !do_while {
            let k = self.cond(fx, cond)?;
            if k.known == Some(false) {
                fx.nest.pop();
                self.skip(fx, body);
                return Ok(hx(HKind::Block(vec![k.h, hnil(sp)]), Ty::Nil, sp));
            }
            c = Some(k);
        }
        let after = fx.flow.clone();
        if let Some(c) = &c {
            fx.facts(&c.yes);
        }
        fx.push_frame(FrameKind::Loop, sp, false);
        fx.frames.last_mut().unwrap().held = held.to_vec();
        let b = self.stmts(fx, body, Want::Void)?;
        self.still(fx, held, sp)?;
        let f = fx.frames.pop().unwrap();
        fx.nest.pop();
        if do_while {
            fx.flow.dead = false;
            fx.path.push(id);
            c = Some(self.cond(fx, cond)?);
            fx.path.pop();
            self.still(fx, held, sp)?;
        }
        let c = c.unwrap();
        fx.flow = if do_while { base } else { after };
        fx.forget(names);
        fx.flow.narrow.extend(held.iter().cloned());
        if !f.breaks {
            fx.facts(&c.no);
        }
        let endless = c.known == Some(true) && !f.breaks;
        let w = hx(HKind::While { cond: bx(c.h), body: bx(b), do_while, brk: f.breaks }, if endless { Ty::Never } else { Ty::Nil }, sp);
        Ok(self.loop_value(fx, w, f.brk))
    }

    /// The value of a loop that contains `break value`.
    pub fn loop_value(&mut self, fx: &mut Fx, l: HExpr, brk: Option<LocalId>) -> HExpr {
        let Some(b) = brk else { return l };
        let sp = l.span;
        let t = fx.locals[b].ty.clone();
        fx.flow.assigned.insert(b);
        hx(HKind::Block(vec![l, hx(HKind::Local(b), t.clone(), sp)]), t, sp)
    }

    fn try_(&mut self, fx: &mut Fx, b: &Begin, w: Want, sp: Span) -> R<HExpr> {
        let mut names = vec![];
        assigned_names(&b.body, &mut names);
        let base = fx.flow.clone();
        let id = fx.uid();
        fx.cdepth += 1;
        fx.nest.push(id);
        let r = self.stmts(fx, &b.body, w);
        fx.nest.pop();
        fx.cdepth -= 1;
        let mut value = r?;
        let mut else_ = None;
        let mut exits = vec![];
        let void = matches!(w, Want::Void);
        if let Some(e) = &b.else_ {
            if !fx.flow.dead {
                else_ = Some(self.stmts(fx, e, w)?);
            }
        }
        exits.push(std::mem::take(&mut fx.flow));
        let mut entry = base.clone();
        entry.dead = false;
        fx.flow = entry.clone();
        fx.forget(&names);
        entry = fx.flow.clone();
        let ety = Ty::Con(EXCEPTION, vec![]);
        let exc = fx.new_local("__exc", ety.clone(), sp);
        fx.locals[exc].param = true;
        fx.locals[exc].read_nested = true;
        fx.flow.assigned.insert(exc);
        entry.assigned.insert(exc);
        let mut arms = vec![];
        for r in &b.rescues {
            fx.flow = entry.clone();
            let mut test: Option<HExpr> = None;
            let mut only = None;
            for t in &r.types {
                let ty = self.type_in(fx, t)?;
                match &ty {
                    Ty::Con(c, _) if self.ancestors(*c).contains(&EXCEPTION) => {}
                    _ => return err(t.span, format!("{} is not an exception class", self.show(&ty))),
                }
                let e = fx.read(exc, t.span);
                let (h, _) = self.is_a(fx, e, &ety, &ty, t.span)?;
                only = Some(match only {
                    None => ty,
                    Some(o) => self.join(&o, &ty).unwrap(),
                });
                test = Some(match test {
                    None => h,
                    Some(a) => hx(HKind::Or(bx(a), bx(h)), Ty::bool(), t.span),
                });
            }
            let mut out = vec![];
            fx.exc.push(exc);
            fx.scopes.push(Scope { vars: HashMap::new(), id: fx.scopes.last().unwrap().id, cdepth: fx.cdepth });
            if let Some((n, s)) = &r.var {
                let ty = only.clone().unwrap_or(ety.clone());
                let e = fx.read(exc, *s);
                let e = if ty == ety { e } else { hx(HKind::Narrow(bx(e), true), ty.clone(), *s) };
                let l = fx.add_local(n, ty, *s);
                fx.flow.assigned.insert(l);
                out.push(hx(HKind::SetLocal(l, bx(e)), Ty::Nil, *s));
            }
            let h = self.stmts(fx, &r.body, w);
            // Variables first set in a rescue belong to the method, as in Ruby
            let s = fx.scopes.pop().unwrap();
            for (n, l) in s.vars {
                if r.var.as_ref().is_none_or(|v| v.0 != n) {
                    fx.scopes.last_mut().unwrap().vars.insert(n, l);
                }
            }
            fx.exc.pop();
            let mut h = h?;
            if r.body.is_empty() {
                h.span = sp;
            }
            exits.push(std::mem::take(&mut fx.flow));
            out.push(h);
            arms.push((test, out));
        }
        // One type for every way out
        let mut ty = else_.as_ref().unwrap_or(&value).ty.clone();
        if void {
            ty = Ty::Nil;
        } else {
            let at = else_.as_ref().unwrap_or(&value).span;
            for (_, a) in &arms {
                let t = self.value_ty(&a.last().unwrap().ty);
                self.beside_nil(&ty, at, &t, a.last().unwrap().span)?;
                let base = self.value_ty(&ty);
                ty = match self.join_values(&base, &t)? {
                    Some(t) => t,
                    None => return err(a.last().unwrap().span, format!("`rescue` gives {} but the body gives {}", self.show(&t), self.show(&ty))),
                };
            }
            match &mut else_ {
                Some(e) => *e = self.coerce(e.clone(), &ty)?,
                None => value = self.coerce(value, &ty)?,
            }
        }
        let mut handler = None;
        if !arms.is_empty() {
            let e = fx.read(exc, sp);
            let mut h = hx(HKind::Raise(bx(e)), Ty::Never, sp);
            for (test, mut out) in arms.into_iter().rev() {
                if !void {
                    let l = out.pop().unwrap();
                    out.push(self.coerce(l, &ty)?);
                }
                let t = out.last().unwrap().ty.clone();
                let body = if out.len() == 1 { out.pop().unwrap() } else { hx(HKind::Block(out), t, sp) };
                h = match test {
                    None => body,
                    Some(c) => hx(HKind::If(bx(c), bx(body), bx(h)), ty.clone(), sp),
                };
            }
            handler = Some(bx(h));
            self.need_errors()?;
        }
        fx.flow = exits.into_iter().reduce(merge).unwrap();
        let dead = fx.flow.dead;
        let mut ensure = None;
        if let Some(e) = &b.ensure {
            let before = fx.flow.clone();
            fx.flow = Flow { dead: false, ..entry };
            fx.cdepth += 1;
            let h = self.stmts(fx, e, Want::Void);
            fx.cdepth -= 1;
            ensure = Some(bx(h?));
            fx.flow = before;
            let mut names = vec![];
            assigned_names(e, &mut names);
            fx.forget(&names);
        }
        if dead {
            ty = Ty::Never;
        }
        Ok(hx(HKind::Try { body: bx(value), else_: else_.map(bx), exc, handler, ensure, retry: b.retry }, ty, sp))
    }

    // ---- blocks ----

    /// Infer a block literal. `inline` blocks become loops.
    pub fn block(&mut self, fx: &mut Fx, b: &Block, ptys: &[Ty], ret: &Ty, inline: bool, endless: bool) -> R<(HBlock, Frame)> {
        let mut names = vec![];
        assigned_names(&b.body, &mut names);
        fx.forget(&names);
        let base = fx.flow.clone();
        if !inline {
            fx.cdepth += 1;
        }
        let id = fx.uid();
        fx.nest.push(id);
        fx.path.push(id);
        fx.push_frame(if inline { FrameKind::Loop } else { FrameKind::Block(ret.clone()) }, b.span, endless);
        fx.scopes.push(Scope { vars: HashMap::new(), id: id as usize, cdepth: fx.cdepth });
        let r = self.block_body(fx, b, ptys, ret, id as usize);
        fx.scopes.pop();
        let f = fx.frames.pop().unwrap();
        fx.path.pop();
        fx.nest.pop();
        if !inline {
            fx.cdepth -= 1;
        }
        fx.flow = base;
        Ok((r?, f))
    }

    pub fn empty_literal(&mut self, fx: &mut Fx, parts: &[Ty], sp: Span) {
        for t in parts {
            if fx.over.contains_key(&Slot::Here(sp, 7)) && matches!(self.shallow(t), Ty::Var(_)) {
                self.unify(t, &Ty::Nil);
            }
        }
        if !self.sm.file(self.sm.origin(sp).file).internal {
            fx.empties.push((sp, Ty::Tuple(parts.to_vec())));
        }
    }

    /// `next nil` alone does not mean that a block always gives nil.
    fn may_be_nil(&mut self, h: &HExpr, ret: &Ty) {
        if h.ty == Ty::Nil && matches!(self.shallow(ret), Ty::Var(_)) {
            let t = Ty::Opt(Box::new(self.fresh()));
            self.unify(ret, &t);
        }
    }

    fn block_body(&mut self, fx: &mut Fx, b: &Block, ptys: &[Ty], ret: &Ty, scope: usize) -> R<HBlock> {
        let me = match self.own_self(ptys) {
            Some(t) if b.forward.is_none() => t,
            _ => return self.block_with(fx, b, ptys, ret, scope),
        };
        let me = match self.known(&me, b.span) {
            // Nobody gives it another `self`
            Err(Stop::Stuck(_)) if self.force => {
                self.unify(&me, &Ty::Nil);
                Ty::Nil
            }
            t => t?,
        };
        let l = fx.new_local("me", ptys[0].clone(), b.span);
        fx.locals[l].param = true;
        fx.locals[l].read_nested = true;
        fx.flow.assigned.insert(l);
        let rebound = me != Ty::Nil;
        let old = (fx.self_ty.clone(), fx.on_self, fx.rebound);
        if rebound {
            if !matches!(me, Ty::Con(..) | Ty::Exact(..)) {
                return err(b.span, format!("`self` in a block cannot be {}", self.show(&me)));
            }
            (fx.self_ty, fx.on_self, fx.rebound) = (Some(me), false, true);
            // Facts about `@name` were about another object
            fx.flow.narrow.retain(|k, _| *k < PATHS);
        }
        let r = self.block_with(fx, b, &ptys[1..], ret, scope);
        (fx.self_ty, fx.on_self, fx.rebound) = old;
        let mut h = r?;
        h.params.insert(0, l);
        h.ptys = ptys.to_vec();
        h.me = rebound.then_some(l);
        Ok(h)
    }

    fn block_with(&mut self, fx: &mut Fx, b: &Block, ptys: &[Ty], ret: &Ty, scope: usize) -> R<HBlock> {
        // The result turned out to need a wider type in an earlier attempt
        if let Some(t) = fx.over.get(&Slot::Here(b.span, 3)).cloned() {
            let t = self.freshen(&t);
            if !self.unify(ret, &t) {
                return Err(self.mismatch(&t, ret, b.span));
            }
        }
        let mut params = vec![];
        let mut out = vec![];
        let mut param = |fx: &mut Fx, name: &str, t: &Ty, sp: Span, vis: bool| {
            let l = if vis { fx.add_local(name, t.clone(), sp) } else { fx.new_local(name, t.clone(), sp) };
            fx.locals[l].param = true;
            fx.locals[l].mutated = fx.counts.get(name).copied().unwrap_or(0) > 0;
            fx.flow.assigned.insert(l);
            params.push(l);
            l
        };
        let mut body = if let Some(f) = &b.forward {
            let mut args = vec![];
            for t in ptys {
                let l = param(fx, "x", t, b.span, false);
                args.push(fx.read(l, b.span));
            }
            self.uses_block(fx, if self.shallow(ret) == Ty::Nil { Want::Void } else { Want::Any });
            self.forward(fx, f, args, b.span)?
        } else {
            let mut pats: Vec<(&Pat, Option<&TypeExpr>)> = b.params.iter().map(|(p, t)| (p, t.as_ref())).collect();
            let whole;
            let tuple = ptys.len() == 1 && pats.len() > 1;
            if tuple {
                // `|key, value|` for a yielded tuple
                whole = Pat::Tuple(b.params.iter().map(|p| p.0.clone()).collect());
                pats = vec![(&whole, None)];
            }
            if pats.len() > ptys.len() {
                return err(b.span, format!("this block takes {} parameter(s) but is given {}", pats.len(), ptys.len()));
            }
            for (i, t) in ptys.iter().enumerate() {
                match pats.get(i) {
                    None => {
                        param(fx, "_", t, b.span, false);
                    }
                    Some((Pat::Name(n, sp), annot)) => {
                        if let Some(a) = annot {
                            let a = self.type_in(fx, a)?;
                            if !self.unify(&a, t) {
                                return err(*sp, format!("this parameter is {}, not {}", self.show(t), self.show(&a)));
                            }
                        }
                        param(fx, n, t, *sp, true);
                    }
                    Some((Pat::Tuple(ps), _)) => {
                        let l = param(fx, "pair", t, b.span, false);
                        let h = fx.read(l, b.span);
                        self.destructure(fx, ps, h, &mut out, b.span)?;
                    }
                }
            }
            let void = matches!(self.shallow(ret), Ty::Nil | Ty::Void);
            self.stmts(fx, &b.body, if void { Want::Void } else { Want::Ty(ret) })?
        };
        if !matches!(self.shallow(ret), Ty::Nil | Ty::Void) {
            if let (Ty::Opt(t), Ty::Nil | Ty::Never) = (self.shallow(ret), self.shallow(&body.ty)) {
                // Only nil was returned
                if let Ty::Var(_) = self.shallow(&t) {
                    self.unify(&t, &Ty::Nil);
                }
            }
            body = self.flow_into(fx, body, ret, Slot::Here(b.span, 3))?;
        }
        if !out.is_empty() {
            let t = body.ty.clone();
            out.push(body);
            body = hx(HKind::Block(out), t, b.span);
        }
        Ok(HBlock { params, me: None, ptys: ptys.to_vec(), body: bx(body), ret: ret.clone(), brk: None, scope, span: b.span })
    }

    fn destructure(&mut self, fx: &mut Fx, ps: &[Pat], h: HExpr, out: &mut Vec<HExpr>, sp: Span) -> R<()> {
        let ty = self.known(&h.ty, sp)?;
        for (i, p) in ps.iter().enumerate() {
            let v = self.item(fx, &h, &ty, i, ps.len(), sp)?;
            match p {
                Pat::Name(n, s) => {
                    let l = fx.add_local(n, v.ty.clone(), *s);
                    fx.locals[l].mutated = fx.counts.get(n).copied().unwrap_or(0) > 0;
                    fx.flow.assigned.insert(l);
                    out.push(hx(HKind::SetLocal(l, bx(v)), Ty::Nil, *s));
                }
                Pat::Tuple(q) => {
                    let (set, v) = self.temp(fx, v);
                    out.extend(set);
                    self.destructure(fx, q, v, out, sp)?;
                }
            }
        }
        Ok(())
    }

    /// Body of a block written as `&something`.
    fn forward(&mut self, fx: &mut Fx, f: &Expr, args: Vec<HExpr>, sp: Span) -> R<HExpr> {
        let own = fx.def.as_ref().filter(|d| !self.keeps_block(d)).and_then(|d| d.block.clone());
        match &f.kind {
            K::Yield(_) => return self.yield_(fx, args, sp),
            K::Ident(n) if own.as_ref().is_some_and(|b| b.name == *n) && fx.find(n).is_none() => return self.yield_(fx, args, sp),
            // `&method(:name)`
            K::Call(c) if c.name == "method" && c.recv.is_none() => {
                if let Some(K::Sym(n)) = c.args.first().map(|a| &a.value.kind) {
                    return self.call_name_done(fx, n, args, f.span);
                }
            }
            _ => {}
        }
        let h = self.val(fx, f)?;
        self.call_proc(h, args, sp)
    }

    pub fn call_proc(&mut self, f: HExpr, args: Vec<HExpr>, sp: Span) -> R<HExpr> {
        match self.known(&f.ty, f.span)? {
            Ty::Proc(ps, r) => {
                let mut ps = ps;
                let given = args.first().is_some_and(|a| self.own_self(std::slice::from_ref(&a.ty)).is_some());
                if given && self.own_self(&ps).is_none() {
                    return err(sp, "this block was kept as an ordinary proc, so it cannot get another `self`")
                        .map_err(|e| help(e, "if its type is written down, leave that out; if it is also run with `call`, use `instance_eval` or `instance_exec` there too"));
                }
                if let (Some(s), false) = (self.own_self(&ps), given) {
                    // An ordinary call leaves `self` as it is where the block was written
                    if !self.unify(&s, &Ty::Nil) {
                        return err(sp, format!("this block runs with {} as its `self` elsewhere, so use `instance_eval` or `instance_exec` here too", self.show(&s)));
                    }
                    ps.remove(0);
                }
                if ps.len() != args.len() {
                    let own = self.own_self(&ps).is_some() as usize;
                    return err(sp, format!("this proc takes {} argument(s), not {}", ps.len() - own, args.len() - own));
                }
                let mut out = vec![];
                for (a, p) in args.into_iter().zip(&ps) {
                    out.push(self.coerce(a, p)?);
                }
                Ok(hx(HKind::CallProc(bx(f), out), *r, sp))
            }
            t => err(f.span, format!("{} is not a proc", self.show(&t))),
        }
    }

    /// Remember that the result of the block matters, unless this `yield` is a mere statement.
    pub fn uses_block(&mut self, fx: &Fx, w: Want) {
        if let (Some(i), false) = (fx.inst, matches!(w, Want::Void)) {
            self.states[i].block_used = true;
        }
    }

    pub fn yield_(&mut self, fx: &mut Fx, args: Vec<HExpr>, sp: Span) -> R<HExpr> {
        if !fx.lambdas.is_empty() {
            // `Thread.new { block.call }`: then the method needs the block as a value
            if fx.def.as_ref().is_some_and(|d| d.block.as_ref().is_some_and(|b| !b.name.is_empty()) && self.keep_blocks.insert(Rc::as_ptr(d))) {
                return Err(Stop::Restart);
            }
            return err(sp, "cannot yield from inside a proc, which may outlive the call");
        }
        let Some(id) = fx.inst.filter(|_| fx.def.is_some()) else {
            return err(sp, "`yield` only works inside a method");
        };
        let Some((ps, ret)) = self.insts[id].block.clone() else {
            // `block.call` in a method whose block is a proc
            return Err(Stop::Err(Diag::new(sp, format!("`{}` needs a block here, but this call does not pass one", self.insts[id].name))));
        };
        let ps = match ps {
            Some(p) if p.len() == args.len() => p,
            Some(p) => return err(sp, format!("this yields {} value(s) but elsewhere the method yields {}", args.len(), p.len())),
            None => {
                let p: Vec<Ty> = args.iter().map(|_| self.fresh()).collect();
                self.insts[id].block.as_mut().unwrap().0 = Some(p.clone());
                p
            }
        };
        let mut out = vec![];
        for (a, p) in args.into_iter().zip(&ps) {
            let (ty, s) = (a.ty.clone(), a.span);
            match self.try_coerce(a, p) {
                Ok(h) => out.push(h),
                Err(_) => {
                    let Some(j) = self.join(p, &ty) else {
                        return Err(self.mismatch(&ty, p, s));
                    };
                    // Start over with the wider type, as if the first `yield` had used it
                    let mut all: Vec<Ty> = ps.clone();
                    all[out.len()] = self.resolve(&j);
                    if self.states[id].state == State::Running && all != ps {
                        self.insts[id].block.as_mut().unwrap().0 = Some(all);
                        return Err(Stop::Again);
                    }
                    return Err(self.mismatch(&ty, p, s));
                }
            }
        }
        Ok(hx(HKind::Yield(out), ret, sp))
    }

    pub fn lambda(&mut self, fx: &mut Fx, b: &Block, ptys: Vec<Ty>, ret: Ty) -> R<HExpr> {
        let mut names = vec![];
        assigned_names(&b.body, &mut names);
        let flow = fx.flow.clone();
        // The proc can run at any later time, so facts about changing variables do not hold
        let changing: Vec<String> = fx.counts.iter().filter(|(_, c)| **c > 1).map(|(n, _)| n.clone()).collect();
        fx.forget(&names);
        fx.forget(&changing);
        fx.lambdas.push((vec![], false));
        fx.cdepth += 1;
        let id = fx.uid();
        fx.nest.push(id);
        fx.path.push(id);
        fx.push_frame(FrameKind::Lambda(ret.clone()), b.span, false);
        fx.scopes.push(Scope { vars: HashMap::new(), id: id as usize, cdepth: fx.cdepth });
        let r = self.block_body(fx, b, &ptys, &ret, id as usize);
        fx.scopes.pop();
        fx.frames.pop();
        fx.path.pop();
        fx.nest.pop();
        fx.cdepth -= 1;
        let (captures, uses_self) = fx.lambdas.pop().unwrap();
        fx.flow = flow;
        fx.forget(&names);
        let block = r?;
        for c in &captures {
            if fx.locals[*c].mutated {
                fx.locals[*c].boxed = true;
            }
        }
        Ok(hx(HKind::Lambda { block, captures, uses_self }, Ty::Proc(ptys, Box::new(ret)), b.span))
    }

    // ---- names ----

    pub fn self_val(&mut self, fx: &mut Fx, sp: Span) -> R<HExpr> {
        let Some(t) = fx.self_ty.clone() else {
            return err(sp, "there is no `self` at the top level");
        };
        if fx.on_self {
            return Ok(hnil_meta(t, sp));
        }
        fx.use_self();
        Ok(match t {
            Ty::Exact(c, a) => {
                let s = hx(HKind::SelfRef, Ty::Exact(c, a.clone()), sp);
                hx(HKind::Upcast(bx(s)), Ty::Con(c, a), sp)
            }
            t => hx(HKind::SelfRef, t, sp),
        })
    }

    fn self_class(&self, fx: &Fx, sp: Span, name: &str) -> R<(ClassId, Vec<Ty>)> {
        match &fx.self_ty {
            Some(Ty::Con(c, a) | Ty::Exact(c, a)) if !fx.on_self => {
                if *c < EXCEPTION {
                    return err(sp, format!("{} cannot have instance variables", self.classes[*c].name));
                }
                if fx.rebound && !self.ancestors(*c).iter().any(|a| self.classes[*a].mentions.iter().any(|m| m == name)) {
                    return err(sp, format!("this block runs with {} as its `self`, which has no `@{name}`", self.show(&Ty::Con(*c, a.clone()))))
                        .map_err(|e| help(e, "to use a value from outside the block, put it in a local variable first"));
                }
                Ok((*c, a.clone()))
            }
            _ => err(sp, format!("`@{name}` can only be used in an instance method")),
        }
    }

    fn cvar(&mut self, fx: &Fx, n: &str, sp: Span) -> R<usize> {
        let cs = fx.class.map(|c| self.ancestors(c)).unwrap_or_default();
        for c in cs {
            if let Some(g) = self.global_names.get(&format!("{}::@@{n}", self.classes[c].name)) {
                return Ok(*g);
            }
        }
        Err(help(Stop::Err(Diag::new(sp, format!("undefined class variable `@@{n}`"))), "give it a value in the class body, such as `@@count = 0`"))
    }

    pub fn global(&mut self, g: usize, sp: Span) -> R<HExpr> {
        match self.global_state[g] {
            Some(State::Running) if !matches!(self.shallow(&self.globals[g].ty), Ty::Var(_)) => {}
            Some(State::Running) => return err(sp, format!("`{}` depends on itself", self.globals[g].name)),
            Some(_) => {}
            None => {
                self.global_state[g] = Some(State::Running);
                let d = &self.global_defs[g];
                let (value, owner, annot) = (d.value.clone(), d.owner, d.ty.clone());
                let mut over = self.global_fx.remove(&g).map(|x| x.0).unwrap_or_default();
                let body = loop {
                    let ty = self.globals[g].ty.clone();
                    let mut fx = self.new_fx(None, std::mem::take(&mut over), ty.clone());
                    fx.class = owner;
                    fx.scope = owner.map_or(String::new(), |c| self.classes[c].name.clone());
                    fx.count(std::slice::from_ref(&value));
                    let r = (|| {
                        if let Some(t) = &annot {
                            let t = self.type_in(&mut fx, t)?;
                            self.unify(&ty, &t);
                        }
                        let h = self.ex(&mut fx, &value, Want::Ty(&ty))?;
                        self.flow_into(&mut fx, h, &ty, Slot::Global(g))
                    })();
                    over = std::mem::take(&mut fx.over);
                    self.global_insts.extend(fx.sites.values());
                    self.keep_notes(&mut fx, true, g);
                    match r {
                        Err(Stop::Again) => {
                            over.retain(|k, _| !matches!(k, Slot::Here(_, 8)));
                            continue;
                        }
                        Err(e) => {
                            // Uses of the constant can tell what is still missing
                            if let (Stop::Stuck(d), Some(t)) = (&e, self.rough(&fx, &over, &value)) {
                                self.unify(&ty, &t);
                                self.global_fx.insert(g, (over, d.clone()));
                                self.global_state[g] = None;
                                return Ok(hx(HKind::Global(g), ty, sp));
                            }
                            self.global_state[g] = None;
                            return Err(e);
                        }
                        Ok(expr) => break Body { locals: fx.locals, expr },
                    }
                };
                self.globals[g].body = Some(body);
                self.global_state[g] = Some(State::Done);
            }
        }
        Ok(hx(HKind::Global(g), self.globals[g].ty.clone(), sp))
    }

    fn const_(&mut self, fx: &mut Fx, n: &str, sp: Span) -> R<HExpr> {
        if let Some(t) = fx.tenv.get(n) {
            return Ok(hnil_meta(t.clone(), sp));
        }
        if let Some(c) = self.find_class(&fx.scope, n) {
            if self.notes.on {
                self.notes.classes.insert((sp, c));
            }
            let a = (0..self.classes[c].params.len()).map(|i| {
                let at = self.origin(fx, sp, i as u8);
                self.item_var(at, None)
            }).collect();
            return Ok(hnil_meta(Ty::Con(c, a), sp));
        }
        // Constants are also inherited
        let mut g = self.lookup_name(&fx.scope, n, |n| self.global_names.get(n).copied());
        if let (None, Some(c)) = (g, fx.class) {
            g = self.ancestors(c).into_iter().find_map(|a| self.global_names.get(&format!("{}::{n}", self.classes[a].name)).copied());
        }
        match g {
            Some(g) => {
                let h = self.global(g, sp)?;
                self.note(fx, sp, Kind::Value, |s, _| Some(Fact::Type(Some(n.into()), h.ty.clone(), Some(s.global_defs[g].span))));
                Ok(h)
            }
            None => {
                let d = Diag::new(sp, format!("undefined constant `{n}`"));
                let library = match n.split("::").next() {
                    Some("JSON") => Some("json"),
                    Some("HTTP") => Some("http"),
                    Some("OptionParser") => Some("optparse"),
                    _ => None,
                };
                if let Some(l) = library {
                    return Err(Stop::Err(d.help(format!("add `require \"{l}\"` at the top of the file"))));
                }
                let near = closest(n, self.by_name.keys().chain(self.global_names.keys()).map(|s| s.as_str()));
                Err(Stop::Err(match near {
                    Some(s) => d.help(format!("did you mean `{s}`?")),
                    None => d,
                }))
            }
        }
    }
}

pub fn hnil_meta(t: Ty, sp: Span) -> HExpr {
    hx(HKind::Nil, Ty::Meta(Box::new(t)), sp)
}

pub fn help(s: Stop, h: &str) -> Stop {
    match s {
        Stop::Err(d) => Stop::Err(d.help(h)),
        s => s,
    }
}

/// What `body` most likely returns, judging only by how it looks.
fn guess_type(body: &[Expr]) -> Option<Ty> {
    let either = |a: Option<Ty>, b: Option<Ty>| match (a, b) {
        (Some(x), Some(y)) => (x == y).then_some(x),
        (x, y) => x.or(y),
    };
    let e = body.last()?;
    match &e.kind {
        K::Int(_) => Some(Ty::int()),
        K::Float(_) => Some(Ty::Con(FLOAT, vec![])),
        K::Str(_) | K::Interp(_) => Some(Ty::str()),
        K::Bool(_) | K::Not(_) => Some(Ty::bool()),
        K::Block(b) => guess_type(b),
        K::Return(Some(e)) => guess_type(std::slice::from_ref(e)),
        K::Or(a, b) => either(guess_type(std::slice::from_ref(a)), guess_type(std::slice::from_ref(b))),
        K::If(_, a, b) if !b.is_empty() => either(guess_type(a), guess_type(b)),
        K::Call(c) => match (c.name.as_str(), &c.recv, &c.args[..]) {
            ("+" | "-" | "*" | "/" | "%", Some(r), [a]) => either(guess_type(std::slice::from_ref(r)), guess_type(std::slice::from_ref(&a.value))),
            ("==" | "<" | ">" | "<=" | ">=" | "!=" | "include?" | "empty?" | "any?" | "all?" | "none?", Some(_), _) => Some(Ty::bool()),
            ("to_s" | "join" | "inspect", Some(_), _) => Some(Ty::str()),
            ("size" | "length" | "count" | "to_i", Some(_), _) => Some(Ty::int()),
            _ => None,
        },
        _ => None,
    }
}

/// The type of a value before it was made optional to fit a variable.
fn plain_ty(h: &HExpr) -> &Ty {
    if let HKind::Some(x) = &h.kind { &x.ty } else { &h.ty }
}

/// What holds after two alternative paths.
pub fn merge(a: Flow, b: Flow) -> Flow {
    if a.dead {
        return b;
    }
    if b.dead {
        return a;
    }
    Flow {
        assigned: a.assigned.intersection(&b.assigned).cloned().collect(),
        narrow: a.narrow.into_iter().filter(|(k, v)| b.narrow.get(k) == Some(v)).collect(),
        dead: false,
    }
}

impl Fx {
    pub fn uid(&mut self) -> u32 {
        self.next += 1;
        self.next
    }
    fn count(&mut self, body: &[Expr]) {
        let mut names = vec![];
        assigned_names(body, &mut names);
        for n in names {
            *self.counts.entry(n).or_default() += 1;
        }
        for e in body {
            e.walk(&mut |e| {
                let on = match &e.kind {
                    K::If(c, _, _) | K::While { cond: c, .. } | K::Not(c) | K::And(c, _) | K::Or(c, _) => c,
                    K::Call(c) if c.safe || c.name == "nil?" || (c.name == "==" && matches!(c.args[..], [Arg { value: Expr { kind: K::Nil, .. }, .. }])) => match &c.recv {
                        Some(r) => r,
                        None => return,
                    },
                    K::OpAssign(t, op, _) if op == "||" => t,
                    K::Case(Some(s), _, _) => {
                        if let K::Ident(n) = &s.kind {
                            self.cased.insert(n.clone());
                        }
                        return;
                    }
                    _ => return,
                };
                let on = match &on.kind {
                    K::Block(b) if b.len() == 1 => &b[0],
                    _ => on,
                };
                if let K::Ident(n) = &on.kind {
                    self.tested.insert(n.clone());
                }
            });
        }
    }
    pub fn find(&self, n: &str) -> Option<LocalId> {
        self.scopes.iter().rev().find_map(|s| s.vars.get(n).copied())
    }
    /// A local that no name in the program refers to.
    pub fn new_local(&mut self, name: &str, ty: Ty, span: Span) -> LocalId {
        let s = self.scopes.last().unwrap();
        self.locals.push(Local {
            name: name.into(),
            ty,
            mutated: false,
            hoisted: false,
            init_nil: false,
            slot: false,
            boxed: false,
            reads: 0,
            read_nested: false,
            param: false,
            scope: s.id,
        });
        self.info.push(LocalInfo {
            span,
            path: self.path.clone(),
            nest: self.nest.clone(),
            cdepth: s.cdepth,
            lambda: self.lambdas.len(),
            annotated: false,
        });
        self.locals.len() - 1
    }
    pub fn add_local(&mut self, name: &str, ty: Ty, span: Span) -> LocalId {
        let l = self.new_local(name, ty, span);
        self.locals[l].mutated = self.counts.get(name).copied().unwrap_or(0) > 1;
        self.scopes.last_mut().unwrap().vars.insert(name.into(), l);
        self.named.push(l);
        l
    }
    /// Where a variable was declared, which tells it apart from others in this body.
    pub fn place_of(&self, l: LocalId) -> Span {
        self.info[l].span
    }
    /// Note a use of `l`: it may turn out to need a wider scope or capturing.
    pub fn touch(&mut self, l: LocalId) {
        if !self.path.starts_with(&self.info[l].path) && !self.locals[l].param {
            self.locals[l].hoisted = true;
        }
        if self.nest != self.info[l].nest {
            self.locals[l].read_nested = true;
        }
        for lam in &mut self.lambdas[self.info[l].lambda..] {
            if !lam.0.contains(&l) {
                lam.0.push(l);
            }
        }
    }
    pub fn read(&mut self, l: LocalId, sp: Span) -> HExpr {
        self.touch(l);
        self.locals[l].reads += 1;
        let h = hx(HKind::Local(l), self.locals[l].ty.clone(), sp);
        match self.flow.narrow.get(&l) {
            Some(t) => hx(HKind::Narrow(Box::new(h), true), t.clone(), sp),
            None => h,
        }
    }
    pub fn use_self(&mut self) {
        self.lambdas.iter_mut().for_each(|l| l.1 = true);
    }
    pub fn facts(&mut self, f: &[(LocalId, Ty)]) {
        for (l, t) in f {
            if *l >= PATHS || self.locals[*l].ty != *t {
                self.flow.narrow.insert(*l, t.clone());
            }
            if let Some(p) = self.copy_of.get(l) {
                self.flow.narrow.insert(*p, t.clone());
            }
        }
    }
    /// Drop what is known about variables that are about to change.
    pub fn forget(&mut self, names: &[String]) {
        for n in names {
            if let Some(l) = self.find(n) {
                self.flow.narrow.remove(&l);
                self.changed(&format!("#{l};"));
            }
            if let Some(n) = n.strip_prefix(['@', '.']) {
                self.changed(&format!("@{n};"));
                self.changed(&format!(".{n};"));
            }
        }
    }
    /// Forget facts about expressions that involve `part`.
    fn changed(&mut self, part: &str) {
        let paths = &self.paths;
        self.flow.narrow.retain(|k, _| *k < PATHS || !paths[*k - PATHS].contains(part));
    }
    fn push_frame(&mut self, kind: FrameKind, span: Span, endless: bool) {
        let scope = self.scopes.last().unwrap().id;
        self.frames.push(Frame { kind, span, scope, brk: None, breaks: false, plain: false, endless, held: vec![] });
    }
}
