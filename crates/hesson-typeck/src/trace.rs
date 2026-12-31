//! Finds out where a type came from, to explain an error.
//!
//! A program with an error is checked a second time, and only then does the checker note
//! what every variable is set to, what methods return and what is passed to them.
use crate::hir::*;
use crate::infer::Fx;
use crate::program::Checker;
use crate::unify::Slot;
use hesson_syntax::ast::{Expr, ExprKind};
use hesson_syntax::{Diag, Span};
use std::collections::{HashMap, HashSet};

/// Something that keeps a value. A local variable or a result belongs to one method instance,
/// in one round of inference.
pub type Place = (Option<(u32, InstId)>, Slot);

/// What a value was before it got here.
#[derive(Clone)]
pub enum Src {
    Place(Place),
    /// Which instance, its name, and whether it is the program's own
    Call((u32, InstId), String, bool),
    /// With the receiver, if that has the same type: `a * b`
    Extern(Option<Box<(Span, Ty, Src)>>),
    /// One of several branches
    Any(Vec<(Span, Ty, Src)>),
    /// An `if` or `case` where nothing applied
    Gap,
    Other,
}

struct Fact {
    span: Span,
    ty: Ty,
    src: Src,
    /// The parameter it was passed for
    passed: Option<String>,
}

#[derive(Default)]
pub struct Trace {
    /// Type and origin of each expression, as of the last time it was checked
    seen: HashMap<Span, (Ty, Src)>,
    stores: HashMap<Place, Vec<Fact>>,
    /// List and hash literals with their items
    lists: Vec<(Span, bool, Vec<Span>)>,
    /// By the place of the error: the value it is about, its type, and the part that does not fit
    suspects: HashMap<Span, Vec<(Span, Ty, Ty)>>,
    /// By call: the library method that ran into the error, and what it was called on
    within: HashMap<Span, (String, Option<Ty>)>,
    round: u32,
}

/// The value itself, without what the checker put around it.
fn bare(h: &HExpr) -> &HExpr {
    match &h.kind {
        HKind::Upcast(a) | HKind::Some(a) => bare(a),
        _ => h,
    }
}

impl Checker {
    fn src(&mut self, fx: &Fx, h: &HExpr) -> Src {
        let one = |s: &mut Self, h: &HExpr| {
            let h = bare(h);
            (h.span, h.ty.clone(), s.src(fx, h))
        };
        match &h.kind {
            HKind::Upcast(a) | HKind::Some(a) | HKind::Narrow(a, _) | HKind::SetLocal(_, a) => self.src(fx, a),
            HKind::Block(v) if !v.is_empty() => self.src(fx, v.last().unwrap()),
            HKind::Local(l) => Src::Place((fx.inst.map(|i| (self.round(), i)), Slot::Here(fx.place_of(*l), 0))),
            HKind::IVar(n) => match fx.self_ty.clone() {
                Some(Ty::Con(c, a) | Ty::Exact(c, a)) => Src::Place((None, self.ivar_slot(c, &a, n))),
                _ => Src::Other,
            },
            HKind::Global(g) => Src::Place((None, Slot::Global(*g))),
            HKind::Call(i, ..) => {
                let n = &self.insts[*i];
                let own = n.def.as_ref().is_some_and(|d| !self.sm.file(self.sm.origin(d.span).file).internal);
                Src::Call((self.round(), *i), n.name.clone(), own)
            }
            HKind::Extern { args, .. } => {
                let me = args.first().filter(|(n, a)| n == "self" && self.resolve(&bare(a).ty) == self.resolve(&h.ty)).map(|a| a.1.clone());
                Src::Extern(me.map(|a| Box::new(one(self, &a))))
            }
            HKind::Nil if self.sm.text(h.span) != "nil" => Src::Gap,
            HKind::If(_, a, b) => Src::Any(vec![one(self, a), one(self, b)]),
            HKind::Or(_, b) => Src::Any(vec![one(self, b)]),
            HKind::Switch(on, arms) => {
                // Each arm has the value under a name of its own
                let on = self.src(fx, on);
                let mut all: Vec<_> = arms.iter().map(|(_, _, e)| one(self, e)).collect();
                for ((_, l, _), a) in arms.iter().zip(&mut all) {
                    let own = fx.place_of(*l);
                    let mut s = &mut a.2;
                    while let Src::Extern(Some(b)) = s {
                        s = &mut b.2;
                    }
                    if matches!(s, Src::Place((_, Slot::Here(p, _))) if *p == own) {
                        *s = on.clone();
                    }
                }
                Src::Any(all)
            }
            HKind::Match(_, arms) => Src::Any(arms.iter().map(|(_, _, e)| one(self, e)).collect()),
            _ => Src::Other,
        }
    }

