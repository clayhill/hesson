//! Type variables, unification, joins and coercions.
use crate::hir::*;
use crate::program::{Checker, Origin, Stop, LIST, R};
use hesson_syntax::{Diag, Span};
use std::collections::HashSet;

/// A place whose type is found from the values stored in it. If two values only
/// fit a wider type, that type is recorded here and inference starts over.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub enum Slot {
    /// Locals, `break` values and yielded values of the current body
    Here(Span, u8),
    Ret,
    IVar(String, String),
    Global(usize),
}

/// What to put back after trying something.
#[derive(Default)]
pub struct Undo {
    vars: Vec<(u32, Option<Ty>)>,
    links: Vec<(u32, u32)>,
}

impl Checker {
    pub fn fresh(&mut self) -> Ty {
        self.subst.push(None);
        Ty::Var(self.subst.len() as u32 - 1)
    }

    fn set(&mut self, v: u32, t: Option<Ty>) {
        let old = std::mem::replace(&mut self.subst[v as usize], t);
        if let Some(u) = &mut self.undo {
            u.vars.push((v, old));
        }
    }

    /// Run `f` and take back what it found out about type variables.
    pub fn try_out<T>(&mut self, f: impl FnOnce(&mut Self) -> T) -> T {
        let (outer, size, progress) = (self.undo.replace(Undo::default()), self.subst.len(), self.progress);
        let r = f(self);
        let mine = std::mem::replace(&mut self.undo, outer).unwrap();
        for (v, t) in mine.vars.into_iter().rev() {
            self.subst[v as usize] = t;
        }
        for (a, b) in mine.links {
            self.links.get_mut(&a).unwrap().remove(&b);
        }
        self.subst.truncate(size);
        self.progress = progress;
        r
    }

    /// Follow type variables at the top level only.
    pub fn shallow(&self, t: &Ty) -> Ty {
        match self.follow_var(t) {
            // A block that never gets another `self` is an ordinary proc
            Ty::Proc(a, r) if self.own_self(&a).is_some_and(|s| self.follow_var(&s) == Ty::Nil) => Ty::Proc(a[1..].to_vec(), r),
            t => t,
        }
    }

    pub fn follow_var(&self, t: &Ty) -> Ty {
        let mut t = t.clone();
        while let Ty::Var(v) = t {
            match self.subst.get(v as usize) {
                Some(Some(u)) => t = u.clone(),
                _ => break,
            }
        }
        // `T?` where T turned out to be optional itself is one level, not two
        if let Ty::Opt(a) = &t {
            if let Ty::Var(_) = **a {
                if let u @ Ty::Opt(_) = self.follow_var(a) {
                    return u;
                }
            }
        }
        t
    }

    pub fn resolve(&self, t: &Ty) -> Ty {
        let all = |v: &Vec<Ty>| v.iter().map(|t| self.resolve(t)).collect::<Vec<_>>();
        match self.shallow(t) {
            Ty::Con(c, a) => Ty::Con(c, all(&a)),
            Ty::Exact(c, a) => Ty::Exact(c, all(&a)),
            Ty::Opt(a) => Ty::opt(self.resolve(&a)),
            Ty::Union(a) => Ty::union(all(&a)),
            Ty::Tuple(a) => Ty::Tuple(all(&a)),
            Ty::Proc(a, r) => Ty::Proc(all(&a), Box::new(self.resolve(&r))),
            Ty::Meta(a) => Ty::Meta(Box::new(self.resolve(&a))),
            t => t,
        }
    }

    /// Replace leftover variables, which belong to an earlier attempt.
    pub fn freshen(&mut self, t: &Ty) -> Ty {
        let mut all = |v: &Vec<Ty>| v.iter().map(|t| self.freshen(t)).collect::<Vec<_>>();
        match t {
            Ty::Var(_) => self.fresh(),
            Ty::Con(c, a) => Ty::Con(*c, all(a)),
            Ty::Exact(c, a) => Ty::Exact(*c, all(a)),
            Ty::Opt(a) => Ty::opt(self.freshen(a)),
            Ty::Union(a) => Ty::union(all(a)),
            Ty::Tuple(a) => Ty::Tuple(all(a)),
            Ty::Proc(a, r) => {
                let a = all(a);
                Ty::Proc(a, Box::new(self.freshen(r)))
            }
            Ty::Meta(a) => Ty::Meta(Box::new(self.freshen(a))),
            t => t.clone(),
        }
    }

