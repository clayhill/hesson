//! Which objects can be part of a circle of references? Only those have to be searched for
//! garbage: reference counts free everything else.
//!
//! Types form a graph: an object leads to the types of its instance variables, a list to that
//! of its items, and a stored block to the variables it uses. A circle of objects needs a
//! circle of types. It also needs a reference that was made later than the object it is in,
//! because a new object can only refer to older ones. So a tree whose nodes get their children
//! in `initialize`, and never change, needs no search either.
use crate::hir::*;
use hesson_syntax::Diag;
use std::collections::{HashMap, HashSet};

/// `Weak__(T)` in the prelude: a reference to a `T` that does not keep it alive
pub const WEAK: &str = "Weak__";

/// Something that holds references
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
enum Holder {
    Type(Ty),
    /// A variable that a stored block shares with the code around it
    Variable(Ty),
}

pub struct Cycles {
    /// The circle of types that a holder is in, if it can be a circle of objects too
    ring: HashMap<Holder, usize>,
}

struct Facts {
    /// What the blocks of each type use
    uses: HashMap<Ty, Vec<Holder>>,
    /// Instance variables that are set after `initialize`
    late: HashSet<String>,
    /// Classes that give `self` away in `initialize`
    early: HashSet<ClassId>,
}

impl Cycles {
    pub fn of(p: &Program) -> Cycles {
        let facts = p.facts();
        let mut s = Search { p, facts: &facts, index: HashMap::new(), low: vec![], all: vec![], stack: vec![], on: vec![], to: vec![], ring: HashMap::new() };
        for (c, a, _) in &p.objects {
            s.visit(Holder::Type(Ty::Exact(*c, a.clone())));
        }
        let blocks: Vec<Ty> = facts.uses.keys().cloned().collect();
        blocks.into_iter().for_each(|t| {
            s.visit(Holder::Type(t));
        });
        Cycles { ring: s.ring }
    }

    fn ring(&self, h: &Holder) -> Option<usize> {
        self.ring.get(h).copied()
    }
    pub fn object(&self, c: ClassId, args: &[Ty]) -> Option<usize> {
        self.ring(&Holder::Type(Ty::Exact(c, args.to_vec())))
    }
    pub fn block(&self, p: &Program, t: &Ty) -> Option<usize> {
        self.ring(&Holder::Type(p.plain(t)))
    }
    /// Can a value of this type lead to others in the ring?
    pub fn leads(&self, p: &Program, t: &Ty, ring: usize) -> bool {
        let mut all = vec![];
        p.holders(t, &mut all);
        all.iter().any(|h| self.ring(h) == Some(ring))
    }
    /// The same for a variable that is shared with a block
    pub fn shared(&self, p: &Program, t: &Ty, ring: usize) -> bool {
        self.ring(&Holder::Variable(p.plain(t))) == Some(ring)
    }
}

impl Program {
    /// Types that look different and are the same to a block
    fn plain(&self, t: &Ty) -> Ty {
        let all = |v: &[Ty]| v.iter().map(|t| self.plain(t)).collect::<Vec<_>>();
        match t {
            Ty::Var(_) | Ty::Nil | Ty::Void | Ty::Never | Ty::Meta(_) => Ty::Nil,
            Ty::Con(c, a) if self.classes[*c].name == "Self__" => self.plain(&a[0]),
            Ty::Con(c, a) if *c >= EXCEPTION && !self.is_poly(*c) => Ty::Exact(*c, a.clone()),
            Ty::Con(c, a) => Ty::Con(*c, all(a)),
            Ty::Exact(..) => t.clone(),
            Ty::Opt(t) => Ty::Opt(Box::new(self.plain(t))),
            Ty::Union(v) => Ty::Union(all(v)),
            Ty::Tuple(v) => Ty::Tuple(all(v)),
            Ty::Proc(a, r) => {
                let none = |t: &Ty| matches!(t, Ty::Con(c, a) if a.first() == Some(&Ty::Nil) && self.classes[*c].name == "Self__");
                let a = if a.first().is_some_and(none) { &a[1..] } else { a };
                Ty::Proc(all(a), Box::new(self.plain(r)))
            }
        }
    }

