//! Interpreter for Hesson's compile-time macros.
//!
//! A macro body is a text template. `{{ expr }}` pastes code, `{% %}` holds
//! control flow. Expressions use ordinary Hesson syntax, evaluated over values
//! that represent pieces of the program.

use hesson_syntax::ast::*;
use hesson_syntax::parser::parse_range;
use hesson_syntax::{Diag, SourceMap, Span};
use std::collections::HashMap;
use std::rc::Rc;
use ExprKind as K;

type R<T> = Result<T, Diag>;

/// What `@type` knows about the class being compiled.
#[derive(Debug, Default)]
pub struct TypeInfo {
    pub name: String,
    pub superclass: Option<String>,
    /// Name and, when known, type
    /// Name, type and default value
    pub ivars: Vec<(String, Option<String>, Option<String>)>,
    pub methods: Vec<String>,
    pub subclasses: Vec<String>,
    pub abstract_: bool,
}

#[derive(Clone, Debug)]
pub enum Val {
    Nil,
    Bool(bool),
    Num(i64),
    Str(String),
    Sym(String),
    /// Source code, pasted as is
    Code(String),
    Array(Vec<Val>),
    Hash(Vec<(Val, Val)>),
    /// An instance variable or a `name : Type = value` declaration
    Var { name: String, ty: Option<String>, value: Option<String> },
    Type(Rc<TypeInfo>),
    /// `args` are the plain arguments, `named` the ones passed as `key: value`
    Call { name: String, args: Vec<Val>, named: Vec<(Val, Val)> },
    /// The block given to a macro
    Block { params: Vec<Val>, body: String },
}

impl Val {
    pub fn from_expr(sm: &SourceMap, e: &Expr) -> Val {
        match &e.kind {
            K::Nil => Val::Nil,
            K::Bool(b) => Val::Bool(*b),
            K::Int(i) => Val::Num(*i),
            K::Str(s) => Val::Str(s.clone()),
            K::Sym(s) => Val::Sym(s.clone()),
            K::Array(v, None) => Val::Array(v.iter().map(|e| Val::from_expr(sm, e)).collect()),
            K::Hash(v, None) => Val::Hash(v.iter().map(|(k, v)| (Val::from_expr(sm, k), Val::from_expr(sm, v))).collect()),
            K::Declare(t, ty, v) => Val::Var {
                name: sm.text(t.span).trim_start_matches('@').to_string(),
                ty: Some(sm.text(ty.span).to_string()),
                value: v.as_ref().map(|v| sm.text(v.span).to_string()),
            },
            K::Assign(t, v) if matches!(t.kind, K::Ident(_)) => Val::Var {
                name: sm.text(t.span).to_string(),
                ty: None,
                value: Some(sm.text(v.span).to_string()),
            },
            _ => Val::Code(sm.text(e.span).to_string()),
        }
    }

    /// How the value looks when pasted into code.
    pub fn render(&self) -> String {
        match self {
            Val::Nil => "nil".into(),
            Val::Bool(b) => b.to_string(),
            Val::Num(n) => n.to_string(),
            Val::Str(s) => {
                let mut o = String::from("\"");
                for c in s.chars() {
                    match c {
                        '"' | '\\' => o.extend(['\\', c]),
                        '#' => o.push_str("\\#"),
                        '\n' => o.push_str("\\n"),
                        c => o.push(c),
                    }
                }
                o + "\""
            }
            Val::Sym(s) => format!(":{s}"),
            Val::Array(v) => format!("[{}]", v.iter().map(Val::render).collect::<Vec<_>>().join(", ")),
            Val::Hash(v) => format!("{{{}}}", v.iter().map(|(k, v)| format!("{} => {}", k.render(), v.render())).collect::<Vec<_>>().join(", ")),
            Val::Var { name, ty: None, value: Some(v) } => format!("{name} = {v}"),
            _ => self.id(),
        }
    }

