use crate::source::Span;
use std::rc::Rc;

#[derive(Clone, Debug)]
pub struct Expr {
    pub kind: ExprKind,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub enum StrPart {
    Lit(String),
    Code(Expr),
}

#[derive(Clone, Debug)]
pub enum TypeExprKind {
    /// `Int`, `Array(String)`
    Named(String, Vec<TypeExpr>),
    Option(Box<TypeExpr>),
    /// `Int | String`
    Union(Vec<TypeExpr>),
    Tuple(Vec<TypeExpr>),
    Proc(Vec<TypeExpr>, Box<TypeExpr>),
    SelfType,
}

#[derive(Clone, Debug)]
pub struct TypeExpr {
    pub kind: TypeExprKind,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct Arg {
    pub name: Option<String>,
    pub splat: bool,
    pub value: Expr,
}

#[derive(Clone, Debug)]
pub enum Pat {
    Name(String, Span),
    Tuple(Vec<Pat>),
}

#[derive(Clone, Debug)]
pub struct Block {
    pub params: Vec<(Pat, Option<TypeExpr>)>,
    pub body: Vec<Expr>,
    /// `&handler`: forward this block or proc instead of running `body`.
    pub forward: Option<Box<Expr>>,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct Call {
    pub recv: Option<Expr>,
    pub name: String,
    pub name_span: Span,
    pub args: Vec<Arg>,
    pub block: Option<Block>,
    /// `a&.b`
    pub safe: bool,
}

#[derive(Clone, Debug)]
pub struct Rescue {
    pub types: Vec<TypeExpr>,
    pub var: Option<(String, Span)>,
    pub body: Vec<Expr>,
}

#[derive(Clone, Debug)]
pub struct Begin {
    pub body: Vec<Expr>,
    pub rescues: Vec<Rescue>,
    pub else_: Option<Vec<Expr>>,
    pub ensure: Option<Vec<Expr>>,
    /// A `rescue` starts it over with `retry`
    pub retry: bool,
}

#[derive(Clone, Debug)]
pub struct When {
    pub conds: Vec<Expr>,
    pub body: Vec<Expr>,
}

#[derive(Clone, Debug)]
pub struct Param {
    pub name: String,
    pub span: Span,
    pub ty: Option<TypeExpr>,
    pub default: Option<Expr>,
    pub splat: bool,
    /// `**options`: the named arguments that no other parameter takes
    pub rest: bool,
    /// `def initialize(@name)`
    pub ivar: bool,
}

#[derive(Clone, Debug)]
pub struct BlockParam {
    pub name: String,
    pub ty: Option<TypeExpr>,
    /// The body uses the block as a value, so callers must build a proc.
    pub captured: bool,
}

/// Who may call a method.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Vis {
    Public,
    /// Only on objects of the same class hierarchy, from inside its methods
    Protected,
    /// Only on `self`
    Private,
}

#[derive(Clone, Debug)]
pub struct Def {
    pub name: String,
    pub span: Span,
    pub on_self: bool,
    pub params: Vec<Param>,
    pub block: Option<BlockParam>,
    pub ret: Option<TypeExpr>,
    pub body: Vec<Expr>,
    /// `extern def`: the Rust template.
    pub extern_: Option<String>,
    pub abstract_: bool,
    pub vis: Vis,
    pub yields: bool,
}

#[derive(Clone, Debug)]
pub struct ClassDecl {
    pub name: String,
    pub span: Span,
    pub params: Vec<String>,
    pub superclass: Option<TypeExpr>,
    pub body: Vec<Expr>,
    pub module: bool,
    pub abstract_: bool,
    /// `extern class X = "rust::Type"`
    pub extern_: Option<String>,
}

#[derive(Clone, Debug)]
pub struct MacroDef {
    pub name: String,
    pub span: Span,
    pub params: Vec<MacroParam>,
    pub body: Span,
}

#[derive(Clone, Debug)]
pub struct MacroParam {
    pub name: String,
    pub splat: bool,
    pub rest: bool,
    pub default: Option<Expr>,
}

#[derive(Clone, Debug)]
pub enum ExprKind {
    Nil,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    Interp(Vec<StrPart>),
    Sym(String),
    Array(Vec<Expr>, Option<TypeExpr>),
    Hash(Vec<(Expr, Expr)>, Option<(TypeExpr, TypeExpr)>),
    /// `*list` inside an array literal
    Splat(Box<Expr>),
    Tuple(Vec<Expr>),
    Range(Option<Box<Expr>>, Option<Box<Expr>>, bool),
    /// A local variable or a call without arguments.
    Ident(String),
    IVar(String),
    CVar(String),
    /// A class, module or constant; nested names are joined with `::`.
    Const(String),
    /// `Array(Int)` in expression position
    Generic(TypeExpr),
    SelfRef,
    Assign(Box<Expr>, Box<Expr>),
    OpAssign(Box<Expr>, String, Box<Expr>),
    MultiAssign(Vec<Expr>, Vec<Expr>),
    /// `x : Int = 1`, `@x : Int`
    Declare(Box<Expr>, TypeExpr, Option<Box<Expr>>),
    Call(Box<Call>),
    Super(Option<Vec<Arg>>),
    And(Box<Expr>, Box<Expr>),
    Or(Box<Expr>, Box<Expr>),
    Not(Box<Expr>),
    IsA(Box<Expr>, TypeExpr),
    As(Box<Expr>, TypeExpr),
    If(Box<Expr>, Vec<Expr>, Vec<Expr>),
    /// `do_while` is `begin ... end while cond`
    While { cond: Box<Expr>, body: Vec<Expr>, do_while: bool },
    Case(Option<Box<Expr>>, Vec<When>, Option<Vec<Expr>>),
    Begin(Box<Begin>),
    Block(Vec<Expr>),
    Return(Option<Box<Expr>>),
    Retry,
    Break(Option<Box<Expr>>),
    Next(Option<Box<Expr>>),
    Yield(Vec<Expr>),
    Lambda(Block),
    Def(Rc<Def>),
    Class(Rc<ClassDecl>),
    Macro(Rc<MacroDef>),
    /// `{% ... %}` or `{{ ... }}` outside a macro definition
    MacroCode(Span),
    Include(TypeExpr),
    Private(Option<Box<Expr>>),
    Require(String),
}

impl Expr {
    pub fn new(kind: ExprKind, span: Span) -> Self {
        Expr { kind, span }
    }

