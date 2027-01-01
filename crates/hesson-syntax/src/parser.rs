//! Recursive-descent parser.
//!
//! Like Ruby's own parser it tracks which names are local variables, because
//! `foo -1` and `foo [1]` mean different things for a variable and a method.

use crate::ast::*;
use crate::diag::Diag;
use crate::lexer::{lex, Piece, Tok, Token};
use crate::source::{SourceMap, Span};
use std::collections::HashSet;
use std::rc::Rc;

type R<T> = Result<T, Diag>;
use ExprKind as K;

pub fn parse_file(sm: &SourceMap, file: u32) -> R<Vec<Expr>> {
    parse_with_locals(sm, file, &[])
}

/// Parse macro output that will be spliced where `locals` are visible.
pub fn parse_with_locals(sm: &SourceMap, file: u32, locals: &[String]) -> R<Vec<Expr>> {
    let text = sm.file(file).text.clone();
    parse_range(&text, file, 0, text.len(), locals)
}

/// Parse the next line of a console. Its variables are added to those of the lines before.
pub fn parse_next(sm: &SourceMap, file: u32, locals: &mut Vec<String>) -> R<Vec<Expr>> {
    let text = sm.file(file).text.clone();
    let (body, mut names) = parse_all(&text, file, 0, text.len(), locals)?;
    names.sort();
    *locals = names;
    Ok(body)
}

/// Parse a slice of a file, keeping spans relative to the whole file.
pub fn parse_range(text: &str, file: u32, lo: usize, hi: usize, locals: &[String]) -> R<Vec<Expr>> {
    parse_all(text, file, lo, hi, locals).map(|r| r.0)
}

/// What a token is for, where its text alone does not tell. `hsn fmt` needs this.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Role {
    #[default]
    Plain,
    /// `-`, `!`, `*` or `&` that belongs to what follows
    Prefix,
    /// `?` after a type, and the later parts of a name such as `[]=`
    Suffix,
    /// The braces of a block
    Block,
    /// The `|` before and after block parameters
    Before,
    After,
    /// `->` that starts a lambda
    Lambda,
    /// An operator that is the name of a method, as in `def ==(other)`
    Name,
}

/// The roles of all tokens, and for each how many `end`s close what it opens.
pub struct Roles {
    pub of: Vec<Role>,
    pub opens: Vec<u8>,
}

/// Parse a file and tell what its tokens are for.
pub fn parse_roles(text: &str) -> R<(Vec<Expr>, Roles)> {
    let mut p = Parser::new(text, 0, lex(text, 0, 0, text.len())?, &[]);
    Ok((p.all()?, p.roles))
}

fn parse_all(text: &str, file: u32, lo: usize, hi: usize, locals: &[String]) -> R<(Vec<Expr>, Vec<String>)> {
    let mut p = Parser::new(text, file, lex(text, file, lo, hi)?, locals);
    Ok((p.all()?, p.locals.swap_remove(0).into_iter().collect()))
}

struct Parser<'a> {
    toks: Vec<Token>,
    pos: usize,
    text: &'a str,
    file: u32,
    locals: Vec<HashSet<String>>,
    /// Inside `while ...` or command arguments a `do` belongs to the outer construct
    no_do: bool,
    /// Set by `retry`, read by the `rescue` it belongs to
    retry: bool,
    roles: Roles,
}

fn describe(t: &Tok) -> String {
    match t {
        Tok::Newline => "end of line".into(),
        Tok::Eof => "end of file".into(),
        Tok::Kw(k) => format!("`{k}`"),
        Tok::Op(o) => format!("`{o}`"),
        Tok::Ident(n) | Tok::Const(n) => format!("`{n}`"),
        Tok::Label(n) => format!("`{n}:`"),
        Tok::IVar(n) => format!("`@{n}`"),
        Tok::CVar(n) => format!("`@@{n}`"),
        Tok::Int(_) | Tok::Float(_) => "a number".into(),
        Tok::Str(_) => "a string".into(),
        Tok::Regex(..) => "a regular expression".into(),
        Tok::Sym(_) => "a symbol".into(),
        Tok::Words(..) => "a word list".into(),
        Tok::MacroCode | Tok::MacroBody => "macro code".into(),
    }
}

impl<'a> Parser<'a> {
    fn new(text: &'a str, file: u32, toks: Vec<Token>, locals: &[String]) -> Self {
        let roles = Roles { of: vec![Role::Plain; toks.len()], opens: vec![0; toks.len()] };
        Parser { toks, pos: 0, text, file, locals: vec![locals.iter().cloned().collect()], no_do: false, retry: false, roles }
    }
    fn all(&mut self) -> R<Vec<Expr>> {
        let body = self.stmts(&[])?;
        match self.tok() {
            Tok::Eof => Ok(body),
            _ => self.unexpected("a statement"),
        }
    }
    /// What the token that was just read is for
    fn was(&mut self, r: Role) {
        self.roles.of[self.pos - 1] = r;
    }
    /// Reads an operator that belongs to what follows.
    fn prefix(&mut self, o: &str) -> bool {
        let r = self.op(o);
        if r {
            self.was(Role::Prefix);
        }
        r
    }
    fn tok(&self) -> &Tok {
        &self.toks[self.pos].tok
    }
    fn peek(&self, n: usize) -> &Token {
        &self.toks[(self.pos + n).min(self.toks.len() - 1)]
    }
    fn span(&self) -> Span {
        self.toks[self.pos].span
    }
    fn sp(&self) -> bool {
        self.toks[self.pos].sp
    }
    fn prev_span(&self) -> Span {
        self.toks[self.pos.saturating_sub(1)].span
    }
    fn next(&mut self) -> Tok {
        let t = self.toks[self.pos].tok.clone();
        if self.pos + 1 < self.toks.len() {
            self.pos += 1;
        }
        t
    }
    fn is_op(&self, o: &str) -> bool {
        matches!(self.tok(), Tok::Op(x) if *x == o)
    }
    fn is_kw(&self, k: &str) -> bool {
        matches!(self.tok(), Tok::Kw(x) if *x == k)
    }
    fn op(&mut self, o: &str) -> bool {
        let r = self.is_op(o);
        if r {
            self.next();
        }
        r
    }
    fn kw(&mut self, k: &str) -> bool {
        let r = self.is_kw(k);
        if r {
            self.next();
        }
        r
    }
    fn unexpected<T>(&self, wanted: &str) -> R<T> {
        Err(Diag::new(self.span(), format!("expected {wanted}, found {}", describe(self.tok()))))
    }
    fn expect(&mut self, o: &str) -> R<()> {
        if self.op(o) { Ok(()) } else { self.unexpected(&format!("`{o}`")) }
    }
    fn expect_end(&mut self, open: Span, what: &str) -> R<Span> {
        if self.is_kw("end") {
            let at = self.toks.partition_point(|t| t.span.lo < open.lo);
            self.roles.opens[at.min(self.pos)] += 1;
            self.next();
            return Ok(self.prev_span());
        }
        if matches!(self.tok(), Tok::Eof) {
            return Err(Diag::new(open, format!("this `{what}` is never closed with `end`")));
        }
        self.unexpected("`end`")
    }
    fn skip_nl(&mut self) {
        while matches!(self.tok(), Tok::Newline) {
            self.next();
        }
    }
    fn declare(&mut self, n: &str) {
        self.locals.last_mut().unwrap().insert(n.to_string());
    }
    fn is_local(&self, n: &str) -> bool {
        self.locals.last().unwrap().contains(n)
    }
    /// Run `f` where `do` attaches normally again (inside brackets).
    fn fresh<T>(&mut self, no_do: bool, f: impl FnOnce(&mut Self) -> R<T>) -> R<T> {
        let old = std::mem::replace(&mut self.no_do, no_do);
        let r = f(self);
        self.no_do = old;
        r
    }

    // ---- statements ----

    fn stmts(&mut self, ends: &[&str]) -> R<Vec<Expr>> {
        let mut out = vec![];
        loop {
            self.skip_nl();
            match self.tok() {
                Tok::Eof => break,
                Tok::Kw(k) if ends.contains(k) => break,
                Tok::Op("}") if ends.contains(&"}") => break,
                Tok::Op(")") if ends.contains(&")") => break,
                _ => {}
            }
            out.push(self.stmt()?);
            match self.tok() {
                Tok::Newline | Tok::Eof => {}
                Tok::Kw(k) if ends.contains(k) => {}
                Tok::Op(o @ ("}" | ")")) if ends.contains(o) => {}
                _ => return self.unexpected("end of line"),
            }
        }
        Ok(out)
    }

    fn stmt(&mut self) -> R<Expr> {
        let lo = self.span();
        let mut e = self.stmt_base()?;
        loop {
            if self.kw("if") {
                self.skip_nl();
                let c = self.expr_stmt()?;
                e = self.mk(lo, K::If(Box::new(c), vec![e], vec![]));
            } else if self.kw("unless") {
                self.skip_nl();
                let c = self.expr_stmt()?;
                e = self.mk(lo, K::If(Box::new(c), vec![], vec![e]));
            } else if self.is_kw("while") || self.is_kw("until") {
                let until = self.is_kw("until");
                self.next();
                let mut c = self.expr_stmt()?;
                if until {
                    c = Expr::new(K::Not(Box::new(c.clone())), c.span);
                }
                let (body, do_while) = match e.kind {
                    K::Begin(b) if b.rescues.is_empty() && b.ensure.is_none() => (b.body, true),
                    _ => (vec![e], false),
                };
                e = self.mk(lo, K::While { cond: Box::new(c), body, do_while });
            } else if self.kw("rescue") {
                let v = self.expr_stmt()?;
                e = self.rescue_mod(lo, e, v);
            } else {
                return Ok(e);
            }
        }
    }