    /// The bare text, without quotes or a leading colon.
    fn id(&self) -> String {
        match self {
            Val::Str(s) | Val::Sym(s) | Val::Code(s) => s.clone(),
            Val::Var { name, .. } | Val::Call { name, .. } => name.clone(),
            Val::Type(t) => t.name.clone(),
            Val::Block { params, body } => {
                format!("{{ |{}|\n{body}\n}}", params.iter().map(Val::id).collect::<Vec<_>>().join(", "))
            }
            v => v.render(),
        }
    }
    fn truthy(&self) -> bool {
        !matches!(self, Val::Nil | Val::Bool(false))
    }
    fn same(&self, o: &Val) -> bool {
        match (self, o) {
            (Val::Nil, Val::Nil) => true,
            (Val::Nil, _) | (_, Val::Nil) => false,
            _ => self.id() == o.id(),
        }
    }
}

enum Node {
    Text(Span),
    Paste(Expr),
    Exec(Expr),
    If(Vec<(Option<Expr>, Vec<Node>)>),
    For(Vec<String>, Expr, Vec<Node>),
}

pub struct Env {
    pub vars: HashMap<String, Val>,
    pub type_: Option<Rc<TypeInfo>>,
}

/// Bind the arguments of a macro call to its parameters.
pub fn bind(sm: &SourceMap, m: &MacroDef, args: &[Arg], block: Option<&Block>, at: Span) -> R<HashMap<String, Val>> {
    let mut vars = HashMap::new();
    let mut pos = args.iter().filter(|a| a.name.is_none()).map(|a| Val::from_expr(sm, &a.value));
    if let (Some(b), false) = (block, m.params.iter().any(|p| p.name.starts_with('&'))) {
        return Err(Diag::new(b.span, format!("macro `{}` does not take a block", m.name)));
    }
    for p in &m.params {
        if let Some(n) = p.name.strip_prefix('&') {
            let v = block.map_or(Val::Nil, |b| Val::Block {
                params: b.params.iter().map(|(p, _)| Val::Code(match p {
                    Pat::Name(n, _) => n.clone(),
                    Pat::Tuple(_) => "_".into(),
                })).collect(),
                body: match (b.body.first(), b.body.last()) {
                    (Some(x), Some(y)) => sm.text(x.span.to(y.span)).to_string(),
                    _ => String::new(),
                },
            });
            vars.insert(n.to_string(), v);
            continue;
        }
        let v = if p.rest {
            let own = |n: &str| m.params.iter().any(|p| !p.rest && p.name == n);
            let more = args.iter().filter_map(|a| Some((a.name.as_ref().filter(|n| !own(n))?, &a.value)));
            Val::Hash(more.map(|(n, v)| (Val::Sym(n.clone()), Val::from_expr(sm, v))).collect())
        } else if p.splat {
            Val::Array(pos.by_ref().collect())
        } else if let Some(a) = args.iter().find(|a| a.name.as_ref() == Some(&p.name)) {
            Val::from_expr(sm, &a.value)
        } else if let Some(v) = pos.next() {
            v
        } else if let Some(d) = &p.default {
            Val::from_expr(sm, d)
        } else {
            return Err(Diag::new(at, format!("macro `{}` needs an argument for `{}`", m.name, p.name)));
        };
        vars.insert(p.name.clone(), v);
    }
    if !m.params.iter().any(|p| p.rest) {
        if let Some(a) = args.iter().find(|a| a.name.as_ref().is_some_and(|n| !m.params.iter().any(|p| p.name == *n))) {
            return Err(Diag::new(a.value.span, format!("macro `{}` has no parameter named `{}`", m.name, a.name.as_ref().unwrap())));
        }
    }
    if pos.next().is_some() {
        return Err(Diag::new(at, format!("too many arguments for macro `{}`", m.name)));
    }
    Ok(vars)
}

pub fn expand(sm: &SourceMap, body: Span, env: &mut Env) -> R<String> {
    let mut p = Tpl { sm, span: body, pos: body.lo as usize };
    let (nodes, stop) = p.nodes()?;
    if let Some((_, s)) = stop {
        return Err(Diag::new(s, "this has no matching `{% if %}` or `{% for %}`"));
    }
    let mut out = String::new();
    render(sm, &nodes, env, &mut out)?;
    Ok(out)
}

struct Tpl<'a> {
    sm: &'a SourceMap,
    span: Span,
    pos: usize,
}

type Stop = Option<(String, Span)>;

