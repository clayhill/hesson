//! Expressions and statements.
use crate::layout::mark;
use crate::names::{ident, Names};
use crate::Gen;
use hesson_typeck::hir::*;
use std::collections::{HashMap, HashSet};

/// Constructs that `return`, `break` and `next` may have to get out of.
enum Frame {
    /// `labelled` when something inside a `begin` with `retry` leaves it
    Loop { id: usize, do_while: bool, labelled: bool },
    /// A `begin` that `retry` starts over
    Retry { id: usize },
    /// A block compiled to a closure
    Closure { id: usize, ret: String, returns: bool, breaks: bool },
    Lambda { ret: String },
    /// A `begin` body, which is a closure too
    Try { used: [bool; 3] },
}

/// What `break` or `next` applies to
enum Target<'a> {
    Loop { id: usize, do_while: bool, label: bool },
    Other(&'a mut Frame),
}

pub struct BodyGen<'g, 'a> {
    g: &'g mut Gen<'a>,
    body: &'g Body,
    names: Vec<Option<String>>,
    pool: Names,
    declared: HashSet<LocalId>,
    /// Occurrences in the final code
    reads: HashMap<LocalId, usize>,
    /// Name of `self`, and whether it is a reference
    me: Option<(String, bool)>,
    /// The type of `self` in a block that has its own
    me_ty: Option<Ty>,
    ret: String,
    frames: Vec<Frame>,
    next: usize,
    rebind: Vec<String>,
}

fn atomic(s: &str) -> bool {
    if s.starts_with(['-', '!', '&', '*', '|', '{']) {
        return false;
    }
    let mut depth = 0;
    let mut quote = false;
    let mut esc = false;
    for c in s.chars() {
        if quote {
            match c {
                _ if esc => esc = false,
                '\\' => esc = true,
                '"' => quote = false,
                _ => {}
            }
            continue;
        }
        match c {
            '"' => quote = true,
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            ' ' | '\n' if depth == 0 => return false,
            _ => {}
        }
    }
    true
}

fn atom(s: String) -> String {
    if atomic(&s) { s } else { format!("({s})") }
}

/// `&x` followed by a method call or field needs no `&`.
fn recv(s: String) -> String {
    match s.strip_prefix('&') {
        Some(r) => atom(r.to_string()),
        None => atom(s),
    }
}

fn braces(s: &str) -> String {
    if s.is_empty() {
        "{}".into()
    } else if s.contains('\n') || s.len() > 70 {
        format!("{{\n{s}\n}}")
    } else {
        format!("{{ {s} }}")
    }
}

impl<'g, 'a> BodyGen<'g, 'a> {
    pub fn new(g: &'g mut Gen<'a>, body: &'g Body, me: Option<String>, ret: String) -> Self {
        let mut b = BodyGen {
            g,
            body,
            names: vec![None; body.locals.len()],
            pool: Names::new(&["this"]),
            declared: HashSet::new(),
            reads: HashMap::new(),
            me: me.map(|m| (m, true)),
            me_ty: None,
            ret,
            frames: vec![],
            next: 0,
            rebind: vec![],
        };
        count(&body.expr, &mut b.reads);
        b
    }

    pub fn main(mut self) -> String {
        let s = self.void(&self.body.expr);
        let s = self.hoist(0, s);
        self.entered(s)
    }

    /// The call that `rt::debug::stop` needs to know, for a body where it can stop.
    fn entered(&self, s: String) -> String {
        if self.g.p.debug && s.contains("frame__") { format!("let call__ = rt::debug::enter();\nlet frame__ = call__.0;\n{s}") } else { s }
    }

    pub fn function(mut self, ret: &Ty) -> String {
        let e = &self.body.expr;
        let s = if *ret == Ty::Nil { self.void(e) } else { self.inner(e) };
        let s = self.hoist(0, s);
        let mut lines = std::mem::take(&mut self.rebind);
        lines.push(s);
        self.entered(lines.join("\n"))
    }

    /// Declare a parameter; returns `name: Type` and the plain name.
    pub fn param(&mut self, l: LocalId) -> (String, String) {
        let v = self.local(l);
        let t = self.g.ty(&v.ty);
        let n = self.name(l);
        self.declared.insert(l);
        if v.boxed {
            self.rebind.push(format!("let {n} = rt::Shared::new({n});"));
        }
        (format!("{}{n}: {t}", if v.mutated && !v.boxed { "mut " } else { "" }), n)
    }