    fn rescue_mod(&self, lo: Span, e: Expr, v: Expr) -> Expr {
        let r = Rescue { types: vec![], var: None, body: vec![v] };
        self.mk(lo, K::Begin(Box::new(Begin { body: vec![e], rescues: vec![r], else_: None, ensure: None, retry: false })))
    }

    fn mk(&self, lo: Span, kind: ExprKind) -> Expr {
        Expr { kind, span: lo.to(self.prev_span()) }
    }

    /// `a, b = 1, 2`, `x : Int = 1`, or an ordinary expression statement
    fn stmt_base(&mut self) -> R<Expr> {
        let lo = self.span();
        if let (Tok::Const(n), Tok::Op("="), true) = (self.tok().clone(), &self.peek(1).tok, self.is_struct_new(2)) {
            self.next();
            self.next();
            let (mut body, block) = self.struct_new(lo)?;
            body.extend(block);
            return Ok(self.mk(lo, class_of(n, lo, None, body)));
        }
        if matches!(self.tok(), Tok::Ident(n) if n == "alias") && !self.peek(1).tok.eq(&Tok::Op("=")) && !self.is_local("alias") {
            self.next();
            let (new, old) = (self.alias_name()?, self.alias_name()?);
            let arg = |n| Arg { name: None, splat: false, value: Expr::new(K::Sym(n), lo) };
            let call = Call { recv: None, name: "alias_method".into(), name_span: lo, args: vec![arg(new), arg(old)], block: None, safe: false };
            return Ok(self.mk(lo, K::Call(Box::new(call))));
        }
        if matches!(self.tok(), Tok::Ident(_) | Tok::IVar(_) | Tok::CVar(_)) && self.peek(1).tok == Tok::Op(":") && self.peek(1).sp {
            let t = match self.next() {
                Tok::Ident(n) => {
                    self.declare(&n);
                    K::Ident(n)
                }
                Tok::IVar(n) => K::IVar(n),
                Tok::CVar(n) => K::CVar(n),
                _ => unreachable!(),
            };
            let t = self.mk(lo, t);
            self.next();
            let ty = self.type_expr()?;
            let v = if self.op("=") {
                self.skip_nl();
                Some(Box::new(self.expr()?))
            } else {
                None
            };
            return Ok(self.mk(lo, K::Declare(Box::new(t), ty, v)));
        }
        if matches!(self.tok(), Tok::Ident(_) | Tok::IVar(_) | Tok::CVar(_) | Tok::Op("*")) {
            if let Some(e) = self.try_splat_assign()? {
                return Ok(e);
            }
            if let Some(targets) = self.try_multi_targets() {
                self.skip_nl();
                let mut vals = vec![self.expr()?];
                while self.op(",") {
                    self.skip_nl();
                    vals.push(self.expr()?);
                }
                for t in &targets {
                    if let K::Ident(n) = &t.kind {
                        self.declare(n);
                    }
                }
                return Ok(self.mk(lo, K::MultiAssign(targets, vals)));
            }
        }
        self.expr_stmt()
    }

    fn alias_name(&mut self) -> R<String> {
        self.roles.of[self.pos] = Role::Name;
        let mut name = match self.next() {
            Tok::Ident(n) | Tok::Sym(n) => n,
            Tok::Kw(k) => k.to_string(),
            Tok::Op("[") => {
                self.expect("]")?;
                self.was(Role::Suffix);
                "[]".into()
            }
            Tok::Op(o) => o.to_string(),
            _ => return Err(Diag::new(self.prev_span(), "expected a method name")),
        };
        if self.is_op("=") && !self.sp() {
            self.next();
            self.was(Role::Suffix);
            name.push('=');
        }
        Ok(name)
    }

    /// Does `Struct.new(` start at token `at`?
    fn is_struct_new(&self, at: usize) -> bool {
        matches!(&self.peek(at).tok, Tok::Const(n) if n == "Struct")
            && self.peek(at + 1).tok == Tok::Op(".")
            && matches!(&self.peek(at + 2).tok, Tok::Ident(n) if n == "new")
            && self.peek(at + 3).tok == Tok::Op("(")
    }

    /// `Struct.new(:a, :b) do ... end`: the macro call that defines the fields, and the block
    fn struct_new(&mut self, lo: Span) -> R<(Vec<Expr>, Vec<Expr>)> {
        for _ in 0..4 {
            self.next();
        }
        // Any parameter can be passed by name, so `keyword_init: true` needs nothing
        let args = self.args(")")?.into_iter().filter(|a| a.name.as_deref() != Some("keyword_init")).collect();
        let call = Call { recv: None, name: "__struct".into(), name_span: lo, args, block: None, safe: false };
        let fields = self.mk(lo, K::Call(Box::new(call)));
        let mut body = vec![];
        if self.kw("do") {
            self.locals.push(HashSet::new());
            let b = self.fresh(false, |p| p.stmts(&["end"]));
            self.locals.pop();
            body = b?;
            self.expect_end(lo, "do")?;
        }
        Ok((vec![fields], body))
    }

    /// `first, *rest = list` becomes `tmp = list; first = tmp[0]; rest = tmp.drop(1)`
    fn try_splat_assign(&mut self) -> R<Option<Expr>> {
        let (mut i, mut names, mut splat) = (self.pos, vec![], None);
        loop {
            if self.toks[i].tok == Tok::Op("*") && splat.is_none() {
                splat = Some(names.len());
                i += 1;
            }
            let Tok::Ident(n) = &self.toks[i].tok else { return Ok(None) };
            names.push((n.clone(), self.toks[i].span));
            i += 2;
            match self.toks[i - 1].tok {
                Tok::Op(",") => {}
                Tok::Op("=") => break,
                _ => return Ok(None),
            }
        }
        let Some(at) = splat else { return Ok(None) };
        let lo = self.span();
        for j in self.pos..i {
            if self.toks[j].tok == Tok::Op("*") {
                self.roles.of[j] = Role::Prefix;
            }
        }
        self.pos = i;
        self.skip_nl();
        let mut vals = vec![self.expr()?];
        while self.op(",") {
            vals.push(self.expr()?);
        }
        let list = if vals.len() == 1 { vals.pop().unwrap() } else { self.mk(lo, K::Array(vals, None)) };
        let tmp = format!("__splat{}", lo.lo);
        let id = |n: &str, sp| Expr::new(K::Ident(n.into()), sp);
        let int = |n: i64| Expr::new(K::Int(n), lo);
        let mut out = vec![Expr::new(K::Assign(Box::new(id(&tmp, lo)), Box::new(list)), lo)];
        let after = (names.len() - at - 1) as i64;
        for (i, (n, sp)) in names.iter().enumerate() {
            let t = || id(&tmp, *sp);
            let v = if i < at {
                Self::op_call(t(), "[]", *sp, vec![int(i as i64)])
            } else if i > at {
                Self::op_call(t(), "[]", *sp, vec![int(i as i64 - names.len() as i64)])
            } else if after == 0 {
                Self::op_call(t(), "drop", *sp, vec![int(at as i64)])
            } else {
                let r = K::Range(Some(Box::new(int(at as i64))), Some(Box::new(int(-after - 1))), false);
                Self::op_call(t(), "[]", *sp, vec![Expr::new(r, *sp)])
            };
            self.declare(n);
            out.push(Expr::new(K::Assign(Box::new(id(n, *sp)), Box::new(Expr::new(v, *sp))), *sp));
        }
        Ok(Some(self.mk(lo, K::Block(out))))
    }

    fn try_multi_targets(&mut self) -> Option<Vec<Expr>> {
        // Cheap scan first: a comma must come before any `=` or newline
        let mut i = self.pos;
        let mut depth = 0;
        let mut comma = false;
        loop {
            match &self.toks[i].tok {
                Tok::Op("(" | "[") => depth += 1,
                Tok::Op(")" | "]") if depth > 0 => depth -= 1,
                Tok::Op(",") if depth == 0 => comma = true,
                Tok::Op("=") if depth == 0 => break,
                Tok::Ident(_) | Tok::IVar(_) | Tok::CVar(_) | Tok::Op(".") => {}
                _ if depth > 0 && !matches!(self.toks[i].tok, Tok::Newline | Tok::Eof) => {}
                _ => return None,
            }
            i += 1;
        }
        if !comma {
            return None;
        }
        let save = self.pos;
        let mut out = vec![];
        loop {
            let lo = self.span();
            // A new name must not be parsed as a command call
            let t = match self.tok().clone() {
                Tok::Ident(n) if matches!(self.peek(1).tok, Tok::Op("," | "=")) => {
                    self.next();
                    Some(self.mk(lo, K::Ident(n)))
                }
                _ => self.postfix().ok(),
            };
            match t {
                Some(t) => out.push(t),
                None => {
                    self.pos = save;
                    return None;
                }
            }
            if self.op(",") {
                continue;
            }
            if self.op("=") {
                return Some(out);
            }
            self.pos = save;
            return None;
        }
    }

