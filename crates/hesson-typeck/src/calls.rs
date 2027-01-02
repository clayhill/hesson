//! Method lookup, overloads and calls.
use crate::hir::*;
use crate::infer::*;
use crate::program::{closest, err, reads_json, Checker, State, Stop, R};
use hesson_macro::Val;
use hesson_syntax::ast::*;
use hesson_syntax::{Diag, Span};
use std::collections::HashMap;
use std::rc::Rc;
use ExprKind as K;

/// An argument that may already have been inferred.
#[derive(Clone)]
pub enum AVal {
    Ast(Expr),
    Done(HExpr),
}

#[derive(Clone)]
pub struct CArg {
    name: Option<String>,
    splat: bool,
    val: AVal,
}

/// Everything about a call except its receiver.
#[derive(Clone)]
pub struct CallSite<'a> {
    name: String,
    args: Vec<CArg>,
    block: Option<&'a Block>,
    sp: Span,
    nsp: Span,
    /// Receiver is `self`, so private methods are allowed
    own: bool,
}

/// A method, the class it was found in, and that class's type arguments.
type Cand = (Rc<Def>, Option<ClassId>, Vec<Ty>);

enum Slot1 {
    Default,
    One(usize),
    Splat(Vec<usize>),
    /// `f(*list)`
    Spread(usize),
    /// `**options`: the arguments that become its keys
    Named(Vec<usize>),
}

fn bx(h: HExpr) -> Box<HExpr> {
    Box::new(h)
}
pub fn seq(set: Option<HExpr>, h: HExpr) -> HExpr {
    match set {
        None => h,
        Some(s) => {
            let (t, sp) = (h.ty.clone(), h.span);
            hx(HKind::Block(vec![s, h]), t, sp)
        }
    }
}

impl Checker {
    // ---- entry points ----

    pub fn call(&mut self, fx: &mut Fx, c: &Call, w: Want, sp: Span) -> R<HExpr> {
        let Some(r) = &c.recv else {
            return self.call_name(fx, &c.name, c.name_span, &c.args, c.block.as_ref(), w, sp);
        };
        // `block.call(x)` in a method that takes `&block`
        if let (K::Ident(n), "call") = (&r.kind, c.name.as_str()) {
            let own = fx.def.as_ref().is_some_and(|d| !self.keeps_block(d) && d.block.as_ref().is_some_and(|b| b.name == *n));
            if own && fx.find(n).is_none() {
                let mut args = vec![];
                for a in &c.args {
                    args.push(self.val(fx, &a.value)?);
                }
                self.uses_block(fx, w);
                return self.yield_(fx, args, sp);
            }
        }
        // Only a proc can be called like this, unless the program has a `call` method of its own
        if c.name == "call" && matches!(r.kind, K::Ident(_)) && !self.classes.iter().any(|k| k.defs.iter().any(|d| d.name == "call")) {
            let f = self.val(fx, r)?;
            if let (Ty::Var(_), Err(Stop::Stuck(_))) = (self.shallow(&f.ty), self.known(&f.ty, sp)) {
                let p = c.args.iter().map(|_| self.fresh()).collect();
                let t = Ty::Proc(p, Box::new(self.fresh()));
                self.unify(&f.ty, &t);
            }
        }
        // `reduce(:+)` means `reduce { |a, b| a + b }`
        if matches!(c.name.as_str(), "reduce" | "inject") && c.block.is_none() {
            if let Some(K::Sym(op)) = c.args.last().map(|a| &a.value.kind) {
                let id = |n: &str| Expr::new(K::Ident(n.into()), sp);
                let arg = Arg { name: None, splat: false, value: id("b") };
                let body = Call { recv: Some(id("a")), name: op.clone(), name_span: c.name_span, args: vec![arg], block: None, safe: false };
                let params = ["a", "b"].map(|n| (Pat::Name(n.into(), sp), None)).to_vec();
                let mut c = c.clone();
                c.args.pop();
                c.block = Some(Block { params, body: vec![Expr::new(K::Call(Box::new(body)), sp)], forward: None, span: sp });
                return self.call(fx, &c, w, sp);
            }
        }
        if let K::Call(k) = &r.kind {
            if k.name == "class" && k.args.is_empty() && k.block.is_none() && !k.safe {
                if let Some(h) = self.class_send(fx, k, c, sp)? {
                    return Ok(h);
                }
            }
        }
        let lenient = std::mem::take(&mut fx.lenient);
        // These accept nil, so they need the value as it is
        fx.raw = c.safe || matches!(c.name.as_str(), "nil?" | "==" | "to_s" | "inspect" | "not_nil!" | "try");
        let recv = self.val(fx, r);
        let site = CallSite {
            name: c.name.clone(),
            args: self.spread(fx, &c.args)?,
            block: c.block.as_ref(),
            sp,
            nsp: c.name_span,
            own: matches!(r.kind, K::SelfRef),
        };
        let recv = match (recv, &r.kind) {
            // `bus.on { |x| ... }.fire(1)`: the rest of the chain may tell what `x` is
            (Err(Stop::Stuck(d)), K::Call(k)) => {
                if let Some(t) = self.made(fx, k.name_span) {
                    let r = hx(HKind::SelfRef, t, sp);
                    self.attempt(fx, &mut |s, fx| s.send(fx, r.clone(), &site))?;
                }
                return Err(Stop::Stuck(d));
            }
            (r, _) => r?,
        };
        // `while x = list.pop`, `h[k] || 0`, `if list.first`: where nil is dealt with at once,
        // use the version that returns nil instead of raising
        if lenient && c.block.is_none() && !self.sm.file(self.sm.origin(c.name_span).file).internal {
            if let Ty::Con(k, _) = self.shallow(&recv.ty) {
                let soft = match (k, c.name.as_str(), c.args.len()) {
                    (HASH, "[]", 1) => Some("__get"),
                    (ARRAY | STR, "[]", 1) if !matches!(c.args[0].value.kind, K::Range(..)) => Some("[]?"),
                    (ARRAY, "first", 0) => Some("first?"),
                    (ARRAY, "last", 0) => Some("last?"),
                    (ARRAY, "pop", 0) => Some("pop?"),
                    (ARRAY, "shift", 0) => Some("shift?"),
                    (ARRAY, "min", 0) => Some("min?"),
                    (ARRAY, "max", 0) => Some("max?"),
                    _ => None,
                };
                if let Some(n) = soft {
                    let site = CallSite { name: n.into(), own: true, ..site };
                    if c.safe {
                        return self.safe_nav(fx, recv, sp, &mut |s, fx, r| s.send(fx, r, &site));
                    }
                    // An index that is a range or unknown only fits the ordinary method
                    return self.send(fx, recv, &site);
                }
            }
        }
        if c.safe {
            return self.safe_nav(fx, recv, sp, &mut |s, fx, r| s.send(fx, r, &site));
        }
        self.send(fx, recv, &site)
    }

    /// `self.class.columns`: a class method of whatever class the object has.
    fn class_send(&mut self, fx: &mut Fx, k: &Call, c: &Call, sp: Span) -> R<Option<HExpr>> {
        let class = self.by_name["Class"];
        if c.safe || !self.find_defs(class, &[], &c.name, false).is_empty() || matches!(c.name.as_str(), "nil?" | "==" | "class") {
            return Ok(None);
        }
        let site = CallSite { name: c.name.clone(), args: self.spread(fx, &c.args)?, block: c.block.as_ref(), sp, nsp: c.name_span, own: false };
        let own = k.recv.as_ref().is_none_or(|r| matches!(r.kind, K::SelfRef));
        if own {
            match fx.self_ty.clone() {
                _ if fx.on_self => return Ok(None),
                Some(Ty::Exact(c, a)) => return self.send(fx, hnil_meta(Ty::Con(c, a), sp), &site).map(Some),
                _ => {}
            }
        }
        let recv = match &k.recv {
            Some(r) => self.val(fx, r)?,
            None => self.self_val(fx, sp)?,
        };
        let Ty::Con(c, a) = self.known(&recv.ty, recv.span)? else { return Ok(None) };
        if c == OBJECT {
            return Ok(None);
        }
        if self.is_poly(c) {
            return self.dispatch(fx, recv, c, &a, sp, &mut |s, fx, h| {
                let t = s.value_ty(&h.ty);
                s.send(fx, hnil_meta(t, sp), &site)
            }).map(Some);
        }
        let h = self.send(fx, hnil_meta(Ty::Con(c, a), sp), &site)?;
        Ok(Some(if simple(&recv) { h } else { seq(Some(recv), h) }))
    }

    /// Arguments as the call sees them: `f(*pair)` passes the items of a tuple one by one.
    pub fn spread(&mut self, fx: &mut Fx, args: &[Arg]) -> R<Vec<CArg>> {
        let mut out = vec![];
        for a in args {
            let val = AVal::Ast(a.value.clone());
            if a.splat && matches!(a.value.kind, K::Ident(_) | K::IVar(_)) {
                let h = self.val(fx, &a.value)?;
                if let Ty::Tuple(ts) = self.shallow(&h.ty) {
                    for (i, t) in ts.into_iter().enumerate() {
                        let item = hx(HKind::TupleGet(bx(h.clone()), i), t, a.value.span);
                        out.push(CArg { name: None, splat: false, val: AVal::Done(item) });
                    }
                    continue;
                }
            }
            out.push(CArg { name: a.name.clone(), splat: a.splat, val });
        }
        Ok(out)
    }

