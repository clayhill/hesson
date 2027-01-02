//! What the checker found out about each piece of the source: its type, and where it is
//! defined. Editors and `hsn play` show this.
use crate::hir::*;
use crate::infer::Fx;
use crate::program::{Probe, Watch, Checker, State, R};
use hesson_syntax::ast::{Def, Expr, ExprKind as K};
use hesson_syntax::Span;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;

#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub enum Kind {
    /// A name or a literal
    Value,
    /// The name of a method, where it is called or defined
    Method,
    /// A whole statement
    Statement,
}

/// A method can be checked for several types, so there can be more than one of each.
#[derive(Clone, Debug)]
pub struct Note {
    pub span: Span,
    pub kind: Kind,
    /// `name : String`, `Greeter#greet(name : String) : String` or only a type
    pub texts: Vec<String>,
    pub defs: Vec<Span>,
}

#[derive(Clone)]
pub enum Fact {
    /// A variable or constant with its name, or another value; and where it comes from
    Type(Option<String>, Ty, Option<Span>),
    IVar(ClassId, String, Ty),
    Call(Rc<Def>, Option<InstId>),
    /// Something with only a name, such as a class
    Name(String, Span),
}

/// Place and kind, with texts and definitions
type Merged = BTreeMap<(u32, u32, u32, Kind), (Vec<String>, Vec<Span>)>;

/// The facts about one body.
pub type Facts = HashMap<(Span, Kind), Fact>;

#[derive(Default)]
pub struct Notes {
    pub on: bool,
    /// By instance, or by constant
    pub bodies: HashMap<(bool, usize), Facts>,
    /// Types that are written out, with the class they name
    pub classes: HashSet<(Span, ClassId)>,
}

impl Checker {
    /// Is this text that someone wrote, and not a library or what a macro made?
    fn written(&self, s: Span) -> bool {
        let f = self.sm.file(s.file);
        !f.internal && f.expanded_from.is_none() && s.lo < s.hi
    }

    pub fn note(&self, fx: &mut Fx, at: Span, kind: Kind, fact: impl FnOnce(&Self, &Fx) -> Option<Fact>) {
        if self.notes.on && self.written(at) {
            if let Some(f) = fact(self, fx) {
                fx.notes.insert((at, kind), f);
            }
        }
    }

    pub fn note_expr(&self, fx: &mut Fx, e: &Expr, h: &HExpr) {
        self.note(fx, e.span, Kind::Value, |s, fx| {
            let ty = h.ty.clone();
            Some(match &e.kind {
                K::Ident(n) => Fact::Type(Some(n.clone()), ty, Some(fx.place_of(fx.find(n)?))),
                K::IVar(n) => s.ivar_fact(fx, n, ty),
                K::CVar(n) => Fact::Type(Some(n.clone()), ty, if let HKind::Global(g) = h.kind { Some(s.global_defs[g].span) } else { None }),
                K::Int(_) | K::Float(_) | K::Str(_) | K::Interp(_) | K::Sym(_) | K::Array(..) | K::Hash(..) | K::Range(..) | K::SelfRef | K::Lambda(_) => Fact::Type(None, ty, None),
                _ => return None,
            })
        });
    }

    fn ivar_fact(&self, fx: &Fx, n: &str, ty: Ty) -> Fact {
        match &fx.self_ty {
            Some(Ty::Con(c, _) | Ty::Exact(c, _)) if !fx.on_self => Fact::IVar(*c, n.into(), ty),
            _ => Fact::Type(Some(format!("@{n}")), ty, None),
        }
    }

    /// Something was just assigned to `t`.
    pub fn note_target(&mut self, fx: &mut Fx, t: &Expr) {
        if !self.notes.on || !self.written(t.span) {
            return;
        }
        if let Some(ty) = self.target(fx, t) {
            self.note(fx, t.span, Kind::Value, |s, fx| {
                Some(match &t.kind {
                    K::Ident(n) => Fact::Type(Some(n.clone()), ty, Some(fx.place_of(fx.find(n)?))),
                    K::IVar(n) => s.ivar_fact(fx, n, ty),
                    K::CVar(n) => Fact::Type(Some(n.clone()), ty, None),
                    _ => return None,
                })
            });
        }
    }