    fn expr_stmt(&mut self) -> R<Expr> {
        let lo = self.span();
        let mut a = self.not_expr()?;
        loop {
            let and = self.is_kw("and");
            if !and && !self.is_kw("or") {
                return Ok(a);
            }
            self.next();
            self.skip_nl();
            let b = Box::new(self.not_expr()?);
            a = self.mk(lo, if and { K::And(Box::new(a), b) } else { K::Or(Box::new(a), b) });
        }
    }

    fn not_expr(&mut self) -> R<Expr> {
        let lo = self.span();
        if self.kw("not") {
            let e = self.not_expr()?;
            return Ok(self.mk(lo, K::Not(Box::new(e))));
        }
        self.expr()
    }

    // ---- expressions ----

    fn expr(&mut self) -> R<Expr> {
        let lo = self.span();
        // Declare before parsing the right side so `x = x` is a variable, as in Ruby
        if let (Tok::Ident(n), Tok::Op("=")) = (self.tok().clone(), &self.peek(1).tok) {
            self.declare(&n);
        }
        let lhs = self.ternary()?;
        let op = match self.tok() {
            Tok::Op("=") => None,
            Tok::Op(o @ ("+=" | "-=" | "*=" | "/=" | "%=" | "**=" | "||=" | "&&=" | "<<=" | ">>=" | "|=" | "&=" | "^=")) => {
                Some(o[..o.len() - 1].to_string())
            }
            _ => return Ok(lhs),
        };
        // `n < 2 ? n : memo[n] ||= 5` and `a && b = 5` assign to the last operand
        if let K::If(..) | K::And(..) | K::Or(..) = &lhs.kind {
            fn last(e: &mut Expr) -> &mut Expr {
                if !matches!(&e.kind, K::If(_, _, b) if b.len() == 1) && !matches!(e.kind, K::And(..) | K::Or(..)) {
                    return e;
                }
                match &mut e.kind {
                    K::If(_, _, b) => last(&mut b[0]),
                    K::And(_, b) | K::Or(_, b) => last(b),
                    _ => unreachable!(),
                }
            }
            let mut whole = lhs;
            let target = last(&mut whole);
            if matches!(&target.kind, K::Ident(_) | K::IVar(_) | K::CVar(_)) || matches!(&target.kind, K::Call(c) if c.recv.is_some() && c.block.is_none() && (c.args.is_empty() || c.name == "[]")) {
                if let K::Ident(n) = &target.kind {
                    self.declare(n);
                }
                self.next();
                self.skip_nl();
                let rhs = self.expr()?;
                let t = target.clone();
                target.span = t.span.to(self.prev_span());
                target.kind = match op {
                    None => K::Assign(Box::new(t), Box::new(rhs)),
                    Some(o) => K::OpAssign(Box::new(t), o, Box::new(rhs)),
                };
                whole.span = lo.to(self.prev_span());
                return Ok(whole);
            }
            return Err(Diag::new(whole.span, "cannot assign to this expression"));
        }
        match &lhs.kind {
            K::Ident(_) | K::IVar(_) | K::CVar(_) | K::Const(_) => {}
            K::Call(c) if c.recv.is_some() && c.block.is_none() && (c.args.is_empty() || c.name == "[]") => {}
            _ => return Err(Diag::new(lhs.span, "cannot assign to this expression")),
        }
        if let K::Ident(n) = &lhs.kind {
            self.declare(n);
        }
        self.next();
        self.skip_nl();
        let vlo = self.span();
        let mut rhs = self.expr()?;
        if self.is_op(",") && op.is_none() && matches!(lhs.kind, K::Ident(_)) && self.looks_like_multi_value() {
            return Err(Diag::new(self.span(), "unexpected `,`").help("use `{a, b}` to build a tuple or `[a, b]` for an array"));
        }
        if self.kw("rescue") {
            let v = self.expr()?;
            rhs = self.rescue_mod(vlo, rhs, v);
        }
        Ok(self.mk(lo, match op {
            None => K::Assign(Box::new(lhs), Box::new(rhs)),
            Some(o) => K::OpAssign(Box::new(lhs), o, Box::new(rhs)),
        }))
    }

    fn looks_like_multi_value(&self) -> bool {
        self.locals.len() == 1 && self.pos > 0 && matches!(self.peek(1).tok, Tok::Int(_) | Tok::Str(_) | Tok::Float(_)) && !self.no_do
            && self.toks[..self.pos].iter().rev().take_while(|t| t.tok != Tok::Newline).all(|t| !matches!(t.tok, Tok::Op("(" | "[" | "{" | "|")))
    }

    fn ternary(&mut self) -> R<Expr> {
        let lo = self.span();
        let c = self.range()?;
        if !self.is_op("?") {
            return Ok(c);
        }
        self.next();
        self.skip_nl();
        let a = self.ternary()?;
        self.skip_nl();
        self.expect(":")?;
        self.skip_nl();
        let b = self.ternary()?;
        Ok(self.mk(lo, K::If(Box::new(c), vec![a], vec![b])))
    }

    fn range(&mut self) -> R<Expr> {
        let lo = self.span();
        if self.is_op("..") || self.is_op("...") {
            let ex = self.next() == Tok::Op("...");
            let b = self.binary(0)?;
            return Ok(self.mk(lo, K::Range(None, Some(Box::new(b)), ex)));
        }
        let a = self.binary(0)?;
        if self.is_op("..") || self.is_op("...") {
            let ex = self.next() == Tok::Op("...");
            let end = matches!(self.tok(), Tok::Newline | Tok::Eof | Tok::Op(")" | "]" | ",") | Tok::Kw("then" | "do"));
            let b = if end { None } else { Some(Box::new(self.binary(0)?)) };
            return Ok(self.mk(lo, K::Range(Some(Box::new(a)), b, ex)));
        }
        Ok(a)
    }

    fn binary(&mut self, min: u8) -> R<Expr> {
        let lo = self.span();
        let mut a = if self.prefix("!") {
            let e = self.binary(9)?;
            self.mk(lo, K::Not(Box::new(e)))
        } else {
            self.unary()?
        };
        loop {
            let Tok::Op(o) = *self.tok() else { return Ok(a) };
            let (l, right) = match o {
                "||" => (0, false),
                "&&" => (1, false),
                "==" | "!=" | "<=>" | "===" | "=~" | "!~" => (2, false),
                "<" | "<=" | ">" | ">=" => (3, false),
                "|" | "^" => (4, false),
                "&" => (5, false),
                "<<" | ">>" => (6, false),
                "+" | "-" => (7, false),
                "*" | "/" | "%" => (8, false),
                "**" => (10, true),
                _ => return Ok(a),
            };
            if l < min {
                return Ok(a);
            }
            let op_span = self.span();
            self.next();
            self.skip_nl();
            let b = self.binary(if right { l } else { l + 1 })?;
            a = self.mk(lo, match o {
                "||" => K::Or(Box::new(a), Box::new(b)),
                "&&" => K::And(Box::new(a), Box::new(b)),
                "!=" | "!~" => {
                    let eq = self.mk(lo, Self::op_call(a, if o == "!=" { "==" } else { "=~" }, op_span, vec![b]));
                    K::Not(Box::new(eq))
                }
                _ => Self::op_call(a, o, op_span, vec![b]),
            });
        }
    }

    fn op_call(recv: Expr, name: &str, name_span: Span, args: Vec<Expr>) -> ExprKind {
        let args = args.into_iter().map(|value| Arg { name: None, splat: false, value }).collect();
        K::Call(Box::new(Call { recv: Some(recv), name: name.into(), name_span, args, block: None, safe: false }))
    }

    fn unary(&mut self) -> R<Expr> {
        let lo = self.span();
        if self.prefix("-") {
            // `-2.abs` is (-2).abs but `-2 ** 2` is -(2 ** 2)
            let lit = matches!(self.tok(), Tok::Int(_) | Tok::Float(_)) && !matches!(self.peek(1).tok, Tok::Op("**"));
            if lit {
                let t = &mut self.toks[self.pos];
                match &mut t.tok {
                    Tok::Int(i) => *i = i.wrapping_neg(),
                    Tok::Float(f) => *f = -*f,
                    _ => {}
                }
                t.span = lo.to(t.span);
                return self.postfix();
            }
            let e = self.binary(10)?;
            return Ok(self.mk(lo, Self::op_call(e, "-@", lo, vec![])));
        }
        if self.prefix("+") {
            return self.unary();
        }
        if self.prefix("~") {
            let e = self.unary()?;
            return Ok(self.mk(lo, Self::op_call(e, "~", lo, vec![])));
        }
        self.postfix()
    }

    fn postfix(&mut self) -> R<Expr> {
        let lo = self.span();
        let e = self.primary()?;
        self.postfix_of(lo, e)
    }