    fn local(&self, l: LocalId) -> &'g Local {
        &self.body.locals[l]
    }
    fn name(&mut self, l: LocalId) -> String {
        if self.names[l].is_none() {
            let mut base = ident(self.body.locals[l].name.trim_start_matches('%'));
            if self.g.fn_bases.contains(&base) {
                base.push_str("_v");
            }
            self.names[l] = Some(self.pool.pick(&base));
        }
        self.names[l].clone().unwrap()
    }
    fn uid(&mut self) -> usize {
        self.next += 1;
        self.next
    }

    /// Prefix code with the hoisted variables of its scope.
    fn hoist(&mut self, scope: usize, code: String) -> String {
        let mut out = String::new();
        for l in 0..self.body.locals.len() {
            let v = self.local(l);
            if v.scope != scope || !v.hoisted || self.names[l].is_none() {
                continue;
            }
            let (n, t) = (self.name(l), self.g.ty(&v.ty));
            out.push_str(&if v.boxed {
                format!("let {n} = rt::Shared::<{t}>::{};\n", if v.init_nil && v.ty == Ty::Nil { "new(())" } else if v.init_nil { "new(None)" } else { "unset()" })
            } else if v.init_nil {
                format!("let mut {n}: {t} = {};\n", if v.ty == Ty::Nil { "()" } else { "None" })
            } else if v.slot {
                format!("let mut {n}: Option<{t}> = None;\n")
            } else {
                format!("let mut {n}: {t};\n")
            });
        }
        out + &code
    }

    /// One arm of a `match`. The arguments of a call are repeated in each of them, so what one
    /// declares the next has to declare again.
    fn arm(&mut self, body: &HExpr, how: fn(&mut Self, &HExpr) -> String) -> String {
        let declared = self.declared.clone();
        let code = how(self, body);
        self.declared = declared;
        code
    }

    // ---- statements ----

    /// Code that runs `e` for its effects only.
    /// Is this a few steps that share variables which the program does not know about, and
    /// that declare no others?
    fn own_variables(&self, e: &HExpr) -> bool {
        fn look(b: &BodyGen, e: &HExpr, own: &mut bool, other: &mut bool) {
            match &e.kind {
                HKind::Block(v) => v.iter().for_each(|e| look(b, e, own, other)),
                HKind::SetLocal(l, _) if b.local(*l).name == "%t" && !b.local(*l).hoisted && !b.copy_of(*l) => *own = true,
                HKind::SetLocal(l, _) if b.local(*l).name == "%t" => {}
                HKind::SetLocal(..) => *other = true,
                _ => {}
            }
        }
        let (mut own, mut other) = (false, false);
        if matches!(e.kind, HKind::Block(_)) {
            look(self, e, &mut own, &mut other);
        }
        own && !other
    }
    fn copy_of(&self, l: LocalId) -> bool {
        self.g.copy(&self.local(l).ty)
    }

    pub fn void(&mut self, e: &HExpr) -> String {
        match &e.kind {
            HKind::Nil | HKind::Bool(_) | HKind::Int(_) | HKind::Float(_) | HKind::Str(_) | HKind::Sym(_) | HKind::Local(_) | HKind::SelfRef => String::new(),
            HKind::Narrow(a, true) | HKind::Some(a) | HKind::Upcast(a) => self.void(a),
            HKind::Block(v) => {
                let all: Vec<String> = v.iter().map(|e| {
                    let s = self.void(e);
                    // `p a, b` keeps its values in variables of its own, and only until it is done
                    if v.len() > 1 && self.own_variables(e) { braces(&s) } else { s }
                }).filter(|s| !s.is_empty()).collect();
                all.join("\n")
            }
            HKind::If(c, a, b) => {
                let c = self.val(c);
                let (a, b) = (self.void(a), self.void(b));
                let m = mark(e.span);
                if a.is_empty() && !b.is_empty() {
                    let c = if let Some(x) = c.strip_prefix('!').filter(|x| atomic(x)) { x.to_string() } else { format!("!{}", atom(c)) };
                    return format!("{m}if {c} {{\n{b}\n}}");
                }
                if b.is_empty() {
                    return format!("{m}if {c} {{\n{a}\n}}");
                }
                if b.trim_start_matches(|c| c != '\u{E001}').trim_start_matches('\u{E001}').starts_with("if ") && one_if(&b) {
                    return format!("{m}if {c} {{\n{a}\n}} else {b}");
                }
                format!("{m}if {c} {{\n{a}\n}} else {{\n{b}\n}}")
            }
            HKind::Match(s, arms) => {
                let s = self.val(s);
                let mut out = format!("{}match {s} {{\n", mark(e.span));
                for (c, l, body) in arms {
                    let pat = self.pattern(e, *c, *l);
                    out.push_str(&format!("{pat} => {{\n{}\n}}\n", self.arm(body, Self::void)));
                }
                out + "}"
            }
            HKind::Switch(s, arms) => {
                let v = self.val(s);
                let mut out = format!("{}match {v} {{\n", mark(e.span));
                for (pat, body) in self.switch(&s.ty, arms) {
                    out.push_str(&format!("{pat} => {{\n{}\n}}\n", self.arm(body, Self::void)));
                }
                out + "}"
            }
            HKind::SetLocal(l, v) => format!("{}{}", mark(e.span), self.set(*l, v)),
            HKind::While { .. } | HKind::Each { .. } => format!("{}{}", mark(e.span), self.val(e)),
            HKind::Try { .. } => {
                let s = self.try_(e, true);
                format!("{}{s};", mark(e.span))
            }
            _ => format!("{}{};", mark(e.span), self.val(e)),
        }
    }

    fn set(&mut self, l: LocalId, v: &HExpr) -> String {
        let info = self.local(l);
        let val = self.typed(v);
        let n = self.name(l);
        let first = self.declared.insert(l) && !info.hoisted;
        if info.boxed {
            return if first { format!("let {n} = rt::Shared::new({val});") } else { format!("{n}.set({val});") };
        }
        if first {
            let t = self.g.ty(&info.ty);
            return format!("let {}{n}: {t} = {val};", if info.mutated { "mut " } else { "" });
        }
        if info.slot && !info.init_nil { format!("{n} = Some({val});") } else { format!("{n} = {val};") }
    }

    /// The statements and final value of a block, without braces.
    fn inner(&mut self, e: &HExpr) -> String {
        match &e.kind {
            HKind::Block(v) if !v.is_empty() => {
                let (last, init) = v.split_last().unwrap();
                let mut out: Vec<String> = init.iter().map(|e| self.void(e)).filter(|s| !s.is_empty()).collect();
                out.push(self.inner(last));
                out.join("\n")
            }
            HKind::Block(_) => String::new(),
            _ => format!("{}{}", mark(e.span), self.typed(e)),
        }
    }

    // ---- values ----

    /// Like `val`, where the surrounding code fixes the type of a number.
    fn typed(&mut self, e: &HExpr) -> String {
        match e.kind {
            HKind::Int(i) if i != i64::MIN => i.to_string(),
            _ => self.val(e),
        }
    }

    fn list(&mut self, v: &[HExpr]) -> String {
        v.iter().map(|e| self.val(e)).collect::<Vec<_>>().join(", ")
    }

    /// Code for an owned value.
    pub fn val(&mut self, e: &HExpr) -> String {
        match &e.kind {
            HKind::Nil => if let Ty::Opt(_) = e.ty { "None".into() } else { "()".into() },
            HKind::Bool(b) => b.to_string(),
            HKind::Int(i) => if *i == i64::MAX { "i64::MAX".into() } else if *i == i64::MIN { "i64::MIN".into() } else { format!("{i}i64") },
            HKind::Float(f) => format!("{f:?}f64"),
            HKind::Str(s) => format!("rt::Str::lit({s:?})"),
            HKind::Sym(s) => format!("rt::Sym({s:?})"),
            HKind::Concat(parts) => self.concat(parts),
            HKind::Array(v) => {
                let t = self.elem(&e.ty, 0);
                format!("rt::Array::<{t}>::from(vec![{}])", self.list(v))
            }
            HKind::Hash(v) => {
                let (k, t) = (self.elem(&e.ty, 0), self.elem(&e.ty, 1));
                if v.is_empty() {
                    return format!("rt::Hash::<{k}, {t}>::new()");
                }
                let v: Vec<String> = v.iter().map(|(a, b)| format!("({}, {})", self.val(a), self.val(b))).collect();
                format!("rt::Hash::<{k}, {t}>::of([{}])", v.join(", "))
            }
            HKind::Tuple(v) => format!("({}{})", self.list(v), if v.len() == 1 { "," } else { "" }),
            HKind::Range(a, b, x) => format!("rt::Range::new({}, {}, {x})", self.val(a), self.val(b)),
            HKind::TupleGet(..) => {
                let p = recv(self.rf(e));
                if self.g.copy(&e.ty) { p } else { format!("{p}.clone()") }
            }
            HKind::Local(l) => {
                let v = self.local(*l);
                let n = self.name(*l);
                let copy = self.g.copy(&v.ty);
                if v.boxed {
                    format!("{n}.get()")
                } else if v.slot && v.hoisted && !v.init_nil {
                    if copy { format!("{n}.unwrap()") } else { format!("{n}.clone().unwrap()") }
                } else if copy || (self.reads.get(l) == Some(&1) && !v.read_nested && !v.hoisted) {
                    n
                } else {
                    format!("{n}.clone()")
                }
            }
            HKind::SetLocal(..) => braces(&self.void(e)),
            HKind::SelfRef => {
                let (n, by_ref) = self.me.clone().unwrap();
                if by_ref && self.g.copy(&e.ty) { format!("*{n}") } else if self.g.copy(&e.ty) { n } else { format!("{n}.clone()") }
            }
            HKind::IVar(n) => self.field(&format!("{}.get()", ident(n))),
            HKind::SetIVar(n, v) => {
                let v = self.typed(v);
                self.field(&format!("{}.set({v})", ident(n)))
            }
            HKind::Global(g) => {
                let n = self.g.global(*g);
                format!("{n}.with(|v| v.get().{}())", if self.g.p.globals[*g].mutable { "get" } else { "clone" })
            }
            HKind::SetGlobal(g, v) => {
                let v = self.typed(v);
                format!("{}.with({{ let new = {v}; move |v| v.get().set(new) }})", self.g.global(*g))
            }
            HKind::Call(id, me, args, block) => {
                let t = self.g.target(*id);
                let me = me.as_ref().map(|m| self.receiver(m, block));
                let mut a: Vec<String> = vec![];
                let head = match (&me, &t.owner) {
                    (Some(m), _) if t.method => format!("{}.{}", recv(m.clone()), t.name),
                    (Some(m), _) => {
                        a.push(m.clone());
                        t.name.clone()
                    }
                    (None, Some(o)) => format!("{o}::{}", t.name),
                    (None, None) => t.name.clone(),
                };
                let parallel = self.g.p.is_parallel(*id);
                a.extend(args.iter().flatten().map(|x| match &x.kind {
                    HKind::Lambda { block, captures, uses_self } if parallel => {
                        let me = self.me_ty.clone().or_else(|| self.body.self_ty(self.g.p)).unwrap_or(Ty::Nil);
                        self.lambda(block, captures, *uses_self, Some(&me))
                    }
                    _ => self.typed(x),
                }));
                self.with_block(block, |_, b| {
                    a.extend(b.map(|b| format!("&mut {b}")));
                    format!("{head}({})", a.join(", "))
                })
            }
            HKind::New(id, args, block) => {
                let t = self.g.target(id.unwrap());
                if matches!(&e.ty, Ty::Con(c, _) if self.g.p.classes[*c].name == "WeakRef") {
                    // A variable keeps its object, also if this is the last time it is used
                    args.iter().flatten().for_each(|x| x.walk(&mut |x| if let HKind::Local(l) = &x.kind {
                        *self.reads.entry(*l).or_default() += 1;
                    }));
                }
                let mut a: Vec<String> = args.iter().flatten().map(|x| self.typed(x)).collect();
                let head = format!("{}::{}", t.owner.unwrap(), t.ctor.unwrap());
                self.with_block(block, |_, b| {
                    a.extend(b.map(|b| format!("&mut {b}")));
                    format!("{head}({})", a.join(", "))
                })
            }
            HKind::Extern { tpl, args, block, user, item } => {
                let mut vals: Vec<(String, String, String)> = self.extern_args(tpl, args, block);
                if tpl.contains("{ret}") {
                    vals.push(("ret".into(), self.g.ty(&e.ty), String::new()));
                }
                let t = if *user && self.converts(&e.ty) { Some(self.g.ty(&e.ty)) } else { None };
                let (nil, user, tpl) = (e.ty == Ty::Nil && *user, *user && e.ty != Ty::Never, tpl.clone());
                self.with_block(block, |_, b| {
                    let s = fill(&tpl, &vals, b.as_deref());
                    match t {
                        _ if nil => format!("{{ rt::Outcome({{ {s} }}).take(); }}"),
                        Some(t) => format!("rt::ToHesson::<{t}>::to_hesson({s})"),
                        None if user => format!("rt::Outcome({s}).take()"),
                        // An item that can be nil itself: one level is enough
                        None => match item {
                            Some(Ty::Opt(_)) => format!("{s}.flatten()"),
                            Some(Ty::Nil) => format!("{s}.unwrap_or(())"),
                            _ => s,
                        },
                    }
                })
            }
            HKind::Match(s, arms) => {
                let s = self.val(s);
                let mut out = format!("match {s} {{\n");
                for (c, l, body) in arms {
                    let pat = self.pattern(e, *c, *l);
                    let b = self.arm(body, Self::inner);
                    out.push_str(&if b.contains('\n') { format!("{pat} => {{\n{b}\n}}\n") } else { format!("{pat} => {b},\n") });
                }
                out + "}"
            }
            HKind::Switch(s, arms) => {
                let v = self.val(s);
                let mut out = format!("match {v} {{\n");
                for (pat, body) in self.switch(&s.ty, arms) {
                    let b = self.arm(body, Self::inner);
                    out.push_str(&if b.contains('\n') { format!("{pat} => {{\n{b}\n}}\n") } else { format!("{pat} => {b},\n") });
                }
                out + "}"
            }
            HKind::Truthy(a) => {
                let r = self.rf(a);
                let (some, t) = if let Ty::Opt(t) = &a.ty { (true, &**t) } else { (false, &a.ty) };
                let bool_ = match t {
                    Ty::Union(ts) => {
                        let (n, vs) = self.g.union(ts);
                        ts.iter().zip(vs).find(|(t, _)| t.is(BOOL)).map(|(_, v)| format!("{n}::{v}(false)"))
                    }
                    t if t.is(BOOL) => Some("false".into()),
                    _ => None,
                };
                let falsy = match (some, bool_) {
                    (true, Some(b)) => format!("None | Some({b})"),
                    (true, None) => "None".into(),
                    (false, Some(b)) => b,
                    (false, None) => return format!("{{ {r}; true }}"),
                };
                format!("!matches!({r}, {falsy})")
            }
            HKind::If(c, a, b) => {
                let c = self.val(c);
                let (a, b) = (self.inner(a), self.inner(b));
                let b = if b.starts_with("if ") && one_if(&b) { b } else { braces(&b) };
                format!("if {c} {} else {b}", braces(&a))
            }
            HKind::While { cond, body, do_while, .. } => {
                let endless = matches!(cond.kind, HKind::Bool(true));
                if *do_while {
                    let id = self.uid();
                    self.frames.push(Frame::Loop { id, do_while: true, labelled: false });
                    let b = self.void(body);
                    let label = self.end_loop();
                    let c = atom(self.val(cond));
                    return format!("{label}loop {{\n'body{id}: {{\n{b}\n}}\nif !{c} {{ break; }}\n}}");
                }
                let c = self.val(cond);
                self.begin_loop();
                let b = self.void(body);
                let label = self.end_loop();
                if endless { format!("{label}loop {{\n{b}\n}}") } else { format!("{label}while {c} {{\n{b}\n}}") }
            }
            HKind::Each { kind, args, block } => self.each(*kind, args, block),
            HKind::Block(v) if v.is_empty() => "()".into(),
            HKind::Block(_) => braces(&self.inner(e)),
            HKind::And(a, b) | HKind::Or(a, b) => {
                let and = matches!(e.kind, HKind::And(..));
                // The other side never runs, and may not even make sense for these types
                if matches!(a.kind, HKind::Bool(v) if v != and) {
                    return (!and).to_string();
                }
                let side = |s: &mut Self, x: &HExpr| {
                    let v = s.val(x);
                    // Comparisons bind tighter than `&&`, so only blocks and mixed logic need brackets
                    let plain = !v.contains("&&") && !v.contains("||") && !v.contains('{') && !v.contains(" as ");
                    if plain { v } else { atom(v) }
                };
                let (a, b) = (side(self, a), side(self, b));
                format!("{a} {} {b}", if and { "&&" } else { "||" })
            }
            HKind::Not(a) => match &a.kind {
                HKind::IsSome(x) if matches!(x.ty, Ty::Opt(_)) => format!("{}.is_none()", recv(self.rf(x))),
                _ => format!("!{}", atom(self.val(a))),
            },
            HKind::IsSome(a) if !matches!(a.ty, Ty::Opt(_)) => format!("{{ {}; {} }}", self.val(a), a.ty != Ty::Nil),
            HKind::IsSome(a) => format!("{}.is_some()", recv(self.rf(a))),
            HKind::IsA(a, cs) => {
                let t = self.g.ty(&a.ty);
                let r = self.rf(a);
                let pats: Vec<String> = cs.iter().map(|c| format!("{t}::{}(_)", self.g.variant(*c))).collect();
                format!("matches!({r}, {})", pats.join(" | "))
            }
            HKind::Same(a, b) => {
                if self.g.copy(&a.ty) {
                    let (a, b) = (self.val(a), self.typed(b));
                    return format!("{} == {}", atom(a), atom(b));
                }
                let (a, b) = (self.rf(a), self.rf(b));
                format!("{} == {}", recv(a), recv(b))
            }
            // `T?` where T turned out to be nil or nilable itself is one level, not two
            HKind::Some(a) if a.ty == e.ty => self.val(a),
            HKind::Some(a) => format!("Some({})", self.val(a)),
            HKind::Upcast(a) => {
                let v = self.val(a);
                self.convert(v, &a.ty, &e.ty, true)
            }
            HKind::Narrow(a, safe) => {
                let safe = &(*safe && !self.shared(a));
                let v = self.val(a);
                self.convert(v, &a.ty, &e.ty, *safe)
            }
            HKind::IntToFloat(a) => format!("({} as f64)", self.val(a)),
            HKind::Yield(v) => format!("blk({})", self.list(v)),
            HKind::Lambda { block, captures, uses_self } => self.lambda(block, captures, *uses_self, None),
            HKind::CallProc(f, a) => {
                let f = recv(self.rf(f));
                format!("({f})({})", self.list(a))
            }
            HKind::Return(v) => {
                let v = if v.ty == Ty::Nil && matches!(v.kind, HKind::Nil) { "()".into() } else { self.typed(v) };
                self.leave_return(v, self.frames.len())
            }
            HKind::Break(_) => self.leave_break(self.frames.len()),
            HKind::Next(v) => {
                let v = if matches!(v.kind, HKind::Nil) && v.ty == Ty::Nil { "()".into() } else { self.typed(v) };
                self.leave_next(v, self.frames.len())
            }
            HKind::Raise(v) => {
                // Raising a rescued exception again keeps its original line
                if let HKind::Local(l) = v.kind {
                    if self.local(l).name == "__exc" {
                        let n = self.name(l);
                        return format!("rt::raise_at({n}.clone(), {n}_line.clone())");
                    }
                }
                format!("rt::raise({})", self.val(v))
            }
            HKind::Try { .. } => self.try_(e, e.ty == Ty::Nil),
            HKind::Retry => {
                let id = self.frames.iter().rev().find_map(|f| if let Frame::Retry { id } = f { Some(*id) } else { None });
                format!("continue 'retry{}", id.unwrap())
            }
        }
    }

    fn elem(&mut self, t: &Ty, i: usize) -> String {
        match t {
            Ty::Con(_, a) => self.g.ty(&a[i]),
            _ => "()".into(),
        }
    }

    /// A reference to the value, without copying variables.
    fn rf(&mut self, e: &HExpr) -> String {
        match &e.kind {
            HKind::Local(l) => {
                let v = self.local(*l);
                let n = self.name(*l);
                if v.boxed { format!("&{n}.get()") } else if v.slot && v.hoisted && !v.init_nil { format!("{n}.as_ref().unwrap()") } else { format!("&{n}") }
            }
            HKind::SelfRef => {
                let (n, by_ref) = self.me.clone().unwrap();
                if by_ref { n } else { format!("&{n}") }
            }
            HKind::TupleGet(a, i) => format!("&{}.{i}", recv(self.rf(a))),
            HKind::Narrow(a, true) if !self.shared(a) && matches!(&a.ty, Ty::Opt(t) if **t == e.ty) && !self.g.copy(&e.ty) => {
                format!("{}.as_ref().unwrap()", recv(self.rf(a)))
            }
            _ => {
                let v = self.val(e);
                format!("&{}", atom(v))
            }
        }
    }

    /// `self` argument of a call. A block may change the variable, so copy it then.
    fn receiver(&mut self, m: &HExpr, block: &Option<HBlock>) -> String {
        match &m.kind {
            HKind::Local(l) if block.is_some() && self.local(*l).mutated && !self.g.copy(&m.ty) => {
                let v = self.val(m);
                format!("&{}", atom(v))
            }
            HKind::Narrow(..) if block.is_some() => {
                let v = self.val(m);
                format!("&{}", atom(v))
            }
            _ => self.rf(m),
        }
    }

    fn concat(&mut self, parts: &[HExpr]) -> String {
        let mut f = String::new();
        let mut args = vec![];
        for p in parts {
            match &p.kind {
                HKind::Str(s) => f.push_str(&s.replace('{', "{{").replace('}', "}}")),
                // Numbers format themselves
                HKind::Extern { tpl, args: a, .. } if tpl == "rt::Str::from({self}.to_string())" => {
                    f.push_str("{}");
                    args.push(self.val(&a[0].1));
                }
                _ => {
                    f.push_str("{}");
                    let r = self.rf(p);
                    args.push(r.strip_prefix('&').map(String::from).unwrap_or(r));
                }
            }
        }
        if args.is_empty() {
            return format!("rt::Str::lit({:?})", f.replace("{{", "{").replace("}}", "}"));
        }
        format!("rt::Str::from(format!({f:?}, {}))", args.join(", "))
    }

    /// Does the result of a user's `extern def` go through `ToHesson`?
    fn converts(&self, t: &Ty) -> bool {
        match t {
            Ty::Opt(t) => self.converts(t),
            Ty::Con(ARRAY, a) => self.converts(&a[0]),
            Ty::Con(c, _) => *c < EXCEPTION,
            _ => false,
        }
    }

    /// Render template arguments as (name, owned value, reference).
    fn extern_args(&mut self, tpl: &str, args: &[(String, HExpr)], block: &Option<HBlock>) -> Vec<(String, String, String)> {
        // `a + 1` reads better than `a + 1i64`, and `a` fixes the type
        let infix = args.len() == 2 && tpl.starts_with("{self} ") && !matches!(args[0].1.kind, HKind::Int(_));
        args.iter().map(|(n, a)| {
            let owned = tpl.contains(&format!("{{{n}}}"));
            let refd = tpl.contains(&format!("{{&{n}}}"));
            let v = if !owned { String::new() } else if infix && n != "self" { atom(self.typed(a)) } else { atom(self.val(a)) };
            (n.clone(), v, if refd { self.receiver(a, block) } else { String::new() })
        }).collect()
    }

    /// Convert between a class and its sub- or superclasses, inside options too.
    pub(crate) fn convert(&mut self, v: String, from: &Ty, to: &Ty, safe: bool) -> String {
        match (from, to) {
            _ if from == to => v,
            (Ty::Opt(a), Ty::Opt(b)) => {
                let f = self.convert("v".into(), a, b, safe);
                if f == "v" { v } else { format!("{}.map(|v| {f})", atom(v)) }
            }
            (Ty::Opt(a), _) => {
                let u = if safe { format!("{}.unwrap()", atom(v)) } else { format!("rt::not_nil({v})") };
                self.convert(u, a, to, safe)
            }
            (_, Ty::Opt(b)) if !matches!(from, Ty::Nil) => format!("Some({})", self.convert(v, from, b, safe)),
            (Ty::Union(ts), _) => {
                let (n, vs) = self.g.union(ts);
                let mut arms = vec![];
                for (t, x) in ts.iter().zip(vs) {
                    if self.possible(t, to) {
                        arms.push(format!("{n}::{x}(v) => {},", self.convert("v".into(), t, to, safe)));
                    }
                }
                if arms.len() < ts.len() {
                    arms.push(if safe { "_ => unreachable!(),".into() } else { format!("_ => rt::cast_failed({:?}),", self.g.type_name(to)) });
                }
                format!("match {v} {{ {} }}", arms.join(" "))
            }
            (_, Ty::Union(ts)) => {
                let (n, vs) = self.g.union(ts);
                let near = |t: &Ty| matches!((from, t), (Ty::Con(c, _) | Ty::Exact(c, _), Ty::Con(d, _)) if c == d);
                let i = ts.iter().position(|t| t == from).or_else(|| ts.iter().position(near)).or_else(|| ts.iter().position(|t| self.possible(from, t)));
                let Some(i) = i else { return v };
                format!("{n}::{}({})", vs[i], self.convert(v, from, &ts[i], safe))
            }
            (Ty::Tuple(a), Ty::Tuple(b)) if a.len() == b.len() => {
                let parts: Vec<String> = a.iter().zip(b).enumerate().map(|(i, (a, b))| self.convert(format!("v.{i}"), a, b, safe)).collect();
                format!("{{ let v = {v}; ({}{}) }}", parts.join(", "), if parts.len() == 1 { "," } else { "" })
            }
            (Ty::Con(INT, _), Ty::Con(FLOAT, _)) => format!("({v} as f64)"),
            (Ty::Exact(c, _), Ty::Con(d, _)) => {
                let t = self.g.ty(to);
                if self.g.p.is_poly(*d) { format!("{t}::{}({v})", self.g.variant(*c)) } else { v }
            }
            (Ty::Con(c, _), Ty::Con(d, _)) if c != d => {
                let (cp, dp) = (self.g.p.is_poly(*c), self.g.p.is_poly(*d));
                let (f, t) = (self.g.ty(from), self.g.ty(to));
                if !cp {
                    return if dp { format!("{t}::{}({v})", self.g.variant(*c)) } else { v };
                }
                let into = self.g.p.concrete(*d);
                let from_c = self.g.p.concrete(*c);
                let mut arms = vec![];
                for x in from_c.iter().filter(|x| into.contains(x)) {
                    let n = self.g.variant(*x);
                    arms.push(if dp { format!("{f}::{n}(v) => {t}::{n}(v),") } else { format!("{f}::{n}(v) => v,") });
                }
                if arms.len() < from_c.len() {
                    arms.push(if safe { "_ => unreachable!(),".into() } else { format!("_ => rt::cast_failed({:?}),", self.g.p.classes[*d].name) });
                }
                format!("match {v} {{ {} }}", arms.join(" "))
            }
            _ => v,
        }
    }

    /// A variable that a stored block may change between the test and this use
    fn shared(&self, e: &HExpr) -> bool {
        matches!(e.kind, HKind::Local(l) if self.local(l).boxed)
    }

    /// Can a value of type `a` be one of type `b`?
    fn possible(&self, a: &Ty, b: &Ty) -> bool {
        match (a, b) {
            _ if a == b => true,
            (Ty::Opt(a), Ty::Opt(b)) => self.possible(a, b),
            (_, Ty::Opt(b)) => self.possible(a, b),
            (_, Ty::Union(ts)) => ts.iter().any(|t| self.possible(a, t)),
            (Ty::Tuple(a), Ty::Tuple(b)) => a.len() == b.len() && a.iter().zip(b).all(|(a, b)| self.possible(a, b)),
            (Ty::Con(INT, _), Ty::Con(FLOAT, _)) => true,
            (Ty::Con(c, x) | Ty::Exact(c, x), Ty::Con(d, y) | Ty::Exact(d, y)) => {
                if c == d { x == y } else {
                    *c >= EXCEPTION && *d >= EXCEPTION && {
                        let to = self.g.p.concrete(*d);
                        self.g.p.concrete(*c).iter().any(|c| to.contains(c))
                    }
                }
            }
            _ => false,
        }
    }

    /// Patterns for the arms of a `Switch`.
    fn switch<'h>(&mut self, on: &Ty, arms: &'h [(Ty, LocalId, HExpr)]) -> Vec<(String, &'h HExpr)> {
        let mut out: Vec<(String, &HExpr)> = vec![];
        let mut seen: Vec<&Ty> = vec![];
        for (t, l, body) in arms {
            // Two types that turned out to be the same
            if seen.contains(&t) {
                continue;
            }
            seen.push(t);
            let n = self.name(*l);
            self.declared.insert(*l);
            let Ty::Union(ts) = on else { return vec![(n, body)] };
            let (e, vs) = self.g.union(ts);
            if let Some(i) = ts.iter().position(|u| u == t) {
                out.push((format!("{e}::{}({n})", vs[i]), body));
            }
        }
        out
    }

    fn pattern(&mut self, m: &HExpr, c: ClassId, l: LocalId) -> String {
        let HKind::Match(s, _) = &m.kind else { unreachable!() };
        let t = self.g.ty(&s.ty);
        let n = self.name(l);
        self.declared.insert(l);
        format!("{t}::{}({n})", self.g.variant(c))
    }

    // ---- blocks ----

    /// Parameters of a block or lambda, and lines that must start its body.
    fn block_params(&mut self, b: &HBlock, types: bool) -> (Vec<String>, String) {
        let mut ps = vec![];
        let mut pre = String::new();
        for (l, t) in b.params.iter().zip(&b.ptys) {
            if self.g.no_self(t) {
                continue;
            }
            let v = self.local(*l);
            let n = self.name(*l);
            self.declared.insert(*l);
            let m = if v.mutated && !v.boxed { "mut " } else { "" };
            ps.push(if types { format!("{m}{n}: {}", self.g.ty(t)) } else { format!("{m}{n}") });
            if v.boxed {
                pre.push_str(&format!("let {n} = rt::Shared::new({n});\n"));
            }
        }
        (ps, pre)
    }

    /// The body of a block in braces. If it is on other lines than the call, then also in Rust,
    /// because a Rust line stands for one line of the program.
    fn lines(&self, b: &HBlock, body: &str) -> String {
        let line = |s| self.g.p.sm.line_col(self.g.p.sm.origin(s)).0;
        let first = if let HKind::Block(v) = &b.body.kind { v.first().map_or(b.span, |e| e.span) } else { b.body.span };
        if body.is_empty() || line(first) == line(b.span) { braces(body) } else { format!("{{\n{body}\n}}") }
    }

    /// Give the body of a block its own `self`, if it has one. Returns the one around it.
    fn enter_self(&mut self, b: &HBlock) -> (Option<(String, bool)>, Option<Ty>) {
        let old = (self.me.clone(), self.me_ty.clone());
        if let Some(l) = b.me {
            self.me = Some((self.name(l), false));
            let Some(Ty::Con(_, a)) = b.ptys.first() else { unreachable!() };
            self.me_ty = Some(a[0].clone());
        }
        old
    }

    /// `action` on the variables of `self`, whatever subclass it is.
    fn field(&mut self, action: &str) -> String {
        let me = self.me.clone().unwrap().0;
        match &self.me_ty {
            Some(t @ Ty::Con(c, _)) if self.g.p.is_poly(*c) => {
                let (t, c) = (t.clone(), *c);
                let e = self.g.ty(&t);
                let arms: Vec<String> = self.g.p.concrete(c).into_iter().map(|d| format!("{e}::{}(it) => it.{action}", self.g.variant(d))).collect();
                format!("(match &{me} {{ {} }})", arms.join(", "))
            }
            _ => format!("{me}.{action}"),
        }
    }

    /// Generate a call that may take a block, handling `break` and `return` out of it.
    fn with_block(&mut self, block: &Option<HBlock>, call: impl FnOnce(&mut Self, Option<String>) -> String) -> String {
        let Some(b) = block else { return call(self, None) };
        if b.scope == usize::MAX {
            // Never called; the parameter types come from the method
            return call(self, Some("|| ()".into()));
        }
        let id = self.uid();
        let ret = self.g.ty(&b.ret);
        self.frames.push(Frame::Closure { id, ret: ret.clone(), returns: false, breaks: false });
        let (ps, pre) = self.block_params(b, true);
        let outer = self.enter_self(b);
        let body = if matches!(b.ret, Ty::Nil | Ty::Void) { self.void(&b.body) } else { self.inner(&b.body) };
        (self.me, self.me_ty) = outer;
        let body = pre + &self.hoist(b.scope, body);
        let Some(Frame::Closure { returns, breaks, .. }) = self.frames.pop() else { unreachable!() };
        let arrow = if ret == "()" { String::new() } else { format!(" -> {ret}") };
        let code = self.lines(b, &body);
        let s = call(self, Some(format!("|{}|{arrow} {code}", ps.join(", "))));
        if !returns && !breaks {
            return s;
        }
        let mut out = format!("{{\nlet esc{id} = rt::Escape::new();\n");
        if returns {
            let r = self.outer_ret(self.frames.len());
            out.push_str(&format!("let mut ret{id}: Option<{r}> = None;\n"));
        }
        out.push_str(&format!("match esc{id}.run(|| {s}) {{\n"));
        match &b.brk {
            Some((l, ok, broken)) => {
                let n = self.name(*l);
                self.declared.insert(*l);
                let (ok, broken) = (self.val(ok), self.val(broken));
                out.push_str(&format!("Ok({n}) => {ok},\nErr(rt::BREAK) => {broken},\n"));
            }
            None => out.push_str("Ok(v) => v,\n"),
        }
        if returns {
            let r = self.leave_return(format!("ret{id}.unwrap()"), self.frames.len());
            out.push_str(&format!("Err(_) => {r},\n"));
        } else {
            out.push_str("Err(_) => unreachable!(),\n");
        }
        out + "}\n}"
    }

    fn each(&mut self, kind: LoopKind, args: &[HExpr], b: &HBlock) -> String {
        let a: Vec<String> = match kind {
            // The runtime iterators keep their own handle on the collection
            LoopKind::Array | LoopKind::ArrayIndex | LoopKind::Hash => vec![recv(self.rf(&args[0]))],
            _ => args.iter().map(|a| self.val(a)).collect(),
        };
        self.begin_loop();
        let (ps, pre) = self.block_params(b, false);
        let body = self.void(&b.body);
        let body = pre + &self.hoist(b.scope, body);
        let label = self.end_loop();
        let p = ps.first().cloned().unwrap_or("_".into());
        let head = match kind {
            LoopKind::Loop => return format!("{label}loop {{\n{body}\n}}"),
            LoopKind::Times => format!("for {p} in 0..{}", a[0]),
            LoopKind::Upto => format!("for {p} in {}..={}", atom(a[0].clone()), atom(a[1].clone())),
            LoopKind::Downto => format!("for {p} in ({}..={}).rev()", atom(a[1].clone()), atom(a[0].clone())),
            LoopKind::Step => format!("for {p} in rt::step({}, {}, {})", a[0], a[1], a[2]),
            LoopKind::Range => match &args[0].kind {
                HKind::Range(x, y, excl) => {
                    let (x, y) = (atom(self.val(x)), atom(self.val(y)));
                    format!("for {p} in {x}{}{y}", if *excl { ".." } else { "..=" })
                }
                _ => format!("for {p} in {}.iter()", atom(a[0].clone())),
            },
            LoopKind::RangeStep => format!("for {p} in {{ let r = {}; rt::step(r.lo, r.last(), {}) }}", a[0], a[1]),
            LoopKind::Array => format!("for {p} in {}.iter()", a[0]),
            LoopKind::ArrayIndex => {
                let i = ps.get(1).cloned().unwrap_or("_".into());
                format!("for ({i}, {p}) in (0i64..).zip({}.iter())", a[0])
            }
            LoopKind::Hash => match ps.get(1) {
                Some(v) => format!("for ({p}, {v}) in {}.iter()", a[0]),
                None => format!("for {p} in {}.iter()", a[0]),
            },
        };
        format!("{label}{head} {{\n{body}\n}}")
    }

    /// `portable`: together with code that makes the same block again, from copies.
    fn lambda(&mut self, b: &HBlock, captures: &[LocalId], uses_self: bool, portable: Option<&Ty>) -> String {
        let mut copies = String::new();
        let mut pre = String::new();
        // Variables that can lead back to this block go where the search for circles finds them
        let ring = self.g.cycles.block(self.g.p, &Ty::Proc(b.ptys.clone(), Box::new(b.ret.clone()))).filter(|_| portable.is_none());
        let mut held: Vec<(String, String)> = vec![];
        let old = (self.me.clone(), self.me_ty.clone());
        if let (true, Some((n, _))) = (uses_self, &old.0) {
            pre.push_str(&format!("let this = {n}.clone();\n"));
            copies.push_str("let this = rt::parallel::Carry::carry(&this, m);\n");
            self.me = Some(("this".into(), false));
            let t = self.me_ty.clone().or_else(|| self.body.self_ty(self.g.p));
            if let Some(s) = t.zip(ring).and_then(|(t, r)| self.g.tracer(&t, r)) {
                held.push(("this".into(), s));
            }
        }
        for l in captures {
            let v = self.local(*l);
            let n = self.name(*l);
            if v.boxed || (v.slot && v.hoisted && !v.init_nil) || !self.g.copy(&v.ty) {
                pre.push_str(&format!("let {n} = {n}.clone();\n"));
                copies.push_str(&format!("let {n} = rt::parallel::Carry::carry(&{n}, m);\n"));
                if let Some(r) = ring.filter(|_| v.boxed || !v.slot) {
                    let s = if !v.boxed {
                        self.g.tracer(&v.ty, r)
                    } else if self.g.cycles.shared(self.g.p, &v.ty, r) {
                        Some(format!("x.trace(t, |x, t| {{\n{}\n}});", self.g.tracer(&v.ty, r).unwrap_or_default()))
                    } else {
                        None
                    };
                    held.extend(s.map(|s| (n.clone(), s)));
                }
                if portable.is_some() {
                    let t = self.local(*l).ty.clone();
                    self.g.carry(&t);
                }
            }
        }
        let ret = self.g.ty(&b.ret);
        let ty = self.g.ty(&Ty::Proc(b.ptys.clone(), Box::new(b.ret.clone())));
        let frames = std::mem::replace(&mut self.frames, vec![Frame::Lambda { ret: ret.clone() }]);
        let (ps, bind) = self.block_params(b, true);
        self.enter_self(b);
        let body = if matches!(b.ret, Ty::Nil | Ty::Void) { self.void(&b.body) } else { self.inner(&b.body) };
        let body = bind + &self.hoist(b.scope, body);
        self.frames = frames;
        (self.me, self.me_ty) = old;
        let arrow = if ret == "()" { String::new() } else { format!(" -> {ret}") };
        let names: String = held.iter().map(|(n, _)| format!("{n}, ")).collect();
        let body = if held.is_empty() { body } else { format!("let ({names}) = held.get();\n{body}") };
        let code = self.lines(b, &body);
        let mut f = format!("Rc::new(move |{}|{arrow} {code}) as {ty}", ps.join(", "));
        if !held.is_empty() {
            let look: Vec<String> = held.iter().enumerate().map(|(i, (_, s))| format!("{{\nlet x = &x.{i};\n{s}\n}}")).collect();
            f = format!("rt::heap::block(({names}), |x, t| {{\n{}\n}}, move |held| {f})", look.join("\n"));
        }
        if let Some(of) = portable {
            b.ptys.iter().chain([&b.ret, of]).for_each(|t| self.g.carry(t));
            let gone: Vec<&str> = ps.iter().map(|_| "_").collect();
            return format!("{{\n{pre}rt::parallel::portable(Rc::new(move |m: &mut rt::parallel::Memo| -> {ty} {{\n{copies}{f}\n}}), Rc::new(|{}| -> {ret} {{ unreachable!() }}) as {ty})\n}}", gone.join(", "));
        }
        if pre.is_empty() { format!("({f})") } else { format!("{{\n{pre}{f}\n}}") }
    }

    // ---- leaving ----

    /// What `return` gives back, seen from below frame `n`.
    fn outer_ret(&self, n: usize) -> String {
        self.frames[..n].iter().rev().find_map(|f| if let Frame::Lambda { ret } = f { Some(ret.clone()) } else { None }).unwrap_or(self.ret.clone())
    }
    /// What `next` gives back.
    fn next_ty(&self, n: usize) -> String {
        for f in self.frames[..n].iter().rev() {
            match f {
                Frame::Loop { .. } => return "()".into(),
                Frame::Closure { ret, .. } | Frame::Lambda { ret } => return ret.clone(),
                Frame::Try { .. } | Frame::Retry { .. } => {}
            }
        }
        "()".into()
    }

    fn leave_return(&mut self, v: String, n: usize) -> String {
        for i in (0..n).rev() {
            match &mut self.frames[i] {
                Frame::Loop { .. } | Frame::Retry { .. } => {}
                Frame::Lambda { .. } => break,
                Frame::Try { used } => {
                    used[0] = true;
                    return format!("return rt::Flow::Return({v})");
                }
                Frame::Closure { id, returns, .. } => {
                    *returns = true;
                    return format!("{{ ret{id} = Some({v}); esc{id}.leave(rt::RETURN) }}");
                }
            }
        }
        if v == "()" { "return".into() } else { format!("return {v}") }
    }

    /// What `break` and `next` below frame `n` belong to, and whether a `begin` with
    /// `retry` is in between. That one is a loop in Rust, so the target needs a label.
    fn target(&mut self, n: usize) -> (Option<Target<'_>>, bool) {
        let i = self.frames[..n].iter().rposition(|f| !matches!(f, Frame::Retry { .. }));
        let across = i.is_some_and(|i| i + 1 < n);
        let f = i.and_then(|i| self.frames.get_mut(i));
        match f {
            Some(Frame::Loop { id, do_while, labelled }) => {
                *labelled |= across;
                (Some(Target::Loop { id: *id, do_while: *do_while, label: *labelled }), across)
            }
            f => (f.map(Target::Other), across),
        }
    }
    fn begin_loop(&mut self) {
        let id = self.uid();
        self.frames.push(Frame::Loop { id, do_while: false, labelled: false });
    }
    /// Closes a loop and returns its label, if it needs one.
    fn end_loop(&mut self) -> String {
        match self.frames.pop() {
            Some(Frame::Loop { id, labelled: true, .. }) => format!("'loop{id}: "),
            _ => String::new(),
        }
    }

    fn leave_break(&mut self, n: usize) -> String {
        match self.target(n) {
            (Some(Target::Loop { label: true, id, .. }), _) => format!("break 'loop{id}"),
            (Some(Target::Loop { .. }), _) => "break".into(),
            (Some(Target::Other(Frame::Try { used })), _) => {
                used[1] = true;
                "return rt::Flow::Break".into()
            }
            (Some(Target::Other(Frame::Closure { id, breaks, .. })), _) => {
                *breaks = true;
                format!("esc{id}.leave(rt::BREAK)")
            }
            _ => unreachable!("the checker rejects a stray `break`"),
        }
    }

    fn leave_next(&mut self, v: String, n: usize) -> String {
        match self.target(n) {
            (Some(Target::Loop { do_while: true, id, .. }), _) => format!("break 'body{id}"),
            (Some(Target::Loop { id, .. }), true) => format!("continue 'loop{id}"),
            (Some(Target::Loop { .. }), _) => "continue".into(),
            (Some(Target::Other(Frame::Try { used })), _) => {
                used[2] = true;
                format!("return rt::Flow::Next({v})")
            }
            _ => if v == "()" { "return".into() } else { format!("return {v}") },
        }
    }

    /// Run code in a closure passed to `how`, letting `return` and friends through.
    /// `finish` turns the call into a plain value.
    fn guarded(&mut self, ty: &str, code: impl FnOnce(&mut Self) -> String, finish: impl FnOnce(&mut Self, String) -> String) -> String {
        self.frames.push(Frame::Try { used: [false; 3] });
        let body = code(self);
        let Some(Frame::Try { used }) = self.frames.pop() else { unreachable!() };
        let n = self.frames.len();
        if used == [false; 3] {
            let arrow = if ty == "()" { String::new() } else { format!(" -> {ty}") };
            return finish(self, format!("||{arrow} {{\n{body}\n}}"));
        }
        let (r, x) = (self.outer_ret(n), self.next_ty(n));
        let call = finish(self, format!("|| -> rt::Flow<{ty}, {r}, {x}> {{\nrt::Flow::Value({{\n{body}\n}})\n}}"));
        let mut out = format!("match {call} {{\nrt::Flow::Value(v) => v,\n");
        if used[0] {
            out.push_str(&format!("rt::Flow::Return(v) => {},\n", self.leave_return("v".into(), n)));
        }
        if used[1] {
            out.push_str(&format!("rt::Flow::Break => {},\n", self.leave_break(n)));
        }
        if used[2] {
            out.push_str(&format!("rt::Flow::Next(v) => {},\n", self.leave_next("v".into(), n)));
        }
        if used != [true; 3] {
            out.push_str("_ => unreachable!(),\n");
        }
        out + "}"
    }

    fn try_(&mut self, e: &HExpr, void: bool) -> String {
        let HKind::Try { body, else_, exc, handler, ensure, retry } = &e.kind else { unreachable!() };
        let void = void || matches!(e.ty, Ty::Nil | Ty::Never);
        let ty = if void { "()".to_string() } else { self.g.ty(&e.ty) };
        let run = |s: &mut Self, x: &HExpr| if void { s.void(x) } else { s.inner(x) };
        let rescued = |s: &mut Self| -> String {
            let Some(h) = handler else {
                return run(s, body);
            };
            // With an `else`, the body's own value is not used
            let bt = if else_.is_some() { "()".to_string() } else { ty.clone() };
            let caught = s.uid();
            let v = s.guarded(&bt, |s| if else_.is_some() { s.void(body) } else { run(s, body) }, |_, c| format!("rt::catch({c})"));
            // `guarded` matched on the flow of a value; here it is inside `Ok`
            let (head, arms) = split_match(&v);
            let ok = match else_ {
                Some(x) => run(s, x),
                None => "v".into(),
            };
            let n = s.name(*exc);
            s.declared.insert(*exc);
            let et = s.g.ty(&Ty::Con(EXCEPTION, vec![]));
            let wrap = s.g.target(s.g.p.wrap_error.unwrap()).name;
            let keep = s.g.target(s.g.p.keep_trace.unwrap()).name;
            let h = run(s, h);
            let arms = match arms {
                None => format!("Ok(v) => {{\n{ok}\n}}\n"),
                Some(a) => a.iter().map(|(p, x)| {
                    if p.contains("Value") { format!("Ok(rt::Flow::Value(v)) => {{\n{ok}\n}}\n") } else if p == "_" { "Ok(_) => unreachable!(),\n".into() } else { format!("Ok({p}) => {x},\n") }
                }).collect(),
            };
            format!("match {head} {{\n{arms}Err(caught{caught}) => {{\nlet ({n}, {n}_line) = caught{caught}.exception::<{et}>({wrap});\n{keep}({n}.clone(), {n}_line.clone());\n{h}\n}}\n}}")
        };
        let rescued = |s: &mut Self| -> String {
            if !retry {
                return rescued(s);
            }
            let id = s.uid();
            s.frames.push(Frame::Retry { id });
            let v = rescued(s);
            s.frames.pop();
            format!("'retry{id}: loop {{\nbreak 'retry{id} {{\n{v}\n}}\n}}")
        };
        let mut out = match ensure {
            None if handler.is_none() => braces(&rescued(self)),
            None => rescued(self),
            Some(x) => {
                let id = self.uid();
                let after = self.void(x);
                let mut call = String::new();
                let v = self.guarded(&ty, rescued, |_, c| {
                    call = c;
                    format!("rt::resume(done{id})")
                });
                format!("{{\nlet done{id} = rt::attempt({call});\n{after}\n{v}\n}}")
            }
        };
        if e.ty == Ty::Never {
            out = format!("{{\n{out};\nunreachable!()\n}}");
        }
        out
    }
}