    /// The type of a variable that has a value.
    fn target(&mut self, fx: &mut Fx, t: &Expr) -> Option<Ty> {
        match &t.kind {
            K::Ident(n) => fx.find(n).map(|l| fx.locals[l].ty.clone()),
            K::IVar(n) if !fx.on_self => match fx.self_ty.clone()? {
                Ty::Con(c, a) | Ty::Exact(c, a) => self.ivar_ty(c, &a, n, t.span).ok(),
                _ => None,
            },
            _ => None,
        }
    }

    pub fn note_statement(&mut self, fx: &mut Fx, e: &Expr, h: &HExpr) {
        if !self.notes.on || !self.written(e.span) {
            return;
        }
        let ty = match &e.kind {
            K::Assign(t, _) | K::OpAssign(t, ..) | K::Declare(t, ..) => self.target(fx, t).unwrap_or(h.ty.clone()),
            K::MultiAssign(ts, _) => {
                for t in ts {
                    if let Some(ty) = self.target(fx, t) {
                        self.note(fx, t.span, Kind::Statement, |_, _| Some(Fact::Type(None, ty, None)));
                    }
                }
                return;
            }
            K::Def(_) | K::Class(_) | K::Macro(_) => return,
            _ => h.ty.clone(),
        };
        self.note(fx, e.span, Kind::Statement, |_, _| Some(Fact::Type(None, ty, None)));
    }

    /// `name` at `at` turned out to be the method `d`.
    pub fn note_call(&self, fx: &mut Fx, name: &str, at: Span, d: &Rc<Def>, id: Option<InstId>) {
        // `a += b` and the like call methods that the text does not name
        let shown = |s: &Self| {
            let t = s.sm.text(at);
            t == name || name == "initialize" && t == "new" || name.strip_suffix('=') == Some(t)
        };
        self.note(fx, at, Kind::Method, |s, _| shown(s).then(|| Fact::Call(d.clone(), id)));
    }

    /// Keep the facts of a body that is finished, or as far as it got.
    pub fn keep_notes(&mut self, fx: &mut Fx, constant: bool, id: usize) {
        if !self.notes.on {
            return;
        }
        let mut all = std::mem::take(&mut fx.notes);
        for l in &fx.named {
            let (l, at) = (&fx.locals[*l], fx.place_of(*l));
            if self.written(at) && self.sm.text(at).trim_start_matches('@') == l.name {
                all.entry((at, Kind::Value)).or_insert_with(|| Fact::Type(Some(l.name.clone()), l.ty.clone(), Some(at)));
            }
        }
        self.notes.bodies.insert((constant, id), all);
    }

    fn method(&self, d: &Def, id: Option<InstId>) -> String {
        let inst = id.map(|i| &self.insts[i]);
        let mut ps: Vec<String> = d.params.iter().enumerate().map(|(i, p)| {
            let given = inst.and_then(|n| n.args.get(i)?.as_ref()).map(|t| self.show(t)).filter(|t| t != "_");
            let ty = p.ty.as_ref().map(|t| self.sm.text(t.span).to_string());
            // `*rest` is written with the type of its items
            let ty = if p.splat || p.rest { ty.or(given) } else { given.or(ty) };
            format!("{}{}{}{}", if p.rest { "**" } else if p.splat { "*" } else { "" }, p.name, ty.map_or(String::new(), |t| format!(" : {t}")), if p.default.is_some() { " = ..." } else { "" })
        }).collect();
        let block = match inst {
            Some(n) => n.block.as_ref().and_then(|(p, r)| Some(self.show(&Ty::Proc(p.clone()?, Box::new(r.clone()))))),
            None => d.block.as_ref().and_then(|b| b.ty.as_ref()).map(|t| self.sm.text(t.span).to_string()),
        };
        ps.extend(block.map(|t| format!("&block : {t}")));
        let ps = if ps.is_empty() { String::new() } else { format!("({})", ps.join(", ")) };
        let new = d.name == "initialize";
        let ret = match inst {
            Some(n) if new => n.self_ty.as_ref().map(|t| self.show(t)),
            Some(n) => Some(self.show(&n.ret)),
            None => d.ret.as_ref().map(|t| self.sm.text(t.span).to_string()),
        };
        let ret = ret.filter(|t| t != "_").map_or(String::new(), |t| format!(" : {t}"));
        let owner = match inst {
            Some(n) => n.owner,
            None => (0..self.classes.len()).find(|c| self.classes[*c].defs.iter().chain(&self.classes[*c].sdefs).any(|x| x.span == d.span)),
        };
        // `new` belongs to the class of the object, also when it inherits `initialize`
        let owner = match inst.and_then(|n| n.self_ty.as_ref()) {
            Some(Ty::Con(c, _) | Ty::Exact(c, _)) if new => Some(*c),
            _ => owner,
        };
        let owner = owner.map_or(String::new(), |c| format!("{}{}", self.classes[c].name, if new || d.on_self { "." } else { "#" }));
        format!("{owner}{}{ps}{ret}", if new { "new" } else { &d.name })
    }

