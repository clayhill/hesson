//! Type variables, unification, joins and coercions.
use crate::hir::*;
use crate::program::{Checker, Stop, R};
use hesson_syntax::{Diag, Span};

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

impl Checker {
    pub fn fresh(&mut self) -> Ty {
        self.subst.push(None);
        Ty::Var(self.subst.len() as u32 - 1)
    }

    /// Follow type variables at the top level only.
    pub fn shallow(&self, t: &Ty) -> Ty {
        let mut t = t.clone();
        while let Ty::Var(v) = t {
            match self.subst.get(v as usize) {
                Some(Some(u)) => t = u.clone(),
                _ => break,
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
            Ty::Con(c, a) | Ty::Exact(c, a) => {
                let n = self.classes[c].name.clone();
                if a.is_empty() { n } else { format!("{n}({})", all(&a)) }
            }
            Ty::Opt(a) => match self.shallow(&a) {
                Ty::Proc(..) => format!("({})?", self.show(&a)),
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
            Ty::Con(_, a) | Ty::Exact(_, a) | Ty::Tuple(a) => a.iter().any(|t| self.occurs(v, t)),
            Ty::Opt(a) | Ty::Meta(a) => self.occurs(v, &a),
            Ty::Proc(a, r) => a.iter().any(|t| self.occurs(v, t)) || self.occurs(v, &r),
            _ => false,
        }
    }

    pub fn has_vars(&self, t: &Ty) -> bool {
        match self.shallow(t) {
            Ty::Var(_) => true,
            Ty::Con(_, a) | Ty::Exact(_, a) | Ty::Tuple(a) => a.iter().any(|t| self.has_vars(t)),
            Ty::Opt(a) | Ty::Meta(a) => self.has_vars(&a),
            Ty::Proc(a, r) => a.iter().any(|t| self.has_vars(t)) || self.has_vars(&r),
            _ => false,
        }
    }

    pub fn unify(&mut self, a: &Ty, b: &Ty) -> bool {
        let (a, b) = (self.shallow(a), self.shallow(b));
        let all = |s: &mut Self, x: &[Ty], y: &[Ty]| x.len() == y.len() && x.iter().zip(y).all(|(x, y)| s.unify(x, y));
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
                self.subst[*v as usize] = Some(t);
                true
            }
            (Ty::Con(c, x) | Ty::Exact(c, x), Ty::Con(d, y) | Ty::Exact(d, y)) => c == d && all(self, x, y),
            (Ty::Opt(x), Ty::Opt(y)) | (Ty::Meta(x), Ty::Meta(y)) => self.unify(x, y),
            (Ty::Tuple(x), Ty::Tuple(y)) => all(self, x, y),
            (Ty::Proc(x, r), Ty::Proc(y, s)) => all(self, x, y) && self.unify(r, s),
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

    /// The least type both fit in.
    pub fn join(&mut self, a: &Ty, b: &Ty) -> Option<Ty> {
        let (a, b) = (self.shallow(a), self.shallow(b));
        Some(match (&a, &b) {
            (Ty::Never, _) => b,
            (_, Ty::Never) => a,
            (Ty::Nil, Ty::Nil) => a,
            (Ty::Nil, t) | (t, Ty::Nil) => Ty::opt(t.clone()),
            (Ty::Opt(x), Ty::Opt(y)) => Ty::opt(self.join(x, y)?),
            (Ty::Opt(x), y) | (y, Ty::Opt(x)) => Ty::opt(self.join(x, y)?),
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
                Ty::Tuple(x.iter().zip(y).map(|(x, y)| self.join(x, y)).collect::<Option<_>>()?)
            }
            _ => return self.unify(&a, &b).then(|| self.shallow(&a)),
        })
    }

    pub fn mismatch(&self, found: &Ty, want: &Ty, span: Span) -> Stop {
        let (f, w) = (self.show(found), self.show(want));
        let mut d = Diag::new(span, format!("expected {w}, found {f}")).label(format!("this is {f}"));
        let (f, w) = (self.shallow(found), self.shallow(want));
        if matches!(f, Ty::Opt(_)) && !matches!(w, Ty::Opt(_)) {
            d = d.help("this can be nil: check it with `if`, give a fallback with `||`, or insist with `.not_nil!`");
        } else if f.is(INT) && w.is(FLOAT) {
            d = d.help("convert it with `.to_f`");
        } else if f.is(FLOAT) && w.is(INT) {
            d = d.help("convert it with `.to_i`, `.round`, `.floor` or `.ceil`");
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
                let (Ty::Con(c, x), Ty::Con(d, _)) = (self.shallow(a), self.shallow(b)) else { return Err(h) };
                if !self.ancestors(c).contains(&d) {
                    return Err(h);
                }
                let args = self.ancestor_args(c, &x, d).unwrap_or_default();
                return if self.unify(&Ty::Con(d, args), b) { Ok(wrap(h, dst, HKind::Upcast)) } else { Err(h) };
            }
            (Ty::Var(_), Ty::Opt(_)) => {}
            (_, Ty::Opt(b)) => return self.try_coerce(h, b).map(|h| wrap(h, dst.clone(), HKind::Some)),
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
            _ => {}
        }
        if self.unify(&src, &dst) { Ok(h) } else { Err(h) }
    }

    pub fn coerce(&mut self, h: HExpr, target: &Ty) -> R<HExpr> {
        let (ty, span) = (h.ty.clone(), h.span);
        self.try_coerce(h, target).map_err(|_| self.mismatch(&ty, target, span))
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
            (Ty::Nil, Ty::Opt(_)) => !strict,
            (_, Ty::Opt(b)) => !strict && self.fits(&s, b, false, lit),
            (Ty::Tuple(a), Ty::Tuple(b)) => a.len() == b.len() && a.iter().zip(b).all(|(x, y)| self.fits(x, y, strict, false)),
            (Ty::Proc(a, r), Ty::Proc(b, q)) => a.len() == b.len() && a.iter().zip(b).all(|(x, y)| self.fits(x, y, true, false)) && self.fits(r, q, true, false),
            (Ty::Nil, Ty::Nil) | (Ty::Void, Ty::Void) => true,
            (Ty::Meta(a), Ty::Meta(b)) => self.fits(a, b, true, false),
            _ => false,
        }
    }
}