    pub fn show(&self, t: &Ty) -> String {
        let all = |v: &Vec<Ty>| v.iter().map(|t| self.show(t)).collect::<Vec<_>>().join(", ");
        match self.shallow(t) {
            Ty::Var(_) => "_".into(),
            Ty::Con(c, a) if self.classes[c].name == "Self__" => format!("self {}", all(&a)),
            Ty::Con(c, a) | Ty::Exact(c, a) => {
                let n = self.classes[c].name.clone();
                if a.is_empty() { n } else { format!("{n}({})", all(&a)) }
            }
            Ty::Union(a) => a.iter().map(|t| self.show(t)).collect::<Vec<_>>().join(" | "),
            Ty::Opt(a) => match self.shallow(&a) {
                Ty::Proc(..) | Ty::Union(_) => format!("({})?", self.show(&a)),
                _ => format!("{}?", self.show(&a)),
            },
            Ty::Tuple(a) => format!("{{{}}}", all(&a)),
            Ty::Proc(a, r) => if a.len() == 1 { format!("{} -> {}", all(&a), self.show(&r)) } else { format!("({}) -> {}", all(&a), self.show(&r)) },
            Ty::Nil => "Nil".into(),
            Ty::Void => "Void".into(),
            Ty::Never => "Never".into(),
            Ty::Meta(a) => format!("{}.class", self.show(&a)),
        }
    }

    fn occurs(&self, v: u32, t: &Ty) -> bool {
        match self.shallow(t) {
            Ty::Var(w) => v == w,
            Ty::Con(_, a) | Ty::Exact(_, a) | Ty::Tuple(a) | Ty::Union(a) => a.iter().any(|t| self.occurs(v, t)),
            Ty::Opt(a) | Ty::Meta(a) => self.occurs(v, &a),
            Ty::Proc(a, r) => a.iter().any(|t| self.occurs(v, t)) || self.occurs(v, &r),
            _ => false,
        }
    }

    pub fn has_vars(&self, t: &Ty) -> bool {
        match self.shallow(t) {
            Ty::Var(_) => true,
            Ty::Con(_, a) | Ty::Exact(_, a) | Ty::Tuple(a) | Ty::Union(a) => a.iter().any(|t| self.has_vars(t)),
            Ty::Opt(a) | Ty::Meta(a) => self.has_vars(&a),
            Ty::Proc(a, r) => a.iter().any(|t| self.has_vars(t)) || self.has_vars(&r),
            _ => false,
        }
    }