    /// Where `@n` gets its first value.
    fn ivar_place(&self, c: ClassId, n: &str) -> Option<Span> {
        let all = self.ancestors(c);
        for c in &all {
            for d in &self.classes[*c].defs {
                if let Some(p) = d.params.iter().find(|p| p.ivar && p.name == n) {
                    return Some(p.span);
                }
            }
        }
        let mut found = None;
        for c in &all {
            let mut defs: Vec<&Rc<Def>> = self.classes[*c].defs.iter().collect();
            defs.sort_by_key(|d| d.name != "initialize");
            for e in defs.iter().flat_map(|d| &d.body) {
                e.walk(&mut |e| if let K::Assign(t, _) | K::OpAssign(t, ..) = &e.kind {
                    if found.is_none() && matches!(&t.kind, K::IVar(m) if m == n) {
                        found = Some(t.span);
                    }
                });
            }
            let k = &self.classes[*c];
            let given = k.ivar_decls.iter().find(|d| d.0 == n).map(|d| d.1.span).or(k.ivar_inits.iter().find(|i| i.0 == n).map(|i| i.1.span));
            found = given.or(found);
        }
        found
    }

    fn class_text(&self, c: ClassId) -> String {
        let k = &self.classes[c];
        let up = k.superclass.as_ref().map_or(String::new(), |s| format!(" < {}", self.sm.text(s.span)));
        format!("{} {}{up}", if k.module { "module" } else { "class" }, k.name)
    }

    pub fn finish_notes(&mut self) -> Vec<Note> {
        if !self.notes.on {
            return vec![];
        }
        let notes = std::mem::take(&mut self.notes);
        let mut out = Merged::new();
        let mut add = |s: &Self, at: Span, kind: Kind, text: String, def: Option<Span>| {
            let e = out.entry((at.file, at.lo, at.hi, kind)).or_default();
            if !text.is_empty() && !e.0.contains(&text) {
                e.0.push(text);
            }
            if let Some(d) = def.map(|d| s.sm.origin(d)).filter(|d| d.lo < d.hi && !s.sm.file(d.file).internal && !e.1.contains(d)) {
                e.1.push(d);
            }
        };
        let mut places: HashMap<(ClassId, String), Option<Span>> = HashMap::new();
        for ((constant, id), facts) in &notes.bodies {
            if !constant && self.states.get(*id).is_none_or(|s| s.state == State::Dropped) {
                continue;
            }
            for ((at, kind), f) in facts {
                match f {
                    Fact::Type(n, t, def) => {
                        let t = self.show(t);
                        if t != "_" && (*kind != Kind::Statement || !matches!(t.as_str(), "Nil" | "Void" | "Never")) {
                            add(self, *at, *kind, n.as_ref().map_or(t.clone(), |n| format!("{n} : {t}")), *def);
                        }
                    }
                    Fact::IVar(c, n, t) => {
                        let def = *places.entry((*c, n.clone())).or_insert_with(|| self.ivar_place(*c, n));
                        add(self, *at, *kind, format!("@{n} : {}", self.show(t)), def);
                    }
                    Fact::Call(d, id) => {
                        let def = match (d.name.as_str(), id.map(|i| self.insts[i].self_ty.clone())) {
                            // A class without `initialize`
                            ("initialize", Some(Some(Ty::Con(c, _) | Ty::Exact(c, _)))) if d.span == Span::default() => self.classes[c].span,
                            _ => d.span,
                        };
                        add(self, *at, *kind, self.method(d, *id), Some(def));
                    }
                    Fact::Name(t, def) => add(self, *at, *kind, t.clone(), Some(*def)),
                }
            }
        }
        for (at, c) in notes.classes.iter().filter(|n| self.written(n.0)) {
            add(self, *at, Kind::Value, self.class_text(*c), Some(self.classes[*c].span));
        }
        // The methods themselves
        let mut called = HashSet::new();
        for (i, n) in self.insts.iter().enumerate() {
            let Some(d) = n.def.as_ref().filter(|d| self.written(d.span) && self.states[i].state != State::Dropped) else { continue };
            called.insert(d.span);
            add(self, d.span, Kind::Method, self.method(d, Some(i)), Some(d.span));
        }
        let all = self.classes.iter().flat_map(|c| c.defs.iter().chain(&c.sdefs)).chain(self.funcs.values().flatten());
        for d in all.filter(|d| self.written(d.span) && !called.contains(&d.span)) {
            let why = if d.extern_.is_some() || d.abstract_ { "" } else { "\nNothing calls this, so it has not been checked." };
            add(self, d.span, Kind::Method, format!("{}{why}", self.method(d, None)), Some(d.span));
        }
        for (i, c) in self.classes.iter().enumerate().filter(|(_, c)| self.written(c.span)) {
            add(self, c.span, Kind::Value, self.class_text(i), Some(c.span));
        }
        out.into_iter().map(|((file, lo, hi, kind), (mut texts, mut defs))| {
            texts.sort();
            defs.sort_by_key(|d| (d.file, d.lo));
            Note { span: Span { file, lo, hi }, kind, texts, defs }
        }).collect()
    }