    /// The holders that a value of this type is, or has inside it.
    fn holders(&self, t: &Ty, out: &mut Vec<Holder>) {
        match t {
            Ty::Opt(t) => self.holders(t, out),
            Ty::Union(v) | Ty::Tuple(v) => v.iter().for_each(|t| self.holders(t, out)),
            Ty::Proc(..) => out.push(Holder::Type(self.plain(t))),
            Ty::Con(c, a) => match *c {
                ARRAY | HASH => out.push(Holder::Type(self.plain(t))),
                c if c < EXCEPTION => {}
                c if self.classes[c].name == "Self__" => self.holders(&a[0], out),
                c if self.classes[c].extern_.is_some() || self.classes[c].name == WEAK => {}
                c => for d in self.concrete(c) {
                    let a = if self.classes[d].params.len() == a.len() { a.clone() } else { vec![] };
                    if self.classes[d].extern_.is_none() {
                        out.push(Holder::Type(Ty::Exact(d, a)));
                    }
                },
            },
            Ty::Exact(..) => out.push(Holder::Type(t.clone())),
            _ => {}
        }
    }

    /// Only something that can go away can have a weak reference.
    pub(crate) fn check_weak(&self) -> Result<(), Diag> {
        let weak = |t: &Ty| matches!(t, Ty::Con(c, _) | Ty::Exact(c, _) if self.classes[*c].name == "WeakRef");
        if !self.objects.iter().any(|o| weak(&Ty::Exact(o.0, vec![]))) {
            return Ok(());
        }
        let bodies = self.insts.iter().filter_map(|i| i.body.as_ref()).chain(self.globals.iter().filter_map(|g| g.body.as_ref()));
        for b in bodies {
            let mut r = Ok(());
            b.expr.walk(&mut |e| if let (HKind::New(..), Ty::Con(_, a) | Ty::Exact(_, a), true, true) = (&e.kind, &e.ty, r.is_ok(), weak(&e.ty)) {
                if let Some(why) = self.stays(&a[0]) {
                    r = Err(Diag::new(e.span, format!("a WeakRef cannot hold {why}")).help("it is for objects, lists, hashes and stored blocks"));
                }
            });
            r?;
        }
        Ok(())
    }
    fn stays(&self, t: &Ty) -> Option<String> {
        match t {
            Ty::Opt(_) | Ty::Nil => Some("nil".into()),
            Ty::Tuple(_) => Some("a tuple".into()),
            Ty::Union(v) => v.iter().find_map(|t| self.stays(t)),
            Ty::Con(c, _) if *c >= EXCEPTION => self.concrete(*c).iter().map(|c| &self.classes[*c]).find(|c| c.extern_.is_some()).map(|c| format!("a {}, which comes from Rust", c.name)),
            _ => None,
        }
    }

    fn facts(&self) -> Facts {
        let mut f = Facts { uses: HashMap::new(), late: HashSet::new(), early: HashSet::new() };
        for i in &self.insts {
            let Some(b) = &i.body else { continue };
            let me = i.self_ty.as_ref().filter(|t| !i.on_self && !matches!(t, Ty::Meta(_)));
            let making = i.name == "initialize" && !i.on_self;
            let (mut given, mut passed) = (0, 0);
            self.look(b, me, &mut f.uses, &mut |e| match &e.kind {
                HKind::SetIVar(n, _) if !making => {
                    f.late.insert(n.clone());
                }
                HKind::SelfRef => given += 1,
                HKind::Lambda { uses_self: true, .. } => given += 1,
                // `super`
                HKind::Call(id, Some(me), ..) if matches!(me.kind, HKind::SelfRef) && self.insts[*id].name == "initialize" => passed += 1,
                _ => {}
            });
            if let (true, true, Some(Ty::Con(c, _) | Ty::Exact(c, _))) = (making, given > passed, me) {
                f.early.extend(self.concrete(*c).into_iter().chain([*c]));
            }
        }
        for b in self.globals.iter().filter_map(|g| g.body.as_ref()) {
            self.look(b, None, &mut f.uses, &mut |e| if let HKind::SetIVar(n, _) = &e.kind {
                f.late.insert(n.clone());
            });
        }
        f
    }