    pub fn unify(&mut self, a: &Ty, b: &Ty) -> bool {
        let (a, b) = (self.shallow(a), self.shallow(b));
        let all = |s: &mut Self, x: &[Ty], y: &[Ty]| x.len() == y.len() && x.iter().zip(y).all(|(x, y)| {
            let ok = s.unify(x, y);
            // The items of two names for one list
            if let (Ty::Var(v), Ty::Var(w), true) = (x, y, ok) {
                s.tie(*v, *w);
                s.tie(*w, *v);
            }
            ok
        });
        match (&a, &b) {
            (Ty::Var(x), Ty::Var(y)) if x == y => true,
            (Ty::Var(v), t) | (t, Ty::Var(v)) => {
                if self.occurs(*v, t) {
                    return false;
                }
                // A variable never stands for "exactly this class"
                let t = if let Ty::Exact(c, a) = t { Ty::Con(*c, a.clone()) } else { t.clone() };
                // Only news about variables from before this round counts. Retrying a body
                // makes new ones, and linking two unknowns says nothing yet.
                if (*v as usize) < self.round_vars && !matches!(t, Ty::Var(_)) {
                    self.progress += 1;
                }
                if let Ty::Var(w) = t {
                    self.tie(w, *v);
                }
                self.set(*v, Some(t));
                true
            }
            (Ty::Con(c, x) | Ty::Exact(c, x), Ty::Con(d, y) | Ty::Exact(d, y)) => c == d && all(self, x, y),
            (Ty::Opt(x), Ty::Opt(y)) | (Ty::Meta(x), Ty::Meta(y)) => self.unify(x, y),
            (Ty::Tuple(x), Ty::Tuple(y)) => all(self, x, y),
            (Ty::Union(x), Ty::Union(y)) => {
                x.len() == y.len() && x.iter().all(|t| match y.iter().find(|u| self.resolve(t) == self.resolve(u)) {
                    Some(_) => true,
                    None => y.iter().any(|u| self.fits(t, u, true, false) && self.unify(t, u)),
                })
            }
            (Ty::Proc(x, r), Ty::Proc(y, s)) => {
                match (self.own_self(x), self.own_self(y)) {
                    (Some(me), None) if x.len() == y.len() + 1 => self.unify(&me, &Ty::Nil) && all(self, &x[1..], y) && self.unify(r, s),
                    (None, Some(me)) if x.len() + 1 == y.len() => self.unify(&me, &Ty::Nil) && all(self, x, &y[1..]) && self.unify(r, s),
                    _ => all(self, x, y) && self.unify(r, s),
                }
            }
            (Ty::Nil, Ty::Nil) | (Ty::Never, Ty::Never) | (Ty::Void, Ty::Void) => true,
            _ => false,
        }
    }

    /// Superclasses and modules of `c`, nearest first, including `c`.
    pub fn ancestors(&self, c: ClassId) -> Vec<ClassId> {
        let mut out = vec![c];
        for (m, _) in self.classes[c].includes.iter().rev() {
            out.extend(self.ancestors(*m));
        }
        if let Some(p) = self.classes[c].parent {
            out.extend(self.ancestors(p));
        }
        let mut seen = std::collections::HashSet::new();
        out.retain(|c| *c != OBJECT && seen.insert(*c));
        out.push(OBJECT);
        out
    }

    pub fn is_poly(&self, c: ClassId) -> bool {
        c != OBJECT && (!self.classes[c].children.is_empty() || self.classes[c].module || self.classes[c].abstract_)
    }

    /// The arguments of ancestor `target` as seen from `c(args)`.
    pub fn ancestor_args(&mut self, c: ClassId, args: &[Ty], target: ClassId) -> Option<Vec<Ty>> {
        self.mro(c, args).into_iter().find(|(d, _)| *d == target).map(|(_, a)| a)
    }

    fn tie(&mut self, a: u32, b: u32) {
        if a != b && self.links.entry(a).or_default().insert(b) {
            if let Some(u) = &mut self.undo {
                u.links.push((a, b));
            }
        }
    }

    /// If an item type in `a` has to be widened, so does the one in `b`: `a` is a parameter and
    /// `b` what was passed for it.
    pub fn follow(&mut self, a: &Ty, b: &Ty) {
        let (x, y) = (self.shallow(a), self.shallow(b));
        match (&x, &y) {
            (Ty::Con(_, p) | Ty::Exact(_, p), Ty::Con(_, q) | Ty::Exact(_, q)) | (Ty::Tuple(p), Ty::Tuple(q)) => {
                for (p, q) in p.iter().zip(q) {
                    if let (Ty::Var(v), Ty::Var(w)) = (p, q) {
                        self.tie(*v, *w);
                    }
                    self.follow(p, q);
                }
            }
            (Ty::Opt(p), Ty::Opt(q)) => self.follow(p, q),
            _ => {}
        }
    }

    /// The same type with item types of its own, which are widened together with those of `t`.
    pub fn loosen(&mut self, t: &Ty) -> Ty {
        match self.shallow(t) {
            Ty::Con(c, a) => Ty::Con(c, self.loose_items(&a)),
            Ty::Exact(c, a) => Ty::Exact(c, self.loose_items(&a)),
            Ty::Tuple(a) => Ty::Tuple(self.loose_items(&a)),
            Ty::Opt(a) => Ty::opt(self.loosen(&a)),
            t => t,
        }
    }