impl Tpl<'_> {
    fn expr(&self, lo: usize, hi: usize) -> R<Expr> {
        let text = &self.sm.file(self.span.file).text;
        let mut v = parse_range(text, self.span.file, lo, hi, &[])?;
        match v.len() {
            1 => Ok(v.pop().unwrap()),
            _ => Err(Diag::new(Span::new(self.span.file, lo, hi), "expected one macro expression")),
        }
    }

    /// Read nodes until the end of the template or an `else`, `elsif` or `end` tag.
    fn nodes(&mut self) -> R<(Vec<Node>, Stop)> {
        let text = self.sm.file(self.span.file).text.clone();
        let end = self.span.hi as usize;
        let mut out = vec![];
        loop {
            let rest = &text[self.pos..end];
            let next = [rest.find("{{"), rest.find("{%")].into_iter().flatten().min();
            let Some(i) = next else {
                out.push(Node::Text(Span::new(self.span.file, self.pos, end)));
                self.pos = end;
                return Ok((out, None));
            };
            let lo = self.pos + i;
            out.push(Node::Text(Span::new(self.span.file, self.pos, lo)));
            let paste = text[lo..].starts_with("{{");
            let close = if paste { "}}" } else { "%}" };
            let Some(j) = text[lo + 2..end].find(close) else {
                return Err(Diag::new(Span::new(self.span.file, lo, lo + 2), "this macro tag is never closed"));
            };
            let hi = lo + 2 + j;
            self.pos = hi + 2;
            let tag = Span::new(self.span.file, lo, hi + 2);
            if paste {
                out.push(Node::Paste(self.expr(lo + 2, hi)?));
                continue;
            }
            let code = &text[lo + 2..hi];
            let trimmed = code.trim_start();
            let word = trimmed.split_whitespace().next().unwrap_or("").to_string();
            let after = lo + 2 + (code.len() - trimmed.len()) + word.len();
            match word.as_str() {
                "end" | "else" | "elsif" => return Ok((out, Some((code.trim().to_string(), Span::new(self.span.file, after, hi))))),
                "if" | "unless" => {
                    let mut c = self.expr(after, hi)?;
                    if word == "unless" {
                        c = Expr::new(K::Not(Box::new(c.clone())), c.span);
                    }
                    let mut arms = vec![];
                    let mut cond = Some(c);
                    loop {
                        let (body, stop) = self.nodes()?;
                        arms.push((cond.take(), body));
                        match stop {
                            None => return Err(Diag::new(tag, "this is never closed with `{% end %}`")),
                            Some((w, _)) if w == "end" => break,
                            Some((w, _)) if w == "else" => {}
                            Some((_, s)) => cond = Some(self.expr(s.lo as usize, s.hi as usize)?),
                        }
                    }
                    out.push(Node::If(arms));
                }
                // Groups code that only parses once the tags inside have been expanded
                "begin" => {
                    let (body, stop) = self.nodes()?;
                    if !matches!(&stop, Some((w, _)) if w == "end") {
                        return Err(Diag::new(tag, "this is never closed with `{% end %}`"));
                    }
                    out.push(Node::If(vec![(None, body)]));
                }
                "for" => {
                    let Some(k) = text[after..hi].find(" in ") else {
                        return Err(Diag::new(tag, "expected `{% for name in list %}`"));
                    };
                    let names = text[after..after + k].split(',').map(|s| s.trim().to_string()).collect();
                    let it = self.expr(after + k + 4, hi)?;
                    let (body, stop) = self.nodes()?;
                    if !matches!(&stop, Some((w, _)) if w == "end") {
                        return Err(Diag::new(tag, "this is never closed with `{% end %}`"));
                    }
                    out.push(Node::For(names, it, body));
                }
                _ => out.push(Node::Exec(self.expr(lo + 2, hi)?)),
            }
        }
    }
}

