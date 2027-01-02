//! What a block of `Parallel` may do. It runs on copies, so everything it uses has to be data,
//! and what it changes outside would be lost.
use crate::hir::*;
use hesson_syntax::{Diag, Span};

/// Rust types behind library classes that hold data. They implement `Carry` in the runtime.
const DATA: &[&str] = &["rt::json::Json", "rt::re::Regexp", "rt::At"];

/// Methods that change a list, hash or other collection. Most of the others end in `!` or `=`.
const CHANGES: &[&str] = &["<<", "push", "append", "unshift", "prepend", "insert", "[]=", "store", "add", "delete", "delete_at", "delete_if", "clear", "concat", "pop", "shift", "update"];

impl Program {
    /// Is this `Parallel.map` or `Parallel.each`?
    pub fn is_parallel(&self, id: InstId) -> bool {
        let i = &self.insts[id];
        i.owner.is_some_and(|c| self.classes[c].name == "Parallel") && i.args.iter().flatten().any(|t| matches!(t, Ty::Proc(..)))
    }

    pub fn uses_parallel(&self) -> bool {
        (0..self.insts.len()).any(|i| self.is_parallel(i))
    }

    /// The types that one of the calls in `ruby.hsn` passes between Ruby and Hesson.
    pub fn crossing<'a>(tpl: &str, args: &'a [(String, HExpr)], ret: &'a Ty) -> Vec<(&'a Ty, &'static str)> {
        let arg = |n: &str| args.iter().find(|a| a.0 == n).map(|a| &a.1.ty);
        let m = tpl.strip_prefix("{&self}.").and_then(|t| t.split(['(', ':']).next()).unwrap_or("");
        match m {
            "take" | "rest" => vec![(ret, "a parameter")],
            "me" => vec![(ret, "the object")],
            "give" | "keep" => arg("value").map(|t| (t, "the result")).into_iter().collect(),
            "call" => arg("args").map(|t| (t, "the block")).into_iter().chain([(ret, "the block")]).collect(),
            _ => vec![],
        }
    }

    /// Why Ruby cannot use values of this type, or None if it can.
    pub fn not_ruby(&self, t: &Ty) -> Option<String> {
        let any = |ts: &[Ty]| ts.iter().find_map(|t| self.not_ruby(t));
        match t {
            Ty::Proc(..) => Some("a stored block".into()),
            Ty::Opt(t) => self.not_ruby(t),
            Ty::Tuple(v) if v.len() > 8 => Some("a tuple of more than 8 values".into()),
            Ty::Tuple(v) | Ty::Union(v) => any(v),
            Ty::Con(c, a) if *c < EXCEPTION => any(a),
            Ty::Con(c, _) | Ty::Exact(c, _) => {
                let k = &self.classes[*c];
                let own = !self.sm.file(self.sm.origin(k.span).file).internal;
                let mut up = Some(*c);
                while up.is_some_and(|u| u != EXCEPTION) {
                    up = self.classes[up.unwrap()].parent;
                }
                (!own || k.extern_.is_some() || !k.params.is_empty() || up.is_some()).then(|| article(&k.name))
            }
            _ => None,
        }
    }

    /// Why values of this type cannot be copied to another thread, or None if they can.
    pub fn not_data(&self, t: &Ty) -> Option<String> {
        self.trouble(t, &mut vec![])
    }

    fn trouble(&self, t: &Ty, seen: &mut Vec<Ty>) -> Option<String> {
        let mut any = |ts: &[Ty]| ts.iter().find_map(|t| self.trouble(t, seen));
        match t {
            Ty::Proc(..) => Some("a stored block".into()),
            Ty::Opt(t) => self.trouble(t, seen),
            Ty::Tuple(v) | Ty::Union(v) => any(v),
            Ty::Con(c, a) if *c < EXCEPTION => any(a),
            Ty::Con(c, a) if self.classes[*c].name == "Self__" => any(a),
            Ty::Con(c, a) | Ty::Exact(c, a) => {
                if seen.contains(t) {
                    return None;
                }
                seen.push(t.clone());
                let all = if matches!(t, Ty::Exact(..)) { vec![*c] } else { self.concrete(*c) };
                for d in all {
                    let class = &self.classes[d];
                    let name = article(&class.name);
                    if let Some(e) = &class.extern_ {
                        if DATA.contains(&e.as_str()) {
                            continue;
                        }
                        return Some(name);
                    }
                    let args = if class.params.len() == a.len() { &a[..] } else { &[] };
                    let ivars = self.objects.iter().find(|o| o.0 == d && o.1 == args).map_or(&[][..], |o| &o.2);
                    for (n, t) in ivars {
                        if let Some(why) = self.trouble(t, seen) {
                            // `Thread::Waiters__` in a Mutex says nothing to anybody
                            let inner = why.contains("__");
                            return Some(if inner { name } else { format!("{name}, and its @{} holds {}", n.trim_start_matches('@'), why.split(", and its").next().unwrap()) });
                        }
                    }
                }
                None
            }
            _ => None,
        }
    }

    /// The first mistake in the blocks that go to `Parallel`.
    pub(crate) fn check_parallel(&self) -> Result<(), Diag> {
        if !self.uses_parallel() {
            return Ok(());
        }
        let bodies = self.insts.iter().filter_map(|i| i.body.as_ref()).chain(self.globals.iter().filter_map(|g| g.body.as_ref()));
        for b in bodies {
            let mut r = Ok(());
            b.expr.walk(&mut |e| {
                if let (HKind::Call(id, _, args, _), true) = (&e.kind, r.is_ok()) {
                    if self.is_parallel(*id) {
                        r = args.iter().flatten().filter(|a| matches!(a.ty, Ty::Proc(..))).try_for_each(|a| self.check_block(a, b));
                    }
                }
            });
            r?;
        }
        Ok(())
    }

    fn check_block(&self, e: &HExpr, body: &Body) -> Result<(), Diag> {
        let HKind::Lambda { block, captures, uses_self } = &e.kind else {
            return Err(Diag::new(e.span, "Parallel needs a block that is written with the call").help("it copies the variables that the block uses, and those of a stored block are not known here"));
        };
        let outer = |e: &HExpr| match &e.kind {
            HKind::Local(l) if captures.contains(l) => Some(format!("`{}`", body.locals[*l].name)),
            HKind::IVar(n) => Some(format!("`@{}`", n.trim_start_matches('@'))),
            _ => None,
        };
        let mut found: Option<Diag> = None;
        let lost = |span: Span, what: String| {
            Diag::new(span, format!("a parallel block cannot change {what}")).label("this would only change a copy")
                .help("give the new value back as the result of the block, and combine the results after `Parallel.map`")
        };
        let barred = |span: Span, what: &str, why: String| {
            let why = match why.split_once(", and its ") {
                Some((a, b)) => format!("it is {a}, and its {b}"),
                None => format!("it is {why}"),
            };
            Diag::new(span, format!("a parallel block cannot use {what}")).label(why)
                .help("the block works on copies, so it can only use data: numbers, text, lists, hashes and objects made of those")
        };
        block.body.walk(&mut |e| {
            if found.is_some() {
                return;
            }
            found = match &e.kind {
                HKind::SetLocal(l, _) if captures.contains(l) => Some(lost(e.span, format!("`{}`", body.locals[*l].name))),
                HKind::SetIVar(n, _) if *uses_self => Some(lost(e.span, format!("`@{}`", n.trim_start_matches('@')))),
                HKind::Local(l) if captures.contains(l) => self.not_data(&body.locals[*l].ty).map(|why| barred(e.span, &format!("`{}`", body.locals[*l].name), why)),
                HKind::IVar(n) if *uses_self => self.not_data(&e.ty).map(|why| barred(e.span, &format!("`@{}`", n.trim_start_matches('@')), why)),
                HKind::Call(id, Some(me), ..) => {
                    let n = &self.insts[*id].name;
                    let changes = CHANGES.contains(&n.as_str()) || n.ends_with('!') || n.ends_with('=') && n.starts_with(|c: char| c.is_alphabetic());
                    // For a Queue the message about using it is the better one, and that comes later
                    outer(me).filter(|_| changes && self.not_data(&me.ty).is_none()).map(|what| lost(e.span, what))
                }
                HKind::Extern { tpl, args, .. } => {
                    let changes = ["append(", "push(", "set(", "insert(", "remove(", "delete(", "clear(", "pop(", "shift(", "replace("].iter().any(|m| tpl.strip_prefix("{&self}.").is_some_and(|t| t.starts_with(m)));
                    args.iter().find(|a| a.0 == "self" && changes).and_then(|a| outer(&a.1)).map(|what| lost(e.span, what))
                }
                _ => None,
            };
        });
        if let Some(d) = found {
            return Err(d);
        }
        if let (true, Some(me)) = (*uses_self, body.self_ty(self)) {
            if let Some(why) = self.not_data(&me) {
                return Err(barred(e.span, "`self`", why));
            }
        }
        for (t, what) in block.ptys.iter().map(|t| (t, "the items")).chain([(&block.ret, "the results")]) {
            if let Some(why) = self.not_data(t) {
                return Err(Diag::new(e.span, format!("{what} of a parallel block have to be data")).label(format!("one of them is {why}"))
                    .help("they are copied between threads: numbers, text, lists, hashes and objects made of those"));
            }
        }
        Ok(())
    }
}