    /// `recv&.f`: run `f` on the value unless it is nil.
    pub fn safe_nav(&mut self, fx: &mut Fx, recv: HExpr, sp: Span, f: &mut dyn FnMut(&mut Self, &mut Fx, HExpr) -> R<HExpr>) -> R<HExpr> {
        let ty = self.known(&recv.ty, recv.span)?;
        let t = match ty {
            Ty::Opt(t) => *t,
            Ty::Nil => return Ok(hnil(sp)),
            _ => return f(self, fx, recv),
        };
        let (set, r) = self.temp(fx, recv);
        let base = fx.flow.clone();
        let v = f(self, fx, hx(HKind::Narrow(bx(r.clone()), true), t, sp))?;
        fx.flow = merge(std::mem::take(&mut fx.flow), base);
        if let Ty::Var(n) = self.shallow(&v.ty) {
            // The result of a method that is still being checked, as in `@next&.each(&block)`:
            // assume nil and let its other results widen that
            if (0..self.insts.len()).any(|i| self.states[i].state == State::Running && self.shallow(&self.insts[i].ret) == Ty::Var(n)) {
                self.unify(&v.ty, &Ty::Nil);
            } else {
                self.known(&v.ty, sp)?;
            }
        }
        let ty = Ty::opt(self.value_ty(&v.ty));
        let v = self.coerce(v, &ty)?;
        let nil = self.coerce(hnil(sp), &ty)?;
        let test = hx(HKind::IsSome(bx(r)), Ty::bool(), sp);
        Ok(seq(set, hx(HKind::If(bx(test), bx(v), bx(nil)), ty, sp)))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn call_done(&mut self, fx: &mut Fx, recv: HExpr, name: &str, args: Vec<HExpr>, own: bool, sp: Span, nsp: Span) -> R<HExpr> {
        let args = args.into_iter().map(|h| CArg { name: None, splat: false, val: AVal::Done(h) }).collect();
        self.send(fx, recv, &CallSite { name: name.into(), args, block: None, sp, nsp, own })
    }

    pub fn call_name_done(&mut self, fx: &mut Fx, name: &str, args: Vec<HExpr>, sp: Span) -> R<HExpr> {
        let args = args.into_iter().map(|h| CArg { name: None, splat: false, val: AVal::Done(h) }).collect();
        self.call_free(fx, &CallSite { name: name.into(), args, block: None, sp, nsp: sp, own: true })
    }

    /// A call without a receiver.
    #[allow(clippy::too_many_arguments)]
    pub fn call_name(&mut self, fx: &mut Fx, name: &str, nsp: Span, args: &[Arg], block: Option<&Block>, w: Want, sp: Span) -> R<HExpr> {
        // `f(x)` calls the method `f` if there is one, as in Ruby, and otherwise a proc in the variable `f`
        let method = self.funcs.contains_key(name) || match fx.self_ty.clone() {
            Some(Ty::Con(c, a) | Ty::Exact(c, a)) => !self.find_defs(c, &a, name, fx.on_self).is_empty(),
            _ => false,
        };
        if let (Some(l), false) = (fx.find(name), method) {
            let f = fx.read(l, nsp);
            let hs = args.iter().map(|a| self.val(fx, &a.value)).collect::<R<Vec<_>>>()?;
            return self.call_proc(f, hs, sp);
        }
        let class = match &fx.self_ty {
            Some(Ty::Con(c, _) | Ty::Exact(c, _)) if fx.rebound => Some(*c),
            _ => fx.class,
        };
        if let Some(m) = self.find_macro(name, class).or_else(|| self.find_macro(name, fx.class)) {
            self.note(fx, nsp, crate::notes::Kind::Method, |_, _| Some(crate::notes::Fact::Name(format!("macro {name}"), m.span)));
            let info = self.fx_type_info(fx);
            let locals: Vec<String> = fx.scopes.iter().flat_map(|s| s.vars.keys().cloned()).collect();
            let code = self.expand_macro(&m, args, block, sp, info, &locals)?;
            return self.stmts(fx, &code, w);
        }
        let plain = !args.iter().any(|a| a.splat || a.name.is_some());
        if matches!(name, "format" | "sprintf" | "printf") && plain && !args.is_empty() && !self.funcs.contains_key(name) {
            let mut hs = args.iter().map(|a| self.val(fx, &a.value)).collect::<R<Vec<_>>>()?;
            let f = hs.remove(0);
            let s = self.format(fx, f, hs, sp)?;
            return if name == "printf" { self.call_name_done(fx, "print", vec![s], sp) } else { Ok(s) };
        }
        match name {
            "raise" => return self.raise(fx, args, sp),
            "puts" | "print" | "p" if args.len() > 1 && plain => {
                // Work out every value before printing the first
                let (mut out, mut vals) = (vec![], vec![]);
                for a in args {
                    let h = self.val(fx, &a.value)?;
                    self.known(&h.ty, h.span)?;
                    // A later argument might change this variable
                    let (set, h) = if matches!(&h.kind, HKind::Local(l) if fx.locals[*l].mutated) {
                        self.copy(fx, h)
                    } else {
                        self.temp(fx, h)
                    };
                    out.extend(set);
                    vals.push(h);
                }
                for h in vals {
                    out.push(self.call_name_done(fx, name, vec![h], sp)?);
                }
                out.push(hnil(sp));
                return Ok(hx(HKind::Block(out), Ty::Nil, sp));
            }
            "loop" => {
                let Some(b) = block else { return err(sp, "`loop` needs a block") };
                return self.each(fx, LoopKind::Loop, vec![], &[], b, sp);
            }
            "lambda" | "proc" => {
                let Some(b) = block else { return err(sp, format!("`{name}` needs a block")) };
                let ps = b.params.iter().map(|_| self.fresh()).collect();
                let r = self.fresh();
                return self.lambda(fx, b, ps, r);
            }
            "block_given?" => {
                let e = Expr::new(K::Ident(name.into()), sp);
                return Ok(self.cond(fx, &e)?.h);
            }
            _ => {}
        }
        let args = self.spread(fx, args)?;
        self.call_free(fx, &CallSite { name: name.into(), args, block, sp, nsp, own: true })
    }

    fn call_free(&mut self, fx: &mut Fx, site: &CallSite) -> R<HExpr> {
        if let Some(t) = fx.self_ty.clone() {
            let (Ty::Con(c, a) | Ty::Exact(c, a)) = &t else { unreachable!() };
            let found = !self.find_defs(*c, a, &site.name, fx.on_self).is_empty();
            let missing = !fx.on_self && !self.funcs.contains_key(&site.name) && self.ancestors(*c).iter().any(|a| self.classes[*a].macros.contains_key("method_missing"));
            if found || missing || (fx.on_self && (site.name == "new" || matches!(site.name.as_str(), "name" | "to_s" | "inspect") && site.args.is_empty())) || matches!(site.name.as_str(), "nil?" | "class" | "respond_to?") {
                let recv = if fx.on_self { hnil_meta(t.clone(), site.sp) } else {
                    fx.use_self();
                    hx(HKind::SelfRef, t.clone(), site.sp)
                };
                return self.send(fx, recv, site);
            }
        }
        if let Some(ds) = self.funcs.get(&site.name).cloned() {
            let cands = ds.into_iter().map(|d| (d, None, vec![])).collect();
            return self.invoke(fx, cands, None, None, false, site);
        }
        let mut names: Vec<String> = fx.scopes.iter().flat_map(|s| s.vars.keys().cloned()).collect();
        names.extend(self.funcs.keys().cloned());
        if let Some(Ty::Con(c, _) | Ty::Exact(c, _)) = &fx.self_ty {
            for a in self.ancestors(*c) {
                names.extend(self.classes[a].defs.iter().map(|d| d.name.clone()));
            }
        }
        let what = if site.args.is_empty() && site.block.is_none() { "variable or method" } else { "method" };
        let d = Diag::new(site.nsp, format!("undefined {what} `{}`", site.name));
        Err(Stop::Err(match closest(&site.name, names.iter().map(|s| s.as_str())) {
            Some(n) => d.help(format!("did you mean `{n}`?")),
            None if fx.rebound => {
                let me = fx.self_ty.as_ref().map_or(String::new(), |t| self.show(t));
                d.help(format!("this block runs with {} {me} as its `self`", if me.starts_with(['A', 'E', 'I', 'O']) { "an" } else { "a" }))
            }
            None => d,
        }))
    }

    fn raise(&mut self, fx: &mut Fx, args: &[Arg], sp: Span) -> R<HExpr> {
        self.need_errors()?;
        let exc = Ty::Con(EXCEPTION, vec![]);
        let h = match args {
            [] => match fx.exc.last() {
                Some(l) => {
                    let l = *l;
                    fx.read(l, sp)
                }
                None => return err(sp, "`raise` without arguments only works inside `rescue`"),
            },
            [a, rest @ ..] => {
                let h = self.val(fx, &a.value)?;
                match self.known(&h.ty, sp)? {
                    Ty::Con(STR, _) => {
                        let c = self.by_name["RuntimeError"];
                        self.call_done(fx, hnil_meta(Ty::Con(c, vec![]), sp), "new", vec![h], false, sp, sp)?
                    }
                    Ty::Meta(_) => {
                        let hs = rest.iter().map(|a| self.val(fx, &a.value)).collect::<R<_>>()?;
                        self.call_done(fx, h, "new", hs, false, sp, sp)?
                    }
                    _ => h,
                }
            }
        };
        let t = self.known(&h.ty, sp)?;
        if !self.fits(&t, &exc, false, false) {
            return err(sp, format!("cannot raise {}", self.show(&t))).map_err(|e| help(e, "raise a string or an instance of a class that inherits from `Exception`"));
        }
        let h = self.coerce(h, &exc)?;
        Ok(hx(HKind::Raise(bx(h)), Ty::Never, sp))
    }

    /// Make sure the prelude functions that convert and report errors are compiled.
    pub fn need_errors(&mut self) -> R<()> {
        if self.wrap_error.is_some() {
            return Ok(());
        }
        let trace = self.classes.iter().position(|c| c.name == "Trace__").unwrap();
        for (name, args) in [("__keep_trace", vec![Ty::Con(EXCEPTION, vec![]), Ty::Con(trace, vec![])]), ("__wrap_error", vec![Ty::str(), Ty::str()]), ("__report", vec![Ty::Con(EXCEPTION, vec![])])] {
            let d = self.funcs[name][0].clone();
            let mut tenv = HashMap::new();
            let ret = self.resolve_type(d.ret.as_ref().unwrap(), "", &mut tenv, false)?;
            let id = self.add_inst(Inst {
                name: name.into(),
                on_self: false,
                self_ty: None,
                owner: None,
                args: args.into_iter().map(Some).collect(),
                params: vec![],
                block: None,
                ret,
                body: None,
                def: Some(d),
            }, HashMap::new(), String::new(), Span::default());
            match name {
                "__report" => self.report = Some(id),
                "__wrap_error" => self.wrap_error = Some(id),
                _ => self.keep_trace = Some(id),
            }
            self.infer_inst(id)?;
        }
        Ok(())
    }

    // ---- receivers ----

    fn send(&mut self, fx: &mut Fx, recv: HExpr, site: &CallSite) -> R<HExpr> {
        let ty = self.known(&recv.ty, recv.span)?;
        let name = site.name.as_str();
        let sp = site.sp;
        if let ("includes?", true, Some(lax), [a]) = (name, ty.is(RANGE), self.whens.get(&sp).copied(), &site.args[..]) {
            let h = self.arg(fx, &a.val, None)?;
            return self.in_range(fx, recv, h, lax, site);
        }
        if let (Ty::Union(ts), false) = (&ty, matches!(name, "nil?" | "==" | "not_nil!")) {
            return self.dispatch_union(fx, recv, ts, sp, &mut |s, fx, r| s.send(fx, r, site));
        }
        match name {
            // Already known not to be nil
            "not_nil!" if !matches!(ty, Ty::Opt(_) | Ty::Nil) => return Ok(recv),
            "nil?" if site.args.is_empty() => return self.make_eq(fx, recv, hnil(sp), sp),
            "==" if site.args.len() == 1 => {
                let hint = ty.clone();
                let b = self.arg(fx, &site.args[0].val, Some(&hint))?;
                // `when test`, where `test` is a proc or an object with its own `===`
                if self.whens.contains_key(&sp) {
                    let tb = self.shallow(&b.ty);
                    let name = match &tb {
                        Ty::Proc(..) if !matches!(ty, Ty::Proc(..)) => Some("call"),
                        Ty::Con(c, a) | Ty::Exact(c, a) if !(self.sm.file(self.classes[*c].span.file).internal && self.resolve(&tb) == self.resolve(&ty)) => {
                            (!self.find_defs(*c, a, "===", false).is_empty()).then_some("===")
                        }
                        _ => None,
                    };
                    if let Some(name) = name {
                        let h = self.call_done(fx, b, name, vec![recv], false, sp, sp)?;
                        return Ok(if self.shallow(&h.ty).is(BOOL) { h } else { self.truthy(h)?.0 });
                    }
                }
                // `when "x"` in a method that also gets numbers
                if self.whens.get(&sp) == Some(&true) {
                    return self.eq_or_false(fx, recv, b, sp);
                }
                return self.make_eq(fx, recv, b, sp);
            }
            _ => {}
        }
        if name == "to_json" && site.args.is_empty() && self.funcs.contains_key("__to_json") {
            match &ty {
                Ty::Opt(_) | Ty::Nil => return self.call_name_done(fx, "__to_json", vec![recv], sp),
                Ty::Tuple(ts) => {
                    let (set, v) = self.temp(fx, recv);
                    let mut parts = vec![hx(HKind::Str("[".into()), Ty::str(), sp)];
                    for (i, t) in ts.iter().enumerate() {
                        if i > 0 {
                            parts.push(hx(HKind::Str(",".into()), Ty::str(), sp));
                        }
                        parts.push(self.call_name_done(fx, "__to_json", vec![hx(HKind::TupleGet(bx(v.clone()), i), t.clone(), sp)], sp)?);
                    }
                    parts.push(hx(HKind::Str("]".into()), Ty::str(), sp));
                    return Ok(seq(set, hx(HKind::Concat(parts), Ty::str(), sp)));
                }
                _ => {}
            }
        }
        // `[a, b].min` needs no list
        if let (HKind::Array(items), "min" | "max") = (&recv.kind, name) {
            let plain = |t: &Ty| t.is(INT) || t.is(FLOAT);
            if items.len() > 1 && site.args.is_empty() && site.block.is_none() && items.iter().all(|i| plain(&self.shallow(&i.ty))) {
                let pick = format!("__{name}_of");
                let mut items = items.clone().into_iter();
                let first = items.next().unwrap();
                return items.try_fold(first, |a, b| self.call_name_done(fx, &pick, vec![a, b], sp));
            }
        }
        // The number of groups decides what `scan` returns
        if name == "scan" && ty.is(STR) && site.args.len() == 1 {
            if let AVal::Ast(e) = &site.args[0].val {
                if let Some(p) = self.pattern(fx, e).filter(|p| hesson_syntax::lexer::groups(p) > 0) {
                    let name = if hesson_syntax::lexer::groups_can_miss(&p) { "__scan_some" } else { "__scan_groups" };
                    let site = CallSite { name: name.into(), ..site.clone() };
                    return self.send_exact(fx, recv, &site);
                }
            }
        }
        if let ("on", Ty::Con(c, _)) = (name, &ty) {
            if self.classes[*c].name == "OptionParser" && self.sm.file(self.classes[*c].span.file).internal {
                let site = self.option(site)?;
                return self.send_exact(fx, recv, &site);
            }
        }
        if name == "hash" && site.args.is_empty() && !matches!(&ty, Ty::Con(c, a) | Ty::Exact(c, a) if !self.find_defs(*c, a, "hash", false).is_empty()) {
            fn float(s: &Checker, t: &Ty) -> bool {
                match s.shallow(t) {
                    Ty::Con(c, a) => c == FLOAT || a.iter().any(|t| float(s, t)),
                    Ty::Tuple(a) => a.iter().any(|t| float(s, t)),
                    Ty::Opt(t) => float(s, &t),
                    Ty::Proc(..) => true,
                    _ => false,
                }
            }
            if float(self, &ty) {
                let call = |tpl: &str, h: HExpr| Ok(hx(HKind::Extern { tpl: tpl.into(), args: vec![("self".into(), h)], block: None, user: false, item: None }, Ty::int(), sp));
                return match &ty {
                    t if t.is(FLOAT) => call("rt::hash_float({self})", recv),
                    Ty::Tuple(ts) => {
                        let (set, a) = self.temp(fx, recv);
                        let mut hs = vec![];
                        for (i, t) in ts.iter().enumerate() {
                            let v = hx(HKind::TupleGet(bx(a.clone()), i), t.clone(), sp);
                            hs.push(self.call_done(fx, v, "hash", vec![], false, sp, sp)?);
                        }
                        let ty = Ty::Tuple(vec![Ty::int(); hs.len()]);
                        call("rt::hash_of({&self})", hx(HKind::Tuple(hs), ty, sp)).map(|h| seq(set, h))
                    }
                    // Equal values must have equal hashes, and these are equal in ways a hash cannot follow
                    _ => Ok(seq(Some(recv), hx(HKind::Int(0), Ty::int(), sp))),
                };
            }
            return Ok(hx(HKind::Extern { tpl: "rt::hash_of({&self})".into(), args: vec![("self".into(), recv)], block: None, user: false, item: None }, Ty::int(), sp));
        }
        // `"%s %d" % [name, n]`
        if name == "%" && ty.is(STR) && site.args.len() == 1 {
            let a = self.arg(fx, &site.args[0].val, None)?;
            let (set, vals) = match (self.known(&a.ty, sp)?, a) {
                (_, HExpr { kind: HKind::Array(v) | HKind::Tuple(v), .. }) => (None, v),
                (Ty::Tuple(ts), a) => {
                    let (set, a) = self.temp(fx, a);
                    (set, ts.iter().enumerate().map(|(i, t)| hx(HKind::TupleGet(bx(a.clone()), i), t.clone(), sp)).collect())
                }
                (t, a) if t.is(ARRAY) => {
                    let Ty::Con(_, e) = &t else { unreachable!() };
                    let kind = match self.known(&e[0], sp)? {
                        t if t.is(INT) => "Int",
                        t if t.is(FLOAT) => "Float",
                        t if t.is(STR) => "Str",
                        t => return err(sp, format!("cannot format a list of {}", self.show(&t))),
                    };
                    let tpl = format!("rt::sprintf({{&f}}, {{&a}}.iter().map(rt::Value::{kind}).collect())");
                    return Ok(hx(HKind::Extern { tpl, args: vec![("f".into(), recv), ("a".into(), a)], block: None, user: false, item: None }, Ty::str(), sp));
                }
                (_, a) => (None, vec![a]),
            };
            let h = self.format(fx, recv, vals, sp)?;
            return Ok(seq(set, h));
        }
        match &ty {
            Ty::Void => Err(Stop::Err(Diag::new(sp, "this result cannot be used, because the blocks it comes from return different types")
                .help("end those blocks with values of the same type"))),
            Ty::Never => Ok(recv),
            Ty::Con(c, a) if self.is_poly(*c) => {
                let a = a.clone();
                self.dispatch(fx, recv, *c, &a, sp, &mut |s, fx, r| s.send_exact(fx, r, site))
            }
            Ty::Con(..) | Ty::Exact(..) => self.send_exact(fx, recv, site),
            Ty::Meta(t) => {
                let t = (**t).clone();
                self.send_meta(fx, &t, site)
            }
            Ty::Opt(t) => match name {
                "to_s" | "inspect" if site.args.is_empty() => self.make_str(fx, recv, name == "inspect"),
                "not_nil!" => {
                    let t = (**t).clone();
                    Ok(hx(HKind::Narrow(bx(recv), false), t, sp))
                }
                // `value.try { |v| ... }`
                "try" => {
                    let site = CallSite { name: "then".into(), ..site.clone() };
                    self.safe_nav(fx, recv, sp, &mut |s, fx, r| s.send(fx, r, &site))
                }
                _ => {
                    let inner = self.show(t);
                    self.suspect(site.nsp, recv.span, &ty, &Ty::Nil);
                    let other = match self.shallow(t) {
                        t if t.is(INT) => "0",
                        t if t.is(FLOAT) => "0.0",
                        t if t.is(STR) => "\"\"",
                        _ => "other",
                    };
                    let me = self.word(recv.span, "x");
                    Err(Stop::Err(Diag::new(site.nsp, format!("undefined method `{name}` for Nil"))
                        .label(format!("the receiver is {inner}?, so it can be nil here"))
                        .help(match recv.kind {
                            _ if is_operator(name) => format!("check it with `if` first, or give a fallback, as in `({me} || {other})`"),
                            HKind::IVar(n) => format!("assign it to a variable and check that: `if {n} = @{n}`, or use `&.{name}`"),
                            _ if name.starts_with('[') => "check it with `if` first".into(),
                            _ => format!("check it with `if` first, or use `&.{name}`"),
                        })))
                }
            },
            Ty::Nil => match name {
                "to_s" | "inspect" => self.make_str(fx, recv, name == "inspect"),
                _ => err(site.nsp, format!("undefined method `{name}` for Nil")),
            },
            Ty::Tuple(ts) => {
                let ts = ts.clone();
                self.send_tuple(fx, recv, &ts, site)
            }
            Ty::Proc(..) => match name {
                "call" | "()" | "[]" => {
                    let Ty::Proc(ps, _) = &ty else { unreachable!() };
                    let mut args = vec![];
                    for (i, a) in site.args.iter().enumerate() {
                        args.push(self.arg(fx, &a.val, ps.get(i))?);
                    }
                    self.call_proc(recv, args, sp)
                }
                "to_s" | "inspect" => Ok(hx(HKind::Str("#<Proc>".into()), Ty::str(), sp)),
                _ => err(site.nsp, format!("undefined method `{name}` for {}", self.show(&ty))),
            },
            Ty::Var(_) | Ty::Union(_) => unreachable!("`known` never returns a variable, and unions were dispatched"),
        }
    }

    /// `opts.on("-n", "--count N", Integer, "help") { |n| ... }`: what the arguments say about the
    /// value decides the type of `n`, so each kind has a method of its own.
    fn option<'a>(&self, site: &CallSite<'a>) -> R<CallSite<'a>> {
        let (mut texts, mut name, mut choices) = (vec![], None, Expr::new(K::Array(vec![], None), site.sp));
        for a in &site.args {
            let AVal::Ast(e) = &a.val else { return Ok(site.clone()) };
            match &e.kind {
                K::Array(..) => (name, choices) = (Some("__on_text"), e.clone()),
                K::Const(n) if !n.rsplit("::").next().unwrap().contains(|c: char| c.is_ascii_lowercase()) => (name, choices) = (Some("__on_text"), e.clone()),
                K::Const(n) => name = Some(match n.as_str() {
                    "Integer" | "Int" => "__on_int",
                    "Float" | "Numeric" => "__on_float",
                    "String" => "__on_text",
                    "Array" => "__on_list",
                    _ => return Err(Stop::Err(Diag::new(e.span, format!("an option cannot be read as {n}")).help("use Integer, Float, String or Array, or a list of the allowed texts"))),
                }),
                K::Str(s) => {
                    if s.starts_with('-') {
                        let long = s.trim_start_matches("--[no-]");
                        let kind = if long.contains('[') {
                            Some("__on_optional")
                        } else if s.contains([' ', '=']) || (!s.starts_with("--") && s.len() > 2) {
                            Some("__on_text")
                        } else {
                            None
                        };
                        name = name.or(kind);
                    }
                    texts.push(e.clone());
                }
                K::Interp(_) if !texts.is_empty() => texts.push(e.clone()),
                _ => return Err(Stop::Err(Diag::new(e.span, "`on` takes literal texts, because they decide the type of the value").help("for example `opts.on(\"-n\", \"--count N\", Integer, \"how many\") { |n| ... }`"))),
            }
        }
        let arg = |e| CArg { name: None, splat: false, val: AVal::Ast(e) };
        let list = Expr::new(K::Array(texts, None), site.sp);
        Ok(CallSite { name: name.unwrap_or("__on_flag").into(), args: vec![arg(list), arg(choices)], ..site.clone() })
    }

    /// The source of a regular expression, if `e` is one or a constant that stands for one.
    pub fn pattern(&self, fx: &Fx, e: &Expr) -> Option<String> {
        match &e.kind {
            K::Call(c) if matches!(c.name.as_str(), "literal" | "new") && matches!(&c.recv, Some(Expr { kind: K::Const(n), .. }) if n == "Regexp") => {
                Some(c.args.first().map_or(String::new(), |a| match &a.value.kind {
                    K::Str(s) => s.clone(),
                    K::Interp(p) => p.iter().map(|p| if let StrPart::Lit(s) = p { s.as_str() } else { "" }).collect(),
                    _ => String::new(),
                }))
            }
            K::Const(n) => {
                let own = self.lookup_name(&fx.scope, n, |n| self.global_names.get(n).copied());
                let above = || self.ancestors(fx.class?).into_iter().find_map(|a| self.global_names.get(&format!("{}::{n}", self.classes[a].name)).copied());
                let g = &self.global_defs[own.or_else(above)?];
                if g.mutable || matches!(g.value.kind, K::Const(_)) { None } else { self.pattern(fx, &g.value) }
            }
            _ => None,
        }
    }

    /// Instances of a method that may have these types (`self` first).
    fn known_insts(&mut self, d: *const Def, types: &[Option<Ty>]) -> Vec<InstId> {
        let Some(mut all) = self.by_def.remove(&d) else { return vec![] };
        // File those whose types are complete by now. Nothing changes them any more.
        all.open.retain(|&i| {
            let ts: Vec<Option<Ty>> = [&self.insts[i].self_ty].into_iter().chain(&self.insts[i].args).map(|t| t.as_ref().map(|t| self.resolve(t))).collect();
            let open = ts.iter().flatten().any(|t| self.has_vars(t));
            if !open {
                all.closed.entry(ts).or_default().push(i);
            }
            open
        });
        let mut out = all.closed.get(types).cloned().unwrap_or_default();
        out.extend(&all.open);
        out.sort();
        self.by_def.insert(d, all);
        out
    }

    /// The source text of a value if it is one word, to use in an example.
    fn word(&self, s: Span, other: &str) -> String {
        let t = self.sm.text(s);
        let plain = t.starts_with(|c: char| c.is_ascii_lowercase()) && t.chars().all(|c| c.is_alphanumeric() || c == '_');
        if plain && !self.sm.file(s.file).internal { t.into() } else { other.into() }
    }

    /// Is this error about the call itself, or about library code that it runs?
    fn at_call(&self, d: &Diag) -> bool {
        d.trace.is_empty() || self.sm.file(self.sm.origin(d.span).file).internal && d.trace.len() == 1
    }

    /// `when 1..5`: only numbers can be in a range.
    fn in_range(&mut self, fx: &mut Fx, range: HExpr, h: HExpr, lax: bool, site: &CallSite) -> R<HExpr> {
        let sp = site.sp;
        match self.known(&h.ty, h.span)? {
            Ty::Opt(t) => {
                let (set, h) = self.temp(fx, h);
                let some = hx(HKind::IsSome(bx(h.clone())), Ty::bool(), sp);
                let r = self.in_range(fx, range, hx(HKind::Narrow(bx(h), true), *t, sp), true, site)?;
                Ok(seq(set, hx(HKind::And(bx(some), bx(r)), Ty::bool(), sp)))
            }
            Ty::Union(ts) => {
                let (set, range) = self.temp(fx, range);
                let r = self.dispatch_union(fx, h, &ts, sp, &mut |s, fx, x| s.in_range(fx, range.clone(), x, true, site))?;
                Ok(seq(set, r))
            }
            t if lax && !t.is(INT) && !t.is(FLOAT) => Ok(hx(HKind::Bool(false), Ty::bool(), sp)),
            _ => {
                let mut one = site.clone();
                one.args[0].val = AVal::Done(h);
                self.send_exact(fx, range, &one)
            }
        }
    }

    /// Run `f` once for every type `recv` can have and join the results.
    pub fn dispatch_union(&mut self, fx: &mut Fx, recv: HExpr, ts: &[Ty], sp: Span, f: &mut dyn FnMut(&mut Self, &mut Fx, HExpr) -> R<HExpr>) -> R<HExpr> {
        let mut arms = vec![];
        let base = fx.flow.clone();
        let mut out = Flow { dead: true, ..Flow::default() };
        for t in ts {
            fx.flow = base.clone();
            let l = fx.new_local("it", t.clone(), sp);
            fx.locals[l].param = true;
            fx.locals[l].read_nested = true;
            fx.flow.assigned.insert(l);
            let name = self.word(recv.span, "x");
            let r = f(self, fx, hx(HKind::Local(l), t.clone(), sp));
            if let Err(Stop::Err(d)) = &r {
                if d.label.is_empty() && self.at_call(d) || self.at_call(d) && d.msg.starts_with("expected") {
                    self.suspect(d.span, recv.span, &recv.ty, t);
                }
            }
            let h = r.map_err(|e| match e {
                Stop::Err(mut d) if d.label.is_empty() && self.at_call(&d) && (d.msg.starts_with("undefined method") || d.msg.starts_with("no version")) => {
                    let (all, one) = (self.show(&Ty::Union(ts.to_vec())), self.show(t));
                    d.label = format!("this is {all}, so it can be {one} here");
                    d.help = Some(format!("check the type first, for example with `if {name}.is_a?({one})` or `case {name}`"));
                    Stop::Err(d)
                }
                Stop::Err(mut d) if self.at_call(&d) && d.msg.starts_with("expected") && !d.help.as_ref().is_some_and(|h| h.starts_with("check the type")) => {
                    let (all, one) = (self.show(&Ty::Union(ts.to_vec())), self.show(t));
                    d.label = d.label.split(", and the left").next().unwrap_or("").into();
                    d.help = Some(format!("check the type first: the other value is {all}, so it can be {one} here"));
                    Stop::Err(d)
                }
                e => e,
            })?;
            if self.shallow(&h.ty) == Ty::Never {
                fx.flow.dead = true;
            }
            out = merge(out, std::mem::take(&mut fx.flow));
            arms.push((t.clone(), l, h));
        }
        fx.flow = out;
        let mut ty = Ty::Never;
        for (t, _, h) in &arms {
            let r = self.value_ty(&h.ty);
            ty = match self.join_values(&ty, &r)? {
                Some(t) => t,
                None => return err(sp, format!("this returns {} for {} but {} for others", self.show(&r), self.show(t), self.show(&ty))),
            };
        }
        let mut done = vec![];
        for (t, l, h) in arms {
            done.push((t, l, self.coerce(h, &ty)?));
        }
        Ok(hx(HKind::Switch(bx(recv), done), ty, sp))
    }

    fn format(&mut self, fx: &mut Fx, f: HExpr, vals: Vec<HExpr>, sp: Span) -> R<HExpr> {
        // `%d` needs to know whether a value is a number
        for (i, v) in vals.iter().enumerate() {
            if let Ty::Union(ts) = self.known(&v.ty, v.span)? {
                let (s1, f) = self.temp(fx, f);
                let mut sets: Vec<HExpr> = s1.into_iter().collect();
                let mut all = vec![];
                for v in vals.clone() {
                    let (s, v) = self.temp(fx, v);
                    sets.extend(s);
                    all.push(v);
                }
                let r = self.dispatch_union(fx, all[i].clone(), &ts, sp, &mut |s, fx, x| {
                    let mut all = all.clone();
                    all[i] = x;
                    s.format(fx, f.clone(), all, sp)
                })?;
                sets.push(r);
                return Ok(hx(HKind::Block(sets), Ty::str(), sp));
            }
        }
        let mut args = vec![("f".to_string(), self.coerce(f, &Ty::str())?)];
        let mut list = vec![];
        for (i, v) in vals.into_iter().enumerate() {
            let t = self.known(&v.ty, v.span)?;
            let (kind, v) = if t.is(INT) { ("Int", v) } else if t.is(FLOAT) { ("Float", v) } else { ("Str", self.make_str(fx, v, false)?) };
            list.push(format!("rt::Value::{kind}({{a{i}}})"));
            args.push((format!("a{i}"), v));
        }
        let tpl = format!("rt::sprintf({{&f}}, vec![{}])", list.join(", "));
        Ok(hx(HKind::Extern { tpl, args, block: None, user: false, item: None }, Ty::str(), sp))
    }

    fn arg(&mut self, fx: &mut Fx, a: &AVal, want: Option<&Ty>) -> R<HExpr> {
        match a {
            AVal::Done(h) => Ok(h.clone()),
            AVal::Ast(e) => {
                let h = self.ex(fx, e, want.map_or(Want::Any, Want::Ty))?;
                let h = self.as_class(fx, h, want)?;
                if let Ty::Meta(t) = &h.ty {
                    return err(e.span, format!("the class {} cannot be used as a value", self.show(t)));
                }
                Ok(h)
            }
        }
    }

    /// The name of a class, for a parameter that is declared as `Class`.
    pub fn as_class(&mut self, fx: &mut Fx, h: HExpr, want: Option<&Ty>) -> R<HExpr> {
        match &h.ty {
            Ty::Meta(t) if want.is_some_and(|w| matches!(self.shallow(w), Ty::Con(k, _) if k == self.by_name["Class"])) => {
                let c = self.class_of(t);
                self.class_value(fx, c, h.span)
            }
            _ => Ok(h),
        }
    }

    /// `pair.map { ... }`: items of one type can be used as an array.
    fn tuple_list(&mut self, fx: &mut Fx, recv: HExpr, ts: &[Ty], sp: Span) -> Option<HExpr> {
        let t = self.item_type(ts)?;
        let (set, v) = self.temp(fx, recv);
        let mut items = vec![];
        for (i, u) in ts.iter().enumerate() {
            items.push(self.coerce(hx(HKind::TupleGet(bx(v.clone()), i), u.clone(), sp), &t).ok()?);
        }
        Some(seq(set, hx(HKind::Array(items), Ty::array(t), sp)))
    }

    fn send_tuple(&mut self, fx: &mut Fx, recv: HExpr, ts: &[Ty], site: &CallSite) -> R<HExpr> {
        let sp = site.sp;
        let get = |i: usize| Ok(hx(HKind::TupleGet(bx(recv.clone()), i), ts[i].clone(), sp));
        // The list is a copy, so methods that change it would do nothing
        let changes = |n: &str| {
            n.ends_with(['!', '=']) && !matches!(n, "==" | "!=" | "<=" | ">=")
                || matches!(n, "<<" | "push" | "append" | "concat" | "unshift" | "insert" | "delete" | "delete_at" | "delete_if" | "keep_if" | "clear" | "pop" | "shift" | "fill" | "replace")
        };
        let literal = matches!(site.args.first().map(|a| &a.val), Some(AVal::Ast(Expr { kind: K::Int(_), .. }) | AVal::Done(HExpr { kind: HKind::Int(_), .. })));
        let own = matches!(site.name.as_str(), "first" | "last" if site.args.is_empty()) || matches!(site.name.as_str(), "size" | "to_s" | "inspect" | "to_a" | "dup" | "join" | "<=>") || (site.name == "[]" && literal);
        if changes(&site.name) {
            self.as_list(ts)?;
        }
        if !own && !changes(&site.name) {
            if let Some(list) = self.tuple_list(fx, recv.clone(), ts, sp) {
                return self.send(fx, list, site);
            }
        }
        match site.name.as_str() {
            "[]" => {
                let i = match site.args.first().map(|a| &a.val) {
                    Some(AVal::Ast(Expr { kind: K::Int(i), .. })) => *i,
                    Some(AVal::Done(HExpr { kind: HKind::Int(i), .. })) => *i,
                    _ => return err(sp, "a tuple can only be indexed with a literal number"),
                };
                let i = if i < 0 { i + ts.len() as i64 } else { i };
                if i < 0 || i >= ts.len() as i64 {
                    return err(sp, format!("this tuple has only {} items", ts.len()));
                }
                get(i as usize)
            }
            "first" => get(0),
            "last" => get(ts.len() - 1),
            "size" => Ok(hx(HKind::Int(ts.len() as i64), Ty::int(), sp)),
            "to_s" | "inspect" => self.make_str(fx, recv, true),
            "to_a" | "dup" if site.args.is_empty() => Ok(recv),
            "join" if site.args.len() < 2 => {
                let by = match site.args.first() {
                    Some(a) => self.arg(fx, &a.val, None)?,
                    None => hx(HKind::Str(String::new()), Ty::str(), sp),
                };
                let by = self.coerce(by, &Ty::str())?;
                let (s1, t) = self.temp(fx, recv.clone());
                let (s2, by) = self.temp(fx, by);
                let mut parts = vec![];
                for (i, ty) in ts.iter().enumerate() {
                    if i > 0 {
                        parts.push(by.clone());
                    }
                    parts.push(self.make_str(fx, hx(HKind::TupleGet(bx(t.clone()), i), ty.clone(), sp), false)?);
                }
                Ok(seq(s1, seq(s2, hx(HKind::Concat(parts), Ty::str(), sp))))
            }
            "<=>" => {
                let other = self.arg(fx, &site.args[0].val, None)?;
                let Ty::Tuple(us) = self.known(&other.ty, sp)? else {
                    return err(sp, "tuples can only be compared with tuples");
                };
                let (s1, a) = self.temp(fx, recv.clone());
                let (s2, b) = self.temp(fx, other);
                let mut acc = hx(HKind::Int(0), Ty::int(), sp);
                for i in (0..ts.len().min(us.len())).rev() {
                    let x = hx(HKind::TupleGet(bx(a.clone()), i), ts[i].clone(), sp);
                    let y = hx(HKind::TupleGet(bx(b.clone()), i), us[i].clone(), sp);
                    let c = self.call_done(fx, x, "<=>", vec![y], false, sp, site.nsp)?;
                    if i + 1 == ts.len() {
                        acc = c;
                        continue;
                    }
                    let (s, c) = self.temp(fx, c);
                    let zero = hx(HKind::Int(0), Ty::int(), sp);
                    let same = hx(HKind::Same(bx(c.clone()), bx(zero)), Ty::bool(), sp);
                    acc = seq(s, hx(HKind::If(bx(same), bx(acc), bx(c)), Ty::int(), sp));
                }
                Ok(seq(s1, seq(s2, acc)))
            }
            n => err(site.nsp, format!("undefined method `{n}` for {}", self.show(&Ty::Tuple(ts.to_vec()))))
                .map_err(|e| help(e, if changes(n) {
                    "a tuple cannot be changed; make a new one, or give the items the same type to get an array"
                } else {
                    "a list that mixes types is a tuple: read it with `[0]`, `[1]`, or take it apart with `a, b = pair`"
                })),
        }
    }

    /// Run `f` once per concrete class of `recv` and join the results.
    #[allow(clippy::too_many_arguments)]
    fn dispatch(&mut self, fx: &mut Fx, recv: HExpr, c: ClassId, args: &[Ty], sp: Span, f: &mut dyn FnMut(&mut Self, &mut Fx, HExpr) -> R<HExpr>) -> R<HExpr> {
        let mut arms = vec![];
        let base = fx.flow.clone();
        let mut out = Flow { dead: true, ..Flow::default() };
        let all = concrete(&self.classes, c);
        if all.is_empty() {
            return err(sp, format!("`{}` has no concrete subclasses", self.classes[c].name));
        }
        for d in all {
            let dargs = if self.classes[d].params.len() == args.len() { args.to_vec() } else if self.classes[d].params.is_empty() { vec![] } else {
                return err(sp, format!("cannot call a method on every {}: `{}` has type parameters of its own", self.classes[c].name, self.classes[d].name));
            };
            // Skip subclasses whose parent has other type arguments
            if self.ancestor_args(d, &dargs, c).is_some_and(|x| x.len() == args.len() && !x.iter().zip(args).all(|(x, y)| self.fits(x, y, true, false))) {
                continue;
            }
            fx.flow = base.clone();
            self.obj(d, &dargs);
            let t = if self.is_poly(d) { Ty::Exact(d, dargs) } else { Ty::Con(d, dargs) };
            let l = fx.new_local("it", t.clone(), sp);
            fx.locals[l].param = true;
            fx.locals[l].read_nested = true;
            fx.flow.assigned.insert(l);
            if self.dead.contains(&d) {
                let never = HKind::Extern { tpl: "unreachable!()".into(), args: vec![], block: None, user: false, item: None };
                arms.push((d, l, hx(never, Ty::Never, sp)));
                continue;
            }
            let h = match f(self, fx, hx(HKind::Local(l), t, sp)) {
                // Only a class that exists at run time has to understand the call. A base class
                // like `Node` often leaves its methods to its subclasses.
                Err(Stop::Err(_)) if !self.stale && d > EXCEPTION && !self.created.contains(&d) && !self.live.contains(&d) => {
                    self.dead.insert(d);
                    return Err(Stop::Restart);
                }
                r => r?,
            };
            out = merge(out, std::mem::take(&mut fx.flow));
            arms.push((d, l, h));
        }
        fx.flow = out;
        let mut ty = Ty::Never;
        for (d, _, h) in &arms {
            let t = self.value_ty(&h.ty);
            ty = match self.join_values(&ty, &t)? {
                Some(t) => t,
                None => return err(sp, format!("this returns {} for {} but {} for others", self.show(&t), self.classes[*d].name, self.show(&ty))),
            };
        }
        let mut done = vec![];
        for (d, l, h) in arms {
            done.push((d, l, self.coerce(h, &ty)?));
        }
        Ok(hx(HKind::Match(bx(recv), done), ty, sp))
    }

    /// A call on a receiver whose class is known exactly.
    fn send_exact(&mut self, fx: &mut Fx, recv: HExpr, site: &CallSite) -> R<HExpr> {
        let ty = self.shallow(&recv.ty);
        let (Ty::Con(c, a) | Ty::Exact(c, a)) = ty.clone() else { unreachable!() };
        let (name, sp) = (site.name.as_str(), site.sp);
        if let Some(b) = site.block {
            if let Some(h) = self.builtin_loop(fx, &recv, c, &a, name, site, b)? {
                return Ok(h);
            }
        }
        match name {
            "object_id" | "equal?" if c < EXCEPTION && !matches!(c, ARRAY | HASH) => {
                return Err(help(err::<()>(site.nsp, format!("{} is a plain value: two equal ones are the same", self.classes[c].name)).unwrap_err(), "compare with `==`"));
            }
            "class" if site.args.is_empty() => return self.class_value(fx, c, sp),
            "respond_to?" => {
                let Some(AVal::Ast(Expr { kind: K::Sym(n), .. })) = site.args.first().map(|a| &a.val) else {
                    return err(sp, "`respond_to?` needs a literal symbol");
                };
                let b = !self.find_defs(c, &a, n, false).is_empty();
                return Ok(hx(HKind::Bool(b), Ty::bool(), sp));
            }
            _ => {}
        }
        let cands = self.find_defs(c, &a, name, false);
        if cands.is_empty() {
            return self.missing(fx, recv, c, &a, site);
        }
        let near = || match (&fx.self_ty, cands[0].1) {
            (Some(Ty::Con(k, _) | Ty::Exact(k, _)), Some(owner)) => self.ancestors(*k).contains(&owner),
            _ => false,
        };
        match cands[0].0.vis {
            Vis::Private if !site.own => return err(site.nsp, format!("`{name}` is a private method of `{}`", self.classes[c].name)),
            Vis::Protected if !site.own && !near() => {
                return Err(help(err::<()>(site.nsp, format!("`{name}` is a protected method of `{}`", self.classes[c].name)).unwrap_err(), "only methods of the same class can call it"));
            }
            _ => {}
        }
        if cands.iter().all(|d| d.0.abstract_) {
            return err(site.nsp, format!("`{}` must define `{name}`, which is abstract in `{}`", self.classes[c].name, self.classes[cands[0].1.unwrap()].name));
        }
        let cands = cands.into_iter().filter(|d| !d.0.abstract_).collect();
        self.invoke(fx, cands, Some(recv), Some(ty), false, site)
    }

    fn missing(&mut self, fx: &mut Fx, recv: HExpr, c: ClassId, args: &[Ty], site: &CallSite) -> R<HExpr> {
        let name = &site.name;
        let mm = self.ancestors(c).into_iter().find_map(|a| self.classes[a].macros.get("method_missing").cloned());
        if let Some(m) = mm {
            // Turn the expansion into an ordinary method so it is compiled once
            let labels: Vec<&str> = site.args.iter().map(|a| a.name.as_deref().unwrap_or("")).collect();
            let key = format!("{}#{name}/{}/{}", self.classes[c].name, labels.join(","), site.block.is_some());
            let key = format!("{key}/{}", site.args.len());
            if !self.synthetic.contains_key(&key) {
                let names: Vec<String> = (0..site.args.len()).map(|i| format!("arg{i}")).collect();
                let pick = |named: bool| -> Vec<(Val, Val)> {
                    let all = labels.iter().zip(&names).filter(|(l, _)| l.is_empty() != named);
                    all.map(|(l, n)| (Val::Sym(l.to_string()), Val::Code(n.clone()))).collect()
                };
                let call = Val::Call { name: name.clone(), args: pick(false).into_iter().map(|p| p.1).collect(), named: pick(true) };
                let Some(p) = m.params.first() else {
                    return err(m.span, "`method_missing` takes one parameter, the call");
                };
                let vars = HashMap::from([(p.name.clone(), call)]);
                let info = self.type_info(c, args);
                let code = self
                    .expand_code(m.body, Some(info), vars, &names)
                    .map_err(|d| if d.for_caller { Diag::new(site.nsp, d.msg) } else { d })?;
                // The same template gives different code for every name
                self.expansions.clear();
                if !code.is_empty() {
                    let d = Def {
                        name: name.clone(),
                        span: Span { file: code[0].span.file, lo: 0, hi: 0 },
                        on_self: false,
                        params: names.into_iter().enumerate().map(|(i, n)| Param { name: n, span: Span { file: code[0].span.file, lo: 0, hi: i as u32 }, ty: None, default: None, splat: false, rest: false, ivar: false }).collect(),
                        block: None,
                        ret: None,
                        body: code.to_vec(),
                        extern_: None,
                        abstract_: false,
                        vis: Vis::Public,
                        yields: site.block.is_some(),
                    };
                    self.synthetic.insert(key.clone(), Rc::new(d));
                }
            }
            if let Some(d) = self.synthetic.get(&key).cloned() {
                let t = self.shallow(&recv.ty);
                // The method takes them all in order; the macro has seen the names
                let mut site = site.clone();
                site.args.iter_mut().for_each(|a| a.name = None);
                return self.invoke(fx, vec![(d, Some(c), args.to_vec())], Some(recv), Some(t), false, &site);
            }
        }
        self.suspect(site.nsp, recv.span, &recv.ty, &recv.ty);
        let mut d = Diag::new(site.nsp, format!("undefined method `{name}` for {}", self.show(&Ty::Con(c, args.to_vec()))));
        let names: Vec<String> = self.ancestors(c).iter().flat_map(|a| self.classes[*a].defs.iter().filter(|d| d.vis == Vis::Public).map(|d| d.name.clone())).collect();
        if c == STR && matches!(name.as_str(), "<<" | "concat" | "gsub!" | "upcase!" | "downcase!" | "strip!") {
            d = d.help("strings are immutable; build a new one, for example with `+=` or interpolation");
        } else if name == "to_json" {
            d = d.help(match self.by_name.contains_key("JSON") {
                false => "add `require \"json\"` at the top of the file",
                true => "add `include JSON::Serializable` to the class",
            });
        } else if let Some(n) = closest(name, names.iter().map(|s| s.as_str())) {
            d = d.help(format!("did you mean `{n}`?"));
        } else if self.ivar_names(c).iter().any(|n| n == name.trim_end_matches('=')) {
            let n = name.trim_end_matches('=');
            d = d.help(format!("`@{n}` exists but is not public; add `attr_accessor :{n}` to the class"));
        }
        Err(Stop::Err(d))
    }

    fn send_meta(&mut self, fx: &mut Fx, t: &Ty, site: &CallSite) -> R<HExpr> {
        let t = self.known(t, site.sp)?;
        let (Ty::Con(c, a) | Ty::Exact(c, a)) = &t else {
            return err(site.sp, format!("{} has no class methods", self.show(&t)));
        };
        let (c, a) = (*c, a.clone());
        let cands = self.find_defs(c, &a, &site.name, true);
        // A `self.new` with other arguments does not hide the constructor
        let ctor = site.name == "new" && !cands.iter().any(|d| Self::map_args(&d.0, &site.args).is_some()) && self.classes[c].defs.iter().any(|d| d.name == "initialize");
        if !cands.is_empty() && !ctor {
            if cands[0].0.vis == Vis::Private && !site.own {
                return err(site.nsp, format!("`{}` is a private method of `{}`", site.name, self.classes[c].name));
            }
            return self.invoke(fx, cands, None, Some(Ty::Con(c, a)), true, site);
        }
        match site.name.as_str() {
            "new" => self.new_(fx, c, a, site),
            "name" | "to_s" | "inspect" => Ok(hx(HKind::Str(self.show(&Ty::Con(c, a))), Ty::str(), site.sp)),
            "superclass" if site.args.is_empty() => {
                let v = self.class_value(fx, c, site.sp)?;
                self.call_done(fx, v, "superclass", vec![], false, site.sp, site.nsp)
            }
            n => {
                let names: Vec<String> = self.ancestors(c).iter().flat_map(|a| self.classes[*a].sdefs.iter().map(|d| d.name.clone())).collect();
                let mut d = Diag::new(site.nsp, format!("undefined class method `{n}` for {}", self.classes[c].name));
                if let Some(s) = closest(n, names.iter().map(|s| s.as_str())) {
                    d = d.help(format!("did you mean `{s}`?"));
                } else if self.ancestors(c).iter().any(|a| self.classes[*a].defs.iter().any(|d| d.name == n)) {
                    d = d.help(format!("`{n}` is an instance method; call it on `{}.new`", self.classes[c].name));
                }
                Err(Stop::Err(d))
            }
        }
    }

    fn new_(&mut self, fx: &mut Fx, c: ClassId, a: Vec<Ty>, site: &CallSite) -> R<HExpr> {
        let k = &self.classes[c];
        if k.module || k.abstract_ || k.extern_.is_some() || c < EXCEPTION {
            let why = if k.module { "a module" } else if k.abstract_ { "an abstract class" } else if k.extern_.is_some() { "a Rust type without a `self.new`" } else { "built in" };
            return err(site.sp, format!("cannot create a `{}`: it is {why}", k.name));
        }
        self.created.insert(c);
        if self.dead.remove(&c) {
            self.live.insert(c);
            return Err(Stop::Restart);
        }
        let t = Ty::Con(c, a.clone());
        let me = if self.is_poly(c) { Ty::Exact(c, a.clone()) } else { t.clone() };
        self.obj(c, &a);
        let mut cands = self.find_defs(c, &a, "initialize", false);
        if !site.args.iter().any(|a| a.name.as_deref() == Some("__json")) {
            let all = cands.len();
            cands.retain(|d| !reads_json(&d.0));
            let set = |n: &String| self.ancestors(c).iter().any(|a| self.classes[*a].ivar_inits.iter().any(|i| i.0 == *n));
            if let (true, Some(n)) = (cands.is_empty() && all > 0, self.ivar_names(c).iter().find(|n| !set(n))) {
                let k = &self.classes[c].name;
                return Err(Stop::Err(Diag::new(site.sp, format!("`{k}` has no `initialize` that sets `@{n}`"))
                    .help(format!("without one, only `{k}.from_json` can create it"))));
            }
        }
        if cands.is_empty() {
            let d = self.synthetic.entry("initialize".into()).or_insert_with(|| {
                Rc::new(Def {
                    name: "initialize".into(),
                    span: Span::default(),
                    on_self: false,
                    params: vec![],
                    block: None,
                    ret: None,
                    body: vec![],
                    extern_: None,
                    abstract_: false,
                    vis: Vis::Public,
                    yields: false,
                })
            });
            cands.push((d.clone(), Some(c), a));
        }
        let call = self.invoke(fx, cands, Some(hx(HKind::SelfRef, me.clone(), site.sp)), Some(me.clone()), false, &CallSite { name: "initialize".into(), ..site.clone() })?;
        // `invoke` may have bound arguments to temporaries first
        let unwrap = |h: HExpr| match h.kind {
            HKind::Call(id, _, args, block) => hx(HKind::New(Some(id), args, block), me.clone(), site.sp),
            _ => unreachable!("initialize is always a plain call"),
        };
        let h = unwrap(call);
        Ok(if let Ty::Exact(..) = me { hx(HKind::Upcast(bx(h)), t, site.sp) } else { h })
    }

    pub fn super_(&mut self, fx: &mut Fx, args: Option<&[Arg]>, sp: Span) -> R<HExpr> {
        let (Some(d), Some(t)) = (fx.def.clone(), fx.self_ty.clone()) else {
            return err(sp, "`super` only works inside a method");
        };
        let (Ty::Con(c, a) | Ty::Exact(c, a)) = &t else { unreachable!() };
        let all = self.find_defs(*c, a, &d.name, fx.on_self);
        let at = all.iter().position(|f| Rc::ptr_eq(&f.0, &d));
        let cur = at.and_then(|i| all[i].1);
        let rest: Vec<Cand> = all.into_iter().skip(at.map_or(0, |i| i + 1)).filter(|f| f.1 != cur && !f.0.abstract_).collect();
        if rest.is_empty() {
            if d.name == "initialize" {
                return Ok(hnil(sp));
            }
            return err(sp, format!("no superclass defines `{}`", d.name));
        }
        // `super(name, &block)`
        let given = args.and_then(|a| a.iter().find(|a| a.name.as_deref() == Some("&"))).map(|a| a.value.clone());
        let args = match args {
            Some(a) => a.iter().filter(|a| a.name.as_deref() != Some("&")).map(|a| CArg { name: a.name.clone(), splat: a.splat, val: AVal::Ast(a.value.clone()) }).collect(),
            None => d.params.iter().map(|p| CArg { name: p.rest.then(|| "**".into()), splat: p.splat, val: AVal::Ast(Expr::new(K::Ident(p.name.clone()), sp)) }).collect(),
        };
        let has = given.is_some() || match &d.block {
            Some(b) if self.keeps_block(&d) => fx.find(&b.name).is_some_and(|l| self.shallow(&fx.locals[l].ty) != Ty::Nil),
            _ => fx.inst.is_some_and(|i| self.insts[i].block.is_some()),
        };
        let fwd = Block { params: vec![], body: vec![], span: sp, forward: Some(Box::new(match &d.block {
            _ if given.is_some() => given.unwrap(),
            Some(b) if self.keeps_block(&d) => Expr::new(K::Ident(b.name.clone()), sp),
            _ => Expr::new(K::Yield(vec![]), sp),
        })) };
        let recv = if fx.on_self { None } else {
            fx.use_self();
            Some(hx(HKind::SelfRef, t.clone(), sp))
        };
        let site = CallSite { name: d.name.clone(), args, block: if has { Some(&fwd) } else { None }, sp, nsp: sp, own: true };
        self.invoke(fx, rest, recv, Some(t), fx.on_self, &site)
    }

    // ---- loops ----

    #[allow(clippy::too_many_arguments)]
    fn builtin_loop(&mut self, fx: &mut Fx, recv: &HExpr, c: ClassId, a: &[Ty], name: &str, site: &CallSite, b: &Block) -> R<Option<HExpr>> {
        let int = Ty::int();
        let n = site.args.len();
        let (kind, ptys) = match (c, name) {
            (INT, "times") if n == 0 => (LoopKind::Times, vec![int.clone()]),
            (INT, "upto") if n == 1 => (LoopKind::Upto, vec![int.clone()]),
            (INT, "downto") if n == 1 => (LoopKind::Downto, vec![int.clone()]),
            (INT, "step") if n == 2 => (LoopKind::Step, vec![int.clone()]),
            (RANGE, "each") if n == 0 => (LoopKind::Range, vec![int.clone()]),
            (RANGE, "step") if n == 1 => (LoopKind::RangeStep, vec![int.clone()]),
            (ARRAY, "each") if n == 0 => (LoopKind::Array, vec![a[0].clone()]),
            (ARRAY, "each_with_index") if n == 0 => (LoopKind::ArrayIndex, vec![a[0].clone(), int.clone()]),
            (HASH, "each" | "each_pair") if n == 0 => {
                if b.params.len() == 2 { (LoopKind::Hash, a.to_vec()) } else { (LoopKind::Hash, vec![Ty::Tuple(a.to_vec())]) }
            }
            _ => return Ok(None),
        };
        let mut args = vec![recv.clone()];
        // `10.step(by: 2, to: 100)` is accepted in either order
        let mut list: Vec<&CArg> = site.args.iter().collect();
        list.sort_by_key(|a| a.name.as_deref() == Some("by"));
        for x in list {
            let h = self.arg(fx, &x.val, None)?;
            args.push(self.coerce(h, &int)?);
        }
        self.each(fx, kind, args, &ptys, b, site.sp).map(Some)
    }

    pub fn each(&mut self, fx: &mut Fx, kind: LoopKind, args: Vec<HExpr>, ptys: &[Ty], b: &Block, sp: Span) -> R<HExpr> {
        let endless = kind == LoopKind::Loop;
        let (block, f) = self.block(fx, b, ptys, &Ty::Nil, true, endless)?;
        let t = if endless && !f.breaks { Ty::Never } else { Ty::Nil };
        let h = hx(HKind::Each { kind, args, block }, t, sp);
        Ok(self.loop_value(fx, h, f.brk))
    }

    // ---- invocation ----

    pub fn find_defs(&mut self, c: ClassId, args: &[Ty], name: &str, on_self: bool) -> Vec<Cand> {
        let mut out = vec![];
        for (k, a) in self.mro(c, args) {
            let ds = if on_self { &self.classes[k].sdefs } else { &self.classes[k].defs };
            for d in ds.iter().filter(|d| d.name == name) {
                out.push((d.clone(), Some(k), a.clone()));
            }
        }
        out
    }

    /// Match arguments to parameters; None if the shapes do not fit.
    fn map_args(d: &Def, args: &[CArg]) -> Option<Vec<Slot1>> {
        let mut pos = args.iter().enumerate().filter(|(_, a)| a.name.is_none()).map(|(i, _)| i).peekable();
        let own = |n: &str| d.params.iter().any(|p| !p.rest && p.name == n);
        let loose = args.iter().any(|a| a.name.as_deref() == Some("**"));
        let after = |i: usize| d.params[i + 1..].iter().filter(|p| p.default.is_none() && !p.splat && !p.rest && !args.iter().any(|a| a.name.as_ref() == Some(&p.name))).count();
        let mut out = vec![];
        for (i, p) in d.params.iter().enumerate() {
            if p.rest {
                out.push(Slot1::Named((0..args.len()).filter(|i| args[*i].name.as_ref().is_some_and(|n| !own(n))).collect()));
            } else if let Some(j) = args.iter().position(|a| a.name.as_ref() == Some(&p.name)) {
                out.push(Slot1::One(j));
            } else if p.splat {
                if let Some(&j) = pos.peek().filter(|j| args[**j].splat) {
                    pos.next();
                    out.push(Slot1::Spread(j));
                    continue;
                }
                let mut v = vec![];
                while pos.clone().count() > after(i) {
                    v.push(pos.next()?);
                }
                out.push(Slot1::Splat(v));
            } else if p.default.is_some() && pos.clone().count() <= after(i) {
                if loose {
                    return None;
                }
                out.push(Slot1::Default);
            } else {
                let j = pos.next()?;
                if args[j].splat {
                    return None;
                }
                out.push(Slot1::One(j));
            }
        }
        let named_ok = args.iter().filter_map(|a| a.name.as_ref()).all(|n| own(n) || d.params.iter().any(|p| p.rest));
        (pos.next().is_none() && named_ok).then_some(out)
    }

    pub fn signature(&self, d: &Def) -> String {
        let ps: Vec<String> = d.params.iter().map(|p| {
            let t = p.ty.as_ref().map_or(String::new(), |t| format!(" : {}", self.sm.text(t.span)));
            format!("{}{}{t}{}", if p.rest { "**" } else if p.splat { "*" } else { "" }, p.name, if p.default.is_some() { " = ..." } else { "" })
        }).collect();
        format!("{}({})", d.name, ps.join(", "))
    }

    fn invoke(&mut self, fx: &mut Fx, cands: Vec<Cand>, recv: Option<HExpr>, self_ty: Option<Ty>, on_self: bool, site: &CallSite) -> R<HExpr> {
        let (sp, all) = (site.sp, cands.clone());
        // Shape first: number and names of arguments, then whether a block is taken
        let mut fit: Vec<(Cand, Vec<Slot1>)> = cands.into_iter().filter_map(|c| Self::map_args(&c.0, &site.args).map(|m| (c, m))).collect();
        let takes = |d: &Def| d.yields || d.block.is_some();
        if fit.iter().any(|(c, _)| takes(&c.0) == site.block.is_some()) {
            fit.retain(|(c, _)| takes(&c.0) == site.block.is_some());
        } else if site.block.is_some() && !fit.is_empty() {
            return err(sp, format!("`{}` does not take a block", site.name));
        }
        // `h.merge(b: 2)`: names that no version has are the keys of a hash
        let known = |n: &str| all.iter().any(|c| c.0.params.iter().any(|p| p.name == n));
        let loose = site.args.iter().any(|a| a.name.as_deref() == Some("**"));
        if fit.is_empty() && !loose && site.args.last().is_some_and(|a| a.name.is_some()) && site.args.iter().filter_map(|a| a.name.as_ref()).all(|n| !known(n)) {
            let mut one = site.clone();
            let mut items = vec![];
            one.args.retain(|a| match (&a.name, &a.val) {
                (Some(n), AVal::Ast(e)) => {
                    items.push((Expr::new(K::Sym(n.clone()), e.span), e.clone()));
                    false
                }
                _ => true,
            });
            let hash = Expr::new(K::Hash(items, None), sp);
            if one.args.iter().all(|a| a.name.is_none()) {
                one.args.push(CArg { name: None, splat: false, val: AVal::Ast(hash) });
                if all.iter().any(|c| Self::map_args(&c.0, &one.args).is_some()) {
                    return self.invoke(fx, all, recv, self_ty, on_self, &one);
                }
            }
        }
        if fit.is_empty() {
            let d = &all[0].0;
            if let Some(a) = site.args.iter().find(|a| a.splat) {
                let s = if let AVal::Ast(e) = &a.val { e.span } else { sp };
                return Err(Stop::Err(Diag::new(s, format!("the size of this array is only known when the program runs, so it cannot fill the parameters of `{}`", site.name))
                    .help("only methods with a `*splat` parameter in the same position accept `*array`; otherwise pass the items one by one")));
            }
            if let Some(a) = site.args.iter().find(|a| a.name.as_deref() == Some("**")) {
                let s = if let AVal::Ast(e) = &a.val { e.span } else { sp };
                let open: Vec<String> = d.params.iter().filter(|p| p.default.is_some() && !site.args.iter().any(|a| a.name.as_ref() == Some(&p.name))).map(|p| format!("`{}:`", p.name)).collect();
                return Err(Stop::Err(if d.params.iter().any(|p| p.rest) && !open.is_empty() {
                    Diag::new(s, format!("the keys of this hash are only known when the program runs, and one of them could be meant for {}", open.join(" or ")))
                        .help(format!("pass {} as well; the hash then fills the rest of `{}`", open.join(" and "), self.signature(d)))
                } else {
                    Diag::new(s, format!("the keys of this hash are only known when the program runs, so it cannot fill the parameters of `{}`", site.name))
                        .help(format!("only methods with a `**` parameter accept `**hash`; this one is defined as {}", self.signature(d)))
                }));
            }
            let bad = site.args.iter().filter_map(|a| a.name.as_ref()).find(|n| !d.params.iter().any(|p| p.name == **n));
            let msg = match bad {
                Some(n) => format!("`{}` has no parameter named `{n}`", site.name),
                None => {
                    let req = d.params.iter().filter(|p| p.default.is_none() && !p.splat && !p.rest).count();
                    let max = if d.params.iter().any(|p| p.splat) { format!("{req} or more") } else if req == d.params.iter().filter(|p| !p.rest).count() { req.to_string() } else { format!("{req} to {}", d.params.iter().filter(|p| !p.rest).count()) };
                    format!("wrong number of arguments for `{}`: given {}, expected {max}", site.name, site.args.len())
                }
            };
            let sigs: Vec<String> = all.iter().take(4).map(|c| self.signature(&c.0)).collect();
            return Err(Stop::Err(Diag::new(sp, msg).help(format!("it is defined as {}", sigs.join(" or ")))));
        }
        let mut done: Vec<Option<HExpr>> = vec![None; site.args.len()];
        let typed = fit.iter().any(|(c, _)| c.0.params.iter().any(|p| p.ty.is_some()));
        if fit.len() == 1 && typed {
            // Only literals need to know what is expected. Is one of the others a union?
            let plain = |a: &CArg| match &a.val {
                AVal::Done(_) => true,
                AVal::Ast(e) => matches!(e.kind, K::Ident(_) | K::IVar(_) | K::Call(_)),
            };
            for (i, a) in site.args.iter().enumerate().filter(|(_, a)| !a.splat && plain(a)) {
                let nil = matches!(&a.val, AVal::Ast(Expr { kind: K::Call(c), .. }) if matches!(c.name.as_str(), "new" | "lambda" | "proc"));
                if !nil {
                    done[i] = Some(self.arg(fx, &a.val, None)?);
                }
            }
        }
        if typed && fit.len() == 1 {
            if let Some(i) = self.union_arg(&fit, &site.args, &done, self_ty.as_ref())? {
                return self.split(fx, all, recv, self_ty, on_self, site, done, i);
            }
        }
        if fit.len() > 1 {
            let class = Ty::Con(self.by_name["Class"], vec![]);
            let takes_class = fit.iter().flat_map(|(c, _)| &c.0.params).any(|p| matches!(&p.ty, Some(t) if matches!(&t.kind, TypeExprKind::Named(n, _) if n == "Class")));
            for (i, a) in site.args.iter().enumerate() {
                let want = takes_class && matches!(&a.val, AVal::Ast(Expr { kind: K::Const(_), .. }));
                done[i] = Some(self.arg(fx, &a.val, want.then_some(&class))?);
            }
            let mut hits = self.matching(&fit, &site.args, &done, self_ty.as_ref())?;
            if hits.is_empty() {
                if let Some(i) = self.union_arg(&fit, &site.args, &done, self_ty.as_ref())? {
                    return self.split(fx, all, recv, self_ty, on_self, site, done, i);
                }
                // `[1, 2][0] = "x"`: the item type is too narrow, not the method wrong
                if fit.len() > 1 && site.name == "[]=" {
                    let k = fit.iter().position(|(c, _)| c.0.params.first().and_then(|p| p.ty.as_ref()).is_none_or(|t| self.sm.text(t.span) != "Range")).unwrap_or(0);
                    let ((d, owner, oargs), map) = fit.swap_remove(k);
                    return self.enter(fx, d, owner, oargs, map, done, recv, self_ty, on_self, site);
                }
                let given: Vec<String> = done.iter().flatten().map(|h| self.show(&h.ty)).collect();
                let sigs: Vec<String> = fit.iter().take(6).map(|(c, _)| self.signature(&c.0)).collect();
                let on = self_ty.as_ref().map_or(String::new(), |t| format!("{} ", self.show(t)));
                let at = done.iter().flatten().next().map_or(sp, |h| h.span);
                if let Some(t) = done.iter().flatten().next().map(|h| h.ty.clone()) {
                    self.suspect(at, at, &t, &t);
                }
                let help = match done.iter().flatten().next().map(|h| self.shallow(&h.ty)) {
                    Some(Ty::Opt(_)) => "this can be nil: check it with `if`, give a fallback with `||`, or insist with `.not_nil!`".into(),
                    Some(t) if t.is(STR) && self_ty.as_ref().is_some_and(|t| t.is(INT) || t.is(FLOAT)) => "convert it with `.to_i` or `.to_f`".into(),
                    _ => format!("it accepts {}", sigs.join(" or ")),
                };
                return Err(Stop::Err(Diag::new(at, format!("no version of {on}`{}` accepts {}", site.name, given.join(", "))).help(help)));
            }
            if hits.len() > 1 && !self.force {
                // An argument of unknown type could still rule some of them out
                for h in done.iter().flatten().map(|h| (h.ty.clone(), h.span)).collect::<Vec<_>>() {
                    let typed = |s: &Self, i: &usize| fit[*i].0 .0.params.iter().any(|p| p.ty.as_ref().is_some_and(|t| s.sm.text(t.span).len() > 1));
                    if hits.iter().any(|i| typed(self, i)) {
                        self.known(&h.0, h.1)?;
                    }
                }
                // What was unknown may have been found out just now
                hits = self.matching(&fit, &site.args, &done, self_ty.as_ref())?;
            }
            // Still unknown: a version that takes anything is a safer guess than a specific one
            let unknown = done.iter().flatten().any(|h| matches!(self.shallow(&h.ty), Ty::Var(_)));
            let any = hits.iter().copied().find(|i| unknown && fit[*i].0 .0.params.iter().all(|p| p.ty.is_none()));
            // `[1] + rest(n - 1)`: most likely more of the same
            let any = any.filter(|_| !matches!(self_ty, Some(Ty::Con(ARRAY | HASH, _))) || !matches!(site.name.as_str(), "+" | "merge"));
            let keep = any.unwrap_or(hits[0]);
            // `show(x : Int)` and `show(x)`: an `Int | String` needs both
            if let Some(i) = self.better_apart(&fit, keep, &site.args, &done, self_ty.as_ref())? {
                return self.split(fx, all, recv, self_ty, on_self, site, done, i);
            }
            fit = fit.into_iter().skip(keep).take(1).collect();
        }
        let ((d, owner, oargs), map) = fit.pop().unwrap();
        self.enter(fx, d, owner, oargs, map, done, recv, self_ty, on_self, site)
    }

    /// An argument that can have several types, not all of which any version accepts.
    fn union_arg(&mut self, fit: &[(Cand, Vec<Slot1>)], site: &[CArg], done: &[Option<HExpr>], self_ty: Option<&Ty>) -> R<Option<usize>> {
        for (i, h) in done.iter().enumerate() {
            let Some(h) = h else { continue };
            if !matches!(self.shallow(&h.ty), Ty::Union(_)) {
                continue;
            }
            let mut only = vec![None; done.len()];
            only[i] = Some(h.clone());
            if self.matching(fit, site, &only, self_ty)?.is_empty() {
                return Ok(Some(i));
            }
        }
        Ok(None)
    }

    /// An argument that the version `keep` takes because it takes anything, while another
    /// version is made for one of the types it can have.
    fn better_apart(&mut self, fit: &[(Cand, Vec<Slot1>)], keep: usize, site: &[CArg], done: &[Option<HExpr>], self_ty: Option<&Ty>) -> R<Option<usize>> {
        let written = |k: usize, i: usize| {
            let (c, m) = &fit[k];
            c.0.params.iter().zip(m).any(|(p, s)| matches!(s, Slot1::One(j) if *j == i) && p.ty.is_some())
        };
        for (i, h) in done.iter().enumerate() {
            let Some(h) = h else { continue };
            let ms = match self.shallow(&h.ty) {
                Ty::Union(ts) => ts,
                Ty::Opt(t) => vec![(*t).clone(), Ty::Nil],
                _ => continue,
            };
            if written(keep, i) || self.has_vars(&h.ty) {
                continue;
            }
            let ms: Vec<Ty> = ms.iter().flat_map(|m| match self.shallow(m) {
                Ty::Union(ts) => ts,
                m => vec![m],
            }).collect();
            for m in ms {
                let mut one = done.to_vec();
                one[i] = Some(hx(HKind::SelfRef, m, h.span));
                if self.matching(fit, site, &one, self_ty)?.first().is_some_and(|k| written(*k, i)) {
                    return Ok(Some(i));
                }
            }
        }
        Ok(None)
    }

    /// `1 + x` where `x` is an Int or a Float: choose the version for each separately.
    #[allow(clippy::too_many_arguments)]
    fn split(&mut self, fx: &mut Fx, cands: Vec<Cand>, recv: Option<HExpr>, self_ty: Option<Ty>, on_self: bool, site: &CallSite, done: Vec<Option<HExpr>>, at: usize) -> R<HExpr> {
        let mut sets = vec![];
        let recv = recv.map(|r| {
            let (s, r) = self.temp(fx, r);
            sets.extend(s);
            r
        });
        let mut args = site.args.clone();
        for (a, h) in args.iter_mut().zip(done) {
            if let Some(h) = h {
                let (s, h) = self.temp(fx, h);
                sets.extend(s);
                a.val = AVal::Done(h);
            }
        }
        let AVal::Done(h) = args[at].val.clone() else { unreachable!() };
        let (sp, span) = (site.sp, h.span);
        let all = self.show(&h.ty);
        let ty = self.shallow(&h.ty);
        let whole = ty.clone();
        let name = self.word(span, "x");
        let mut call = |s: &mut Self, fx: &mut Fx, x: HExpr| {
            let one = s.show(&x.ty);
            let mut args = args.clone();
            args[at].val = AVal::Done(hx(x.kind, x.ty, span));
            let part = if let AVal::Done(h) = &args[at].val { Some(h.ty.clone()) } else { None };
            let r = s.invoke(fx, cands.clone(), recv.clone(), self_ty.clone(), on_self, &CallSite { args, ..site.clone() });
            if let (Err(Stop::Err(d)), Some(part)) = (&r, part) {
                s.suspect(d.span, span, &whole, &part);
            }
            r.map_err(|e| match e {
                Stop::Err(mut d) if d.trace.is_empty() && (d.msg.starts_with("expected") || d.msg.starts_with("no version")) => {
                    d.label = format!("this is {all}, so it can be {one} here");
                    d.help = Some(format!("check the type first, for example with `if {name}.is_a?({one})` or `case {name}`"));
                    Stop::Err(d)
                }
                e => e,
            })
        };
        let r = match ty {
            Ty::Union(ts) => self.dispatch_union(fx, h, &ts, sp, &mut call)?,
            Ty::Opt(t) => {
                let base = fx.flow.clone();
                let some = hx(HKind::IsSome(bx(h.clone())), Ty::bool(), sp);
                let a = call(self, fx, hx(HKind::Narrow(bx(h), true), (*t).clone(), sp))?;
                let first = std::mem::replace(&mut fx.flow, base);
                let b = call(self, fx, hnil(sp))?;
                fx.flow = merge(first, std::mem::take(&mut fx.flow));
                let (x, y) = (self.value_ty(&a.ty), self.value_ty(&b.ty));
                let Some(ty) = self.join_values(&x, &y)? else {
                    return err(sp, format!("this returns {} for nil but {} for others", self.show(&y), self.show(&x)));
                };
                let (a, b) = (self.coerce(a, &ty)?, self.coerce(b, &ty)?);
                hx(HKind::If(bx(some), bx(a), bx(b)), ty, sp)
            }
            _ => unreachable!(),
        };
        let ty = r.ty.clone();
        sets.push(r);
        Ok(if sets.len() == 1 { sets.pop().unwrap() } else { hx(HKind::Block(sets), ty, sp) })
    }

    /// The versions that accept these arguments, exact matches first.
    fn matching(&mut self, fit: &[(Cand, Vec<Slot1>)], site: &[CArg], done: &[Option<HExpr>], self_ty: Option<&Ty>) -> R<Vec<usize>> {
        for strict in [true, false] {
            let mut hits = vec![];
            for (i, (c, m)) in fit.iter().enumerate() {
                if self.accepts(c, m, site, done, self_ty, strict)? {
                    hits.push(i);
                }
            }
            if hits.is_empty() {
                continue;
            }
            // `show(x : Animal)` is closer to a Dog than `show(x)`, and `show(x : Pet)` may be
            // closer still
            let mut near = vec![];
            for (i, (c, m)) in fit.iter().enumerate() {
                if let Some(n) = self.distance(c, m, done, self_ty)? {
                    near.push((n, i));
                }
            }
            near.sort();
            let all_plain = |i: usize| fit[i].0 .0.params.iter().all(|p| p.ty.is_none());
            if strict && !all_plain(hits[0]) {
                return Ok(hits);
            }
            let near: Vec<usize> = near.into_iter().map(|n| n.1).collect();
            hits.retain(|h| !near.contains(h));
            return Ok(near.into_iter().chain(hits).collect());
        }
        Ok(vec![])
    }

    /// How far the classes of the arguments are from the parameter types of a version that takes
    /// them for being a subclass. None if that is not how it takes them.
    fn distance(&mut self, c: &Cand, m: &[Slot1], done: &[Option<HExpr>], self_ty: Option<&Ty>) -> R<Option<usize>> {
        let mut tenv = c.1.map_or(HashMap::new(), |k| self.class_tenv(k, &c.2));
        if let Some(t) = self_ty {
            tenv.insert("self".into(), t.clone());
        }
        let scope = c.1.map_or(String::new(), |k| self.classes[k].name.clone());
        let mut far = 0;
        for (p, s) in c.0.params.iter().zip(m) {
            let (Slot1::One(i), Some(t)) = (s, &p.ty) else { continue };
            let Some(h) = &done[*i] else { continue };
            let t = self.resolve_type(t, &scope, &mut tenv, true)?;
            let (a, t) = (self.shallow(&h.ty), self.shallow(&t));
            if let (Ty::Con(a, _) | Ty::Exact(a, _), Ty::Con(b, _)) = (&a, &t) {
                if a != b && *b != OBJECT {
                    let Some(n) = self.ancestors(*a).iter().position(|x| x == b) else { return Ok(None) };
                    far += n + 1;
                    continue;
                }
            }
            if !self.fits(&a, &t, true, false) {
                return Ok(None);
            }
        }
        Ok((far > 0).then_some(far))
    }

    /// Do the argument types match the written parameter types?
    fn accepts(&mut self, c: &Cand, m: &[Slot1], site: &[CArg], done: &[Option<HExpr>], self_ty: Option<&Ty>, strict: bool) -> R<bool> {
        let mut tenv = c.1.map_or(HashMap::new(), |k| self.class_tenv(k, &c.2));
        if let Some(t) = self_ty {
            tenv.insert("self".into(), t.clone());
        }
        let scope = c.1.map_or(String::new(), |k| self.classes[k].name.clone());
        for (p, s) in c.0.params.iter().zip(m) {
            let Some(t) = &p.ty else { continue };
            let t = self.resolve_type(t, &scope, &mut tenv, true)?;
            let one = |s: &mut Self, i: usize, t: &Ty| {
                let Some(h) = done[i].as_ref() else { return true };
                s.fits(&h.ty.clone(), t, strict, matches!(h.kind, HKind::Int(_)))
            };
            let ok = match s {
                Slot1::Default => true,
                Slot1::One(i) => one(self, *i, &t),
                Slot1::Splat(v) => v.iter().all(|i| one(self, *i, &t)),
                Slot1::Spread(i) => one(self, *i, &Ty::array(t)),
                Slot1::Named(v) => v.iter().all(|i| {
                    let t = if site[*i].name.as_deref() == Some("**") { Ty::Con(HASH, vec![Ty::Con(SYM, vec![]), t.clone()]) } else { t.clone() };
                    one(self, *i, &t)
                }),
            };
            if !ok {
                return Ok(false);
            }
        }
        Ok(true)
    }

    #[allow(clippy::too_many_arguments)]
    fn enter(&mut self, fx: &mut Fx, d: Rc<Def>, owner: Option<ClassId>, oargs: Vec<Ty>, map: Vec<Slot1>, mut done: Vec<Option<HExpr>>, recv: Option<HExpr>, self_ty: Option<Ty>, on_self: bool, site: &CallSite) -> R<HExpr> {
        let sp = site.sp;
        let mut tenv = owner.map_or(HashMap::new(), |k| self.class_tenv(k, &oargs));
        if let Some(t) = &self_ty {
            tenv.insert("self".into(), t.clone());
        }
        let scope = owner.map_or(String::new(), |k| self.classes[k].name.clone());
        let mut args: Vec<Option<HExpr>> = vec![];
        // Looking up a key of another type is a mistake, not a reason to widen the hash
        let internal = self.sm.file(self.sm.origin(d.span).file).internal;
        let looks = internal && owner.is_some_and(|k| k == ARRAY || k == HASH) && matches!(d.name.as_str(), "[]" | "[]?" | "__get" | "key?" | "has_key?" | "include?" | "fetch" | "delete" | "dig" | "==" | "<=>" | "key" | "value?");
        // A lambda among the arguments whose parameters only the method can explain
        let mut unclear: Option<Stop> = None;
        for (at, (p, s)) in d.params.iter().zip(map).enumerate() {
            let slot = (Rc::as_ptr(&d), at);
            let wide = self.param_over.get(&slot).cloned().map(|t| self.freshen(&t));
            let t = match &p.ty {
                Some(t) => Some(self.resolve_type(t, &scope, &mut tenv, true)?),
                None => None,
            };
            let mut one = |s: &mut Self, fx: &mut Fx, i: usize, t: Option<&Ty>| -> R<HExpr> {
                let h = match done[i].take() {
                    Some(h) => h,
                    None => match (s.arg(fx, &site.args[i].val, t), &site.args[i].val) {
                        (Err(e @ Stop::Stuck(_)), AVal::Ast(a)) if matches!(a.kind, K::Lambda(_)) && d.extern_.is_none() => {
                            let Some(t) = fx.over.get(&crate::unify::Slot::Here(a.span, 8)).cloned() else { return Err(e) };
                            unclear = Some(e);
                            hx(HKind::SelfRef, t, a.span)
                        }
                        (r, _) => r?,
                    },
                };
                match t {
                    Some(t) => {
                        let was = std::mem::replace(&mut s.looking, looks);
                        let r = s.coerce(h, t);
                        s.looking = was;
                        match (r, &recv) {
                            // `total + 1`: what is on the left decides what is expected
                            (Err(Stop::Err(mut d)), Some(me)) if internal && d.msg.starts_with("expected") && is_operator(&site.name) => {
                                s.suspect(d.span, me.span, &me.ty, &me.ty);
                                d.label = format!("{}, and the left side is {}", d.label, s.show(&me.ty));
                                if s.shallow(&me.ty).is(STR) && site.name != "+" {
                                    d.help = Some("to calculate with the left side, convert it with `.to_i` or `.to_f`".into());
                                }
                                Err(Stop::Err(d))
                            }
                            (r, _) => r,
                        }
                    }
                    None => {
                        let t = s.value_ty(&h.ty);
                        s.coerce(h, &t)
                    }
                }
            };
            args.push(match s {
                Slot1::Default if d.extern_.is_some() => {
                    let h = self.ex(fx, p.default.as_ref().unwrap(), t.as_ref().map_or(Want::Any, Want::Ty))?;
                    Some(match &t {
                        Some(t) => self.coerce(h, t)?,
                        None => h,
                    })
                }
                Slot1::Default => None,
                Slot1::One(i) => {
                    let mut h = one(self, fx, i, t.as_ref())?;
                    if h.ty == Ty::Never {
                        return Ok(h);
                    }
                    if let Some(w) = &wide {
                        h = self.try_coerce(h, w).unwrap_or_else(|h| h);
                    }
                    if t.is_none() && d.name == "initialize" {
                        self.widen_list(slot, &h.ty)?;
                    }
                    Some(h)
                }
                Slot1::Splat(v) => {
                    let mut hs = vec![];
                    let t = match t {
                        Some(t) => {
                            for i in v {
                                hs.push(one(self, fx, i, Some(&t))?);
                            }
                            t
                        }
                        None => {
                            for i in v {
                                hs.push(one(self, fx, i, None)?);
                            }
                            let t = match &wide {
                                Some(Ty::Con(_, a)) => a[0].clone(),
                                _ => self.fresh(),
                            };
                            let fixed = wide.is_some();
                            if hs.is_empty() {
                                self.empty_literal(fx, std::slice::from_ref(&t), sp);
                            }
                            // `*args` that mixes types is a tuple, which can be passed on with `*args`
                            if !fixed && self.mixed(&hs) {
                                let ts = hs.iter().map(|h| self.value_ty(&h.ty)).collect();
                                args.push(Some(hx(HKind::Tuple(hs), Ty::Tuple(ts), sp)));
                                continue;
                            }
                            hs = self.same_type(hs, &t, fixed, &format!("the arguments for `*{}`", p.name))?;
                            t
                        }
                    };
                    if d.name == "initialize" {
                        self.widen_list(slot, &Ty::array(t.clone()))?;
                    }
                    Some(hx(HKind::Array(hs), Ty::array(t), sp))
                }
                Slot1::Named(v) => Some(self.options(fx, &v, t, site)?),
                Slot1::Spread(i) => {
                    let t = Ty::array(t.unwrap_or_else(|| self.fresh()));
                    Some(one(self, fx, i, Some(&t))?)
                }
            });
        }
        // Written block type: `&block : T -> U`
        let sig = match d.block.as_ref().and_then(|b| b.ty.as_ref()) {
            Some(t) => match self.resolve_type(t, &scope, &mut tenv, true)? {
                Ty::Proc(p, r) => Some((p, *r)),
                _ => return err(d.span, "a block parameter needs a proc type such as `Int -> String`"),
            },
            None => None,
        };
        if let Some(tpl) = &d.extern_ {
            self.note_call(fx, &site.name, site.nsp, &d, None);
            let Some(rt) = &d.ret else {
                return err(d.span, "an `extern def` needs a return type");
            };
            let ret = self.resolve_type(rt, &scope, &mut tenv, true)?;
            let item = match &rt.kind {
                TypeExprKind::Option(t) => Some(self.resolve_type(t, &scope, &mut tenv, true)?),
                _ => None,
            };
            let mut list = vec![];
            if let Some(r) = recv {
                list.push(("self".to_string(), r));
            }
            for (p, a) in d.params.iter().zip(args) {
                if p.ty.is_none() {
                    return err(p.span, "parameters of an `extern def` need types");
                }
                list.push((p.name.clone(), a.unwrap()));
            }
            let mut block = None;
            let mut frame = None;
            if let Some(b) = site.block {
                let Some((ps, r)) = sig else {
                    return err(d.span, "the block of an `extern def` needs a type");
                };
                let (h, f) = self.block(fx, b, &ps, &r, false, false)?;
                (block, frame) = (Some(h), Some(f));
            }
            let user = !self.sm.file(self.sm.origin(d.span).file).internal;
            let h = hx(HKind::Extern { tpl: tpl.clone(), args: list, block, user, item }, ret, sp);
            return self.broken_off(fx, h, frame);
        }
        let ret = match &d.ret {
            _ if d.name == "initialize" || (d.name.ends_with('=') && !matches!(d.name.as_str(), "==" | "<=" | ">=" | "===")) => Ty::Nil,
            Some(t) => self.resolve_type(t, &scope, &mut tenv, true)?,
            None => self.fresh(),
        };
        let mut atys: Vec<Option<Ty>> = args.iter().map(|a| a.as_ref().map(|h| h.ty.clone())).collect();
        let captured = self.keeps_block(&d);
        if let (true, Some(f), Some(from)) = (captured, site.block.and_then(|b| b.forward.as_ref()), fx.def.clone()) {
            let own = match &f.kind {
                K::Yield(v) => v.is_empty(),
                K::Ident(n) => fx.find(n).is_none() && from.block.as_ref().is_some_and(|b| b.name == *n),
                _ => false,
            };
            if own && from.block.as_ref().is_some_and(|b| !b.name.is_empty()) && self.keep_blocks.insert(Rc::as_ptr(&from)) {
                return Err(Stop::Restart);
            }
        }
        let mut proc_ty = None;
        if captured {
            let t = match (site.block, &sig) {
                (None, _) => Ty::Nil,
                (Some(_), Some((p, r))) => Ty::Proc(p.clone(), Box::new(r.clone())),
                (Some(b), None) => {
                    let ret = if self.void_blocks.contains(&Rc::as_ptr(&d)) { Ty::Void } else { self.fresh() };
                    // A block may ignore what it is given: `on("x") { |v| ... }` and `on("y") { ... }`
                    let mut n = b.params.len();
                    if b.forward.is_none() {
                        let most = self.block_arity.entry(Rc::as_ptr(&d)).or_insert(n);
                        if *most < n {
                            *most = n;
                            return Err(Stop::Restart);
                        }
                        n = *most;
                    } else if let Some(Some(Ty::Proc(p, _))) = b.forward.as_ref().map(|f| self.forwarded(fx, f)).transpose()? {
                        n = p.len() - self.own_self(&p).is_some() as usize;
                    }
                    let mut ps: Vec<Ty> = (0..n).map(|_| self.fresh()).collect();
                    // The block may be run by `instance_eval` later, which decides its `self`
                    let plain = match &b.forward {
                        Some(f) if self.rebinds => matches!(self.forwarded(fx, f)?, Some(Ty::Proc(p, _)) if self.own_self(&p).is_none()),
                        _ => false,
                    };
                    if self.rebinds && !plain {
                        let s = self.fresh();
                        ps.insert(0, self.as_self(s));
                    }
                    Ty::Proc(ps, Box::new(ret))
                }
            };
            atys.push(Some(t.clone()));
            proc_ty = Some(t);
        }
        let has_block = site.block.is_some() && !captured;
        // Item types of its own: other callers of this method keep theirs
        let given: Vec<Ty> = self_ty.iter().chain(atys.iter().flatten()).cloned().collect();
        let self_ty = self_ty.map(|t| self.loosen(&t));
        atys.iter_mut().flatten().for_each(|t| {
            let u = self.loosen(t);
            *t = u;
        });
        let me = self_ty.as_ref().map(|t| self.resolve(t));
        // Reuse an instance with the same types. With a block, only a recursive call can.
        let mut found = None;
        let mine: Vec<Option<Ty>> = std::iter::once(me.clone()).chain(atys.iter().map(|a| a.as_ref().map(|t| self.resolve(t)))).collect();
        for i in self.known_insts(Rc::as_ptr(&d), &mine) {
            let n = &self.insts[i];
            if self.states[i].state == State::Dropped || n.args.len() != atys.len() {
                continue;
            }
            let same = n.on_self == on_self
                && n.self_ty.as_ref().map(|t| self.resolve(t)) == me
                && n.args.iter().map(|a| a.as_ref().map(|t| self.resolve(t))).eq(mine[1..].iter().cloned())
                && n.block.is_some() == has_block
                && (!has_block || self.states[i].state == State::Running);
            if same {
                found = Some(i);
                let mine = fx.old_sites.iter().find(|(_, j)| **j == i).map(|(k, _)| *k);
                if let Some(k) = mine {
                    // An earlier attempt at this body made it, and is still waiting for it
                    fx.old_sites.remove(&k);
                    fx.sites.insert(k, i);
                } else if fx.inst != Some(i) && !fx.sites.values().any(|j| *j == i) {
                    self.states[i].shared = true;
                }
                break;
            }
        }
        let mut key = None;
        let open = |s: &Self| atys.iter().chain([&self_ty]).flatten().any(|t| s.has_vars(t));
        let mut k = (site.nsp, Rc::as_ptr(&d), 0);
        while fx.sites.contains_key(&k) {
            k.2 += 1;
        }
        if let Some(i) = found.filter(|i| open(self) && !fx.sites.values().any(|j| j == i)) {
            fx.sites.insert(k, i);
        }
        if found.is_none() && (has_block || open(self)) {
            let exact = |t: &Option<Ty>| matches!(t, Some(Ty::Exact(..)));
            found = fx.old_sites.remove(&k).filter(|&i| {
                let n = self.insts[i].clone_types();
                self.states[i].state != State::Dropped
                    && n.0.is_some() == self_ty.is_some()
                    && exact(&n.0) == exact(&self_ty)
                    && n.1.len() == atys.len()
                    && self.insts[i].on_self == on_self
                    && n.1.iter().zip(&atys).chain([(&n.0, &self_ty)]).all(|(o, t)| match (o, t) {
                        (Some(o), Some(t)) => self.fits(o, t, true, false),
                        (o, t) => o.is_none() == t.is_none(),
                    })
            });
            if let Some(i) = found {
                let (olds, news) = (self.insts[i].args.clone(), atys.clone());
                for (o, n) in olds.iter().flatten().zip(news.iter().flatten()) {
                    self.unify(o, n);
                }
                if let (Some(o), Some(n)) = (self.insts[i].self_ty.clone(), &self_ty) {
                    self.unify(&o, n);
                }
                if let (Some((Some(ps), r)), Some((qs, q))) = (self.insts[i].block.clone(), &sig) {
                    for (p, q) in ps.iter().zip(qs) {
                        self.unify(p, q);
                    }
                    self.unify(&r, q);
                }
            }
            key = Some(k);
        }
        let fresh_inst = found.is_none() || key.is_some();
        let id = match found {
            Some(i) => {
                if self.states[i].state == State::Running {
                    self.states[i].ret_used = true;
                }
                self.unify(&ret, &self.insts[i].ret.clone());
                i
            }
            None => {
                let block = has_block.then(|| match &sig {
                    Some((p, r)) => (Some(p.clone()), r.clone()),
                    None => (None, self.fresh()),
                });
                let i = self.add_inst(Inst {
                    name: d.name.clone(),
                    self_ty: self_ty.clone(),
                    on_self,
                    owner,
                    args: atys,
                    params: vec![],
                    block,
                    ret,
                    body: None,
                    def: Some(d.clone()),
                }, tenv, scope, sp);
                if d.ret.is_none() {
                    let key = self.inst_key(i);
                    self.states[i].key = key.clone();
                    if let Some(t) = self.ret_over.get(&key).cloned() {
                        self.insts[i].ret = self.freshen(&t);
                    }
                }
                self.by_def.entry(Rc::as_ptr(&d)).or_default().open.push(i);
                i
            }
        };
        if let Some(k) = key {
            fx.sites.insert(k, id);
        }
        let own: Vec<Ty> = self.insts[id].self_ty.iter().chain(self.insts[id].args.iter().flatten()).cloned().collect();
        for (a, b) in own.iter().zip(&given) {
            self.follow(a, b);
        }
        self.trace_args(fx, id, &args);
        self.note_call(fx, &site.name, site.nsp, &d, Some(id));
        if captured {
            args.push(Some(match (site.block, proc_ty.unwrap()) {
                (Some(b), Ty::Proc(p, r)) => {
                    // The method may reveal what its block is given
                    if fresh_inst && self.states[id].state == State::Pending && p.iter().any(|t| self.has_vars(t)) {
                        self.infer_inst(id)?;
                    }
                    // Callbacks such as `on(:save) { ... }` may each return something else
                    let set = sig.is_none() && !matches!(self.shallow(&r), Ty::Var(_) | Ty::Void);
                    match self.proc_arg(fx, b, p, *r) {
                        // `Again`: nil and a value, which only a wider type could hold
                        Err(Stop::Err(_) | Stop::Again) if set && !self.stale && self.void_blocks.insert(Rc::as_ptr(&d)) => return Err(Stop::Restart),
                        r => r?,
                    }
                }
                _ => hnil(sp),
            }));
        }
        if fresh_inst && self.states[id].state == State::Pending {
            self.infer_inst(id)?;
        }
        let mut block = None;
        let mut frame = None;
        if let (Some(b), true) = (site.block, has_block) {
            let (ps, r) = self.insts[id].block.clone().unwrap();
            if self.states[id].state == State::Done && !self.states[id].block_used && matches!(self.shallow(&r), Ty::Var(_)) {
                self.unify(&r, &Ty::Nil);
            }
            let ps = match ps {
                Some(p) => p,
                None => {
                    // Not reached a `yield` yet (or never will)
                    let n = match &b.forward {
                        None => b.params.len(),
                        // `&block`: as many values as this method itself gives the block
                        Some(_) => {
                            let mut n = 0;
                            for e in fx.def.iter().flat_map(|d| &d.body) {
                                e.walk(&mut |e| match &e.kind {
                                    K::Yield(a) => n = n.max(a.len()),
                                    // `block.call(a, b)`
                                    K::Call(c) if c.name == "call" && matches!(&c.recv, Some(r) if matches!(&r.kind, K::Ident(b) if fx.def.as_ref().and_then(|d| d.block.as_ref()).is_some_and(|x| x.name == *b))) => n = n.max(c.args.len()),
                                    _ => {}
                                });
                            }
                            n.max(1)
                        }
                    };
                    let p: Vec<Ty> = (0..n).map(|_| self.fresh()).collect();
                    if self.states[id].state != State::Done {
                        self.insts[id].block.as_mut().unwrap().0 = Some(p.clone());
                    }
                    p
                }
            };
            if self.states[id].state == State::Done && self.insts[id].block.as_ref().unwrap().0.is_none() {
                // The block is never called: do not compile it
                return Ok(hx(HKind::Call(id, recv.map(bx), args, Some(HBlock { params: vec![], me: None, ptys: vec![], body: bx(hnil(sp)), ret: Ty::Nil, brk: None, scope: usize::MAX, span: b.span })), self.insts[id].ret.clone(), sp));
            }
            let (h, f) = self.block(fx, b, &ps, &r, false, false)?;
            (block, frame) = (Some(h), Some(f));
            if self.states[id].state == State::Pending {
                self.infer_inst(id)?;
            }
        }
        if let Some(e) = unclear {
            return Err(e);
        }
        // Whoever uses an unfinished result must be checked again if it widens later
        if self.states[id].state != State::Done {
            self.states[id].ret_used = true;
        }
        let ret = self.shallow(&self.insts[id].ret.clone());
        let h = hx(HKind::Call(id, recv.map(bx), args, block), ret, sp);
        self.broken_off(fx, h, frame)
    }

    /// The hash for `**options`.
    fn options(&mut self, fx: &mut Fx, which: &[usize], t: Option<Ty>, site: &CallSite) -> R<HExpr> {
        let sp = site.sp;
        let sym = |n: &str, sp| Expr::new(K::Sym(n.into()), sp);
        let mut all: Option<Expr> = None;
        let mut pairs = vec![];
        let call = |recv: Expr, name: &str, arg: Option<Expr>, sp: Span| {
            let args = arg.into_iter().map(|value| Arg { name: None, splat: false, value }).collect();
            Expr::new(K::Call(Box::new(Call { recv: Some(recv), name: name.into(), name_span: sp, args, block: None, safe: false })), sp)
        };
        for (n, i) in which.iter().enumerate() {
            let a = &site.args[*i];
            let AVal::Ast(e) = &a.val else { return err(sp, "this call cannot take named arguments") };
            if a.name.as_deref() != Some("**") {
                pairs.push((sym(a.name.as_ref().unwrap(), e.span), e.clone()));
            }
            let end = n + 1 == which.len();
            if !pairs.is_empty() && (end || site.args[which[n + 1]].name.as_deref() == Some("**")) {
                let at = pairs[0].1.span.to(e.span);
                let h = Expr::new(K::Hash(std::mem::take(&mut pairs), None), at);
                all = Some(match all { None => h, Some(b) => call(b, "merge", Some(h), at) });
            }
            if a.name.as_deref() == Some("**") {
                all = Some(match all { None => call(e.clone(), "dup", None, e.span), Some(b) => call(b, "merge", Some(e.clone()), e.span) });
            }
        }
        let v = t.clone().unwrap_or_else(|| self.fresh());
        let want = Ty::Con(HASH, vec![Ty::Con(SYM, vec![]), v.clone()]);
        let Some(e) = all else {
            if t.is_none() {
                self.empty_literal(fx, std::slice::from_ref(&v), sp);
            }
            return Ok(hx(HKind::Hash(vec![]), want, sp));
        };
        let h = self.ex(fx, &e, if t.is_some() { Want::Ty(&want) } else { Want::Any })?;
        if t.is_some() { self.coerce(h, &want) } else { Ok(h) }
    }

    /// `Group.new([circle])` and `Group.new([circle, square])` fill the same instance variable,
    /// so a list given to a constructor gets the item type that fits all calls.
    fn widen_list(&mut self, slot: (*const Def, usize), t: &Ty) -> R<()> {
        let t = self.resolve(t);
        if !t.is(ARRAY) || self.has_vars(&t) {
            return Ok(());
        }
        let Some(old) = self.param_seen.insert(slot, t.clone()) else { return Ok(()) };
        let (Ty::Con(_, a), Ty::Con(_, b)) = (&old, &t) else { return Ok(()) };
        if a[0] == b[0] {
            return Ok(());
        }
        match self.join(&a[0], &b[0]) {
            Some(j) if self.param_over.get(&slot) != Some(&Ty::array(j.clone())) => {
                self.param_over.insert(slot, Ty::array(j));
                self.stale = true;
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// The type of the proc in `&handler`, unless it is the block of this method.
    /// Does this method use its block as a value, and not only to run it?
    pub fn keeps_block(&self, d: &Rc<Def>) -> bool {
        d.block.as_ref().is_some_and(|b| b.captured) || self.keep_blocks.contains(&Rc::as_ptr(d))
    }

    fn forwarded(&mut self, fx: &mut Fx, f: &Expr) -> R<Option<Ty>> {
        if matches!(&f.kind, K::Yield(_)) || matches!(&f.kind, K::Call(c) if c.name == "method") {
            return Ok(None);
        }
        let h = self.val(fx, f)?;
        Ok(Some(self.shallow(&h.ty)))
    }

    /// The type of a block parameter that becomes `self`.
    fn as_self(&self, t: Ty) -> Ty {
        Ty::Con(self.by_name["Self__"], vec![t])
    }

    /// What `self` is in a block that is given these values, if not the usual one.
    pub fn own_self(&self, ptys: &[Ty]) -> Option<Ty> {
        match self.follow_var(ptys.first()?) {
            Ty::Con(c, a) if self.classes[c].name == "Self__" => Some(a[0].clone()),
            _ => None,
        }
    }

    /// The block or proc passed to a parameter that keeps it.
    fn proc_arg(&mut self, fx: &mut Fx, b: &Block, ptys: Vec<Ty>, ret: Ty) -> R<HExpr> {
        if let Some(f) = &b.forward {
            // `&handler` where `handler` already is a proc
            if !matches!(&f.kind, K::Yield(_)) && !matches!(&f.kind, K::Call(c) if c.name == "method") {
                let h = self.val(fx, f)?;
                return self.coerce(h, &Ty::Proc(ptys, Box::new(ret)));
            }
        }
        let n = b.params.len();
        let given = ptys.len() - self.own_self(&ptys).is_some() as usize;
        if n > given && given != 1 {
            return err(b.span, format!("this block takes {n} parameters but is given {given}"));
        }
        self.lambda(fx, b, ptys, ret)
    }

    /// Account for `break` in the block of a call.
    fn broken_off(&mut self, fx: &mut Fx, mut h: HExpr, f: Option<Frame>) -> R<HExpr> {
        let Some(f) = f.filter(|f| f.breaks) else { return Ok(h) };
        let sp = h.span;
        let l = fx.new_local("done", h.ty.clone(), sp);
        fx.locals[l].param = true;
        fx.locals[l].read_nested = true;
        fx.flow.assigned.insert(l);
        let ok = hx(HKind::Local(l), h.ty.clone(), sp);
        let broken = match f.brk {
            None => hnil(sp),
            Some(b) => {
                let t = self.resolve(&fx.locals[b].ty);
                let v = hx(HKind::Local(b), t.clone(), sp);
                match t {
                    Ty::Opt(t) if !f.plain => hx(HKind::Narrow(bx(v), true), *t, sp),
                    _ => v,
                }
            }
        };
        let (a, b) = (h.ty.clone(), broken.ty.clone());
        let Some(t) = self.join(&a, &b) else {
            return err(sp, format!("this gives {} normally but {} after `break`", self.show(&a), self.show(&b)));
        };
        let brk = Some((l, bx(self.coerce(ok, &t)?), bx(self.coerce(broken, &t)?)));
        match &mut h.kind {
            HKind::Call(_, _, _, Some(b)) | HKind::New(_, _, Some(b)) | HKind::Extern { block: Some(b), .. } => b.brk = brk,
            _ => {}
        }
        h.ty = t;
        Ok(h)
    }

    // ---- protocols that also cover nil and tuples ----

    pub fn make_str(&mut self, fx: &mut Fx, h: HExpr, inspect: bool) -> R<HExpr> {
        let sp = h.span;
        let s = |t: &str| hx(HKind::Str(t.into()), Ty::str(), sp);
        let ty = self.known(&h.ty, sp)?;
        Ok(match &ty {
            Ty::Con(STR, _) if !inspect => h,
            Ty::Nil => {
                let v = s(if inspect { "nil" } else { "" });
                if simple(&h) { v } else { seq(Some(h), v) }
            }
            Ty::Opt(t) => {
                let (set, h) = self.temp(fx, h);
                let v = self.make_str(fx, hx(HKind::Narrow(bx(h.clone()), true), (**t).clone(), sp), inspect)?;
                let test = hx(HKind::IsSome(bx(h)), Ty::bool(), sp);
                seq(set, hx(HKind::If(bx(test), bx(v), bx(s(if inspect { "nil" } else { "" }))), Ty::str(), sp))
            }
            Ty::Tuple(ts) => {
                let (set, h) = self.temp(fx, h);
                let mut parts = vec![s("[")];
                for (i, t) in ts.iter().enumerate() {
                    if i > 0 {
                        parts.push(s(", "));
                    }
                    parts.push(self.make_str(fx, hx(HKind::TupleGet(bx(h.clone()), i), t.clone(), sp), true)?);
                }
                parts.push(s("]"));
                seq(set, hx(HKind::Concat(parts), Ty::str(), sp))
            }
            _ => {
                let r = self.call_done(fx, h, if inspect { "inspect" } else { "to_s" }, vec![], true, sp, sp)?;
                if !self.known(&r.ty, sp)?.is(STR) {
                    return err(sp, format!("`to_s` of {} must return a String", self.show(&ty)));
                }
                r
            }
        })
    }

    /// What `x.class` gives: the name of the class and those of the classes above it.
    fn class_value(&mut self, fx: &mut Fx, c: ClassId, sp: Span) -> R<HExpr> {
        let mut names = vec![];
        let mut at = Some(c);
        while let Some(k) = at {
            names.push(self.classes[k].name.clone());
            at = self.classes[k].parent.or((k != OBJECT).then_some(OBJECT));
        }
        let class = Ty::Con(self.by_name["Class"], vec![]);
        let path = hx(HKind::Str(names.join("<")), Ty::str(), sp);
        self.call_done(fx, hnil_meta(class, sp), "new", vec![path], false, sp, sp)
    }

    fn class_of(&self, t: &Ty) -> ClassId {
        match self.shallow(t) {
            Ty::Con(c, _) | Ty::Exact(c, _) => c,
            _ => OBJECT,
        }
    }

    pub fn make_eq(&mut self, fx: &mut Fx, a: HExpr, b: HExpr, sp: Span) -> R<HExpr> {
        let lit = |b| hx(HKind::Bool(b), Ty::bool(), sp);
        let ta = self.known(&a.ty, a.span)?;
        if let Ty::Var(_) = self.shallow(&b.ty) {
            self.unify(&b.ty.clone(), &self.value_ty(&ta));
        }
        let tb = self.shallow(&b.ty);
        let run = |h: HExpr, v: HExpr| if simple(&h) { v } else { seq(Some(h), v) };
        Ok(match (&ta, &tb) {
            (Ty::Nil, Ty::Nil) => run(a, run(b, lit(true))),
            (Ty::Opt(_), Ty::Nil) => hx(HKind::Not(bx(hx(HKind::IsSome(bx(a)), Ty::bool(), sp))), Ty::bool(), sp),
            (Ty::Nil, Ty::Opt(_)) => hx(HKind::Not(bx(hx(HKind::IsSome(bx(b)), Ty::bool(), sp))), Ty::bool(), sp),
            (Ty::Nil, _) | (_, Ty::Nil) => run(a, run(b, lit(false))),
            (Ty::Opt(x), _) => {
                let (s1, a) = self.temp(fx, a);
                let (s2, b) = self.temp(fx, b);
                let some = hx(HKind::IsSome(bx(a.clone())), Ty::bool(), sp);
                let va = hx(HKind::Narrow(bx(a), true), (**x).clone(), sp);
                let r = if let Ty::Opt(y) = &tb {
                    let bs = hx(HKind::IsSome(bx(b.clone())), Ty::bool(), sp);
                    let eq = self.make_eq(fx, va, hx(HKind::Narrow(bx(b), true), (**y).clone(), sp), sp)?;
                    let yes = hx(HKind::And(bx(bs.clone()), bx(eq)), Ty::bool(), sp);
                    hx(HKind::If(bx(some), bx(yes), bx(hx(HKind::Not(bx(bs)), Ty::bool(), sp))), Ty::bool(), sp)
                } else {
                    let eq = self.make_eq(fx, va, b, sp)?;
                    hx(HKind::And(bx(some), bx(eq)), Ty::bool(), sp)
                };
                seq(s1, seq(s2, r))
            }
            (_, Ty::Opt(y)) => {
                let (s1, a) = self.temp(fx, a);
                let (s2, b) = self.temp(fx, b);
                let some = hx(HKind::IsSome(bx(b.clone())), Ty::bool(), sp);
                let eq = self.make_eq(fx, a, hx(HKind::Narrow(bx(b), true), (**y).clone(), sp), sp)?;
                seq(s1, seq(s2, hx(HKind::And(bx(some), bx(eq)), Ty::bool(), sp)))
            }
            // A value that can never be equal is just not equal here
            (Ty::Union(ts), _) => {
                let (s, b) = self.temp(fx, b);
                let h = self.dispatch_union(fx, a, ts, sp, &mut |s, fx, r| s.eq_or_false(fx, r, b.clone(), sp))?;
                seq(s, h)
            }
            (_, Ty::Union(ts)) => {
                let (s, a) = self.temp(fx, a);
                let h = self.dispatch_union(fx, b, ts, sp, &mut |s, fx, r| s.eq_or_false(fx, a.clone(), r, sp))?;
                seq(s, h)
            }
            (Ty::Tuple(x), Ty::Tuple(y)) if x.len() != y.len() => run(a, run(b, lit(false))),
            (Ty::Tuple(ts), Ty::Con(ARRAY, _)) => match self.tuple_list(fx, a, ts, sp) {
                Some(a) => self.eq_or_false(fx, a, b, sp)?,
                None => lit(false),
            },
            (Ty::Con(ARRAY, _), Ty::Tuple(ts)) => match self.tuple_list(fx, b, ts, sp) {
                Some(b) => self.eq_or_false(fx, a, b, sp)?,
                None => lit(false),
            },
            (Ty::Tuple(x), Ty::Tuple(y)) if x.len() == y.len() => {
                let (s1, a) = self.temp(fx, a);
                let (s2, b) = self.temp(fx, b);
                let mut acc: Option<HExpr> = None;
                for (i, (x, y)) in x.iter().zip(y).enumerate() {
                    let e = self.eq_or_false(fx, hx(HKind::TupleGet(bx(a.clone()), i), x.clone(), sp), hx(HKind::TupleGet(bx(b.clone()), i), y.clone(), sp), sp)?;
                    acc = Some(match acc {
                        None => e,
                        Some(p) => hx(HKind::And(bx(p), bx(e)), Ty::bool(), sp),
                    });
                }
                seq(s1, seq(s2, acc.unwrap_or(lit(true))))
            }
            // The same proc, not one that does the same
            (Ty::Proc(..), Ty::Proc(..)) if self.unify(&ta, &tb) => {
                hx(HKind::Extern { tpl: "std::rc::Rc::ptr_eq({&a}, {&b})".into(), args: vec![("a".into(), a), ("b".into(), b)], block: None, user: false, item: None }, Ty::bool(), sp)
            }
            // `shape.class == Circle`
            (Ty::Con(k, _), Ty::Meta(m)) if *k == self.by_name["Class"] => {
                let m = self.class_of(m);
                let b = self.class_value(fx, m, sp)?;
                self.make_eq(fx, a, b, sp)?
            }
            (Ty::Meta(m), Ty::Con(k, _)) if *k == self.by_name["Class"] => {
                let m = self.class_of(m);
                let a = self.class_value(fx, m, sp)?;
                self.make_eq(fx, a, b, sp)?
            }
            (Ty::Meta(x), Ty::Meta(y)) => {
                let (x, y) = (self.resolve(x), self.resolve(y));
                lit(x == y)
            }
            (Ty::Con(c, x), _) if self.is_poly(*c) && self.has_eq(*c) => {
                let (s, b) = self.temp(fx, b);
                let h = self.dispatch(fx, a, *c, x, sp, &mut |s, fx, r| s.make_eq(fx, r, b.clone(), sp))?;
                seq(s, h)
            }
            (Ty::Con(c, x) | Ty::Exact(c, x), _) => {
                let ds = self.find_defs(*c, x, "==", false);
                if !ds.is_empty() {
                    let site = CallSite {
                        name: "==".into(),
                        args: vec![CArg { name: None, splat: false, val: AVal::Done(b) }],
                        block: None,
                        sp,
                        nsp: sp,
                        own: true,
                    };
                    return self.invoke(fx, ds, Some(a), Some(ta.clone()), false, &site).map_err(|e| match e {
                        Stop::Err(d) if d.msg.starts_with("expected") || d.msg.starts_with("no version") => {
                            Stop::Err(Diag::new(sp, format!("{} and {} are never equal", self.show(&Ty::Con(*c, x.clone())), self.show(&tb))))
                        }
                        e => e,
                    });
                }
                // Objects are equal when they are the same object
                let (u, v) = (self.value_ty(&ta), self.value_ty(&tb));
                let j = match self.join_same(&u, &v) {
                    Some(j @ Ty::Con(..)) => j,
                    _ => return err(sp, format!("{} and {} are never equal", self.show(&ta), self.show(&tb))),
                };
                let (a, b) = (self.coerce(a, &j)?, self.coerce(b, &j)?);
                hx(HKind::Same(bx(a), bx(b)), Ty::bool(), sp)
            }
            _ => return err(sp, format!("{} and {} cannot be compared", self.show(&ta), self.show(&tb))),
        })
    }

    /// `==` where the two sides may turn out to have nothing in common.
    fn eq_or_false(&mut self, fx: &mut Fx, a: HExpr, b: HExpr, sp: Span) -> R<HExpr> {
        let (ta, tb) = (self.value_ty(&a.ty), self.value_ty(&b.ty));
        let (x, y) = (a.clone(), b.clone());
        // Lists with other items, compared one by one
        if let (Ty::Con(ARRAY, p), Ty::Con(ARRAY, q)) = (&ta, &tb) {
            if self.resolve(&p[0]) != self.resolve(&q[0]) && !matches!((self.shallow(&p[0]), self.shallow(&q[0])), (Ty::Var(_), _) | (_, Ty::Var(_))) {
                return self.call_name_done(fx, "__same_items", vec![a, b], sp);
            }
        }
        match self.make_eq(fx, a, b, sp) {
            Err(Stop::Err(d)) if d.msg.contains("never equal") || d.msg.contains("cannot be compared") => {
                let no = hx(HKind::Bool(false), Ty::bool(), sp);
                let run = |h: HExpr, v: HExpr| if simple(&h) { v } else { seq(Some(h), v) };
                Ok(run(x, run(y, no)))
            }
            r => r,
        }
    }

    fn has_eq(&self, c: ClassId) -> bool {
        concrete(&self.classes, c).into_iter().any(|d| self.ancestors(d).iter().any(|a| self.classes[*a].defs.iter().any(|d| d.name == "==")))
    }
}

fn is_operator(name: &str) -> bool {
    !name.starts_with(|c: char| c.is_alphabetic() || c == '_') && !name.starts_with('[')
}