fn render(sm: &SourceMap, nodes: &[Node], env: &mut Env, out: &mut String) -> R<()> {
    for n in nodes {
        match n {
            Node::Text(s) => out.push_str(sm.text(*s)),
            Node::Paste(e) => out.push_str(&eval(sm, e, env)?.render()),
            Node::Exec(e) => {
                eval(sm, e, env)?;
            }
            Node::If(arms) => {
                for (c, body) in arms {
                    let yes = match c {
                        Some(c) => eval(sm, c, env)?.truthy(),
                        None => true,
                    };
                    if yes {
                        render(sm, body, env, out)?;
                        break;
                    }
                }
            }
            Node::For(names, it, body) => {
                let items = match eval(sm, it, env)? {
                    Val::Array(v) => v,
                    Val::Hash(v) => v.into_iter().map(|(k, v)| Val::Array(vec![k, v])).collect(),
                    _ => return Err(Diag::new(it.span, "macro `for` needs an array or a hash")),
                };
                let saved = env.vars.clone();
                for (i, item) in items.into_iter().enumerate() {
                    match (&names[..], item) {
                        ([n], v) => {
                            env.vars.insert(n.clone(), v);
                        }
                        (ns, Val::Array(v)) if v.len() == ns.len() => {
                            env.vars.extend(ns.iter().cloned().zip(v));
                        }
                        (ns, v) => {
                            env.vars.insert(ns[0].clone(), v);
                            env.vars.insert(ns[1].clone(), Val::Num(i as i64));
                        }
                    }
                    render(sm, body, env, out)?;
                }
                env.vars = saved;
            }
        }
    }
    Ok(())
}

fn camelcase(s: &str) -> String {
    s.split('_').map(|p| p[..1.min(p.len())].to_uppercase() + &p[1.min(p.len())..]).collect()
}

pub fn underscore(s: &str) -> String {
    let mut o = String::new();
    let mut lower = false;
    for c in s.replace("::", "_").chars() {
        if c.is_uppercase() && lower {
            o.push('_');
        }
        lower = c.is_lowercase() || c.is_ascii_digit();
        o.extend(c.to_lowercase());
    }
    o
}

fn eval(sm: &SourceMap, e: &Expr, env: &mut Env) -> R<Val> {
    let bad = |m: String| Err(Diag::new(e.span, m));
    Ok(match &e.kind {
        K::Nil | K::Bool(_) | K::Int(_) | K::Str(_) | K::Sym(_) => Val::from_expr(sm, e),
        K::Interp(parts) => {
            let mut s = String::new();
            for p in parts {
                match p {
                    StrPart::Lit(l) => s.push_str(l),
                    StrPart::Code(c) => s.push_str(&eval(sm, c, env)?.id()),
                }
            }
            Val::Str(s)
        }
        K::Array(v, _) => Val::Array(v.iter().map(|x| eval(sm, x, env)).collect::<R<_>>()?),
        K::Hash(v, _) => Val::Hash(v.iter().map(|(k, v)| Ok((eval(sm, k, env)?, eval(sm, v, env)?))).collect::<R<_>>()?),
        K::Range(Some(a), Some(b), excl) => match (eval(sm, a, env)?, eval(sm, b, env)?) {
            (Val::Num(a), Val::Num(b)) => Val::Array((a..b + !excl as i64).map(Val::Num).collect()),
            _ => return bad("macro ranges need two integers".into()),
        },
        K::Ident(n) => match env.vars.get(n) {
            Some(v) => v.clone(),
            None => return bad(format!("undefined macro variable `{n}`")),
        },
        K::IsA(x, t) => {
            let recv = eval(sm, x, env)?;
            let c = Call { recv: None, name: "is_a?".into(), name_span: e.span, args: vec![], block: None, safe: false };
            return method(sm, recv, &c, vec![Val::Code(sm.text(t.span).to_string())], env);
        }
        K::IVar(n) if n == "type" => match &env.type_ {
            Some(t) => Val::Type(t.clone()),
            None => return bad("`@type` is only available inside a class".into()),
        },
        K::Const(n) => Val::Code(n.clone()),
        K::Assign(t, v) => {
            let v = eval(sm, v, env)?;
            if let K::Ident(n) = &t.kind {
                env.vars.insert(n.clone(), v.clone());
            }
            v
        }
        K::Not(a) => Val::Bool(!eval(sm, a, env)?.truthy()),
        K::And(a, b) => {
            let a = eval(sm, a, env)?;
            if a.truthy() { eval(sm, b, env)? } else { a }
        }
        K::Or(a, b) => {
            let a = eval(sm, a, env)?;
            if a.truthy() { a } else { eval(sm, b, env)? }
        }
        K::If(c, a, b) => {
            let body = if eval(sm, c, env)?.truthy() { a } else { b };
            let mut r = Val::Nil;
            for x in body {
                r = eval(sm, x, env)?;
            }
            r
        }
        K::Call(c) => {
            let Some(r) = &c.recv else {
                if c.name == "raise" {
                    let m = eval(sm, &c.args[0].value, env)?.id();
                    return bad(m).map_err(|d| Diag { for_caller: true, ..d });
                }
                if c.name == "flag?" && c.args.len() == 1 {
                    let f = eval(sm, &c.args[0].value, env)?.id();
                    use std::env::consts as os;
                    return Ok(Val::Bool([os::OS, os::FAMILY, os::ARCH].contains(&f.as_str())));
                }
                return bad(format!("undefined macro method `{}`", c.name));
            };
            let recv = eval(sm, r, env)?;
            let mut args = vec![];
            for a in &c.args {
                args.push(eval(sm, &a.value, env)?);
            }
            return method(sm, recv, c, args, env);
        }
        _ => return bad("this is not supported in macro code".into()),
    })
}