    fn postfix_of(&mut self, lo: Span, mut e: Expr) -> R<Expr> {
        loop {
            match self.tok().clone() {
                Tok::Op(o @ ("." | "&.")) => {
                    self.next();
                    self.skip_nl();
                    let name_span = self.span();
                    let name = match self.next() {
                        Tok::Ident(n) | Tok::Const(n) => n,
                        Tok::Op("(") => {
                            self.pos -= 1;
                            "call".into()
                        }
                        // `found&.[](1)`
                        Tok::Op("[") if self.is_op("]") => {
                            self.next();
                            "[]".into()
                        }
                        Tok::Op("+") => "+".into(),
                        Tok::Op("-") => "-".into(),
                        _ => {
                            self.pos -= 1;
                            return self.unexpected("a method name after `.`");
                        }
                    };
                    if matches!(name.as_str(), "is_a?" | "as" | "kind_of?") && self.is_op("(") {
                        self.next();
                        let t = self.type_expr()?;
                        self.expect(")")?;
                        let b = Box::new(e);
                        e = self.mk(lo, if name == "as" { K::As(b, t) } else { K::IsA(b, t) });
                        continue;
                    }
                    let mut c = Call { recv: Some(e), name, name_span, args: vec![], block: None, safe: o == "&." };
                    self.call_rest(&mut c, true)?;
                    e = self.mk(lo, K::Call(Box::new(c)));
                }
                Tok::Op("[") if !self.sp() || matches!(&e.kind, K::Ident(n) if self.is_local(n)) => {
                    let name_span = self.span();
                    self.next();
                    self.was(Role::Suffix);
                    let args = self.fresh(false, |p| p.args("]"))?;
                    // `a[i]?` with no space is the nilable lookup
                    let q = self.is_op("?") && !self.sp();
                    if q {
                        self.next();
                        self.was(Role::Suffix);
                    }
                    let name = if q { "[]?" } else { "[]" }.into();
                    e = self.mk(lo, K::Call(Box::new(Call { recv: Some(e), name, name_span, args, block: None, safe: false })));
                }
                Tok::Op("::") => {
                    self.next();
                    let sp = self.span();
                    match (self.next(), &e.kind) {
                        (Tok::Const(n), K::Const(p)) => e = self.mk(lo, K::Const(format!("{p}::{n}"))),
                        (Tok::Ident(n), _) => {
                            let mut c = Call { recv: Some(e), name: n, name_span: sp, args: vec![], block: None, safe: false };
                            self.call_rest(&mut c, true)?;
                            e = self.mk(lo, K::Call(Box::new(c)));
                        }
                        _ => return Err(Diag::new(sp, "expected a name after `::`")),
                    }
                }
                _ => return Ok(e),
            }
        }
    }

    /// Can the current token start the first argument of a call without parentheses?
    fn starts_command_arg(&self, has_recv: bool) -> bool {
        if !self.sp() {
            return false;
        }
        match self.tok() {
            Tok::Int(_) | Tok::Float(_) | Tok::Str(_) | Tok::Regex(..) | Tok::Sym(_) | Tok::Words(..) | Tok::Ident(_) | Tok::Const(_)
            | Tok::IVar(_) | Tok::CVar(_) | Tok::Label(_) | Tok::MacroCode => true,
            Tok::Kw(k) => matches!(*k, "nil" | "true" | "false" | "self" | "not" | "super" | "yield" | "case"),
            Tok::Op("->" | "!") => true,
            Tok::Op("&.") => !self.peek(1).sp,
            Tok::Op("[") => true,
            Tok::Op("(") => true,
            Tok::Op("-" | "*" | "**" | "&" | "::") => !has_recv && !self.peek(1).sp,
            _ => false,
        }
    }

    /// Arguments and block after a method name.
    /// `lambda { |x| ... }` is `->(x) { ... }`.
    fn call_kind(&self, mut c: Call) -> ExprKind {
        if c.recv.is_none() && matches!(c.name.as_str(), "lambda" | "proc") && c.args.is_empty() && c.block.as_ref().is_some_and(|b| b.forward.is_none()) {
            return K::Lambda(c.block.take().unwrap());
        }
        K::Call(Box::new(c))
    }

    fn call_rest(&mut self, c: &mut Call, has_recv: bool) -> R<()> {
        if self.is_op("(") && !self.sp() {
            self.next();
            c.args = self.fresh(false, |p| p.args(")"))?;
        } else if self.starts_command_arg(has_recv) {
            c.args = self.fresh(true, |p| {
                let mut v = vec![p.arg()?];
                while p.op(",") {
                    p.skip_nl();
                    v.push(p.arg()?);
                }
                Ok(v)
            })?;
        }
        // `map(&.name.upcase)`
        if let Some(i) = c.args.iter().position(|a| a.name.as_deref() == Some("&.")) {
            let a = c.args.remove(i);
            let sp = a.value.span;
            c.block = Some(Block { params: vec![(Pat::Name("it".into(), sp), None)], body: vec![a.value], forward: None, span: sp });
        }
        // `&:name` and `&block` arrive as a marker argument
        if let Some(i) = c.args.iter().position(|a| a.name.as_deref() == Some("&")) {
            let a = c.args.remove(i);
            c.block = Some(match a.value.kind {
                K::Sym(n) => {
                    let sp = a.value.span;
                    let recv = Expr::new(K::Ident("it".into()), sp);
                    let call = Call { recv: Some(recv), name: n, name_span: sp, args: vec![], block: None, safe: false };
                    let body = vec![Expr::new(K::Call(Box::new(call)), sp)];
                    Block { params: vec![(Pat::Name("it".into(), sp), None)], body, forward: None, span: sp }
                }
                _ => Block { params: vec![], body: vec![], span: a.value.span, forward: Some(Box::new(a.value)) },
            });
        }
        if self.is_op("{") || (self.is_kw("do") && !self.no_do) {
            if c.block.is_some() {
                return Err(Diag::new(self.span(), "this call already has a block argument"));
            }
            c.block = Some(self.block()?);
        }
        Ok(())
    }

    fn args(&mut self, close: &str) -> R<Vec<Arg>> {
        let mut v = vec![];
        loop {
            self.skip_nl();
            if self.op(close) {
                return Ok(v);
            }
            v.push(self.arg()?);
            self.skip_nl();
            if !self.op(",") && !self.is_op(close) {
                return self.unexpected(&format!("`,` or `{close}`"));
            }
        }
    }

    fn arg(&mut self) -> R<Arg> {
        if self.is_op("&.") {
            let lo = self.span();
            self.toks[self.pos].tok = Tok::Op(".");
            self.roles.of[self.pos] = Role::Prefix;
            let value = self.postfix_of(lo, Expr::new(K::Ident("it".into()), lo))?;
            return Ok(Arg { name: Some("&.".into()), splat: false, value });
        }
        if let Tok::Label(n) = self.tok().clone() {
            let sp = self.span();
            self.next();
            self.skip_nl();
            let value = if matches!(self.tok(), Tok::Op("," | ")") | Tok::Newline) {
                Expr::new(K::Ident(n.clone()), sp) // `f(name:)`
            } else {
                self.not_expr()?
            };
            return Ok(Arg { name: Some(n), splat: false, value });
        }
        if self.prefix("&") {
            let value = self.ternary()?;
            return Ok(Arg { name: Some("&".into()), splat: false, value });
        }
        if self.prefix("**") {
            let value = self.unary()?;
            return Ok(Arg { name: Some("**".into()), splat: false, value });
        }
        // `property name : String = ""` passes a declaration to a macro
        if matches!(self.tok(), Tok::Ident(_)) && self.peek(1).tok == Tok::Op(":") && self.peek(1).sp {
            return Ok(Arg { name: None, splat: false, value: self.stmt_base()? });
        }
        let splat = self.prefix("*");
        let lo = self.span();
        let value = self.not_expr()?;
        if splat || !self.is_op("=>") {
            return Ok(Arg { name: None, splat, value });
        }
        // `render("name" => "Bo", "age" => "5")`: a hash without braces, always last
        let mut items = vec![];
        let mut key = value;
        loop {
            self.expect("=>")?;
            self.skip_nl();
            let v = self.not_expr()?;
            items.push((key, v));
            if !self.is_op(",") || self.peek(1).tok == Tok::Op("&") {
                break;
            }
            self.next();
            self.skip_nl();
            key = self.not_expr()?;
        }
        Ok(Arg { name: None, splat: false, value: self.mk(lo, K::Hash(items, None)) })
    }

    /// `{ |a, (b, c)| ... }` or `do |a| ... end`
    fn block(&mut self) -> R<Block> {
        let lo = self.span();
        let brace = self.next() == Tok::Op("{");
        if brace {
            self.was(Role::Block);
        }
        let scope = self.locals.last().unwrap().clone();
        self.locals.push(scope);
        let r = self.fresh(false, |p| {
            let mut params = vec![];
            if p.op("||") {
            } else if p.op("|") {
                p.was(Role::Before);
                while !p.op("|") {
                    p.skip_nl();
                    let pat = p.pattern()?;
                    let ty = if p.op(":") { Some(p.type_no_union()?) } else { None };
                    params.push((pat, ty));
                    let comma = p.op(",");
                    if !comma && !p.is_op("|") {
                        return p.unexpected("`,` or `|`");
                    }
                    if comma && p.is_op("|") {
                        return Err(Diag::new(p.prev_span(), "a comma after the last block parameter does nothing in Hesson").help("name the whole item, as in `|item|`, and use `item[0]`"));
                    }
                }
                p.was(Role::After);
            }
            let body = if brace {
                let b = p.stmts(&["}"])?;
                p.expect("}")?;
                p.was(Role::Block);
                b
            } else {
                let b = p.body(&["end"])?;
                p.expect_end(lo, "do")?;
                b
            };
            if params.is_empty() {
                // `_1`, `_2`: numbered parameters
                let mut n = 0;
                body.iter().for_each(|e| e.walk(&mut |e| if let K::Ident(i) = &e.kind {
                    if let Some(d @ b'1'..=b'9') = i.strip_prefix('_').filter(|d| d.len() == 1).map(|d| d.as_bytes()[0]) {
                        n = n.max(d - b'0');
                    }
                }));
                params.extend((1..=n).map(|i| (Pat::Name(format!("_{i}"), lo), None)));
                if n == 0 && uses_it(&body) {
                    params.push((Pat::Name("it".into(), lo), None));
                }
            }
            Ok(Block { params, body, forward: None, span: lo.to(p.prev_span()) })
        });
        self.locals.pop();
        r
    }

