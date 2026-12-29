//! Method lookup, overloads and calls.
use crate::hir::*;
use crate::infer::*;
use crate::program::{closest, err, Checker, State, Stop, R};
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
}

fn bx(h: HExpr) -> Box<HExpr> {
    Box::new(h)
}
fn seq(set: Option<HExpr>, h: HExpr) -> HExpr {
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
            let own = fx.def.as_ref().and_then(|d| d.block.as_ref()).is_some_and(|b| !b.captured && b.name == *n);
            if own && fx.find(n).is_none() {
                let mut args = vec![];
                for a in &c.args {
                    args.push(self.val(fx, &a.value)?);
                }
                return self.yield_(fx, args, sp);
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
        let recv = self.val(fx, r)?;
        let site = CallSite {
            name: c.name.clone(),
            args: c.args.iter().map(|a| CArg { name: a.name.clone(), splat: a.splat, val: AVal::Ast(a.value.clone()) }).collect(),
            block: c.block.as_ref(),
            sp,
            nsp: c.name_span,
            own: matches!(r.kind, K::SelfRef),
        };
        if c.safe {
            return self.safe_nav(fx, recv, sp, &mut |s, fx, r| s.send(fx, r, &site));
        }
        self.send(fx, recv, &site)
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
        if let Some(l) = fx.find(name) {
            // `f(x)` where `f` holds a proc
            let f = fx.read(l, nsp);
            let hs = args.iter().map(|a| self.val(fx, &a.value)).collect::<R<Vec<_>>>()?;
            return self.call_proc(f, hs, sp);
        }
        if let Some(m) = self.find_macro(name, fx.class) {
            let info = self.fx_type_info(fx);
            let locals: Vec<String> = fx.scopes.iter().flat_map(|s| s.vars.keys().cloned()).collect();
            let code = self.expand_macro(&m, args, block, sp, info, &locals)?;
            return self.stmts(fx, &code, w);
        }
        let plain = !args.iter().any(|a| a.splat || a.name.is_some());
        match name {
            "raise" => return self.raise(fx, args, sp),
            "puts" | "print" | "p" if args.len() > 1 && plain => {
                let mut out = vec![];
                for a in args {
                    let h = self.call_name(fx, name, nsp, std::slice::from_ref(a), None, Want::Void, sp)?;
                    out.push(h);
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
        let args = args.iter().map(|a| CArg { name: a.name.clone(), splat: a.splat, val: AVal::Ast(a.value.clone()) }).collect();
        self.call_free(fx, &CallSite { name: name.into(), args, block, sp, nsp, own: true })
    }

    fn call_free(&mut self, fx: &mut Fx, site: &CallSite) -> R<HExpr> {
        if let Some(t) = fx.self_ty.clone() {
            let (Ty::Con(c, a) | Ty::Exact(c, a)) = &t else { unreachable!() };
            let found = !self.find_defs(*c, a, &site.name, fx.on_self).is_empty();
            let missing = !fx.on_self && !self.funcs.contains_key(&site.name) && self.ancestors(*c).iter().any(|a| self.classes[*a].macros.contains_key("method_missing"));
            if found || missing || (fx.on_self && site.name == "new") || matches!(site.name.as_str(), "nil?" | "class" | "respond_to?") {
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
        for (name, args) in [("__wrap_error", vec![Ty::str(), Ty::str()]), ("__report", vec![Ty::Con(EXCEPTION, vec![])])] {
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
            if name == "__report" { self.report = Some(id) } else { self.wrap_error = Some(id) }
            self.infer_inst(id)?;
        }
        Ok(())
    }

    // ---- receivers ----

    fn send(&mut self, fx: &mut Fx, recv: HExpr, site: &CallSite) -> R<HExpr> {
        let ty = self.known(&recv.ty, recv.span)?;
        let name = site.name.as_str();
        let sp = site.sp;
        match name {
            // Already known not to be nil
            "not_nil!" if !matches!(ty, Ty::Opt(_) | Ty::Nil) => return Ok(recv),
            "nil?" if site.args.is_empty() => return self.make_eq(fx, recv, hnil(sp), sp),
            "==" if site.args.len() == 1 => {
                let hint = ty.clone();
                let b = self.arg(fx, &site.args[0].val, Some(&hint))?;
                return self.make_eq(fx, recv, b, sp);
            }
            _ => {}
        }
        match &ty {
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
                    Err(Stop::Err(Diag::new(site.nsp, format!("undefined method `{name}` for Nil"))
                        .label(format!("the receiver is {inner}?, so it can be nil here"))
                        .help(match recv.kind {
                            HKind::IVar(n) => format!("assign it to a variable and check that: `if {n} = @{n}`, or use `&.{name}`"),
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
            Ty::Var(_) => unreachable!("`known` never returns a variable"),
        }
    }

    fn arg(&mut self, fx: &mut Fx, a: &AVal, want: Option<&Ty>) -> R<HExpr> {
        match a {
            AVal::Done(h) => Ok(h.clone()),
            AVal::Ast(e) => {
                let h = self.ex(fx, e, want.map_or(Want::Any, Want::Ty))?;
                if let Ty::Meta(t) = &h.ty {
                    return err(e.span, format!("the class {} cannot be used as a value", self.show(t)));
                }
                Ok(h)
            }
        }
    }

    fn send_tuple(&mut self, fx: &mut Fx, recv: HExpr, ts: &[Ty], site: &CallSite) -> R<HExpr> {
        let sp = site.sp;
        let get = |i: usize| Ok(hx(HKind::TupleGet(bx(recv.clone()), i), ts[i].clone(), sp));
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
            n => err(site.nsp, format!("undefined method `{n}` for {}", self.show(&Ty::Tuple(ts.to_vec())))),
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
                let never = HKind::Extern { tpl: "unreachable!()".into(), args: vec![], block: None, user: false };
                arms.push((d, l, hx(never, Ty::Never, sp)));
                continue;
            }
            let h = f(self, fx, hx(HKind::Local(l), t, sp))?;
            out = merge(out, std::mem::take(&mut fx.flow));
            arms.push((d, l, h));
        }
        fx.flow = out;
        let mut ty = Ty::Never;
        for (d, _, h) in &arms {
            let t = self.value_ty(&h.ty);
            ty = match self.join(&ty, &t) {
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
            "class" if site.args.is_empty() => return Ok(hx(HKind::Str(self.classes[c].name.clone()), Ty::str(), sp)),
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
        if let (true, false) = (cands[0].0.private, site.own) {
            return err(site.nsp, format!("`{name}` is a private method of `{}`", self.classes[c].name));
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
            let key = format!("{}#{name}/{}/{}", self.classes[c].name, site.args.len(), site.block.is_some());
            if !self.synthetic.contains_key(&key) {
                let names: Vec<String> = (0..site.args.len()).map(|i| format!("arg{i}")).collect();
                let call = Val::Call { name: name.clone(), args: names.iter().map(|n| Val::Code(n.clone())).collect() };
                let Some(p) = m.params.first() else {
                    return err(m.span, "`method_missing` takes one parameter, the call");
                };
                let vars = HashMap::from([(p.name.clone(), call)]);
                let info = self.type_info(c, args);
                let code = self.expand_code(m.body, Some(info), vars, &names)?;
                // The same template gives different code for every name
                self.expansions.clear();
                if !code.is_empty() {
                    let d = Def {
                        name: name.clone(),
                        span: Span { file: code[0].span.file, lo: 0, hi: 0 },
                        on_self: false,
                        params: names.into_iter().enumerate().map(|(i, n)| Param { name: n, span: Span { file: code[0].span.file, lo: 0, hi: i as u32 }, ty: None, default: None, splat: false, ivar: false }).collect(),
                        block: None,
                        ret: None,
                        body: code.to_vec(),
                        extern_: None,
                        abstract_: false,
                        private: false,
                        yields: site.block.is_some(),
                    };
                    self.synthetic.insert(key.clone(), Rc::new(d));
                }
            }
            if let Some(d) = self.synthetic.get(&key).cloned() {
                let t = self.shallow(&recv.ty);
                return self.invoke(fx, vec![(d, Some(c), args.to_vec())], Some(recv), Some(t), false, site);
            }
        }
        let mut d = Diag::new(site.nsp, format!("undefined method `{name}` for {}", self.show(&Ty::Con(c, args.to_vec()))));
        let names: Vec<String> = self.ancestors(c).iter().flat_map(|a| self.classes[*a].defs.iter().filter(|d| !d.private).map(|d| d.name.clone())).collect();
        if c == STR && matches!(name.as_str(), "<<" | "concat" | "gsub!" | "upcase!" | "downcase!" | "strip!") {
            d = d.help("strings are immutable; build a new one, for example with `+=` or interpolation");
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
            if cands[0].0.private && !site.own {
                return err(site.nsp, format!("`{}` is a private method of `{}`", site.name, self.classes[c].name));
            }
            return self.invoke(fx, cands, None, Some(Ty::Con(c, a)), true, site);
        }
        match site.name.as_str() {
            "new" => self.new_(fx, c, a, site),
            "name" | "to_s" | "inspect" => Ok(hx(HKind::Str(self.show(&Ty::Con(c, a))), Ty::str(), site.sp)),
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
                    private: false,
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
        let args = match args {
            Some(a) => a.iter().map(|a| CArg { name: a.name.clone(), splat: a.splat, val: AVal::Ast(a.value.clone()) }).collect(),
            None => d.params.iter().map(|p| CArg { name: None, splat: p.splat, val: AVal::Ast(Expr::new(K::Ident(p.name.clone()), sp)) }).collect(),
        };
        let fwd = Block { params: vec![], body: vec![], span: sp, forward: Some(Box::new(match &d.block {
            Some(b) if b.captured => Expr::new(K::Ident(b.name.clone()), sp),
            _ => Expr::new(K::Yield(vec![]), sp),
        })) };
        let has = fx.inst.is_some_and(|i| self.insts[i].block.is_some());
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

    fn each(&mut self, fx: &mut Fx, kind: LoopKind, args: Vec<HExpr>, ptys: &[Ty], b: &Block, sp: Span) -> R<HExpr> {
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
        let after = |i: usize| d.params[i + 1..].iter().filter(|p| p.default.is_none() && !p.splat && !args.iter().any(|a| a.name.as_ref() == Some(&p.name))).count();
        let mut out = vec![];
        for (i, p) in d.params.iter().enumerate() {
            if let Some(j) = args.iter().position(|a| a.name.as_ref() == Some(&p.name)) {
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
                out.push(Slot1::Default);
            } else if let Some(j) = pos.next() {
                if args[j].splat {
                    return None;
                }
                out.push(Slot1::One(j));
            } else {
                return None;
            }
        }
        let named_ok = args.iter().filter_map(|a| a.name.as_ref()).all(|n| d.params.iter().any(|p| p.name == *n));
        (pos.next().is_none() && named_ok).then_some(out)
    }

    pub fn signature(&self, d: &Def) -> String {
        let ps: Vec<String> = d.params.iter().map(|p| {
            let t = p.ty.as_ref().map_or(String::new(), |t| format!(" : {}", self.sm.text(t.span)));
            format!("{}{}{t}{}", if p.splat { "*" } else { "" }, p.name, if p.default.is_some() { " = ..." } else { "" })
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
        if fit.is_empty() {
            let d = &all[0].0;
            if let Some(a) = site.args.iter().find(|a| a.splat) {
                let s = if let AVal::Ast(e) = &a.val { e.span } else { sp };
                return Err(Stop::Err(Diag::new(s, format!("the size of this array is only known when the program runs, so it cannot fill the parameters of `{}`", site.name))
                    .help("only methods with a `*splat` parameter in the same position accept `*array`; otherwise pass the items one by one")));
            }
            let bad = site.args.iter().filter_map(|a| a.name.as_ref()).find(|n| !d.params.iter().any(|p| p.name == **n));
            let msg = match bad {
                Some(n) => format!("`{}` has no parameter named `{n}`", site.name),
                None => {
                    let req = d.params.iter().filter(|p| p.default.is_none() && !p.splat).count();
                    let max = if d.params.iter().any(|p| p.splat) { format!("{req} or more") } else if req == d.params.len() { req.to_string() } else { format!("{req} to {}", d.params.len()) };
                    format!("wrong number of arguments for `{}`: given {}, expected {max}", site.name, site.args.len())
                }
            };
            let sigs: Vec<String> = all.iter().take(4).map(|c| self.signature(&c.0)).collect();
            return Err(Stop::Err(Diag::new(sp, msg).help(format!("it is defined as {}", sigs.join(" or ")))));
        }
        let mut done: Vec<Option<HExpr>> = vec![None; site.args.len()];
        if fit.len() > 1 {
            for (i, a) in site.args.iter().enumerate() {
                done[i] = Some(self.arg(fx, &a.val, None)?);
            }
            let mut hits = vec![];
            for strict in [true, false] {
                for (i, (c, m)) in fit.iter().enumerate() {
                    if self.accepts(c, m, &done, self_ty.as_ref(), strict)? {
                        hits.push(i);
                    }
                }
                if !hits.is_empty() {
                    break;
                }
            }
            if hits.is_empty() {
                let given: Vec<String> = done.iter().flatten().map(|h| self.show(&h.ty)).collect();
                let sigs: Vec<String> = fit.iter().take(6).map(|(c, _)| self.signature(&c.0)).collect();
                let on = self_ty.as_ref().map_or(String::new(), |t| format!("{} ", self.show(t)));
                let at = done.iter().flatten().next().map_or(sp, |h| h.span);
                return Err(Stop::Err(Diag::new(at, format!("no version of {on}`{}` accepts {}", site.name, given.join(", "))).help(format!("it accepts {}", sigs.join(" or ")))));
            }
            if hits.len() > 1 && !self.force {
                // An argument of unknown type could still rule some of them out
                for h in done.iter().flatten().map(|h| (h.ty.clone(), h.span)).collect::<Vec<_>>() {
                    let typed = |s: &Self, i: &usize| fit[*i].0 .0.params.iter().any(|p| p.ty.as_ref().is_some_and(|t| s.sm.text(t.span).len() > 1));
                    if hits.iter().any(|i| typed(self, i)) {
                        self.known(&h.0, h.1)?;
                    }
                }
            }
            // Still unknown: a version that takes anything is a safer guess than a specific one
            let unknown = done.iter().flatten().any(|h| matches!(self.shallow(&h.ty), Ty::Var(_)));
            let any = hits.iter().copied().find(|i| unknown && fit[*i].0 .0.params.iter().all(|p| p.ty.is_none()));
            let keep = any.unwrap_or(hits[0]);
            fit = fit.into_iter().skip(keep).take(1).collect();
        }
        let ((d, owner, oargs), map) = fit.pop().unwrap();
        self.enter(fx, d, owner, oargs, map, done, recv, self_ty, on_self, site)
    }

    /// Do the argument types match the written parameter types?
    fn accepts(&mut self, c: &Cand, m: &[Slot1], done: &[Option<HExpr>], self_ty: Option<&Ty>, strict: bool) -> R<bool> {
        let mut tenv = c.1.map_or(HashMap::new(), |k| self.class_tenv(k, &c.2));
        if let Some(t) = self_ty {
            tenv.insert("self".into(), t.clone());
        }
        let scope = c.1.map_or(String::new(), |k| self.classes[k].name.clone());
        for (p, s) in c.0.params.iter().zip(m) {
            let Some(t) = &p.ty else { continue };
            let t = self.resolve_type(t, &scope, &mut tenv, true)?;
            let one = |s: &mut Self, i: usize, t: &Ty| {
                let h = done[i].as_ref().unwrap();
                s.fits(&h.ty.clone(), t, strict, matches!(h.kind, HKind::Int(_)))
            };
            let ok = match s {
                Slot1::Default => true,
                Slot1::One(i) => one(self, *i, &t),
                Slot1::Splat(v) => v.iter().all(|i| one(self, *i, &t)),
                Slot1::Spread(i) => one(self, *i, &Ty::array(t)),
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
        for (p, s) in d.params.iter().zip(map) {
            let t = match &p.ty {
                Some(t) => Some(self.resolve_type(t, &scope, &mut tenv, true)?),
                None => None,
            };
            let mut one = |s: &mut Self, fx: &mut Fx, i: usize, t: Option<&Ty>| -> R<HExpr> {
                let h = match done[i].take() {
                    Some(h) => h,
                    None => s.arg(fx, &site.args[i].val, t)?,
                };
                match t {
                    Some(t) => s.coerce(h, t),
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
                    let h = one(self, fx, i, t.as_ref())?;
                    if h.ty == Ty::Never {
                        return Ok(h);
                    }
                    Some(h)
                }
                Slot1::Splat(v) => {
                    let t = t.unwrap_or_else(|| self.fresh());
                    let mut hs = vec![];
                    for i in v {
                        hs.push(one(self, fx, i, Some(&t))?);
                    }
                    Some(hx(HKind::Array(hs), Ty::array(t), sp))
                }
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
            let Some(rt) = &d.ret else {
                return err(d.span, "an `extern def` needs a return type");
            };
            let ret = self.resolve_type(rt, &scope, &mut tenv, true)?;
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
            let h = hx(HKind::Extern { tpl: tpl.clone(), args: list, block, user }, ret, sp);
            return self.broken_off(fx, h, frame);
        }
        let ret = match &d.ret {
            _ if d.name == "initialize" || (d.name.ends_with('=') && !matches!(d.name.as_str(), "==" | "<=" | ">=" | "===")) => Ty::Nil,
            Some(t) => self.resolve_type(t, &scope, &mut tenv, true)?,
            None => self.fresh(),
        };
        let mut atys: Vec<Option<Ty>> = args.iter().map(|a| a.as_ref().map(|h| self.resolve(&h.ty))).collect();
        let captured = d.block.as_ref().is_some_and(|b| b.captured);
        let mut proc_ty = None;
        if captured {
            let t = match (site.block, &sig) {
                (None, _) => Ty::Nil,
                (Some(_), Some((p, r))) => Ty::Proc(p.clone(), Box::new(r.clone())),
                (Some(b), None) => Ty::Proc(b.params.iter().map(|_| self.fresh()).collect(), Box::new(self.fresh())),
            };
            atys.push(Some(t.clone()));
            proc_ty = Some(t);
        }
        let has_block = site.block.is_some() && !captured;
        let self_ty = self_ty.map(|t| self.resolve(&t));
        // Reuse an instance with the same types. With a block, only a recursive call can.
        let mut found = None;
        for &i in self.by_def.get(&Rc::as_ptr(&d)).into_iter().flatten() {
            let n = &self.insts[i];
            let same = n.on_self == on_self
                && n.self_ty.as_ref().map(|t| self.resolve(t)) == self_ty
                && n.args.iter().map(|a| a.as_ref().map(|t| self.resolve(t))).eq(atys.iter().map(|a| a.as_ref().map(|t| self.resolve(t))))
                && n.block.is_some() == has_block
                && (!has_block || self.states[i].state == State::Running);
            if same && self.states[i].state != State::Dropped {
                found = Some(i);
                if fx.inst != Some(i) {
                    self.states[i].shared = true;
                }
                break;
            }
        }
        let mut key = None;
        let open = |s: &Self| atys.iter().chain([&self_ty]).flatten().any(|t| s.has_vars(t));
        if found.is_none() && (has_block || open(self)) {
            let mut k = (site.nsp, Rc::as_ptr(&d), 0);
            while fx.sites.contains_key(&k) {
                k.2 += 1;
            }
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
                    if let Some(t) = self.ret_over.get(&key).cloned() {
                        self.insts[i].ret = self.freshen(&t);
                    }
                }
                self.by_def.entry(Rc::as_ptr(&d)).or_default().push(i);
                i
            }
        };
        if let Some(k) = key {
            fx.sites.insert(k, id);
        }
        if captured {
            args.push(Some(match (site.block, proc_ty.unwrap()) {
                (Some(b), Ty::Proc(p, r)) => {
                    // The method may reveal what its block is given
                    if fresh_inst && self.states[id].state == State::Pending && p.iter().any(|t| self.has_vars(t)) {
                        self.infer_inst(id)?;
                    }
                    self.proc_arg(fx, b, p, *r)?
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
            let ps = match ps {
                Some(p) => p,
                None => {
                    // Not reached a `yield` yet (or never will)
                    let n = if b.forward.is_some() { 1 } else { b.params.len() };
                    let p: Vec<Ty> = (0..n).map(|_| self.fresh()).collect();
                    if self.states[id].state != State::Done {
                        self.insts[id].block.as_mut().unwrap().0 = Some(p.clone());
                    }
                    p
                }
            };
            if self.states[id].state == State::Done && self.insts[id].block.as_ref().unwrap().0.is_none() {
                // The block is never called: do not compile it
                return Ok(hx(HKind::Call(id, recv.map(bx), args, Some(HBlock { params: vec![], ptys: vec![], body: bx(hnil(sp)), ret: Ty::Nil, brk: None, scope: usize::MAX, span: b.span })), self.insts[id].ret.clone(), sp));
            }
            let (h, f) = self.block(fx, b, &ps, &r, false, false)?;
            (block, frame) = (Some(h), Some(f));
            if self.states[id].state == State::Pending {
                self.infer_inst(id)?;
            }
        }
        if self.states[id].state == State::Running {
            self.states[id].ret_used = true;
        }
        let ret = self.shallow(&self.insts[id].ret.clone());
        let h = hx(HKind::Call(id, recv.map(bx), args, block), ret, sp);
        self.broken_off(fx, h, frame)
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
        if n > ptys.len() && !(ptys.len() == 1) {
            return err(b.span, format!("this block takes {n} parameters but is given {}", ptys.len()));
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
                let mut parts = vec![s("{")];
                for (i, t) in ts.iter().enumerate() {
                    if i > 0 {
                        parts.push(s(", "));
                    }
                    parts.push(self.make_str(fx, hx(HKind::TupleGet(bx(h.clone()), i), t.clone(), sp), true)?);
                }
                parts.push(s("}"));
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
            (Ty::Tuple(x), Ty::Tuple(y)) if x.len() == y.len() => {
                let (s1, a) = self.temp(fx, a);
                let (s2, b) = self.temp(fx, b);
                let mut acc: Option<HExpr> = None;
                for (i, (x, y)) in x.iter().zip(y).enumerate() {
                    let e = self.make_eq(fx, hx(HKind::TupleGet(bx(a.clone()), i), x.clone(), sp), hx(HKind::TupleGet(bx(b.clone()), i), y.clone(), sp), sp)?;
                    acc = Some(match acc {
                        None => e,
                        Some(p) => hx(HKind::And(bx(p), bx(e)), Ty::bool(), sp),
                    });
                }
                seq(s1, seq(s2, acc.unwrap_or(lit(true))))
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
                let j = match self.join(&u, &v) {
                    Some(j @ Ty::Con(..)) => j,
                    _ => return err(sp, format!("{} and {} are never equal", self.show(&ta), self.show(&tb))),
                };
                let (a, b) = (self.coerce(a, &j)?, self.coerce(b, &j)?);
                hx(HKind::Same(bx(a), bx(b)), Ty::bool(), sp)
            }
            _ => return err(sp, format!("{} and {} cannot be compared", self.show(&ta), self.show(&tb))),
        })
    }

    fn has_eq(&self, c: ClassId) -> bool {
        concrete(&self.classes, c).into_iter().any(|d| self.ancestors(d).iter().any(|a| self.classes[*a].defs.iter().any(|d| d.name == "==")))
    }
}