    fn loose_items(&mut self, v: &[Ty]) -> Vec<Ty> {
        v.iter().map(|t| {
            let u = self.shallow(t);
            if let Ty::Var(_) = u {
                return u;
            }
            let u = self.loosen(&u);
            let v = self.fresh();
            if let Ty::Var(n) = v {
                self.set(n, Some(u));
                if let Ty::Var(w) = t {
                    self.tie(n, *w);
                }
            }
            v
        }).collect()
    }

    /// A type variable for the items of a literal. `now` is what is known about it already.
    pub fn item_var(&mut self, at: Origin, now: Option<&Ty>) -> Ty {
        let v = self.fresh();
        let Ty::Var(n) = v else { unreachable!() };
        self.origins.insert(n, at);
        let t = match (self.pins.get(&at).cloned(), now) {
            (Some(p), _) => {
                let p = self.freshen(&p);
                Some(self.loosen(&p))
            }
            (None, Some(t)) => {
                if let Ty::Var(w) = t {
                    self.tie(*w, n);
                }
                Some(t.clone())
            }
            _ => None,
        };
        self.set(n, t);
        v
    }

    /// Widen the literals that the item type `item` comes from. Is there anything to gain?
    fn pin(&mut self, item: &Ty, to: &Ty, list: bool) -> bool {
        let Ty::Var(v) = item else { return false };
        let (mut seen, mut todo) = (HashSet::from([*v]), vec![*v]);
        let mut changed = false;
        while let Some(v) = todo.pop() {
            if let Some(at) = self.origins.get(&v).copied().filter(|at| (at.2 == LIST) == list) {
                let mut t = self.resolve(to);
                if let Some(old) = self.pins.get(&at).cloned() {
                    t = self.join(&old, &t).unwrap_or(t);
                    t = self.resolve(&t);
                }
                if self.pins.get(&at) != Some(&t) {
                    self.pins.insert(at, t);
                    self.pinned.push(at.1);
                    changed = true;
                }
            }
            let next = if let Some(Some(Ty::Var(w))) = self.subst.get(v as usize) { Some(*w) } else { None };
            for w in self.links.get(&v).into_iter().flatten().copied().chain(next) {
                if seen.insert(w) {
                    todo.push(w);
                }
            }
        }
        changed
    }

    /// Start over with wider literals after this round. What was widened because of the narrow
    /// ones will be forgotten.
    pub fn repin(&mut self, why: Option<Stop>) {
        let new = std::mem::take(&mut self.pinned);
        if let Some(Stop::Err(d)) = why {
            for at in new {
                let all = self.pin_why.entry(at).or_default();
                if all.iter().all(|x| x.span != d.span) {
                    all.push(d.clone());
                }
            }
        }
        self.stale = true;
        self.repinned = true;
    }

    /// Go on as if `h` fits. This round only looks for more types to widen.
    pub fn pretend(&self, h: HExpr, target: &Ty) -> HExpr {
        HExpr { span: h.span, kind: HKind::Narrow(Box::new(h), false), ty: target.clone() }
    }

    /// Two lists that should be one type but hold different items. Widen the literals behind them.
    /// With `one`, only if one of them already is wide enough for both.
    pub fn even_out(&mut self, a: &Ty, b: &Ty, one: bool) -> bool {
        let (x, y) = (self.shallow(a), self.shallow(b));
        match (&x, &y) {
            (Ty::Opt(x), Ty::Opt(y)) => self.even_out(x, y, one),
            (Ty::Opt(x), y) | (y, Ty::Opt(x)) if !matches!(y, Ty::Nil) => self.even_out(x, y, one),
            (Ty::Con(c, p), Ty::Con(d, q)) if c == d && !p.is_empty() => {
                let mut any = false;
                for (p, q) in p.clone().iter().zip(q.clone().iter()) {
                    let (r, s) = (self.resolve(p), self.resolve(q));
                    if r == s || matches!((&r, &s), (Ty::Var(_), _) | (_, Ty::Var(_))) {
                        continue;
                    }
                    if matches!((&r, &s), (Ty::Con(c, a), Ty::Con(d, _)) if c == d && !a.is_empty()) {
                        any |= self.even_out(p, q, one);
                        continue;
                    }
                    let Some(j) = self.join(&r, &s).map(|j| self.resolve(&j)) else { continue };
                    if !one || j == r || j == s {
                        any |= self.pin(p, &j, false) | self.pin(q, &j, false);
                    }
                }
                any
            }
            (Ty::Tuple(ts), Ty::Con(ARRAY, q)) | (Ty::Con(ARRAY, q), Ty::Tuple(ts)) => {
                let Some(t) = self.item_type(ts) else { return false };
                let j = match self.shallow(&q[0]) {
                    Ty::Var(_) => t,
                    u => self.join(&u, &t).unwrap_or(t),
                };
                self.pin(&ts[0], &j, true) | self.pin(&q[0], &j, false)
            }
            _ => false,
        }
    }