    fn pattern(&mut self) -> R<Pat> {
        let sp = self.span();
        match self.next() {
            Tok::Ident(n) => {
                self.declare(&n);
                Ok(Pat::Name(n, sp))
            }
            Tok::Op("(") => {
                let mut v = vec![];
                while !self.op(")") {
                    v.push(self.pattern()?);
                    if !self.op(",") && !self.is_op(")") {
                        return self.unexpected("`,` or `)`");
                    }
                }
                Ok(Pat::Tuple(v))
            }
            _ => {
                self.pos -= 1;
                self.unexpected("a block parameter")
            }
        }
    }

    /// Statements with optional `rescue` / `else` / `ensure` clauses.
    fn body(&mut self, ends: &[&str]) -> R<Vec<Expr>> {
        let lo = self.span();
        let mut stop = vec!["rescue", "ensure"];
        stop.extend(ends);
        let body = self.stmts(&stop)?;
        if !self.is_kw("rescue") && !self.is_kw("ensure") {
            return Ok(body);
        }
        let mut b = Begin { body, rescues: vec![], else_: None, ensure: None, retry: false };
        let mut stop = vec!["rescue", "ensure", "else"];
        stop.extend(ends);
        let outer_retry = std::mem::take(&mut self.retry);
        while self.kw("rescue") {
            let mut r = Rescue { types: vec![], var: None, body: vec![] };
            let sp = self.span();
            if matches!(self.tok(), Tok::Ident(_)) && matches!(self.peek(1).tok, Tok::Op(":")) {
                // Crystal style: `rescue e : MyError`
                let Tok::Ident(n) = self.next() else { unreachable!() };
                self.next();
                self.declare(&n);
                r.var = Some((n, sp));
                loop {
                    r.types.push(self.type_no_union()?);
                    if !self.op("|") {
                        break;
                    }
                }
            } else if matches!(self.tok(), Tok::Ident(_)) && self.peek(1).tok == Tok::Newline {
                let Tok::Ident(n) = self.next() else { unreachable!() };
                self.declare(&n);
                r.var = Some((n, sp));
            } else {
                while matches!(self.tok(), Tok::Const(_)) {
                    r.types.push(self.type_expr()?);
                    if !self.op(",") {
                        break;
                    }
                }
                if self.op("=>") {
                    let sp = self.span();
                    let Tok::Ident(n) = self.next() else {
                        return Err(Diag::new(sp, "expected a variable name after `=>`"));
                    };
                    self.declare(&n);
                    r.var = Some((n, sp));
                }
            }
            self.kw("then");
            r.body = self.stmts(&stop)?;
            b.rescues.push(r);
        }
        if self.kw("else") {
            let mut s = vec!["ensure"];
            s.extend(ends);
            b.else_ = Some(self.stmts(&s)?);
        }
        if self.kw("ensure") {
            b.ensure = Some(self.stmts(ends)?);
        }
        b.retry = std::mem::replace(&mut self.retry, outer_retry);
        Ok(vec![self.mk(lo, K::Begin(Box::new(b)))])
    }

    fn ends_value(&self) -> bool {
        matches!(self.tok(), Tok::Newline | Tok::Eof | Tok::Op("}" | ")" | "]" | ":" | ",") | Tok::Kw("if" | "unless" | "while" | "until" | "end" | "rescue" | "and" | "or"))
    }

    fn opt_value(&mut self) -> R<Option<Box<Expr>>> {
        if self.ends_value() {
            return Ok(None);
        }
        let lo = self.span();
        let e = self.not_expr()?;
        if !self.is_op(",") {
            return Ok(Some(Box::new(e)));
        }
        let mut v = vec![e];
        while self.op(",") {
            self.skip_nl();
            v.push(self.expr()?);
        }
        Ok(Some(Box::new(self.mk(lo, K::Tuple(v)))))
    }

    fn str_expr(&mut self, pieces: Vec<Piece>) -> R<ExprKind> {
        if let [Piece::Lit(s)] = &pieces[..] {
            return Ok(K::Str(s.clone()));
        }
        let mut parts = vec![];
        for p in pieces {
            parts.push(match p {
                Piece::Lit(s) => StrPart::Lit(s),
                Piece::Code(lo, hi) => {
                    let locals: Vec<String> = self.locals.last().unwrap().iter().cloned().collect();
                    let mut v = parse_range(self.text, self.file, lo, hi, &locals)?;
                    let sp = Span::new(self.file, lo, hi);
                    StrPart::Code(if v.len() == 1 { v.pop().unwrap() } else { Expr::new(K::Block(v), sp) })
                }
            });
        }
        Ok(K::Interp(parts))
    }

    fn primary(&mut self) -> R<Expr> {
        let lo = self.span();
        let t = self.next();
        let kind = match t {
            Tok::Int(i) => K::Int(i),
            Tok::Float(f) => K::Float(f),
            Tok::Str(p) => {
                let mut k = self.str_expr(p)?;
                // Adjacent literals join: "a" "b"
                while let Tok::Str(p) = self.tok().clone() {
                    self.next();
                    let part = |k| match k {
                        K::Str(s) => vec![StrPart::Lit(s)],
                        K::Interp(v) => v,
                        _ => unreachable!(),
                    };
                    let mut a = part(k);
                    a.extend(part(self.str_expr(p)?));
                    k = K::Interp(a);
                }
                k
            }
            Tok::Regex(p, flags) => {
                let source = self.str_expr(p)?;
                let args = vec![self.mk(lo, source), self.mk(lo, K::Str(flags))];
                Self::op_call(self.mk(lo, K::Const("Regexp".into())), "literal", lo, args)
            }
            Tok::Sym(s) => K::Sym(s),
            Tok::Words(w, sym) => K::Array(
                w.into_iter().map(|s| Expr::new(if sym { K::Sym(s) } else { K::Str(s) }, lo)).collect(),
                None,
            ),
            Tok::IVar(n) => K::IVar(n),
            Tok::CVar(n) => K::CVar(n),
            Tok::MacroCode => K::MacroCode(lo),
            Tok::Const(n) => {
                if self.is_op("(") && !self.sp() && matches!(n.as_str(), "Integer" | "Float" | "String") {
                    // `Integer("12")` converts
                    let at = self.prev_span();
                    self.next();
                    let args = self.fresh(false, |p| p.args(")"))?;
                    K::Call(Box::new(Call { recv: None, name: n, name_span: at, args, block: None, safe: false }))
                } else if self.is_op("(") && !self.sp() {
                    self.pos -= 1;
                    K::Generic(self.type_atom()?)
                } else {
                    K::Const(n)
                }
            }
            Tok::Ident(n) => {
                if self.is_local(&n) && !(self.is_op("(") && !self.sp()) {
                    K::Ident(n)
                } else {
                    if n == "retry" {
                        self.retry = true;
                        return Ok(self.mk(lo, K::Retry));
                    }
                    let mut c = Call { recv: None, name: n.clone(), name_span: lo, args: vec![], block: None, safe: false };
                    let parens = self.is_op("(") && !self.sp();
                    // `protected def balance`
                    if self.is_kw("def") && matches!(c.name.as_str(), "public" | "protected" | "module_function" | "private_class_method") {
                        self.next();
                        c.args.push(Arg { name: None, splat: false, value: self.keyword("def", lo)? });
                    } else {
                        self.call_rest(&mut c, false)?;
                    }
                    if c.args.is_empty() && c.block.is_none() && !parens {
                        K::Ident(n)
                    } else {
                        self.call_kind(c)
                    }
                }
            }
            Tok::Op("(") => {
                let mut v = self.fresh(false, |p| p.stmts(&[")"]))?;
                self.expect(")")?;
                match v.len() {
                    0 => K::Nil,
                    1 => return Ok(v.pop().unwrap()),
                    _ => K::Block(v),
                }
            }
            Tok::Op("[") => {
                let v = self.fresh(false, |p| p.args("]"))?;
                if let Some(a) = v.iter().find(|a| a.name.is_some()) {
                    return Err(Diag::new(a.value.span, "only plain values are allowed in an array literal"));
                }
                let of = if matches!(self.tok(), Tok::Ident(n) if n == "of") {
                    self.next();
                    Some(self.type_expr()?)
                } else {
                    None
                };
                let item = |a: Arg| if a.splat { let sp = a.value.span; Expr::new(K::Splat(Box::new(a.value)), sp) } else { a.value };
                K::Array(v.into_iter().map(item).collect(), of)
            }
            Tok::Op("{") => self.fresh(false, |p| p.brace_literal())?,
            Tok::Op("->") => {
                self.was(Role::Lambda);
                let scope = self.locals.last().unwrap().clone();
                self.locals.push(scope);
                let r = self.lambda(lo);
                self.locals.pop();
                r?
            }
            Tok::Op("::") => {
                let Tok::Const(n) = self.next() else {
                    return Err(Diag::new(lo, "expected a name after `::`"));
                };
                K::Const(n)
            }
            Tok::Kw(k) => return self.keyword(k, lo),
            _ => {
                self.pos -= 1;
                return self.unexpected("an expression");
            }
        };
        Ok(self.mk(lo, kind))
    }

