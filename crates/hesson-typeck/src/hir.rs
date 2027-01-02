//! Types and the typed intermediate representation.
use hesson_syntax::ast::{Def, Expr, MacroDef, TypeExpr};
use hesson_syntax::{SourceMap, Span};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

pub type ClassId = usize;
pub type LocalId = usize;
pub type InstId = usize;

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Ty {
    /// Not known yet
    Var(u32),
    /// A class. If it has subclasses this means "this class or any below it".
    Con(ClassId, Vec<Ty>),
    /// Exactly this class; only used for `self`.
    Exact(ClassId, Vec<Ty>),
    Opt(Box<Ty>),
    /// One of several types. Sorted, at least two, and never nil or another union: see `Ty::union`.
    Union(Vec<Ty>),
    Tuple(Vec<Ty>),
    Proc(Vec<Ty>, Box<Ty>),
    Nil,
    /// The result of a stored block when several blocks give different types. It cannot be used.
    Void,
    /// The type of `raise` and `return`
    Never,
    /// A class used as a value
    Meta(Box<Ty>),
}

/// Classes the compiler knows by name, in the order the prelude must see them.
pub const BUILTINS: &[&str] = &["Object", "Int", "Float", "Bool", "String", "Symbol", "Array", "Hash", "Range", "Exception"];
pub const OBJECT: ClassId = 0;
pub const INT: ClassId = 1;
pub const FLOAT: ClassId = 2;
pub const BOOL: ClassId = 3;
pub const STR: ClassId = 4;
pub const SYM: ClassId = 5;
pub const ARRAY: ClassId = 6;
pub const HASH: ClassId = 7;
pub const RANGE: ClassId = 8;
pub const EXCEPTION: ClassId = 9;

impl Ty {
    pub fn int() -> Ty { Ty::Con(INT, vec![]) }
    pub fn float() -> Ty { Ty::Con(FLOAT, vec![]) }
    pub fn bool() -> Ty { Ty::Con(BOOL, vec![]) }
    pub fn str() -> Ty { Ty::Con(STR, vec![]) }
    pub fn sym() -> Ty { Ty::Con(SYM, vec![]) }
    pub fn array(t: Ty) -> Ty { Ty::Con(ARRAY, vec![t]) }
    pub fn opt(t: Ty) -> Ty {
        match t {
            Ty::Opt(_) => t,
            Ty::Nil => Ty::Nil,
            t => Ty::Opt(Box::new(t)),
        }
    }
    /// The type of a value that has one of these types.
    pub fn union(ts: impl IntoIterator<Item = Ty>) -> Ty {
        let (mut out, mut nil, mut todo) = (vec![], false, ts.into_iter().collect::<Vec<_>>());
        while let Some(t) = todo.pop() {
            match t {
                Ty::Nil => nil = true,
                Ty::Never => {}
                Ty::Opt(t) => {
                    nil = true;
                    todo.push(*t);
                }
                Ty::Union(v) => todo.extend(v),
                t => out.push(t),
            }
        }
        out.sort();
        out.dedup();
        let t = match out.len() {
            0 => return if nil { Ty::Nil } else { Ty::Never },
            1 => out.pop().unwrap(),
            _ => Ty::Union(out),
        };
        if nil { Ty::opt(t) } else { t }
    }
    /// The types a union consists of; any other type is on its own.
    pub fn members(&self) -> Vec<Ty> {
        if let Ty::Union(v) = self { v.clone() } else { vec![self.clone()] }
    }
    pub fn is(&self, c: ClassId) -> bool {
        matches!(self, Ty::Con(x, _) if *x == c)
    }
}