    /// For `hsn play`: also report the value of a statement when it runs.
    pub fn probe(&mut self, fx: &mut Fx, e: &Expr, h: HExpr) -> R<HExpr> {
        if self.probe.is_none_or(|p| p.what != Watch::Values(e.span.file)) || fx.flow.dead {
            return Ok(h);
        }
        if let K::MultiAssign(ts, _) = &e.kind {
            let mut out = vec![h];
            for t in ts {
                if self.target(fx, t).is_some_and(|t| !self.unseen(&t)) {
                    let v = self.val(fx, t)?;
                    out.push(self.tell(fx, t.span, v)?);
                }
            }
            out.push(crate::infer::hnil(e.span));
            return Ok(HExpr { kind: HKind::Block(out), ty: Ty::Nil, span: e.span });
        }
        let sp = e.span;
        // The lines inside have values of their own
        let long = self.sm.text(sp).contains('\n');
        if matches!(e.kind, K::If(..) | K::While { .. } | K::Case(..) | K::Begin(_) | K::Block(_)) && long || matches!(e.kind, K::Return(_) | K::Lambda(_)) {
            return Ok(h);
        }
        let (mut out, value, last) = match &e.kind {
            K::Assign(t, _) | K::OpAssign(t, ..) if self.shallow(&h.ty) == Ty::Nil => {
                if self.target(fx, t).is_none() {
                    return Ok(h);
                }
                let v = self.val(fx, t)?;
                (vec![h], v, None)
            }
            _ => {
                if self.unseen(&h.ty) {
                    return Ok(h);
                }
                let (set, v) = self.temp(fx, h);
                (set.into_iter().collect(), v.clone(), Some(v))
            }
        };
        if self.unseen(&value.ty) {
            out.extend(last);
        } else {
            out.push(self.tell(fx, sp, value)?);
            out.push(last.unwrap_or(crate::infer::hnil(sp)));
        }
        let ty = out.last().unwrap().ty.clone();
        Ok(HExpr { kind: HKind::Block(out), ty, span: sp })
    }