    fn lambda(&mut self, lo: Span) -> R<ExprKind> {
        let mut params = vec![];
        if self.op("(") {
            while !self.op(")") {
                let sp = self.span();
                let (n, colon) = match self.next() {
                    Tok::Ident(n) => (n, self.op(":")),
                    Tok::Label(n) => (n, true),
                    _ => return Err(Diag::new(sp, "expected a parameter name")),
                };
                self.declare(&n);
                let ty = if colon { Some(self.type_expr()?) } else { None };
                params.push((Pat::Name(n, sp), ty));
                if !self.op(",") && !self.is_op(")") {
                    return self.unexpected("`,` or `)`");
                }
            }
        }
        if !self.is_op("{") && !self.is_kw("do") {
            return self.unexpected("`{` or `do`");
        }
        let mut b = self.block()?;
        if !params.is_empty() {
            b.params = params;
        }
        b.span = lo.to(b.span);
        Ok(K::Lambda(b))
    }

    /// After `{` in value position: a hash or a tuple.
    fn brace_literal(&mut self) -> R<ExprKind> {
        let lo = self.prev_span();
        self.skip_nl();
        let mut pairs = vec![];
        let mut items = vec![];
        // `{**base, size: 2}`: everything before the last `**`, put together
        let mut before: Option<Expr> = None;
        let pack = |p: &Self, before: Option<Expr>, pairs: &mut Vec<(Expr, Expr)>| {
            let hash = |pairs| p.mk(lo, K::Hash(pairs, None));
            let pairs = std::mem::take(pairs);
            match before {
                None => hash(pairs),
                Some(b) if pairs.is_empty() => b,
                Some(b) => p.merge(b, hash(pairs)),
            }
        };
        while !self.op("}") {
            let sp = self.span();
            if self.prefix("**") {
                let v = self.unary()?;
                let first = before.is_none() && pairs.is_empty();
                before = Some(if first {
                    // A copy, so that changing it leaves the original alone
                    let dup = Call { recv: Some(v), name: "dup".into(), name_span: sp, args: vec![], block: None, safe: false };
                    Expr::new(K::Call(Box::new(dup)), sp)
                } else {
                    let b = pack(self, before, &mut pairs);
                    self.merge(b, v)
                });
            } else if let Tok::Label(n) = self.tok().clone() {
                self.next();
                self.skip_nl();
                let v = if self.is_op(",") || self.is_op("}") { Expr::new(K::Ident(n.clone()), sp) } else { self.expr()? };
                pairs.push((Expr::new(K::Sym(n), sp), v));
            } else {
                let k = self.expr()?;
                if self.op("=>") {
                    self.skip_nl();
                    pairs.push((k, self.expr()?));
                } else if matches!((&k.kind, self.tok()), (K::Str(_), Tok::Op(":"))) {
                    return Err(Diag::new(k.span, "use `=>` after a string key"));
                } else {
                    items.push(k);
                }
            }
            if !items.is_empty() && !(pairs.is_empty() && before.is_none()) {
                return Err(Diag::new(sp, "this mixes hash pairs and tuple items"));
            }
            self.skip_nl();
            if !self.op(",") && !self.is_op("}") {
                return self.unexpected("`,` or `}`");
            }
            self.skip_nl();
        }
        if !items.is_empty() {
            return Ok(K::Tuple(items));
        }
        let of = if matches!(self.tok(), Tok::Ident(n) if n == "of") {
            self.next();
            let k = self.type_expr()?;
            self.expect("=>")?;
            Some((k, self.type_expr()?))
        } else {
            None
        };
        if before.is_some() {
            return Ok(pack(self, before, &mut pairs).kind);
        }
        Ok(K::Hash(pairs, of))
    }

    fn merge(&self, a: Expr, b: Expr) -> Expr {
        let sp = b.span;
        let arg = Arg { name: None, splat: false, value: b };
        Expr::new(K::Call(Box::new(Call { recv: Some(a), name: "merge".into(), name_span: sp, args: vec![arg], block: None, safe: false })), sp)
    }

    fn keyword(&mut self, k: &'static str, lo: Span) -> R<Expr> {
        let kind = match k {
            "nil" => K::Nil,
            "true" => K::Bool(true),
            "false" => K::Bool(false),
            "self" => K::SelfRef,
            "if" | "unless" => {
                let c = self.fresh(false, |p| p.expr_stmt())?;
                self.kw("then");
                let a = self.stmts(&["elsif", "else", "end"])?;
                let b = if k == "if" { self.else_part(lo)? } else {
                    let b = if self.kw("else") { self.stmts(&["end"])? } else { vec![] };
                    self.expect_end(lo, "unless")?;
                    b
                };
                if k == "if" { K::If(Box::new(c), a, b) } else { K::If(Box::new(c), b, a) }
            }
            "while" | "until" => {
                let mut c = self.fresh(true, |p| p.expr_stmt())?;
                self.kw("do");
                if k == "until" {
                    c = Expr::new(K::Not(Box::new(c.clone())), c.span);
                }
                let body = self.fresh(false, |p| p.stmts(&["end"]))?;
                self.expect_end(lo, k)?;
                K::While { cond: Box::new(c), body, do_while: false }
            }
            "for" => {
                let sp = self.span();
                let mut params = vec![(self.pattern()?, None)];
                while self.op(",") {
                    params.push((self.pattern()?, None));
                }
                if !self.kw("in") {
                    return self.unexpected("`in`");
                }
                let it = self.fresh(true, |p| p.expr())?;
                self.kw("do");
                let body = self.fresh(false, |p| p.stmts(&["end"]))?;
                self.expect_end(lo, "for")?;
                let block = Some(Block { params, body, forward: None, span: sp.to(self.prev_span()) });
                K::Call(Box::new(Call { name_span: it.span, recv: Some(it), name: "each".into(), args: vec![], block, safe: false }))
            }
            "case" => self.case(lo)?,
            "begin" => {
                let mut b = self.fresh(false, |p| p.body(&["end"]))?;
                self.expect_end(lo, "begin")?;
                match b.pop() {
                    Some(Expr { kind: K::Begin(x), .. }) if b.is_empty() && (!x.rescues.is_empty() || x.ensure.is_some()) => K::Begin(x),
                    last => {
                        b.extend(last);
                        K::Begin(Box::new(Begin { body: b, rescues: vec![], else_: None, ensure: None, retry: false }))
                    }
                }
            }
            "return" => K::Return(self.opt_value()?),
            "break" => K::Break(self.opt_value()?),
            "next" => K::Next(self.opt_value()?),
            "yield" => {
                let args = if self.is_op("(") && !self.sp() {
                    self.next();
                    self.fresh(false, |p| p.args(")"))?.into_iter().map(|a| a.value).collect()
                } else if self.starts_command_arg(false) || self.is_op("{") {
                    let mut v = vec![self.expr()?];
                    while self.op(",") {
                        self.skip_nl();
                        v.push(self.expr()?);
                    }
                    v
                } else {
                    vec![]
                };
                K::Yield(args)
            }
            "super" => {
                if self.is_op("(") && !self.sp() {
                    self.next();
                    K::Super(Some(self.fresh(false, |p| p.args(")"))?))
                } else if self.starts_command_arg(false) {
                    let mut v = vec![self.arg()?];
                    while self.op(",") {
                        v.push(self.arg()?);
                    }
                    K::Super(Some(v))
                } else {
                    K::Super(None)
                }
            }
            "private" => {
                if self.is_kw("def") {
                    self.next();
                    K::Private(Some(Box::new(self.keyword("def", lo)?)))
                } else if let Tok::Sym(_) = self.tok() {
                    // `private :a, :b`
                    let mut args = vec![];
                    while let Tok::Sym(n) = self.tok().clone() {
                        self.next();
                        args.push(Arg { name: None, splat: false, value: self.mk(lo, K::Sym(n)) });
                        if !self.op(",") {
                            break;
                        }
                    }
                    K::Call(Box::new(Call { recv: None, name: "private".into(), name_span: lo, args, block: None, safe: false }))
                } else if let Tok::Ident(_) = self.tok() {
                    // `private attr_reader :a`
                    K::Private(Some(Box::new(self.expr_stmt()?)))
                } else {
                    K::Private(None)
                }
            }
            "include" => {
                let mut v = vec![];
                loop {
                    let t = self.type_no_union()?;
                    v.push(Expr::new(K::Include(t.clone()), t.span));
                    if !self.op(",") {
                        break;
                    }
                }
                if v.len() == 1 { v.pop().unwrap().kind } else { K::Block(v) }
            }
            "require" => match self.next() {
                Tok::Str(p) => match &p[..] {
                    [Piece::Lit(s)] => K::Require(s.clone()),
                    _ => return Err(Diag::new(lo, "`require` needs a plain string")),
                },
                _ => return Err(Diag::new(lo, "expected a string after `require`")),
            },
            "abstract" => match self.next() {
                Tok::Kw("class") => return self.class(lo, false, true, false),
                Tok::Kw("def") => return self.def(lo, true, false),
                _ => return Err(Diag::new(lo, "expected `class` or `def` after `abstract`")),
            },
            "extern" => match self.next() {
                Tok::Kw("class") => return self.class(lo, false, false, true),
                Tok::Kw("def") => return self.def(lo, false, true),
                _ => return Err(Diag::new(lo, "expected `def` or `class` after `extern`")),
            },
            // `class << self`: every method in it belongs to the class
            "class" if self.is_op("<<") => {
                self.next();
                if !self.kw("self") {
                    return self.unexpected("`self`");
                }
                self.locals.push(HashSet::new());
                let body = self.fresh(false, |p| p.stmts(&["end"]))?;
                self.locals.pop();
                self.expect_end(lo, "class")?;
                let mut private = false;
                let mut out = vec![];
                for e in body {
                    let (d, hide) = match e.kind {
                        K::Private(None) => {
                            private = true;
                            continue;
                        }
                        K::Private(Some(d)) => (*d, true),
                        kind => (Expr { kind, span: e.span }, private),
                    };
                    let K::Def(d) = d.kind else {
                        return Err(Diag::new(e.span, "only methods can be defined in `class << self`").help("for a value of the class itself, use a class variable: `def self.limit = @@limit`"));
                    };
                    out.push(Expr::new(K::Def(Rc::new(Def { on_self: true, vis: if hide { Vis::Private } else { Vis::Public }, ..(*d).clone() })), e.span));
                }
                K::Block(out)
            }
            "class" => return self.class(lo, false, false, false),
            "module" => return self.class(lo, true, false, false),
            "def" => return self.def(lo, false, false),
            "macro" => {
                let name = match self.next() {
                    Tok::Ident(n) => n,
                    _ => return Err(Diag::new(lo, "expected a macro name")),
                };
                let mut params = vec![];
                let parens = self.op("(");
                while !matches!(self.tok(), Tok::MacroBody | Tok::Newline) && !(parens && self.op(")")) {
                    let rest = self.prefix("**");
                    let splat = self.prefix("*");
                    let amp = self.prefix("&");
                    let (name, label) = match self.next() {
                        Tok::Ident(n) if amp => (format!("&{n}"), false),
                        Tok::Ident(n) => (n, false),
                        Tok::Label(n) => (n, true),
                        _ => return Err(Diag::new(self.prev_span(), "expected a macro parameter")),
                    };
                    let default = if self.op("=") || (label && !matches!(self.tok(), Tok::Op("," | ")"))) { Some(self.expr()?) } else { None };
                    params.push(MacroParam { name, splat, rest, default });
                    if !self.op(",") && !matches!(self.tok(), Tok::MacroBody | Tok::Newline | Tok::Op(")")) {
                        return self.unexpected("`,` or `)`");
                    }
                }
                self.skip_nl();
                let body = self.span();
                self.next();
                self.expect_end(lo, "macro")?;
                K::Macro(Rc::new(MacroDef { name, span: lo, params, body }))
            }
            _ => {
                self.pos -= 1;
                return self.unexpected("an expression");
            }
        };
        Ok(self.mk(lo, kind))
    }