    /// The type that all items of a tuple fit in.
    pub fn item_type(&mut self, ts: &[Ty]) -> Option<Ty> {
        let mut t = Ty::Never;
        for u in ts {
            t = self.join(&t, u)?;
        }
        Some(t)
    }

    /// A tuple turned out to be changed, so its literal has to make a list.
    pub fn as_list(&mut self, ts: &[Ty]) -> R<()> {
        let Some(t) = self.item_type(ts) else { return Ok(()) };
        if self.pin(&ts[0], &t, true) {
            self.repin(None);
            return Err(Stop::Restart);
        }
        Ok(())
    }

    /// `join` for values that share a place: lists of one origin get one item type.
    pub fn join_values(&mut self, a: &Ty, b: &Ty) -> R<Option<Ty>> {
        if self.even_out(a, b, true) {
            self.repin(None);
            return Ok(Some(a.clone()));
        }
        Ok(self.join(a, b))
    }

    /// The least type both fit in. Types with nothing in common give a union.
    pub fn join(&mut self, a: &Ty, b: &Ty) -> Option<Ty> {
        let (a, b) = (self.value_ty(a), self.value_ty(b));
        if let Some(t) = self.join_same(&a, &b) {
            return Some(t);
        }
        match (&a, &b) {
            (Ty::Void | Ty::Meta(_), _) | (_, Ty::Void | Ty::Meta(_)) => return None,
            (Ty::Opt(x), y) | (y, Ty::Opt(x)) => {
                let y = if let Ty::Opt(y) = y { y } else { y };
                return self.join(x, y).map(Ty::opt);
            }
            _ => {}
        }
        let mut out = a.members();
        for t in b.members() {
            // A Dog joins an Animal that is already there
            let at = (0..out.len()).find_map(|i| {
                let (x, y) = (self.value_ty(&out[i]), self.value_ty(&t));
                let same = match (&x, &y) {
                    (Ty::Con(c, _), Ty::Con(d, _)) if c == d => self.fits(&x, &y, true, false),
                    (Ty::Con(..), Ty::Con(..)) => true,
                    (Ty::Tuple(_), Ty::Tuple(_)) | (Ty::Proc(..), Ty::Proc(..)) => self.fits(&x, &y, true, false),
                    _ => false,
                };
                if same { self.join_same(&x, &y).map(|j| (i, j)) } else { None }
            });
            match at {
                Some((i, j)) => out[i] = j,
                None => out.push(t),
            }
        }
        Some(Ty::union(out))
    }