    pub fn ivar_slot(&mut self, c: ClassId, a: &[Ty], n: &str) -> Slot {
        let owner = self.ivar_owner(c, n);
        let oargs = self.ancestor_args(c, a, owner).unwrap_or_default();
        Slot::IVar(self.show(&Ty::Con(owner, oargs)), n.into())
    }

    /// Note the type of an expression.
    pub fn trace_expr(&mut self, fx: &Fx, e: &Expr, h: &HExpr) {
        if self.trace.is_none() {
            return;
        }
        let src = self.src(fx, h);
        let t = self.trace.as_mut().unwrap();
        t.seen.insert(e.span, (bare(h).ty.clone(), src));
        let items = match &e.kind {
            ExprKind::Array(v, _) => (e.span, false, v.iter().map(|e| e.span).collect()),
            ExprKind::Hash(v, _) => (e.span, true, v.iter().map(|(_, e)| e.span).collect()),
            _ => return,
        };
        t.lists.retain(|l| l.0 != e.span);
        t.lists.push(items);
    }

    /// Note that `h` is stored in a variable or returned.
    pub fn trace_store(&mut self, fx: &Fx, slot: &Slot, h: &HExpr) {
        if self.trace.is_none() {
            return;
        }
        let own = matches!(slot, Slot::Here(..) | Slot::Ret);
        let place = (fx.inst.filter(|_| own).map(|i| (self.round(), i)), slot.clone());
        self.trace_fact(fx, place, h, None);
    }

    /// Note what is passed for the parameters of `id`.
    pub fn trace_args(&mut self, fx: &Fx, id: InstId, args: &[Option<HExpr>]) {
        if self.trace.is_none() {
            return;
        }
        let Some(d) = self.insts[id].def.clone() else { return };
        for (p, h) in d.params.iter().zip(args) {
            if let Some(h) = h {
                self.trace_fact(fx, (Some((self.round(), id)), Slot::Here(p.span, 0)), h, Some(p.name.clone()));
            }
        }
    }

    fn trace_fact(&mut self, fx: &Fx, place: Place, h: &HExpr, passed: Option<String>) {
        let h = bare(h);
        let fact = Fact { span: h.span, ty: self.resolve(&h.ty), src: self.src(fx, h), passed };
        let fresh = self.trace.as_mut().unwrap().stores.entry(place).or_default();
        fresh.retain(|f| f.span != fact.span || f.ty != fact.ty && !matches!(f.ty, Ty::Var(_)));
        fresh.push(fact);
    }

    /// The error at `at` is about the value at `value`, because it can be a `part`.
    pub fn suspect(&mut self, at: Span, value: Span, ty: &Ty, part: &Ty) {
        if let Some(t) = &mut self.trace {
            let all = t.suspects.entry(at).or_default();
            all.retain(|s| s.0 != value);
            all.push((value, ty.clone(), part.clone()));
        }
    }

    /// Note the default of a parameter that got no value.
    pub fn trace_default(&mut self, fx: &Fx, param: Span, h: &HExpr) {
        if self.trace.is_some() {
            self.trace_fact(fx, (fx.inst.map(|i| (self.round(), i)), Slot::Here(param, 0)), h, None);
        }
    }

    pub fn trace_within(&mut self, call: Span, id: InstId) {
        let i = &self.insts[id];
        let library = i.def.as_ref().is_some_and(|d| self.sm.file(self.sm.origin(d.span).file).internal);
        let what = (i.name.clone(), i.self_ty.clone());
        if let (true, Some(t)) = (library, &mut self.trace) {
            t.within.insert(call, what);
        }
    }