/// Take apart the text made by `guarded`: the matched value and its arms.
fn split_match(v: &str) -> (String, Option<Vec<(String, String)>>) {
    let Some(i) = v.rfind(" {\nrt::Flow::Value(v) => v,\n").filter(|_| v.starts_with("match ")) else {
        return (v.to_string(), None);
    };
    let head = v["match ".len()..i].to_string();
    let arms = v[i + 3..v.len() - 2].lines().map(|l| {
        let (p, x) = l.split_once(" => ").unwrap();
        (p.to_string(), x.trim_end_matches(',').to_string())
    }).collect();
    (head, Some(arms))
}

/// Is this text a single `if` statement (possibly with `else`)?
fn one_if(s: &str) -> bool {
    let mut depth = 0i32;
    let mut lines = s.lines().peekable();
    while let Some(l) = lines.next() {
        let mut q = false;
        let mut prev = ' ';
        for c in l.chars() {
            match c {
                '"' if prev != '\\' => q = !q,
                '{' | '(' | '[' if !q => depth += 1,
                '}' | ')' | ']' if !q => depth -= 1,
                _ => {}
            }
            prev = c;
        }
        if depth == 0 && lines.peek().is_some() {
            return false;
        }
    }
    true
}

/// Substitute `{name}`, `{&name}` and `{block}` in a template.
fn fill(tpl: &str, args: &[(String, String, String)], block: Option<&str>) -> String {
    let mut out = String::new();
    let mut rest = tpl;
    while let Some(i) = rest.find('{') {
        out.push_str(&rest[..i]);
        let tail = &rest[i + 1..];
        if let Some(j) = tail.find('}') {
            let key = &tail[..j];
            let after = &tail[j + 1..];
            let (by_ref, n) = key.strip_prefix('&').map_or((false, key), |n| (true, n));
            if key == "block" {
                out.push_str(block.unwrap_or("|| ()"));
                rest = after;
                continue;
            }
            if let Some(a) = args.iter().find(|a| a.0 == n) {
                let v = if by_ref { a.2.clone() } else { a.1.clone() };
                out.push_str(&if by_ref && after.starts_with('.') { recv(v) } else { v });
                rest = after;
                continue;
            }
        }
        out.push('{');
        rest = tail;
    }
    out + rest
}