    /// The least type both fit in, without making a union of the two.
    pub fn join_same(&mut self, a: &Ty, b: &Ty) -> Option<Ty> {
        let (a, b) = (self.shallow(a), self.shallow(b));
        Some(match (&a, &b) {
            (Ty::Never, _) => b,
            (_, Ty::Never) => a,
            (Ty::Nil, Ty::Nil) => a,
            (Ty::Nil, t) | (t, Ty::Nil) => Ty::opt(t.clone()),
            (Ty::Opt(x), Ty::Opt(y)) => Ty::opt(self.join_same(x, y)?),
            (Ty::Opt(x), y) | (y, Ty::Opt(x)) => Ty::opt(self.join_same(x, y)?),
            (Ty::Con(c, x) | Ty::Exact(c, x), Ty::Con(d, y) | Ty::Exact(d, y)) if c != d => {
                let bs = self.ancestors(*d);
                // An Int and a String are both Comparable, but mixing them is a mistake
                let shared = |m: &ClassId| {
                    let k = &self.classes[*m];
                    *m != OBJECT && bs.contains(m) && (!k.module || !self.sm.file(k.span.file).internal)
                };
                let m = self.ancestors(*c).into_iter().find(shared)?;
                let (p, q) = (self.ancestor_args(*c, x, m)?, self.ancestor_args(*d, y, m)?);
                let (p, q) = (Ty::Con(m, p), Ty::Con(m, q));
                return self.unify(&p, &q).then_some(p);
            }
            (Ty::Tuple(x), Ty::Tuple(y)) if x.len() == y.len() => {
                let mut items = vec![];
                for (x, y) in x.iter().zip(y) {
                    let j = self.join(x, y)?;
                    // Remember the literals behind it: changing one tuple makes all of them lists
                    let v = self.fresh();
                    if let Ty::Var(n) = v {
                        self.set(n, Some(j));
                        for t in [x, y] {
                            if let Ty::Var(w) = t {
                                self.tie(n, *w);
                            }
                        }
                    }
                    items.push(v);
                }
                Ty::Tuple(items)
            }
            // Do not bind anything if it cannot work
            _ if !self.fits(&a, &b, true, false) => return None,
            _ => return self.unify(&a, &b).then(|| self.shallow(&a)),
        })
    }

    pub fn mismatch(&mut self, found: &Ty, want: &Ty, span: Span) -> Stop {
        let (f, w) = (self.show(found), self.show(want));
        self.suspect(span, span, found, found);
        let mut d = Diag::new(span, format!("expected {w}, found {f}")).label(format!("this is {f}"));
        let (f, w) = (self.shallow(found), self.shallow(want));
        if matches!(f, Ty::Opt(_)) && !matches!(w, Ty::Opt(_)) {
            d = d.help("this can be nil: check it with `if`, give a fallback with `||`, or insist with `.not_nil!`");
        } else if f.is(INT) && w.is(FLOAT) {
            d = d.help("convert it with `.to_f`");
        } else if f.is(FLOAT) && w.is(INT) {
            d = d.help("convert it with `.to_i`, `.round`, `.floor` or `.ceil`");
        } else if f.is(STR) && (w.is(INT) || w.is(FLOAT)) {
            d = d.help(if w.is(INT) { "convert it with `.to_i`" } else { "convert it with `.to_f`" });
        } else if w.is(STR) && matches!(f, Ty::Con(..)) {
            d = d.help("convert it with `.to_s` or string interpolation");
        }
        if f == Ty::Void {
            d = d.help("the blocks passed here return different types, so their result cannot be used; end them with the same type or with `nil`");
        }
        Stop::Err(d)
    }