    fn round(&self) -> u32 {
        self.trace.as_ref().map_or(0, |t| t.round)
    }

    /// Before inference starts over: its type variables are about to mean something else.
    pub fn trace_reset(&mut self) {
        let Some(mut t) = self.trace.take() else { return };
        t.round += 1;
        for (ty, src) in t.seen.values_mut() {
            self.freeze(ty);
            self.freeze_src(src);
        }
        for f in t.stores.values_mut().flatten() {
            self.freeze(&mut f.ty);
            self.freeze_src(&mut f.src);
        }
        t.suspects.clear();
        t.within.clear();
        self.trace = Some(t);
    }

    fn freeze(&self, t: &mut Ty) {
        if self.has_vars(t) {
            *t = self.resolve(t);
            // Never found out: no type of the next round may take its place
            if self.has_vars(t) {
                *t = Ty::Void;
            }
        }
    }

    fn freeze_src(&self, s: &mut Src) {
        match s {
            Src::Any(v) => v.iter_mut().for_each(|(_, t, s)| {
                self.freeze(t);
                self.freeze_src(s);
            }),
            Src::Extern(Some(b)) => {
                self.freeze(&mut b.1);
                self.freeze_src(&mut b.2);
            }
            _ => {}
        }
    }

    /// Say where the value that caused the error came from.
    pub fn explain(&self, mut d: Diag) -> Diag {
        let Some(t) = &self.trace else { return d };
        let at = d.place(&self.sm).0;
        if let Some((name, me)) = t.within.get(&at).filter(|_| at != d.span) {
            let me = me.as_ref().map(|t| self.resolve(t));
            if d.label.is_empty() {
                d.label = format!("found while running `{name}`{}", me.as_ref().map_or(String::new(), |t| format!(" on {}", self.show(t))));
            }
            if let (Some(Ty::Con(ARRAY, a) | Ty::Exact(ARRAY, a)), "sum" | "max" | "min" | "sort") = (&me, name.as_str()) {
                if let Ty::Opt(_) = a[0] {
                    d.help = Some("take the nils out first with `.compact`".into());
                } else if a[0].is(STR) && name == "sum" {
                    d.help = Some("turn the items into numbers first, for example with `.map { |x| x.to_i }`, or use `.join`".into());
                }
            }
        }
        for (value, full, part) in t.suspects.get(&d.span).into_iter().flatten() {
            if d.label.is_empty() && *value == at {
                d.label = format!("this is {}", self.show(full));
            }
            let notes = self.origins_of(t, at, *value, full, part);
            if !notes.is_empty() {
                let line = |s: Span| (s.file, self.sm.line_col(s).0);
                d.trace.retain(|(s, _)| !notes.iter().any(|n| line(n.0) == line(self.sm.origin(*s))));
                d.notes = notes;
                break;
            }
        }
        d
    }

    fn origins_of(&self, t: &Trace, at: Span, value: Span, full: &Ty, part: &Ty) -> Vec<(Span, String)> {
        let part = if let Ty::Opt(_) = self.shallow(part) { Ty::Nil } else { self.resolve(part) };
        let (ty, src) = t.seen.get(&value).cloned().unwrap_or((full.clone(), Src::Other));
        let ty = if self.has(&ty, &part) { ty } else { full.clone() };
        let mut out = vec![];
        self.walk(t, value, &ty, &src, &part, &mut out, &mut HashSet::new());
        // A step in generated code or in the library says nothing to the reader, and neither
        // does one on the line that is shown already
        let line = |s: Span| (s.file, self.sm.line_col(s).0);
        let mut shown = HashSet::from([line(at)]);
        let mut notes: Vec<(Span, String)> = vec![];
        for (s, text) in out.into_iter().rev() {
            let f = self.sm.file(s.file);
            if s != Span::default() && !f.internal && f.expanded_from.is_none() && shown.insert(line(s)) {
                notes.push((s, text));
            }
        }
        // The last step is where it began
        notes.truncate(3);
        notes.reverse();
        notes
    }