impl Body {
    /// The type of `self` in this code
    pub fn self_ty(&self, p: &Program) -> Option<Ty> {
        p.insts.iter().find(|i| i.body.as_ref().is_some_and(|b| std::ptr::eq(b, self)))?.self_ty.clone().filter(|t| !matches!(t, Ty::Meta(_)))
    }
}

fn article(name: &str) -> String {
    format!("{} {name}", if name.starts_with(['A', 'E', 'I', 'O']) { "an" } else { "a" })
}

impl HExpr {
    /// This expression and everything in it, blocks included.
    pub fn walk<'a>(&'a self, f: &mut dyn FnMut(&'a HExpr)) {
        f(self);
        fn blk<'a>(b: &'a HBlock, f: &mut dyn FnMut(&'a HExpr)) {
            b.body.walk(f);
            if let Option::Some((_, a, c)) = &b.brk {
                a.walk(f);
                c.walk(f);
            }
        }
        use HKind::*;
        match &self.kind {
            Nil | Bool(_) | Int(_) | Float(_) | Str(_) | Sym(_) | Local(_) | SelfRef | IVar(_) | Global(_) | Retry => {}
            Concat(v) | Array(v) | Tuple(v) | Block(v) | Yield(v) => v.iter().for_each(|e| e.walk(f)),
            Hash(v) => v.iter().for_each(|(k, v)| {
                k.walk(f);
                v.walk(f)
            }),
            Range(a, b, _) | And(a, b) | Or(a, b) | Same(a, b) => {
                a.walk(f);
                b.walk(f)
            }
            TupleGet(a, _) | SetLocal(_, a) | SetIVar(_, a) | SetGlobal(_, a) | Not(a) | IsSome(a) | Truthy(a) | IsA(a, _) | Some(a) | Upcast(a) | Narrow(a, _)
            | IntToFloat(a) | Return(a) | Break(a) | Next(a) | Raise(a) => a.walk(f),
            Call(_, s, a, b) => {
                s.iter().for_each(|e| e.walk(f));
                a.iter().flatten().for_each(|e| e.walk(f));
                b.iter().for_each(|b| blk(b, f));
            }
            New(_, a, b) => {
                a.iter().flatten().for_each(|e| e.walk(f));
                b.iter().for_each(|b| blk(b, f));
            }
            Extern { args, block, .. } => {
                args.iter().for_each(|(_, a)| a.walk(f));
                block.iter().for_each(|b| blk(b, f));
            }
            Match(s, arms) => {
                s.walk(f);
                arms.iter().for_each(|(_, _, e)| e.walk(f));
            }
            Switch(s, arms) => {
                s.walk(f);
                arms.iter().for_each(|(_, _, e)| e.walk(f));
            }
            If(a, b, c) => [a, b, c].into_iter().for_each(|e| e.walk(f)),
            While { cond, body, .. } => {
                cond.walk(f);
                body.walk(f)
            }
            Each { args, block, .. } => {
                args.iter().for_each(|e| e.walk(f));
                blk(block, f);
            }
            Lambda { block, .. } => blk(block, f),
            CallProc(p, a) => {
                p.walk(f);
                a.iter().for_each(|e| e.walk(f));
            }
            Try { body, else_, handler, ensure, .. } => {
                body.walk(f);
                [else_, handler, ensure].into_iter().flatten().for_each(|e| e.walk(f));
            }
        }
    }
}