    /// Convert `h` to `target`, or fail without a side effect worth keeping.
    #[allow(clippy::result_large_err)]
    pub fn try_coerce(&mut self, mut h: HExpr, target: &Ty) -> Result<HExpr, HExpr> {
        let (src, dst) = (self.shallow(&h.ty), self.shallow(target));
        let wrap = |h: HExpr, ty: Ty, f: fn(Box<HExpr>) -> HKind| HExpr { span: h.span, kind: f(Box::new(h)), ty };
        match (&src, &dst) {
            (Ty::Never, _) => return Ok(h),
            (Ty::Exact(c, a), Ty::Con(d, b)) if c == d => {
                return if self.unify(&Ty::Con(*c, a.clone()), &Ty::Con(*d, b.clone())) { Ok(wrap(h, dst, HKind::Upcast)) } else { Err(h) };
            }
            (Ty::Nil, Ty::Opt(_)) => {
                if !matches!(h.kind, HKind::Nil) {
                    let nil = HExpr { kind: HKind::Nil, ty: dst.clone(), span: h.span };
                    return Ok(HExpr { span: h.span, kind: HKind::Block(vec![h, nil]), ty: dst });
                }
                h.ty = dst;
                return Ok(h);
            }
            (Ty::Opt(a), Ty::Opt(b)) => {
                if self.unify(a, b) {
                    return Ok(h);
                }
                let (x, y) = (self.shallow(a), self.shallow(b));
                if matches!((&x, &y), (Ty::Union(_), _) | (_, Ty::Union(_)) | (Ty::Tuple(_), Ty::Tuple(_))) {
                    return if self.fits(&x, &y, false, false) { Ok(wrap(h, dst, HKind::Upcast)) } else { Err(h) };
                }
                let (Ty::Con(c, x), Ty::Con(d, _)) = (x, y) else { return Err(h) };
                if !self.ancestors(c).contains(&d) {
                    return Err(h);
                }
                let args = self.ancestor_args(c, &x, d).unwrap_or_default();
                return if self.unify(&Ty::Con(d, args), b) { Ok(wrap(h, dst, HKind::Upcast)) } else { Err(h) };
            }
            (Ty::Var(_), Ty::Opt(_)) => {}
            (_, Ty::Opt(b)) => return self.try_coerce(h, b).map(|h| wrap(h, dst.clone(), HKind::Some)),
            (Ty::Var(_), Ty::Union(_)) => {}
            (Ty::Union(_), Ty::Con(..) | Ty::Tuple(_)) => {
                return if self.fits(&src, &dst, false, false) { Ok(wrap(h, dst, HKind::Upcast)) } else { Err(h) };
            }
            (Ty::Union(x), Ty::Union(y)) => {
                if x.iter().map(|t| self.resolve(t)).eq(y.iter().map(|t| self.resolve(t))) || self.unify(&src, &dst) {
                    return Ok(h);
                }
                return if self.fits(&src, &dst, false, false) { Ok(wrap(h, dst, HKind::Upcast)) } else { Err(h) };
            }
            (_, Ty::Union(ts)) => {
                let s = self.resolve(&src);
                let at = ts.iter().position(|t| self.resolve(t) == s)
                    .or_else(|| ts.iter().position(|t| self.fits(&s, t, true, false)))
                    .or_else(|| ts.iter().position(|t| self.fits(&s, t, false, false)));
                let Some(i) = at else { return Err(h) };
                let h = self.try_coerce(h, &ts[i])?;
                return Ok(wrap(h, dst.clone(), HKind::Upcast));
            }
            (Ty::Con(c, a) | Ty::Exact(c, a), Ty::Con(d, b)) if c != d => {
                if *c == INT && *d == FLOAT {
                    if let HKind::Int(i) = h.kind {
                        return Ok(HExpr { kind: HKind::Float(i as f64), ty: dst, span: h.span });
                    }
                    return Err(h);
                }
                return match self.ancestor_args(*c, a, *d) {
                    Some(x) if *d != OBJECT && self.unify(&Ty::Con(*d, x.clone()), &Ty::Con(*d, b.clone())) => Ok(wrap(h, dst, HKind::Upcast)),
                    _ => Err(h),
                };
            }
            // Literals can be converted item by item
            (Ty::Con(ARRAY, a), Ty::Con(ARRAY, b)) if matches!(h.kind, HKind::Array(_)) => {
                if self.unify(&a[0], &b[0]) {
                    return Ok(h);
                }
                let HKind::Array(items) = std::mem::replace(&mut h.kind, HKind::Nil) else { unreachable!() };
                let mut out = vec![];
                for i in items {
                    out.push(self.try_coerce(i, &b[0])?);
                }
                h.kind = HKind::Array(out);
                h.ty = dst;
                return Ok(h);
            }
            (Ty::Tuple(a), Ty::Tuple(b)) if a.len() == b.len() && matches!(h.kind, HKind::Tuple(_)) => {
                if let HKind::Tuple(items) = std::mem::replace(&mut h.kind, HKind::Nil) {
                    let mut out = vec![];
                    for (i, t) in items.into_iter().zip(b) {
                        out.push(self.try_coerce(i, t)?);
                    }
                    h.kind = HKind::Tuple(out);
                    h.ty = dst;
                    return Ok(h);
                }
            }
            // Tuples cannot change, so a converted copy will do
            (Ty::Tuple(a), Ty::Tuple(b)) if a.len() == b.len() && self.resolve(&src) != self.resolve(&dst) && !self.fits(&src, &dst, true, false) => {
                return if self.fits(&src, &dst, false, false) { Ok(wrap(h, dst, HKind::Upcast)) } else { Err(h) };
            }
            _ => {}
        }
        if self.unify(&src, &dst) { Ok(h) } else { Err(h) }
    }