    /// Can a `t` be a `part`?
    fn has(&self, t: &Ty, part: &Ty) -> bool {
        let t = self.resolve(t);
        t == *part || match &t {
            Ty::Opt(a) => *part == Ty::Nil || self.has(a, part),
            Ty::Union(v) => v.contains(part),
            Ty::Exact(c, a) => *part == Ty::Con(*c, a.clone()),
            _ => false,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn walk(&self, t: &Trace, span: Span, ty: &Ty, src: &Src, part: &Ty, out: &mut Vec<(Span, String)>, been: &mut HashSet<Place>) {
        match src {
            Src::Place(p) => {
                if !been.insert(p.clone()) {
                    return;
                }
                let facts = t.stores.get(p).map_or(&[][..], |v| v);
                if let Some(f) = self.pick(facts, part) {
                    let what = self.a(&f.ty);
                    out.push((f.span, match &f.passed {
                        Some(n) => format!("`{n}` is {what} in this call"),
                        None => format!("`{}` is set to {what} here", self.place_name(p, f.span)),
                    }));
                    self.walk(t, f.span, &f.ty, &f.src, part, out, been);
                } else if let (Ty::Nil, Some(f)) = (part, facts.iter().find(|f| f.passed.is_none())) {
                    // `attr_accessor` sets it with what it is given
                    let given = match &f.src {
                        Src::Place(p) if self.sm.file(f.span.file).expanded_from.is_some() => t.stores.get(p).and_then(|v| v.iter().find(|f| f.passed.is_some())),
                        _ => None,
                    };
                    out.push((given.unwrap_or(f).span, match &p.1 {
                        Slot::IVar(_, n) => format!("`@{n}` is nil until it is set here, because `initialize` does not set it"),
                        _ => format!("`{}` is only set here, so it is nil if this does not run", self.place_name(p, f.span)),
                    }));
                } else {
                    self.odd_item(t, ty, part, out, been);
                }
            }
            Src::Call(id, name, own) => {
                let place = (Some(*id), Slot::Ret);
                if !own || !been.insert(place.clone()) {
                    return self.library(t, span, name, ty, part, out, been);
                }
                if let Some(f) = self.pick(t.stores.get(&place).map_or(&[][..], |v| v), part) {
                    out.push((f.span, match &f.src {
                        Src::Gap => self.gap(f.span, &format!("`{name}` returns nil")),
                        _ => format!("`{name}` returns {} here", self.a(&f.ty)),
                    }));
                    self.walk(t, f.span, &f.ty, &f.src, part, out, been);
                }
            }
            Src::Extern(Some(b)) if *part != Ty::Nil => self.walk(t, b.0, &b.1, &b.2, part, out, been),
            Src::Extern(_) => self.library(t, span, "", ty, part, out, been),
            Src::Any(v) => {
                if let Some((s, u, src)) = v.iter().find(|(_, u, _)| self.resolve(u) == *part).or_else(|| v.iter().find(|(_, u, _)| self.has(u, part))) {
                    out.push((*s, match src {
                        Src::Gap => self.gap(*s, "this gives nil"),
                        _ => format!("this gives {}", self.a(u)),
                    }));
                    self.walk(t, *s, u, src, part, out, been);
                }
            }
            Src::Gap => {}
            Src::Other => self.odd_item(t, ty, part, out, been),
        }
    }

    fn pick<'f>(&self, facts: &'f [Fact], part: &Ty) -> Option<&'f Fact> {
        facts.iter().find(|f| self.resolve(&f.ty) == *part).or_else(|| facts.iter().find(|f| self.has(&f.ty, part)))
    }

    /// A method of the library gave this value.
    #[allow(clippy::too_many_arguments)]
    fn library(&self, t: &Trace, span: Span, name: &str, ty: &Ty, part: &Ty, out: &mut Vec<(Span, String)>, been: &mut HashSet<Place>) {
        let text = self.sm.text(span);
        // `list[i]` raises when there is no such item, so nil has to be one of the items
        let n = out.len();
        if *part != Ty::Nil || text.ends_with(']') {
            self.odd_item(t, ty, part, out, been);
            if *part != Ty::Nil || out.len() > n {
                return;
            }
        }
        // An `extern def` has no name of its own here, so read it from the call
        let head = text.split(['(', '{', ' ']).next().unwrap_or("");
        let name = if name.is_empty() { head.rsplit('.').next().unwrap_or(head) } else { name };
        let name = if text.ends_with("]?") { "[]?" } else if text.ends_with(']') { "[]" } else { name };
        let when = match name {
            "find" | "detect" | "index" | "find_index" | "rindex" | "match" => " when nothing matches",
            "first" | "last" | "max" | "min" | "max_by" | "min_by" | "pop" | "shift" | "sample" | "minmax" => " for an empty list",
            "gets" => " at the end of the input",
            "[]?" | "dig" | "delete" => " when there is no such item",
            _ => "",
        };
        out.push((span, if when.is_empty() { format!("`{name}` can return nil") } else { format!("`{name}` returns nil{when}") }));
    }