    fn else_part(&mut self, open: Span) -> R<Vec<Expr>> {
        let lo = self.span();
        if self.kw("elsif") {
            let c = self.expr_stmt()?;
            self.kw("then");
            let a = self.stmts(&["elsif", "else", "end"])?;
            let b = self.else_part(open)?;
            return Ok(vec![self.mk(lo, K::If(Box::new(c), a, b))]);
        }
        let b = if self.kw("else") { self.stmts(&["end"])? } else { vec![] };
        self.expect_end(open, "if")?;
        Ok(b)
    }

    fn case(&mut self, lo: Span) -> R<ExprKind> {
        let subject = if matches!(self.tok(), Tok::Newline) { None } else { Some(Box::new(self.expr()?)) };
        self.skip_nl();
        let mut whens = vec![];
        while self.kw("when") {
            let mut conds = vec![];
            loop {
                self.skip_nl();
                // `when String?` / `when Array(Int)` are types
                conds.push(self.ternary()?);
                if !self.op(",") {
                    break;
                }
            }
            self.kw("then");
            let body = self.stmts(&["when", "else", "end"])?;
            whens.push(When { conds, body });
        }
        if whens.is_empty() {
            return self.unexpected("`when`");
        }
        let else_ = if self.kw("else") { Some(self.stmts(&["end"])?) } else { None };
        self.expect_end(lo, "case")?;
        Ok(K::Case(subject, whens, else_))
    }

    // ---- definitions ----

    fn class(&mut self, lo: Span, module: bool, abstract_: bool, ext: bool) -> R<Expr> {
        let sp = self.span();
        let Tok::Const(mut name) = self.next() else {
            return Err(Diag::new(sp, "expected a capitalised class name"));
        };
        while self.op("::") {
            match self.next() {
                Tok::Const(n) => name = format!("{name}::{n}"),
                _ => return Err(Diag::new(sp, "expected a name after `::`")),
            }
        }
        let mut params = vec![];
        if self.op("(") {
            while !self.op(")") {
                match self.next() {
                    Tok::Const(n) => params.push(n),
                    _ => return Err(Diag::new(self.prev_span(), "expected a type parameter such as `T`")),
                }
                self.op(",");
            }
        }
        // `class Point < Struct.new(:x, :y)` gets a parent class with the fields
        let mut base = None;
        let superclass = if self.is_op("<") && self.is_struct_new(1) {
            self.next();
            let at = self.span();
            let (mut fields, block) = self.struct_new(at)?;
            fields.extend(block);
            let n = format!("{name}Struct");
            base = Some(self.mk(at, class_of(n.clone(), at, None, fields)));
            Some(TypeExpr { kind: TypeExprKind::Named(n, vec![]), span: at })
        } else if self.op("<") { Some(self.type_expr()?) } else { None };
        let mut extern_ = None;
        if ext {
            self.expect("=")?;
            extern_ = Some(self.template()?);
        }
        self.locals.push(HashSet::new());
        let body = self.fresh(false, |p| p.stmts(&["end"]))?;
        self.locals.pop();
        self.expect_end(lo, if module { "module" } else { "class" })?;
        let class = self.mk(lo, K::Class(Rc::new(ClassDecl { name, span: sp, params, superclass, body, module, abstract_, extern_ })));
        Ok(match base {
            Some(b) => self.mk(lo, K::Block(vec![b, class])),
            None => class,
        })
    }

    fn template(&mut self) -> R<String> {
        self.skip_nl();
        match self.next() {
            Tok::Str(p) => match &p[..] {
                [Piece::Lit(s)] => Ok(s.clone()),
                _ => Err(Diag::new(self.prev_span(), "a Rust template cannot use `#{}`").help("refer to parameters as `{name}`")),
            },
            _ => Err(Diag::new(self.prev_span(), "expected a string with Rust code")),
        }
    }

    fn def(&mut self, lo: Span, abstract_: bool, ext: bool) -> R<Expr> {
        let mut sp = self.span();
        let mut on_self = false;
        if self.is_kw("self") && self.peek(1).tok == Tok::Op(".") {
            self.next();
            self.next();
            on_self = true;
            sp = self.span();
        }
        let mut name = match self.next() {
            Tok::Ident(n) | Tok::Const(n) => n,
            Tok::Kw(k) => k.to_string(),
            // `def name: String` is a mistake worth a clear message
            Tok::Label(n) => return Err(Diag::new(sp, format!("write the return type after a space: `def {n} : Type`"))),
            Tok::Op("[") => {
                self.expect("]")?;
                if self.op("?") { "[]?".into() } else { "[]".into() }
            }
            Tok::Op(o @ ("+" | "-" | "*" | "/" | "%" | "**" | "==" | "=~" | "<=>" | "===" | "<" | ">" | "<=" | ">=" | "<<" | ">>" | "&" | "|" | "^" | "~")) => o.to_string(),
            _ => return Err(Diag::new(sp, "expected a method name")),
        };
        // Setter: `def name=(v)`, `def []=(i, v)`
        if self.is_op("=") && !self.sp() && self.peek(1).tok == Tok::Op("(") && !self.peek(1).sp {
            self.next();
            name.push('=');
        }
        // The parts of `[]=`, and the parenthesis after any name
        let first = self.toks.partition_point(|t| t.span.lo < sp.lo) + 1;
        let paren = self.is_op("(") as usize;
        self.roles.of[first - 1] = Role::Name;
        self.roles.of[first..self.pos + paren].fill(Role::Suffix);
        let sp = sp.to(self.prev_span());
        self.locals.push(HashSet::new());
        let r = self.def_rest(lo, sp, name, on_self, abstract_, ext);
        self.locals.pop();
        r
    }