    /// For `hsn debug`: code that can stop before the statement at `sp` and show the variables.
    pub fn stop(&mut self, fx: &mut Fx, sp: Span) -> R<Option<HExpr>> {
        let Some(Probe { what: Watch::Lines { outer }, .. }) = self.probe else { return Ok(None) };
        let at = self.sm.origin(sp);
        if fx.flow.dead || self.sm.file(at.file).internal || at.lo == at.hi {
            return Ok(None);
        }
        let here = (at.file, self.sm.line_col(at).0);
        if fx.line.replace(here) == Some(here) {
            return Ok(None);
        }
        let hx = |kind, ty| HExpr { kind, ty, span: sp };
        let ext = |tpl: String, args, ty| hx(HKind::Extern { tpl, args, block: None, user: false, item: None }, ty);
        let mut names: Vec<(LocalId, String)> = vec![];
        for s in fx.scopes.iter().rev().filter(|s| outer || s.cdepth == fx.cdepth) {
            for (n, l) in &s.vars {
                if fx.flow.assigned.contains(l) && !n.starts_with(['%', '_']) && !names.iter().any(|x| x.1 == *n) {
                    names.push((*l, n.clone()));
                }
            }
        }
        names.sort();
        let mut shown: Vec<Expr> = names.into_iter().map(|(_, n)| Expr { kind: K::Ident(n), span: sp }).collect();
        if let (Some(Ty::Con(c, _) | Ty::Exact(c, _)), false) = (fx.self_ty.clone(), fx.on_self || !outer && fx.cdepth > 0) {
            shown.extend(self.ivar_names(c).into_iter().filter(|n| !n.contains("__")).map(|n| Expr { kind: K::IVar(n), span: sp }));
        }
        let mut out = vec![];
        for e in shown {
            let (K::Ident(name) | K::IVar(name)) = &e.kind else { continue };
            if self.target(fx, &e).is_none_or(|t| matches!(self.shallow(&t), Ty::Void | Ty::Never | Ty::Var(_) | Ty::Meta(_) | Ty::Proc(..)) || self.probe.is_some_and(|p| p.sure) && self.has_vars(&t)) {
                continue;
            }
            let name = ("name".to_string(), hx(HKind::Str(if let K::IVar(n) = &e.kind { format!("@{}", n.trim_start_matches('@')) } else { name.clone() }), Ty::str()));
            let v = self.val(fx, &e)?;
            let text = if self.shallow(&v.ty) == Ty::Nil { hx(HKind::Str("nil".into()), Ty::str()) } else { self.make_str(fx, v, true)? };
            out.push(ext("rt::debug::show({name}, || {text})".into(), vec![name, ("text".into(), text)], Ty::Nil));
        }
        out.push(ext("rt::debug::pause()".into(), vec![], Ty::Nil));
        out.push(hx(HKind::Nil, Ty::Nil));
        let stop = ext(format!("rt::debug::stop(frame__, {}, {})", here.0, here.1), vec![], Ty::bool());
        Ok(Some(hx(HKind::If(Box::new(stop), Box::new(hx(HKind::Block(out), Ty::Nil)), Box::new(hx(HKind::Nil, Ty::Nil))), Ty::Nil)))
    }

    /// Code that reports `value` for the statement at `sp`.
    fn tell(&mut self, fx: &mut Fx, sp: Span, value: HExpr) -> R<HExpr> {
        let hx = |kind, ty| HExpr { kind, ty, span: sp };
        let ext = |tpl: &str, args, ty| hx(HKind::Extern { tpl: tpl.into(), args, block: None, user: false, item: None }, ty);
        let id = ("id".to_string(), hx(HKind::Int(sp.lo as i64), Ty::int()));
        let mut bare = &value;
        while let HKind::Some(v) | HKind::Upcast(v) | HKind::Narrow(v, _) = &bare.kind {
            bare = v;
        }
        // A plain `nil` has no type in Rust
        let text = if let HKind::Nil = bare.kind { hx(HKind::Str("nil".into()), Ty::str()) } else { self.make_str(fx, value, true)? };
        let text = ("text".to_string(), text);
        let wants = ext("rt::play::wants({id})", vec![id.clone()], Ty::bool());
        let tell = ext("rt::play::tell({id}, {&text})", vec![id, text], Ty::Nil);
        Ok(hx(HKind::If(Box::new(wants), Box::new(tell), Box::new(hx(HKind::Nil, Ty::Nil))), Ty::Nil))
    }

    /// Types whose values say nothing, or are not known yet.
    fn unseen(&self, t: &Ty) -> bool {
        matches!(self.shallow(t), Ty::Nil | Ty::Void | Ty::Never | Ty::Var(_) | Ty::Meta(_) | Ty::Proc(..)) || self.probe.is_some_and(|p| p.sure) && self.has_vars(t)
    }
}