    /// The value came out of a list or hash: find what put the odd one in.
    fn odd_item(&self, t: &Trace, ty: &Ty, part: &Ty, out: &mut Vec<(Span, String)>, been: &mut HashSet<Place>) {
        let ty = self.resolve(ty);
        let core = |t: &Ty| if let Ty::Opt(a) = t { (**a).clone() } else { t.clone() };
        if !matches!(core(&ty), Ty::Union(_)) && !matches!(ty, Ty::Opt(_)) {
            return;
        }
        let kind = |s: Span| if self.sm.text(s).starts_with('{') { "hash" } else { "list" };
        let mut hits = vec![];
        for (at, _) in self.pins.iter().filter(|(_, u)| { let u = self.resolve(u); u == ty || core(&u) == core(&ty) }) {
            let label = format!("this is {}", self.show(part));
            hits.extend(self.pin_why.get(&at.1).into_iter().flatten().filter(|d| d.label == label).map(|d| (d.span, kind(at.1))));
        }
        for (_, hash, items) in &t.lists {
            let types: Vec<(Span, &Ty)> = items.iter().filter_map(|s| Some((*s, &t.seen.get(s)?.0))).collect();
            let fits = types.iter().all(|(_, u)| self.resolve(u).members().iter().all(|m| self.has(&ty, m)));
            let odd = types.iter().find(|(_, u)| self.resolve(u) == *part);
            let mixed = types.iter().any(|(_, u)| self.resolve(u) != *part);
            if let (true, true, Some((s, _))) = (fits, mixed, odd) {
                hits.push((*s, if *hash { "hash" } else { "list" }));
            }
        }
        hits.sort_by_key(|h| (h.0.file, h.0.lo));
        // The same item can be known from its literal and from what it did to the type
        hits.reverse();
        hits.dedup_by_key(|h| h.0);
        // With several candidates, naming one would be a guess
        let user: Vec<_> = hits.into_iter().filter(|h| !self.sm.file(h.0.file).internal).collect();
        if let [(s, kind)] = user[..] {
            out.push((s, format!("the {kind} gets {} here", self.a(part))));
            if let Some((ty, src)) = t.seen.get(&s) {
                if let Src::Place(_) = src {
                    self.walk(t, s, ty, src, part, out, been);
                }
            }
        }
    }

    fn gap(&self, s: Span, what: &str) -> String {
        if self.sm.text(s).starts_with("case") {
            format!("{what} when no `when` matches, because there is no `else`")
        } else {
            format!("{what} when the condition does not hold, because there is no `else`")
        }
    }

    fn place_name(&self, p: &Place, at: Span) -> String {
        match &p.1 {
            Slot::IVar(_, n) => format!("@{n}"),
            Slot::Global(g) => {
                let n = &self.globals[*g].name;
                n.rsplit("::").next().unwrap_or(n).to_string()
            }
            Slot::Here(s, _) => self.sm.text(*s).to_string(),
            Slot::Ret => self.sm.text(at).to_string(),
        }
    }

    /// `an Int`, `a String`, `nil`
    fn a(&self, t: &Ty) -> String {
        let t = self.resolve(t);
        let name = self.show(&t);
        match &t {
            Ty::Nil => "nil".into(),
            Ty::Opt(a) => {
                let _ = a;
                format!("{}, which can be nil", self.with_article(&name))
            },
            _ => self.with_article(&name),
        }
    }

    fn with_article(&self, n: &str) -> String {
        format!("{} {n}", if n.starts_with(['A', 'E', 'I', 'O']) { "an" } else { "a" })
    }
}