    fn def_rest(&mut self, lo: Span, sp: Span, mut name: String, on_self: bool, abstract_: bool, ext: bool) -> R<Expr> {
        let mut params: Vec<Param> = vec![];
        let mut block = None;
        let parens = self.op("(");
        loop {
            if parens {
                self.skip_nl();
                if self.op(")") {
                    break;
                }
            } else if matches!(self.tok(), Tok::Newline | Tok::Eof | Tok::Op(":" | "=")) {
                break;
            }
            let psp = self.span();
            if self.prefix("&") {
                let mut colon = false;
                let n = match self.tok().clone() {
                    Tok::Ident(n) => { self.next(); n }
                    Tok::Label(n) => { self.next(); colon = true; n }
                    _ => String::new(),
                };
                self.declare(&n);
                let ty = if colon || self.op(":") { Some(self.type_expr()?) } else { None };
                block = Some(BlockParam { name: n, ty, captured: false });
            } else {
                let rest = self.prefix("**");
                let splat = self.prefix("*");
                // `def start(*)` takes anything and ignores it
                let unnamed = (rest || splat) && (self.is_op(",") || self.is_op(")"));
                let (n, ivar, colon) = match if unnamed { Tok::Ident(if rest { "__options" } else { "__others" }.into()) } else { self.next() } {
                    Tok::Ident(n) => (n, false, false),
                    Tok::Label(n) => (n, false, true),
                    Tok::IVar(n) => (n, true, false),
                    _ => {
                        self.pos -= 1;
                        return self.unexpected("a parameter name");
                    }
                };
                self.declare(&n);
                // Ruby keyword parameters: `to:` and `limit: 5`. `x: Int` is a type, though.
                let bare = colon && (self.is_op(",") || self.is_op(")") || self.is_op("=") || *self.tok() == Tok::Newline);
                let is_type = matches!(self.tok(), Tok::Const(_) | Tok::Op("(" | "{" | "->")) || self.is_kw("self");
                let ty = if (colon && !bare && is_type) || self.op(":") { Some(self.type_expr()?) } else { None };
                let default = if self.op("=") || (colon && !bare && !is_type) { Some(self.ternary()?) } else { None };
                if rest && default.is_some() {
                    return Err(Diag::new(psp, format!("`**{n}` cannot have a default; it is empty when nothing is given")));
                }
                if params.iter().any(|p| p.rest) {
                    return Err(Diag::new(psp, "`**` must be the last parameter before the block"));
                }
                params.push(Param { name: n, span: psp, ty, default, splat, rest, ivar });
            }
            if parens {
                self.skip_nl();
            }
            if !self.op(",") && !(parens && self.is_op(")")) && !matches!(self.tok(), Tok::Newline | Tok::Op(":" | "=")) {
                return self.unexpected("`,` or `)`");
            }
        }
        if name == "-" && params.is_empty() {
            name = "-@".into();
        }
        let ret = if self.op(":") { Some(self.type_expr()?) } else { None };
        let mut extern_ = None;
        let mut body = vec![];
        if ext {
            self.expect("=")?;
            extern_ = Some(self.template()?);
        } else if abstract_ {
        } else if self.op("=") {
            self.skip_nl();
            body.push(self.stmt()?);
        } else {
            body = self.fresh(false, |p| p.body(&["end"]))?;
            self.expect_end(lo, "def")?;
        }
        let mut yields = false;
        for e in &body {
            e.walk(&mut |e| yields |= matches!(e.kind, K::Yield(_)));
        }
        if let Some(b) = &mut block {
            b.captured = !b.name.is_empty() && body.iter().any(|e| block_escapes(e, &b.name));
        }
        yields |= block.is_some();
        let d = Def { name, span: sp, on_self, params, block, ret, body, extern_, abstract_, vis: Vis::Public, yields };
        Ok(self.mk(lo, K::Def(Rc::new(d))))
    }

    // ---- types ----

    fn type_expr(&mut self) -> R<TypeExpr> {
        let lo = self.span();
        if self.op("->") {
            let r = self.type_expr()?;
            return Ok(TypeExpr { kind: TypeExprKind::Proc(vec![], Box::new(r)), span: lo.to(self.prev_span()) });
        }
        let first = self.type_no_union()?;
        let mut params = vec![first];
        // `A, B -> C` only when an arrow really follows
        let save = self.pos;
        while self.is_op(",") {
            self.next();
            match self.type_no_union() {
                Ok(t) => params.push(t),
                Err(_) => break,
            }
        }
        if self.is_op("->") {
            return self.proc_type(lo, params);
        }
        self.pos = save;
        self.type_rest(params.swap_remove(0))
    }

    /// `Int | String` where a comma means something else.
    fn type_union(&mut self) -> R<TypeExpr> {
        let first = self.type_no_union()?;
        self.type_rest(first)
    }

    fn type_rest(&mut self, first: TypeExpr) -> R<TypeExpr> {
        if !self.is_op("|") {
            return Ok(first);
        }
        let lo = first.span;
        let mut all = vec![first];
        while self.op("|") {
            all.push(self.type_no_union()?);
        }
        Ok(TypeExpr { kind: TypeExprKind::Union(all), span: lo.to(self.prev_span()) })
    }

    /// `-> U` after the types of the parameters.
    fn proc_type(&mut self, lo: Span, mut params: Vec<TypeExpr>) -> R<TypeExpr> {
        self.expect("->")?;
        if params.len() == 1 {
            if let TypeExprKind::Tuple(v) = &params[0].kind {
                if self.text.as_bytes().get(params[0].span.lo as usize) == Some(&b'(') {
                    params = v.clone();
                }
            }
        }
        // `Int ->` returns nothing of interest
        let nil = matches!(self.tok(), Tok::Op(")" | "," | "=") | Tok::Newline | Tok::Eof);
        let r = if nil { TypeExpr { kind: TypeExprKind::Named("Nil".into(), vec![]), span: self.prev_span() } } else { self.type_expr()? };
        Ok(TypeExpr { kind: TypeExprKind::Proc(params, Box::new(r)), span: lo.to(self.prev_span()) })
    }

    fn type_no_union(&mut self) -> R<TypeExpr> {
        let mut t = self.type_atom()?;
        while self.op("?") {
            self.was(Role::Suffix);
            if !matches!(t.kind, TypeExprKind::Option(_)) {
                let span = t.span.to(self.prev_span());
                t = TypeExpr { kind: TypeExprKind::Option(Box::new(t)), span };
            }
        }
        Ok(t)
    }

    fn type_atom(&mut self) -> R<TypeExpr> {
        let lo = self.span();
        let kind = match self.next() {
            Tok::Const(mut n) => {
                while self.is_op("::") {
                    self.next();
                    match self.next() {
                        Tok::Const(m) => n = format!("{n}::{m}"),
                        _ => return Err(Diag::new(lo, "expected a name after `::`")),
                    }
                }
                let mut args = vec![];
                if self.is_op("(") && !self.sp() {
                    self.next();
                    while !self.op(")") {
                        self.skip_nl();
                        let lo = self.span();
                        let t = self.type_union()?;
                        // `Array(String -> Nil)`
                        args.push(if self.is_op("->") { self.proc_type(lo, vec![t])? } else { t });
                        self.skip_nl();
                        if !self.op(",") && !self.is_op(")") {
                            return self.unexpected("`,` or `)`");
                        }
                    }
                }
                TypeExprKind::Named(n, args)
            }
            Tok::Kw("self") => TypeExprKind::SelfType,
            Tok::Op(o @ ("{" | "(")) => {
                let close = if o == "{" { "}" } else { ")" };
                let mut v = vec![];
                while !self.op(close) {
                    v.push(if o == "(" && v.is_empty() { self.type_expr()? } else { self.type_union()? });
                    if !self.op(",") && !self.is_op(close) {
                        return self.unexpected(&format!("`,` or `{close}`"));
                    }
                }
                // `(Int -> Int)` is grouping
                if o == "(" && v.len() == 1 && !self.is_op("->") {
                    return Ok(v.pop().unwrap());
                }
                TypeExprKind::Tuple(v)
            }
            _ => {
                self.pos -= 1;
                return self.unexpected("a type");
            }
        };
        Ok(TypeExpr { kind, span: lo.to(self.prev_span()) })
    }
}

/// Is the block parameter `name` used other than as `name.call(...)` or `&name`?
fn block_escapes(e: &Expr, name: &str) -> bool {
    let is = |e: &Expr| matches!(&e.kind, K::Ident(n) if n == name);
    match &e.kind {
        K::Ident(n) => n == name,
        K::Call(c) => {
            let recv = c.recv.as_ref().is_some_and(|r| !(is(r) && c.name == "call") && block_escapes(r, name));
            let blk = c.block.as_ref().is_some_and(|b| {
                b.forward.as_ref().is_some_and(|f| !is(f) && block_escapes(f, name)) || b.body.iter().any(|e| block_escapes(e, name))
            });
            recv || blk || c.args.iter().any(|a| block_escapes(&a.value, name))
        }
        // A lambda outlives the call, so the block must too
        K::Lambda(b) => {
            let mut used = false;
            b.body.iter().for_each(|e| e.walk(&mut |e| used |= is(e)));
            used
        }
        _ => {
            let mut r = false;
            e.children(&mut |c| r |= block_escapes(c, name));
            r
        }
    }
}

/// Does a block body use the implicit `it` parameter (not counting inner blocks that bind it)?
fn uses_it(body: &[Expr]) -> bool {
    fn go(e: &Expr) -> bool {
        let binds = |b: &Block| b.params.iter().any(|(p, _)| matches!(p, Pat::Name(n, _) if n == "it"));
        match &e.kind {
            K::Ident(n) => n == "it",
            K::Lambda(b) if binds(b) => false,
            K::Call(c) => {
                c.recv.as_ref().is_some_and(go) || c.args.iter().any(|a| go(&a.value))
                    || c.block.as_ref().is_some_and(|b| {
                        b.forward.as_ref().is_some_and(|f| go(f)) || (!binds(b) && b.body.iter().any(go))
                    })
            }
            _ => {
                let mut r = false;
                e.children(&mut |c| r |= go(c));
                r
            }
        }
    }
    body.iter().any(go)
}

fn class_of(name: String, span: Span, superclass: Option<TypeExpr>, body: Vec<Expr>) -> ExprKind {
    K::Class(Rc::new(ClassDecl { name, span, params: vec![], superclass, body, module: false, abstract_: false, extern_: None }))
}