    pub fn coerce(&mut self, h: HExpr, target: &Ty) -> R<HExpr> {
        let (ty, span) = (h.ty.clone(), h.span);
        let h = match self.try_coerce(h, target) {
            Ok(h) => return Ok(h),
            Err(h) => h,
        };
        let e = self.mismatch(&ty, target, span);
        if self.looking {
            return Err(e);
        }
        // `list << "x"` where `list` started as `[1, 2]`: give that literal a wider item type
        let j = self.join(target, &ty);
        if j.is_some_and(|j| self.pin(target, &j, false)) || self.even_out(&ty, target, false) {
            self.repin(Some(e));
            return Ok(self.pretend(h, target));
        }
        Err(e)
    }

    /// Would `coerce` succeed? Never binds variables. With `strict`, only the same type counts.
    pub fn fits(&mut self, src: &Ty, dst: &Ty, strict: bool, lit: bool) -> bool {
        let (s, d) = (self.shallow(src), self.shallow(dst));
        match (&s, &d) {
            (Ty::Var(_), _) | (_, Ty::Var(_)) | (Ty::Never, _) => true,
            (Ty::Con(c, a) | Ty::Exact(c, a), Ty::Con(e, b) | Ty::Exact(e, b)) => {
                if c == e {
                    return a.iter().zip(b).all(|(x, y)| self.fits(x, y, true, false));
                }
                !strict && (*e != OBJECT && self.ancestors(*c).contains(e) || (lit && *c == INT && *e == FLOAT))
            }
            (Ty::Opt(a), Ty::Opt(b)) => self.fits(a, b, strict, false),
            (Ty::Union(a), Ty::Union(b)) if strict => a.len() == b.len() && a.iter().all(|x| b.iter().any(|y| self.fits(x, y, true, false))),
            (Ty::Union(a), Ty::Opt(b)) if !strict => a.iter().all(|x| self.fits(x, b, false, false)),
            (Ty::Union(a), _) if !strict => a.iter().all(|x| self.fits(x, &d, false, false)),
            (_, Ty::Union(b)) if !strict => b.iter().any(|y| self.fits(&s, y, false, false)),
            (Ty::Nil, Ty::Opt(_)) => !strict,
            (_, Ty::Opt(b)) => !strict && self.fits(&s, b, false, lit),
            (Ty::Tuple(a), Ty::Tuple(b)) => a.len() == b.len() && a.iter().zip(b).all(|(x, y)| self.fits(x, y, strict, false)),
            // `[1, "a"]` is an Array too
            (Ty::Tuple(a), Ty::Con(ARRAY, b)) => a.iter().all(|x| self.fits(x, &b[0], strict, false)),
            (Ty::Proc(a, r), Ty::Proc(b, q)) if self.own_self(a).is_some() != self.own_self(b).is_some() => {
                // Fine as long as nothing has said what `self` is
                let open = |s: &Self, a: &[Ty]| s.own_self(a).is_none_or(|t| matches!(s.shallow(&t), Ty::Var(_)));
                let rest = |s: &Self, a: &[Ty]| a[s.own_self(a).is_some() as usize..].to_vec();
                let (x, y) = (Ty::Proc(rest(self, a), r.clone()), Ty::Proc(rest(self, b), q.clone()));
                open(self, a) && open(self, b) && self.fits(&x, &y, strict, lit)
            }
            (Ty::Proc(a, r), Ty::Proc(b, q)) => a.len() == b.len() && a.iter().zip(b).all(|(x, y)| self.fits(x, y, true, false)) && self.fits(r, q, true, false),
            (Ty::Nil, Ty::Nil) | (Ty::Void, Ty::Void) => true,
            (Ty::Meta(a), Ty::Meta(b)) => self.fits(a, b, true, false),
            _ => false,
        }
    }
}