    fn look(&self, b: &Body, me: Option<&Ty>, uses: &mut HashMap<Ty, Vec<Holder>>, f: &mut dyn FnMut(&HExpr)) {
        // A block can have a `self` of its own. Which one a block inside it uses is not worth
        // finding out: to take all of them only means to search a bit more
        let mut selves: Vec<Holder> = vec![];
        me.into_iter().for_each(|t| self.holders(t, &mut selves));
        b.locals.iter().filter(|l| matches!(&l.ty, Ty::Con(c, _) if self.classes[*c].name == "Self__")).for_each(|l| self.holders(&l.ty, &mut selves));
        b.expr.walk(&mut |e| {
            if let HKind::Lambda { block, captures, uses_self } = &e.kind {
                if let Some(l) = block.me {
                    self.holders(&b.locals[l].ty, &mut selves);
                }
                let t = self.plain(&Ty::Proc(block.ptys.clone(), Box::new(block.ret.clone())));
                let to = uses.entry(t).or_default();
                for l in captures.iter().map(|l| &b.locals[*l]) {
                    if l.boxed {
                        to.push(Holder::Variable(self.plain(&l.ty)));
                    } else {
                        self.holders(&l.ty, to);
                    }
                }
                if *uses_self {
                    to.extend(selves.iter().cloned());
                }
            }
            f(e);
        });
    }
}

/// Tarjan's search for circles in a graph
struct Search<'a> {
    p: &'a Program,
    facts: &'a Facts,
    index: HashMap<Holder, usize>,
    low: Vec<usize>,
    all: Vec<Holder>,
    stack: Vec<usize>,
    on: Vec<bool>,
    /// What each leads to, and whether that can be set later
    to: Vec<Vec<(usize, bool)>>,
    ring: HashMap<Holder, usize>,
}

impl Search<'_> {
    fn next(&self, h: &Holder) -> Vec<(Holder, bool)> {
        let mut out = vec![];
        let mut add = |t: &Ty, late: bool| {
            let mut all = vec![];
            self.p.holders(t, &mut all);
            out.extend(all.into_iter().map(|h| (h, late)));
        };
        match h {
            Holder::Variable(t) => add(t, true),
            Holder::Type(Ty::Exact(c, a)) => {
                let early = self.facts.early.contains(c);
                for (n, t) in self.p.objects.iter().filter(|o| o.0 == *c && o.1 == *a).flat_map(|o| &o.2) {
                    add(t, early || self.facts.late.contains(n));
                }
            }
            Holder::Type(t @ Ty::Con(c, a)) => {
                a.iter().for_each(|t| add(t, true));
                if *c == HASH {
                    add(&Ty::Proc(vec![t.clone(), a[0].clone()], Box::new(a[1].clone())), true);
                }
            }
            Holder::Type(t @ Ty::Proc(..)) => out.extend(self.facts.uses.get(t).into_iter().flatten().map(|h| (h.clone(), false))),
            _ => {}
        }
        out
    }

    fn visit(&mut self, h: Holder) -> usize {
        if let Some(i) = self.index.get(&h) {
            return *i;
        }
        let i = self.all.len();
        self.index.insert(h.clone(), i);
        self.all.push(h.clone());
        self.low.push(i);
        self.on.push(true);
        self.to.push(vec![]);
        self.stack.push(i);
        for (h, late) in self.next(&h) {
            let new = !self.index.contains_key(&h);
            let j = self.visit(h);
            if new {
                self.low[i] = self.low[i].min(self.low[j]);
            } else if self.on[j] {
                self.low[i] = self.low[i].min(j);
            }
            self.to[i].push((j, late));
        }
        if self.low[i] == i {
            let at = self.stack.iter().position(|x| *x == i).unwrap();
            let ring = self.stack.split_off(at);
            ring.iter().for_each(|j| self.on[*j] = false);
            let inside = |j: &usize| ring.contains(j);
            if ring.iter().any(|j| self.to[*j].iter().any(|(k, late)| *late && inside(k))) {
                for j in &ring {
                    self.ring.insert(self.all[*j].clone(), i);
                }
            }
        }
        i
    }
}