/// Count how often each local occurs.
fn count(e: &HExpr, n: &mut HashMap<LocalId, usize>) {
    let blk = |b: &HBlock, n: &mut HashMap<LocalId, usize>| {
        count(&b.body, n);
        if let Option::Some((_, a, c)) = &b.brk {
            count(a, n);
            count(c, n);
        }
    };
    use HKind::*;
    match &e.kind {
        Local(l) => *n.entry(*l).or_default() += 1,
        Nil | Bool(_) | Int(_) | Float(_) | Str(_) | Sym(_) | SelfRef | IVar(_) | Global(_) | Retry => {}
        Concat(v) | Array(v) | Tuple(v) | Block(v) | Yield(v) => v.iter().for_each(|e| count(e, n)),
        Hash(v) => v.iter().for_each(|(k, v)| {
            count(k, n);
            count(v, n)
        }),
        Range(a, b, _) | And(a, b) | Or(a, b) | Same(a, b) => {
            count(a, n);
            count(b, n)
        }
        TupleGet(a, _) | SetLocal(_, a) | SetIVar(_, a) | SetGlobal(_, a) | Not(a) | IsSome(a) | Truthy(a) | IsA(a, _) | Some(a) | Upcast(a) | Narrow(a, _)
        | IntToFloat(a) | Return(a) | Break(a) | Next(a) | Raise(a) => count(a, n),
        Call(_, s, a, b) => {
            s.iter().for_each(|e| count(e, n));
            a.iter().flatten().for_each(|e| count(e, n));
            b.iter().for_each(|b| blk(b, n));
        }
        New(_, a, b) => {
            a.iter().flatten().for_each(|e| count(e, n));
            b.iter().for_each(|b| blk(b, n));
        }
        Extern { tpl, args, block, .. } => {
            for (k, a) in args {
                // A template may repeat an argument
                for _ in 0..tpl.matches(&format!("{{{k}}}")).count().max(1) {
                    count(a, n);
                }
            }
            block.iter().for_each(|b| blk(b, n));
        }
        Match(s, arms) => {
            count(s, n);
            arms.iter().for_each(|(_, _, e)| count(e, n));
        }
        Switch(s, arms) => {
            count(s, n);
            arms.iter().for_each(|(_, _, e)| count(e, n));
        }
        If(c, a, b) => {
            count(c, n);
            count(a, n);
            count(b, n)
        }
        While { cond, body, .. } => {
            count(cond, n);
            count(body, n)
        }
        Each { args, block, .. } => {
            args.iter().for_each(|e| count(e, n));
            blk(block, n);
        }
        Lambda { block, .. } => blk(block, n),
        CallProc(f, a) => {
            count(f, n);
            a.iter().for_each(|e| count(e, n));
        }
        Try { body, else_, handler, ensure, .. } => {
            count(body, n);
            [else_, handler, ensure].into_iter().flatten().for_each(|e| count(e, n));
        }
    }
}