fn method(sm: &SourceMap, recv: Val, c: &Call, args: Vec<Val>, env: &mut Env) -> R<Val> {
    let block = |x: Val, env: &mut Env| -> R<Val> {
        let Some(b) = &c.block else {
            return Err(Diag::new(c.name_span, format!("`{}` needs a block", c.name)));
        };
        let saved = env.vars.clone();
        if let Some((Pat::Name(n, _), _)) = b.params.first() {
            env.vars.insert(n.clone(), x);
        }
        let mut r = Val::Nil;
        for s in &b.body {
            r = eval(sm, s, env)?;
        }
        env.vars = saved;
        Ok(r)
    };
    let arg = |i: usize| args.get(i).cloned().unwrap_or(Val::Nil);
    // Text operations keep the kind of value they were applied to
    let same = |s: String| match &recv {
        Val::Str(_) => Val::Str(s),
        Val::Sym(_) => Val::Sym(s),
        _ => Val::Code(s),
    };
    let strs = |v: &[String]| Val::Array(v.iter().map(|s| Val::Code(s.clone())).collect());
    let name = c.name.as_str();
    Ok(match (&recv, name) {
        (_, "id") => Val::Code(recv.id()),
        (Val::Array(_), "stringify") => Val::Str(recv.render()),
        (_, "stringify") => Val::Str(recv.id()),
        (_, "is_a?") => {
            // The names Crystal uses for its syntax nodes
            Val::Bool(match arg(0).id().as_str() {
                "StringLiteral" => matches!(recv, Val::Str(_)),
                "NumberLiteral" => matches!(recv, Val::Num(_)),
                "SymbolLiteral" => matches!(recv, Val::Sym(_)),
                "BoolLiteral" => matches!(recv, Val::Bool(_)),
                "NilLiteral" => matches!(recv, Val::Nil),
                "ArrayLiteral" => matches!(recv, Val::Array(_)),
                "HashLiteral" => matches!(recv, Val::Hash(_)),
                "Call" => matches!(recv, Val::Call { .. }),
                n => return Err(Diag::new(c.name_span, format!("unknown kind of syntax `{n}`"))),
            })
        }
        (_, "nil?") => Val::Bool(matches!(recv, Val::Nil)),
        (_, "==") => Val::Bool(recv.same(&arg(0))),
        (Val::Type(t), "name") => Val::Code(t.name.clone()),
        (Val::Type(t), "superclass") => t.superclass.clone().map_or(Val::Nil, Val::Code),
        (Val::Type(t), "abstract?") => Val::Bool(t.abstract_),
        (Val::Type(t), "methods") => strs(&t.methods),
        (Val::Type(t), "subclasses") => strs(&t.subclasses),
        (Val::Type(t), "has_method?") => Val::Bool(t.methods.contains(&arg(0).id())),
        (Val::Type(t), "instance_vars") => Val::Array(
            t.ivars.iter().map(|(n, ty, value)| Val::Var { name: n.clone(), ty: ty.clone(), value: value.clone() }).collect(),
        ),
        (Val::Var { name, .. }, "name" | "var") => Val::Code(name.clone()),
        (Val::Var { ty, .. }, "type") => ty.clone().map_or(Val::Nil, Val::Code),
        (Val::Var { value, .. }, "value") => value.clone().map_or(Val::Nil, Val::Code),
        // `getter x` passes a plain name where `getter x : Int` passes a declaration
        (Val::Code(_) | Val::Sym(_) | Val::Str(_), "name") => Val::Code(recv.id()),
        (Val::Code(_) | Val::Sym(_) | Val::Str(_), "type" | "value") => Val::Nil,
        (Val::Block { body, .. }, "body") => Val::Code(body.clone()),
        (Val::Block { params, .. }, "args") => Val::Array(params.clone()),
        (Val::Call { name, .. }, "name") => Val::Code(name.clone()),
        (Val::Call { args, .. }, "args") => Val::Array(args.clone()),
        (Val::Call { named, .. }, "named_args") => Val::Hash(named.clone()),
        (Val::Num(a), "+" | "-" | "*" | "<" | ">" | "<=" | ">=") => {
            let Val::Num(b) = arg(0) else {
                return Err(Diag::new(c.name_span, "expected a number"));
            };
            match name {
                "+" => Val::Num(a + b),
                "-" => Val::Num(a - b),
                "*" => Val::Num(a * b),
                "<" => Val::Bool(*a < b),
                ">" => Val::Bool(*a > b),
                "<=" => Val::Bool(*a <= b),
                _ => Val::Bool(*a >= b),
            }
        }
        (Val::Hash(v), "keys") => Val::Array(v.iter().map(|p| p.0.clone()).collect()),
        (Val::Hash(v), "values") => Val::Array(v.iter().map(|p| p.1.clone()).collect()),
        (Val::Hash(v), "[]") => v.iter().find(|p| p.0.same(&arg(0))).map_or(Val::Nil, |p| p.1.clone()),
        (Val::Hash(v), "empty?") => Val::Bool(v.is_empty()),
        (Val::Array(v), "size") => Val::Num(v.len() as i64),
        (Val::Array(v), "empty?") => Val::Bool(v.is_empty()),
        (Val::Array(v), "first") => v.first().cloned().unwrap_or(Val::Nil),
        (Val::Array(v), "last") => v.last().cloned().unwrap_or(Val::Nil),
        (Val::Array(v), "[]") => match arg(0) {
            Val::Num(i) => v.get(i as usize).cloned().unwrap_or(Val::Nil),
            _ => Val::Nil,
        },
        (Val::Array(v), "includes?" | "include?") => Val::Bool(v.iter().any(|x| x.same(&arg(0)))),
        (Val::Array(v), "+") => match arg(0) {
            Val::Array(w) => Val::Array(v.iter().cloned().chain(w).collect()),
            _ => return Err(Diag::new(c.name_span, "expected an array")),
        },
        // Pasted text, so `{{ names.map { |n| "@#{n}".id }.join(", ") }}` works
        (Val::Array(v), "join") => Val::Code(v.iter().map(|x| if let Val::Str(_) = x { x.id() } else { x.render() }).collect::<Vec<_>>().join(&arg(0).id())),
        (Val::Array(v), "map") => Val::Array(v.iter().map(|x| block(x.clone(), env)).collect::<R<_>>()?),
        (Val::Array(v), "select" | "reject" | "any?" | "all?") => {
            let hits = v.iter().map(|x| Ok(block(x.clone(), env)?.truthy())).collect::<R<Vec<_>>>()?;
            let pick = |want| Val::Array(v.iter().zip(&hits).filter(|p| *p.1 == want).map(|p| p.0.clone()).collect());
            match name {
                "select" => pick(true),
                "reject" => pick(false),
                "any?" => Val::Bool(hits.contains(&true)),
                _ => Val::Bool(!hits.contains(&false)),
            }
        }
        (_, "+") => same(recv.id() + &arg(0).id()),
        (_, "size") => Val::Num(recv.id().chars().count() as i64),
        (_, "upcase") => same(recv.id().to_uppercase()),
        (_, "downcase") => same(recv.id().to_lowercase()),
        (_, "capitalize" | "camelcase") => same(camelcase(&recv.id())),
        (_, "underscore") => same(underscore(&recv.id())),
        (_, "starts_with?" | "start_with?") => Val::Bool(recv.id().starts_with(&arg(0).id())),
        (_, "ends_with?" | "end_with?") => Val::Bool(recv.id().ends_with(&arg(0).id())),
        (_, "includes?" | "include?") => Val::Bool(recv.id().contains(&arg(0).id())),
        (_, "gsub" | "tr") => same(recv.id().replace(&arg(0).id(), &arg(1).id())),
        _ => return Err(Diag::new(c.name_span, format!("undefined macro method `{name}`"))),
    })
}