    /// Visit every direct child expression.
    pub fn children<'a>(&'a self, f: &mut dyn FnMut(&'a Expr)) {
        use ExprKind::*;
        fn all<'a>(v: &'a [Expr], f: &mut dyn FnMut(&'a Expr)) {
            v.iter().for_each(f);
        }
        fn blk<'a>(b: &'a super::ast::Block, f: &mut dyn FnMut(&'a Expr)) {
            if let Some(e) = &b.forward {
                f(e);
            }
            all(&b.body, f);
        }
        match &self.kind {
            Interp(p) => p.iter().for_each(|p| if let StrPart::Code(e) = p { f(e) }),
            Array(v, _) | Tuple(v) | Block(v) | Yield(v) => all(v, f),
            Hash(v, _) => v.iter().for_each(|(k, v)| { f(k); f(v) }),
            Range(a, b, _) => [a, b].into_iter().flatten().for_each(|e| f(e)),
            Assign(a, b) | OpAssign(a, _, b) | And(a, b) | Or(a, b) => { f(a); f(b) }
            MultiAssign(a, b) => { all(a, f); all(b, f) }
            Declare(a, _, b) => { f(a); if let Some(b) = b { f(b) } }
            Call(c) => {
                if let Some(r) = &c.recv { f(r) }
                c.args.iter().for_each(|a| f(&a.value));
                if let Some(b) = &c.block { blk(b, f) }
            }
            Super(Some(a)) => a.iter().for_each(|a| f(&a.value)),
            Not(a) | Splat(a) | IsA(a, _) | As(a, _) => f(a),
            If(c, a, b) => { f(c); all(a, f); all(b, f) }
            While { cond, body, .. } => { f(cond); all(body, f) }
            Case(s, w, e) => {
                if let Some(s) = s { f(s) }
                for w in w { all(&w.conds, f); all(&w.body, f) }
                if let Some(e) = e { all(e, f) }
            }
            Begin(b) => {
                all(&b.body, f);
                b.rescues.iter().for_each(|r| all(&r.body, f));
                if let Some(e) = &b.else_ { all(e, f) }
                if let Some(e) = &b.ensure { all(e, f) }
            }
            Return(e) | Break(e) | Next(e) | Private(e) => if let Some(e) = e { f(e) },
            Lambda(b) => blk(b, f),
            _ => {}
        }
    }

    /// Visit this expression and everything below it.
    pub fn walk<'a>(&'a self, f: &mut dyn FnMut(&'a Expr)) {
        f(self);
        self.children(&mut |c| c.walk(f));
    }
}

/// Names of local variables assigned anywhere in `body`, one entry per assignment.
/// Also lists `@name` for instance variables and `.name` for setters.
pub fn assigned_names(body: &[Expr], out: &mut Vec<String>) {
    let mut target = |e: &Expr| match &e.kind {
        ExprKind::Ident(n) => out.push(n.clone()),
        ExprKind::IVar(n) => out.push(format!("@{n}")),
        ExprKind::Call(c) => out.push(format!(".{}", c.name)),
        _ => {}
    };
    for e in body {
        e.walk(&mut |e| match &e.kind {
            ExprKind::Assign(t, _) | ExprKind::OpAssign(t, _, _) | ExprKind::Declare(t, _, _) => target(t),
            ExprKind::MultiAssign(ts, _) => ts.iter().for_each(&mut target),
            _ => {}
        });
    }
}