pub struct Class {
    pub name: String,
    pub span: Span,
    pub params: Vec<String>,
    pub superclass: Option<TypeExpr>,
    pub parent: Option<ClassId>,
    pub includes: Vec<(ClassId, TypeExpr)>,
    /// `extend self`: every method is also a class method
    pub extend_self: bool,
    pub module: bool,
    pub abstract_: bool,
    pub extern_: Option<String>,
    pub defs: Vec<Rc<Def>>,
    pub sdefs: Vec<Rc<Def>>,
    pub macros: HashMap<String, Rc<MacroDef>>,
    pub ivar_decls: Vec<(String, TypeExpr)>,
    /// `@x = value` in the class body, run before `initialize`
    pub ivar_inits: Vec<(String, Expr)>,
    /// Direct subclasses, and includers for a module
    pub children: Vec<ClassId>,
    /// Instance variables used in this class's own code
    pub mentions: Vec<String>,
    pub assigns: HashSet<String>,
}

#[derive(Clone, Debug)]
pub struct HExpr {
    pub kind: HKind,
    pub ty: Ty,
    pub span: Span,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LoopKind {
    Loop,
    Times,
    Upto,
    Downto,
    /// from, to, by
    Step,
    Range,
    RangeStep,
    Array,
    ArrayIndex,
    Hash,
}

#[derive(Clone, Debug)]
pub struct HBlock {
    pub params: Vec<LocalId>,
    /// The parameter that is `self` in the body, for `instance_eval`
    pub me: Option<LocalId>,
    pub ptys: Vec<Ty>,
    pub body: Box<HExpr>,
    pub ret: Ty,
    /// When the block breaks out of the call: the local bound to the normal
    /// result, the value of the call when it finishes, and when it is broken off
    pub brk: Option<(LocalId, Box<HExpr>, Box<HExpr>)>,
    pub scope: usize,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub enum HKind {
    Nil,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    Sym(String),
    /// All parts are strings
    Concat(Vec<HExpr>),
    Array(Vec<HExpr>),
    Hash(Vec<(HExpr, HExpr)>),
    Tuple(Vec<HExpr>),
    Range(Box<HExpr>, Box<HExpr>, bool),
    TupleGet(Box<HExpr>, usize),
    Local(LocalId),
    SetLocal(LocalId, Box<HExpr>),
    SelfRef,
    IVar(String),
    SetIVar(String, Box<HExpr>),
    Global(usize),
    SetGlobal(usize, Box<HExpr>),
    /// `self` (absent for functions), arguments, block
    Call(InstId, Option<Box<HExpr>>, Vec<Option<HExpr>>, Option<HBlock>),
    /// Rust template with named arguments
    /// `item` is T when the template gives a `T?`
    Extern { tpl: String, args: Vec<(String, HExpr)>, block: Option<HBlock>, user: bool, item: Option<Ty> },
    New(Option<InstId>, Vec<Option<HExpr>>, Option<HBlock>),
    /// Dispatch on the concrete class
    Match(Box<HExpr>, Vec<(ClassId, LocalId, HExpr)>),
    /// Dispatch on the member of a union
    Switch(Box<HExpr>, Vec<(Ty, LocalId, HExpr)>),
    /// Neither nil nor false, for a union that includes Bool
    Truthy(Box<HExpr>),
    If(Box<HExpr>, Box<HExpr>, Box<HExpr>),
    While { cond: Box<HExpr>, body: Box<HExpr>, do_while: bool, brk: bool },
    Each { kind: LoopKind, args: Vec<HExpr>, block: HBlock },
    Block(Vec<HExpr>),
    And(Box<HExpr>, Box<HExpr>),
    Or(Box<HExpr>, Box<HExpr>),
    Not(Box<HExpr>),
    IsSome(Box<HExpr>),
    /// Is one of these concrete classes
    IsA(Box<HExpr>, Vec<ClassId>),
    /// Two references to the same object
    Same(Box<HExpr>, Box<HExpr>),
    Some(Box<HExpr>),
    Upcast(Box<HExpr>),
    /// Unwrap and/or downcast; the flag is set when the checker proved it safe
    Narrow(Box<HExpr>, bool),
    IntToFloat(Box<HExpr>),
    Yield(Vec<HExpr>),
    Lambda { block: HBlock, captures: Vec<LocalId>, uses_self: bool },
    CallProc(Box<HExpr>, Vec<HExpr>),
    Return(Box<HExpr>),
    Break(Box<HExpr>),
    Next(Box<HExpr>),
    Raise(Box<HExpr>),
    Try { body: Box<HExpr>, else_: Option<Box<HExpr>>, exc: LocalId, handler: Option<Box<HExpr>>, ensure: Option<Box<HExpr>>, retry: bool },
    /// Start the surrounding `Try` over
    Retry,
}

#[derive(Clone, Debug)]
pub struct Local {
    pub name: String,
    pub ty: Ty,
    /// Assigned more than once
    pub mutated: bool,
    /// Declared at the top of its scope rather than at its first assignment
    pub hoisted: bool,
    /// Starts out as nil
    pub init_nil: bool,
    /// Hoisted and first assigned inside a closure: needs a runtime "unset" state
    pub slot: bool,
    /// Shared with an escaping proc
    pub boxed: bool,
    pub reads: usize,
    /// Read inside a loop or closure that does not contain its declaration
    pub read_nested: bool,
    pub param: bool,
    pub scope: usize,
}

#[derive(Clone, Debug)]
pub struct Body {
    pub locals: Vec<Local>,
    pub expr: HExpr,
}

pub struct Inst {
    pub name: String,
    pub def: Option<Rc<Def>>,
    pub self_ty: Option<Ty>,
    pub on_self: bool,
    /// Class whose code this is, for constant lookup
    pub owner: Option<ClassId>,
    /// None: use the default value
    pub args: Vec<Option<Ty>>,
    pub params: Vec<LocalId>,
    pub block: Option<(Option<Vec<Ty>>, Ty)>,
    pub ret: Ty,
    pub body: Option<Body>,
}

pub struct Global {
    pub name: String,
    pub ty: Ty,
    pub mutable: bool,
    pub body: Option<Body>,
}

pub struct Program {
    pub sm: SourceMap,
    pub classes: Vec<Class>,
    pub insts: Vec<Inst>,
    pub globals: Vec<Global>,
    /// The program's top-level code
    pub main: InstId,
    /// Objects created: class, arguments, instance variables
    #[allow(clippy::type_complexity)]
    pub objects: Vec<(ClassId, Vec<Ty>, Vec<(String, Ty)>)>,
    /// Classes with their own `hash`: their `hash` and `==` decide about hash keys
    pub keys: Vec<(ClassId, Vec<Ty>, InstId, InstId)>,
    /// Turns a runtime error into an exception object
    pub wrap_error: Option<InstId>,
    /// Gives an exception that is rescued its backtrace
    pub keep_trace: Option<InstId>,
    /// Formats an uncaught exception
    pub report: Option<InstId>,
    /// Methods outside any class
    pub funcs: HashMap<String, Vec<Rc<Def>>>,
    /// This is an extension of Ruby, with this name
    pub ruby: Option<String>,
    pub notes: Vec<crate::notes::Note>,
    /// Made for `hsn profile`: methods of the library have a name too, with a `+`
    pub profile: bool,
    /// Made for `hsn debug`
    pub debug: bool,
}

impl Program {
    pub fn is_poly(&self, c: ClassId) -> bool {
        c != OBJECT && (!self.classes[c].children.is_empty() || self.classes[c].module || self.classes[c].abstract_)
    }
    /// Classes a value of static type `c` can really have.
    pub fn concrete(&self, c: ClassId) -> Vec<ClassId> {
        concrete(&self.classes, c)
    }
}

pub fn concrete(classes: &[Class], c: ClassId) -> Vec<ClassId> {
    let mut out = vec![];
    let mut todo = vec![c];
    while let Some(c) = todo.pop() {
        if out.contains(&c) {
            continue;
        }
        if !classes[c].module && !classes[c].abstract_ {
            out.push(c);
        }
        todo.extend(&classes[c].children);
    }
    out.sort();
    out.dedup();
    out
}

impl Inst {
    /// The types it was made for: `self` and the arguments.
    pub fn clone_types(&self) -> (Option<Ty>, Vec<Option<Ty>>) {
        (self.self_ty.clone(), self.args.clone())
    }
}
