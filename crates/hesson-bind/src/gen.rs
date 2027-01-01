//! Turns signatures into `extern def`s and the Rust functions behind them.
use crate::api::{is_std, Bound, FnTy, Function, Generics, Impl, Ty};
use crate::world::{Subst, World};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt::Write;

type Res<T> = Result<T, String>;

/// More combinations of parameter types than this are not worth trying
const MAX_CHOICES: usize = 48;
const MAX_CLASSES: usize = 500;

/// One possible translation of a function.
struct Alt {
    /// Parameters and result in Hesson, such as `(text : String) : Int`
    sig: String,
    /// Template arguments
    call: String,
    glue: String,
    ok: bool,
}

/// A Hesson method. The first alternative that compiles is used.
struct Group {
    class: Option<usize>,
    is_static: bool,
    name: String,
    docs: String,
    alts: Vec<Alt>,
}

struct Class {
    ty: Ty,
    rust: String,
    name: String,
    docs: String,
}

pub struct Bindings {
    krate: String,
    module: String,
    classes: Vec<Class>,
    groups: Vec<Group>,
    skipped: BTreeMap<String, String>,
}

struct Gen<'a> {
    w: &'a World,
    krate: String,
    classes: Vec<Class>,
    index: HashMap<String, usize>,
    groups: Vec<Group>,
    keys: HashMap<String, usize>,
    names: HashSet<String>,
    skipped: BTreeMap<String, String>,
}

/// A value on its way from Rust to Hesson. `§` stands for it in `conv`.
struct Out {
    hsn: String,
    rust: String,
    conv: String,
}

/// A parameter: `conv` turns `§`, a reference to the Hesson value, into the Rust value.
struct In {
    hsn: String,
    rust: String,
    conv: String,
}

fn out(hsn: impl Into<String>, rust: impl Into<String>, conv: impl Into<String>) -> Res<Out> {
    Ok(Out { hsn: hsn.into(), rust: rust.into(), conv: conv.into() })
}
fn inp(hsn: impl Into<String>, rust: impl Into<String>, conv: impl Into<String>) -> Res<In> {
    Ok(In { hsn: hsn.into(), rust: rust.into(), conv: conv.into() })
}

/// Where the standard library exports a type that it defines in a private module.
fn std_path(name: &str) -> String {
    let parts: Vec<&str> = name.split("::").collect();
    let last = parts[parts.len() - 1];
    match parts.get(1) {
        Some(&"collections") => format!("::std::collections::{last}"),
        Some(m) if parts.len() > 2 => format!("::std::{m}::{last}"),
        _ => format!("::std::{}", parts[1..].join("::")),
    }
}

/// The first paragraph of a comment, on one line.
fn summary(docs: &str) -> String {
    docs.trim().lines().map(str::trim).take_while(|l| !l.is_empty() && !l.starts_with("```")).collect::<Vec<_>>().join(" ")
}

const INTS: &[&str] = &["i8", "i16", "i32", "i64", "i128", "isize", "u8", "u16", "u32", "u64", "u128", "usize"];
const MARKERS: &[&str] = &["Sized", "Send", "Sync", "Unpin", "UnwindSafe", "RefUnwindSafe", "MetaSized", "Copy"];

fn prim(n: &str) -> Ty {
    Ty::Prim(n.into())
}
fn refer(t: Ty) -> Ty {
    Ty::Ref { lt: None, mutable: false, ty: Box::new(t) }
}

fn snake(s: &str) -> String {
    let mut out = String::new();
    let c: Vec<char> = s.chars().collect();
    for (i, x) in c.iter().enumerate() {
        if x.is_uppercase() && i > 0 && c[i - 1] != '_' && (!c[i - 1].is_uppercase() || c.get(i + 1).is_some_and(|n| n.is_lowercase())) {
            out.push('_');
        }
        out.extend(x.to_lowercase());
    }
    out
}
pub fn camel(s: &str) -> String {
    s.split(['_', '-']).filter(|p| !p.is_empty()).map(|p| p[..1].to_uppercase() + &p[1..]).collect()
}
fn raw(n: &str) -> String {
    const WORDS: &[&str] = &["as", "box", "break", "const", "continue", "dyn", "else", "enum", "extern", "false", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub", "ref", "return", "static", "struct", "trait", "true", "try", "type", "unsafe", "use", "where", "while", "yield", "async", "await"];
    if WORDS.contains(&n) { format!("r#{n}") } else { n.into() }
}

fn class_ref(i: usize) -> String {
    format!("\u{1}{i}\u{2}")
}

/// The type without the names that its lifetimes had where it was found.
fn bare(t: &Ty) -> Ty {
    match t {
        Ty::Path { name, args, .. } => Ty::path(name, args.iter().map(bare).collect()),
        Ty::Ref { mutable, ty, .. } => Ty::Ref { lt: None, mutable: *mutable, ty: Box::new(bare(ty)) },
        Ty::Tuple(v) => Ty::Tuple(v.iter().map(bare).collect()),
        t => t.clone(),
    }
}

/// Which lifetimes a type mentions: in outer references and inside.
fn lifetimes(t: &Ty) -> (BTreeSet<String>, BTreeSet<String>) {
    let (mut outer, mut inner) = (BTreeSet::new(), BTreeSet::new());
    t.map(&mut |t| {
        match t {
            Ty::Ref { lt, .. } => outer.extend(lt.clone()),
            Ty::Path { lts, .. } => inner.extend(lts.iter().cloned()),
            Ty::Fn(_) => return Some(t.clone()),
            _ => {}
        }
        None
    });
    (outer, inner)
}

struct Call<'a> {
    class: Option<usize>,
    /// The type that `self` has, with the names its `impl` uses
    self_ty: Option<Ty>,
    subst: Subst,
    generics: Vec<&'a Generics>,
    /// The Rust to call, or an expression with `§0` for the first argument
    path: String,
    /// The receiver derefs to `self_ty`
    deref: bool,
    label: String,
}

impl Gen<'_> {
    // ----- types -----

    /// The type in Rust, with one lifetime for everything.
    fn rust(&self, t: &Ty, lt: &str) -> Res<String> {
        let all = |v: &[Ty]| v.iter().map(|t| self.rust(t, lt)).collect::<Res<Vec<_>>>();
        Ok(match t {
            Ty::Prim(p) if p == "never" => return Err("it never returns".into()),
            Ty::Prim(p) => p.clone(),
            Ty::Opaque(n) => n.clone(),
            Ty::Ref { mutable, ty, .. } => format!("&{lt} {}{}", if *mutable { "mut " } else { "" }, self.rust(ty, lt)?),
            Ty::Slice(t) => format!("[{}]", self.rust(t, lt)?),
            Ty::Tuple(v) => format!("({})", all(v)?.iter().map(|t| format!("{t},")).collect::<String>()),
            Ty::Path { name, args, lts } => {
                let (path, n) = if is_std(name) {
                    (std_path(name), if name == "alloc::borrow::Cow" { 1 } else { lts.len() })
                } else {
                    let Some(p) = self.w.public(name) else { return Err(format!("the type {} is not public", name.rsplit("::").next().unwrap())) };
                    let n = self.w.body(name).map_or(0, |(k, _, b)| k.generics(&b["generics"]).lifetimes.len());
                    (p.to_string(), n)
                };
                let mut a = vec![lt.to_string(); n];
                a.extend(all(args)?);
                if a.is_empty() { path } else { format!("{path}<{}>", a.join(", ")) }
            }
            Ty::Dyn(name) => match self.w.public(name) {
                Some(p) => format!("dyn {p}"),
                None => return Err("a trait object".into()),
            },
            Ty::Fn(_) => return Err("a closure".into()),
            Ty::Gen(g) => return Err(format!("the generic type {g}")),
            Ty::Impl(_) => return Err("an unnamed type".into()),
            Ty::Array(_) => return Err("a fixed-size array".into()),
            Ty::Unknown(s) => return Err(s.clone()),
        })
    }

    /// The class for a type of the crate, made when first needed.
    fn class(&mut self, t: &Ty) -> Res<usize> {
        let Ty::Path { name, .. } = t else { return Err("not a type of the crate".into()) };
        if t.any(&mut |t| matches!(t, Ty::Opaque(_))) {
            return Err("a generic type".into());
        }
        let key = self.rust(t, "'static")?;
        if let Some(i) = self.index.get(&key) {
            return Ok(*i);
        }
        let last = name.rsplit("::").next().unwrap().to_string();
        let Some((k, kind, b)) = self.w.body(name) else { return Err(format!("the type {last} comes from another crate")) };
        if kind == "trait" || k.generics(&b["generics"]).consts || key.len() > 200 || self.classes.len() >= MAX_CLASSES {
            return Err(format!("the type {last}"));
        }
        let docs = self.w.def(name).and_then(|d| d.1["docs"].as_str()).unwrap_or("").to_string();
        let i = self.classes.len();
        self.index.insert(key.clone(), i);
        // `http::Error` next to the crate's own `Error`
        let first = name.split("::").next().unwrap();
        let own = self.w.types.first().is_none_or(|t| t.split("::").next() == Some(first));
        let clash = !own && self.w.types.iter().any(|t| t.rsplit("::").next() == Some(&last) && t != name);
        let last = if clash { camel(first) + &last } else { last };
        self.classes.push(Class { ty: bare(t), rust: key, name: last, docs });
        Ok(i)
    }

    fn is_local(&self, t: &Ty) -> bool {
        matches!(t, Ty::Path { name, .. } if !is_std(name))
    }

    /// What an iterator yields.
    fn item(&self, t: &Ty) -> Option<Ty> {
        match t {
            Ty::Impl(b) => b.iter().find(|b| matches!(b.last(), "Iterator" | "DoubleEndedIterator" | "ExactSizeIterator")).and_then(|b| b.item.clone()),
            Ty::Path { args, .. } if t.std() == Some("Iter") && args.len() == 1 => Some(refer(args[0].clone())),
            _ if self.is_local(t) => self.w.assoc(t, "Iterator", "Item"),
            _ => None,
        }
    }

    // ----- results -----

    fn out(&mut self, t: &Ty, held: &mut bool) -> Res<Out> {
        if let Some(item) = self.item(t) {
            let i = self.out(&item, held)?;
            return out(format!("Array({})", i.hsn), format!("rt::Array<{}>", i.rust), format!("rt::list(§.map(|v| {}))", i.conv.replace('§', "v")));
        }
        match t {
            Ty::Prim(p) => match p.as_str() {
                p if INTS.contains(&p) => out("Int", "i64", "rt::ToHesson::<i64>::to_hesson(§)"),
                "f32" | "f64" => out("Float", "f64", "(§ as f64)"),
                "bool" => out("Bool", "bool", "§"),
                "char" => out("String", "rt::Str", "rt::Str::from(§)"),
                p => Err(format!("the type {p}")),
            },
            Ty::Opaque(n) => out(n, n, "§"),
            Ty::Tuple(v) if v.is_empty() => out("Nil", "()", "{ let _ = §; }"),
            Ty::Tuple(v) if v.len() <= 6 => {
                let parts = v.iter().map(|t| self.out(t, held)).collect::<Res<Vec<_>>>()?;
                let list = |f: &dyn Fn(usize, &Out) -> String| parts.iter().enumerate().map(|(i, p)| f(i, p)).collect::<Vec<_>>().join(", ");
                out(format!("{{{}}}", list(&|_, p| p.hsn.clone())), format!("({},)", list(&|_, p| p.rust.clone())), format!("{{ let v = §; ({},) }}", list(&|i, p| p.conv.replace('§', &format!("v.{i}")))))
            }
            Ty::Ref { mutable, ty, .. } => self.out_ref(ty, *mutable, held),
            Ty::Path { args, .. } => {
                let Some(std) = t.std() else {
                    let c = self.class(t)?;
                    let rust = format!("rt::Foreign<{}>", self.rust(t, "'static")?);
                    if self.w.has_lifetimes(t) {
                        *held = true;
                        return out(class_ref(c), rust, "rt::foreign!(held, §, &owners)");
                    }
                    return out(class_ref(c), rust, "rt::foreign!(own, §)");
                };
                match (std, args.as_slice()) {
                    ("String", _) => out("String", "rt::Str", "rt::Str::from(§)"),
                    ("Cow", [Ty::Prim(p)]) if p == "str" => out("String", "rt::Str", "rt::Str::from(&*§)"),
                    ("Cow", [Ty::Path { .. }]) | ("PathBuf" | "OsString", _) => out("String", "rt::Str", "rt::Str::from(&*§.to_string_lossy())"),
                    ("Duration", _) => out("Float", "f64", "§.as_secs_f64()"),
                    ("Ordering", []) => out("Int", "i64", "(§ as i64)"),
                    ("Range", [Ty::Prim(p)]) if INTS.contains(&p.as_str()) => out("Range", "rt::Range", "{ let v = §; rt::Range::new(rt::ToHesson::to_hesson(v.start), rt::ToHesson::to_hesson(v.end), true) }"),
                    ("IpAddr" | "Ipv4Addr" | "Ipv6Addr" | "SocketAddr" | "NonZero", _) => out("String", "rt::Str", "rt::Str::from(§.to_string())"),
                    ("Box", [t]) => {
                        let i = self.out(t, held)?;
                        out(i.hsn, i.rust, i.conv.replace('§', "(*§)"))
                    }
                    ("Option", [t]) if *t == Ty::Tuple(vec![]) => out("Bool", "bool", "§.is_some()"),
                    ("Option", [t]) => {
                        let i = self.out(t, held)?;
                        let conv = i.conv.replace('§', "v");
                        if i.hsn.ends_with('?') {
                            return out(i.hsn, i.rust, format!("§.and_then(|v| {conv})"));
                        }
                        out(format!("{}?", i.hsn), format!("Option<{}>", i.rust), format!("§.map(|v| {conv})"))
                    }
                    // An error that says nothing: false or nil will do
                    ("Result", [t, e]) if *e == Ty::Tuple(vec![]) => {
                        let i = self.out(&Ty::path("core::option::Option", vec![t.clone()]), held)?;
                        out(i.hsn, i.rust, i.conv.replace('§', "§.ok()"))
                    }
                    // `close` gives the connection back together with the error
                    ("Result", [t, Ty::Tuple(e)]) if e.len() == 2 => {
                        let i = self.out(t, held)?;
                        out(i.hsn, i.rust, i.conv.replace('§', "rt::check(§.map_err(|e| e.1))"))
                    }
                    ("Result", [t, ..]) => {
                        let i = self.out(t, held)?;
                        out(i.hsn, i.rust, i.conv.replace('§', "rt::check(§)"))
                    }
                    ("Vec" | "VecDeque" | "HashSet" | "BTreeSet", [t, ..]) => {
                        let i = self.out(t, held)?;
                        out(format!("Array({})", i.hsn), format!("rt::Array<{}>", i.rust), format!("rt::list(§.into_iter().map(|v| {}))", i.conv.replace('§', "v")))
                    }
                    ("HashMap" | "BTreeMap", [k, v, ..]) => {
                        let (k, v) = (self.out(k, held)?, self.out(v, held)?);
                        out(format!("Hash({}, {})", k.hsn, v.hsn), format!("rt::Hash<{}, {}>", k.rust, v.rust), format!("rt::to_hash(§.into_iter().map(|(k, v)| ({}, {})))", k.conv.replace('§', "k"), v.conv.replace('§', "v")))
                    }
                    (n, _) => Err(format!("the type {n}")),
                }
            }
            t => Err(self.rust(t, "'_").err().unwrap_or("an unknown type".into())),
        }
    }

    fn out_ref(&mut self, t: &Ty, mutable: bool, held: &mut bool) -> Res<Out> {
        let list = |s: &mut Self, t: &Ty, held: &mut bool| {
            let i = s.out(&refer(t.clone()), held)?;
            out(format!("Array({})", i.hsn), format!("rt::Array<{}>", i.rust), format!("rt::list(§.iter().map(|v| {}))", i.conv.replace('§', "v")))
        };
        match t {
            Ty::Prim(p) if p == "str" => out("String", "rt::Str", "rt::Str::from(&*§)"),
            Ty::Prim(_) => {
                let i = self.out(t, held)?;
                out(i.hsn, i.rust, i.conv.replace('§', "(*§)"))
            }
            Ty::Opaque(n) => out(n, n, "§.clone()"),
            Ty::Slice(t) => list(self, t, held),
            Ty::Ref { ty, mutable: false, .. } => {
                let i = self.out_ref(ty, false, held)?;
                out(i.hsn, i.rust, i.conv.replace('§', "(*§)"))
            }
            Ty::Tuple(v) if !v.is_empty() && v.len() <= 6 => {
                let refs = v.iter().map(|t| self.out(&refer(t.clone()), held)).collect::<Res<Vec<_>>>()?;
                let join = |f: &dyn Fn(usize, &Out) -> String| refs.iter().enumerate().map(|(i, p)| f(i, p)).collect::<Vec<_>>().join(", ");
                out(format!("{{{}}}", join(&|_, p| p.hsn.clone())), format!("({},)", join(&|_, p| p.rust.clone())), format!("{{ let v = §; ({},) }}", join(&|i, p| p.conv.replace('§', &format!("(&v.{i})")))))
            }
            Ty::Path { args, .. } => {
                let Some(std) = t.std() else {
                    if self.w.has(t, "Copy") {
                        let i = self.out(t, held)?;
                        return out(i.hsn, i.rust, i.conv.replace('§', "(*§)"));
                    }
                    let c = self.class(t)?;
                    *held = true;
                    let how = if mutable { "held_mut" } else { "held_ref" };
                    return out(class_ref(c), format!("rt::Foreign<{}>", self.rust(t, "'static")?), format!("rt::foreign!({how}, §, &owners)"));
                };
                match (std, args.as_slice()) {
                    ("String", _) => out("String", "rt::Str", "rt::Str::from(§.as_str())"),
                    ("Cow", [Ty::Prim(p)]) if p == "str" => out("String", "rt::Str", "rt::Str::from(&**§)"),
                    ("PathBuf" | "Path" | "OsString" | "OsStr", _) => out("String", "rt::Str", "rt::Str::from(&*§.to_string_lossy())"),
                    ("Box", [t]) => {
                        let i = self.out_ref(t, mutable, held)?;
                        let deref = if mutable { "(&mut **§)" } else { "(&**§)" };
                        out(i.hsn, i.rust, i.conv.replace('§', deref))
                    }
                    ("Option", [t]) => {
                        let i = self.out(&refer(t.clone()), held)?;
                        if i.hsn.ends_with('?') || i.hsn == "Nil" {
                            return Err("a nested Option".into());
                        }
                        out(format!("{}?", i.hsn), format!("Option<{}>", i.rust), format!("§.as_ref().map(|v| {})", i.conv.replace('§', "v")))
                    }
                    ("Vec" | "VecDeque" | "HashSet" | "BTreeSet", [t, ..]) => list(self, t, held),
                    ("HashMap" | "BTreeMap", [k, v, ..]) => {
                        let (k, v) = (self.out(&refer(k.clone()), held)?, self.out(&refer(v.clone()), held)?);
                        out(format!("Hash({}, {})", k.hsn, v.hsn), format!("rt::Hash<{}, {}>", k.rust, v.rust), format!("rt::to_hash(§.iter().map(|(k, v)| ({}, {})))", k.conv.replace('§', "k"), v.conv.replace('§', "v")))
                    }
                    ("Duration" | "Ordering" | "IpAddr" | "Ipv4Addr" | "Ipv6Addr" | "SocketAddr" | "NonZero", _) => {
                        let i = self.out(t, held)?;
                        out(i.hsn, i.rust, i.conv.replace('§', "(*§)"))
                    }
                    ("Range", _) => {
                        let i = self.out(t, held)?;
                        out(i.hsn, i.rust, i.conv.replace('§', "§.clone()"))
                    }
                    (n, _) => Err(format!("the type {n}")),
                }
            }
            t => Err(self.rust(t, "'_").err().unwrap_or("an unknown type".into())),
        }
    }

    // ----- parameters -----

    fn in_(&mut self, t: &Ty, pin: bool, by: &str) -> Res<In> {
        let list = |s: &mut Self, t: &Ty| {
            let i = s.in_(t, false, by)?;
            inp(format!("Array({})", i.hsn), format!("rt::Array<{}>", i.rust), format!("§.to_vec().iter().map(|x| {}).collect::<Vec<_>>()", i.conv.replace('§', "x")))
        };
        match t {
            Ty::Prim(p) => match p.as_str() {
                "i64" => inp("Int", "i64", "(*§)"),
                p if INTS.contains(&p) => inp("Int", "i64", format!("rt::narrow::<{p}>(*§)")),
                "f64" => inp("Float", "f64", "(*§)"),
                "f32" => inp("Float", "f64", "(*§ as f32)"),
                "bool" => inp("Bool", "bool", "(*§)"),
                "char" => inp("String", "rt::Str", "rt::one_char(§.as_str())"),
                p => Err(format!("a parameter of type {p}")),
            },
            Ty::Opaque(n) => inp(n, n, "§.clone()"),
            Ty::Tuple(v) if !v.is_empty() && v.len() <= 6 => {
                let p = v.iter().map(|t| self.in_(t, false, by)).collect::<Res<Vec<_>>>()?;
                let join = |f: &dyn Fn(usize, &In) -> String| p.iter().enumerate().map(|(i, p)| f(i, p)).collect::<Vec<_>>().join(", ");
                inp(format!("{{{}}}", join(&|_, p| p.hsn.clone())), format!("({},)", join(&|_, p| p.rust.clone())), format!("({},)", join(&|i, p| p.conv.replace('§', &format!("(&§.{i})")))))
            }
            Ty::Ref { lt, mutable, ty } => {
                if lt.as_deref() == Some("'static") {
                    return Err("a parameter that must live for the whole program".into());
                }
                match &**ty {
                    t if self.is_local(t) => {
                        let c = self.class(t)?;
                        let conv = match (pin, mutable) {
                            (false, false) => "(&*§.get())",
                            (false, true) => "(&mut *§.get_mut())",
                            (true, false) => "keep.pin(§)",
                            (true, true) => "keep.pin_mut(§)",
                        };
                        inp(class_ref(c), format!("rt::Foreign<{}>", self.rust(t, "'static")?), conv)
                    }
                    _ if *mutable => Err("a parameter that the method changes".into()),
                    Ty::Prim(p) if p == "str" => inp("String", "rt::Str", "§.as_str()"),
                    Ty::Slice(t) if **t == prim("u8") => inp("String", "rt::Str", "§.as_str().as_bytes()"),
                    Ty::Slice(t) => {
                        if let Ty::Ref { ty, .. } = &**t {
                            if let Ty::Dyn(name) = &**ty {
                                let d = self.w.public(name).ok_or("a trait object")?;
                                let arms = "rt::Scalar::Int(v) => Box::new(v), rt::Scalar::Float(v) => Box::new(v), rt::Scalar::Bool(v) => Box::new(v), rt::Scalar::Str(v) => Box::new(v.as_str().to_string()), rt::Scalar::Nil => Box::new(None::<String>)";
                                return inp("Array(\u{3})", "rt::Array<\u{3}>", format!("&§.to_vec().iter().map(|x| -> Box<dyn {d}> {{ match rt::ToScalar::scalar(x) {{ {arms} }} }}).collect::<Vec<_>>().iter().map(|x| &**x).collect::<Vec<&dyn {d}>>()[..]"));
                            }
                        }
                        let i = list(self, t)?;
                        inp(i.hsn, i.rust, format!("&{}[..]", i.conv))
                    }
                    t if t.std() == Some("Path") => inp("String", "rt::Str", "::std::path::Path::new(§.as_str())"),
                    t if t.std() == Some("OsStr") => inp("String", "rt::Str", "::std::ffi::OsStr::new(§.as_str())"),
                    t => {
                        let i = self.in_(t, false, by)?;
                        inp(i.hsn, i.rust, format!("(&{})", i.conv))
                    }
                }
            }
            Ty::Path { args, lts, .. } => {
                let Some(std) = t.std() else {
                    if lts.iter().any(|l| l == "'static") {
                        return Err("a parameter that must live for the whole program".into());
                    }
                    let c = self.class(t)?;
                    let conv = if self.w.has(t, "Clone") { "(*§.get()).clone()".to_string() } else { format!("§.take({by:?})") };
                    return inp(class_ref(c), format!("rt::Foreign<{}>", self.rust(t, "'static")?), conv);
                };
                match (std, args.as_slice()) {
                    ("String", _) => inp("String", "rt::Str", "§.as_str().to_string()"),
                    ("Cow", [Ty::Prim(p)]) if p == "str" => inp("String", "rt::Str", "::std::borrow::Cow::Owned(§.as_str().to_string())"),
                    ("PathBuf", _) => inp("String", "rt::Str", "::std::path::PathBuf::from(§.as_str())"),
                    ("OsString", _) => inp("String", "rt::Str", "::std::ffi::OsString::from(§.as_str())"),
                    ("Duration", _) => inp("Float", "f64", "rt::duration(*§)"),
                    ("Range", [Ty::Prim(p)]) if INTS.contains(&p.as_str()) => inp("Range", "rt::Range", format!("(rt::narrow::<{p}>(§.lo)..rt::narrow::<{p}>(if §.excl {{ §.hi }} else {{ §.hi + 1 }}))")),
                    ("Box", [t]) => {
                        let i = self.in_(t, false, by)?;
                        inp(i.hsn, i.rust, format!("Box::new({})", i.conv))
                    }
                    ("Option", [t]) => {
                        let i = self.in_(t, pin, by)?;
                        if i.hsn.ends_with('?') {
                            return Err("a nested Option".into());
                        }
                        inp(format!("{}?", i.hsn), format!("Option<{}>", i.rust), format!("§.as_ref().map(|x| {})", i.conv.replace('§', "x")))
                    }
                    ("Vec", [t, ..]) => list(self, t),
                    ("VecDeque" | "HashSet" | "BTreeSet", [t, ..]) => {
                        let i = list(self, t)?;
                        inp(i.hsn, i.rust, format!("{}.into_iter().collect()", i.conv))
                    }
                    ("HashMap" | "BTreeMap", [k, v, ..]) => {
                        let (k, v) = (self.in_(k, false, by)?, self.in_(v, false, by)?);
                        inp(format!("Hash({}, {})", k.hsn, v.hsn), format!("rt::Hash<{}, {}>", k.rust, v.rust), format!("rt::pairs(§).iter().map(|(k, v)| ({}, {})).collect()", k.conv.replace('§', "k"), v.conv.replace('§', "v")))
                    }
                    (n, _) => Err(format!("a parameter of type {n}")),
                }
            }
            t => Err(self.rust(t, "'_").err().unwrap_or("an unknown parameter".into())),
        }
    }

    /// A closure that calls the program's block: type in Hesson, bound in Rust, expression.
    fn block(&mut self, f: &FnTy) -> Res<(String, String, String)> {
        let (mut hsn, mut rust, mut params, mut lets, mut args) = (vec![], vec![], vec![], String::new(), vec![]);
        for (i, t) in f.ins.iter().enumerate() {
            if let Ty::Ref { mutable, ty, .. } = t {
                if self.is_local(ty) {
                    let c = self.class(ty)?;
                    let st = self.rust(ty, "'static")?;
                    let (m, how) = if *mutable { ("mut ", "lend_mut") } else { ("", "lend") };
                    params.push(format!("a{i}: &{m}{}", self.rust(ty, "'_")?));
                    write!(lets, "let l{i} = rt::{how}(::std::mem::transmute::<&{m}{}, &'static {m}{st}>(a{i})); ", self.rust(ty, "'_")?).unwrap();
                    hsn.push(class_ref(c));
                    rust.push(format!("rt::Foreign<{st}>"));
                    args.push(format!("l{i}.handle()"));
                    continue;
                }
            }
            let mut held = false;
            let o = self.out(t, &mut held)?;
            if held {
                return Err("a block that gets a borrowed value".into());
            }
            params.push(format!("a{i}: {}", self.rust(t, "'_")?));
            args.push(o.conv.replace('§', &format!("a{i}")));
            hsn.push(o.hsn);
            rust.push(o.rust);
        }
        let call = format!("block({})", args.join(", "));
        let (ok, inner) = match &f.out {
            t @ Ty::Path { args, .. } if t.std() == Some("Result") => {
                let e = args.get(1).map_or(Ok("_".to_string()), |e| self.rust(e, "'static"))?;
                (Some(e), args[0].clone())
            }
            t => (None, t.clone()),
        };
        let (h, r, value) = if inner == Ty::Tuple(vec![]) {
            ("Nil".to_string(), "()".to_string(), call)
        } else if let Ty::Opaque(n) = &inner {
            (n.clone(), n.clone(), call)
        } else {
            let i = self.in_(&inner, false, "the block")?;
            (i.hsn, i.rust, format!("{{ let r = {call}; {} }}", i.conv.replace('§', "(&r)")))
        };
        let value = match ok {
            Some(e) => format!("Ok::<_, {e}>({value})"),
            None => value,
        };
        Ok((format!("{} -> {h}", hsn.join(", ")).trim_start().to_string(), format!("impl FnMut({}) -> {r}", rust.join(", ")), format!("|{}| {{ {lets}{value} }}", params.join(", "))))
    }

    // ----- generic parameters -----

    /// Types to try for a type parameter that the arguments decide.
    fn candidates(&self, bounds: &[Bound], by_ref: bool, extra: &mut Vec<(Ty, Vec<Bound>)>, fresh: &mut usize) -> Vec<Ty> {
        let text = || refer(prim("str"));
        let scalars = || vec![text(), Ty::string(), prim("usize"), prim("i64"), prim("f64"), prim("bool")];
        let real: Vec<&Bound> = bounds.iter().filter(|b| !MARKERS.contains(&b.last())).collect();
        if let Some(b) = real.iter().find(|b| b.last() == "IntoIterator") {
            return match &b.item {
                Some(t) => vec![Ty::path("alloc::vec::Vec", vec![t.clone()])],
                None => [text(), Ty::string(), prim("i64"), Ty::Tuple(vec![text(), text()])].into_iter().map(|t| Ty::path("alloc::vec::Vec", vec![t])).collect(),
            };
        }
        let mut v = vec![];
        for b in &real {
            match b.last() {
                "AsRef" | "ToString" | "Display" | "Pattern" => v.push(text()),
                "Borrow" | "Hash" | "Eq" | "Ord" | "PartialEq" => v.push(prim("str")),
                "Read" | "BufRead" => v.push(refer(Ty::Slice(Box::new(prim("u8"))))),
                "Into" => {
                    v.extend(b.args.first().filter(|t| self.is_local(t)).cloned());
                    v.extend(scalars());
                }
                _ => {
                    if by_ref {
                        v.push(prim("str"));
                    }
                    for i in self.w.implementors(&b.name) {
                        match &i.for_ {
                            Ty::Tuple(t) if t.is_empty() => v.push(i.for_.clone()),
                            Ty::Ref { ty, .. } if matches!(&**ty, Ty::Slice(t) if matches!(&**t, Ty::Ref { ty, .. } if matches!(&**ty, Ty::Dyn(_)))) => v.push(i.for_.clone()),
                            Ty::Gen(f) => {
                                // A trait that closures implement
                                let func = i.generics.bounds.iter().filter(|(g, _)| *g == Ty::Gen(f.clone())).flat_map(|b| &b.1).find_map(|b| b.func.clone());
                                let Some(func) = func else { continue };
                                *fresh += 1;
                                let m: Subst = i.generics.types.iter().map(|(n, _)| (n.clone(), Ty::Gen(format!("{n}.{fresh}")))).collect();
                                extra.extend(i.generics.bounds.iter().map(|(t, b)| (t.subst(&m), b.iter().map(|b| b.map(&mut |t| if let Ty::Gen(n) = t { m.get(n).cloned() } else { None })).collect())));
                                v.push(Ty::Fn(Box::new(func)).subst(&m));
                            }
                            t if self.is_local(t) && !self.w.has_lifetimes(t) && !t.any(&mut |t| matches!(t, Ty::Gen(_))) && v.len() < 6 => v.push(t.clone()),
                            _ => {}
                        }
                    }
                    v.extend(self.w.local_implementors(b));
                    v.extend(scalars());
                }
            }
        }
        let mut seen = vec![];
        v.retain(|t| !seen.contains(t) && { seen.push(t.clone()); true });
        v
    }

    /// Every way to fill in the type parameters, with a suffix for the method's name.
    fn expand(&self, inputs: Vec<Ty>, output: Ty, bounds: Vec<(Ty, Vec<Bound>)>, state: (String, usize), found: &mut Vec<(Vec<Ty>, Ty, String)>) -> Res<()> {
        let (suffix, mut fresh) = state;
        let first = |t: &Ty, inside: bool| {
            let mut g = None;
            t.map(&mut |t| {
                match t {
                    Ty::Gen(n) if g.is_none() => g = Some(n.clone()),
                    Ty::Fn(_) if !inside => return Some(t.clone()),
                    _ => {}
                }
                None
            });
            g
        };
        let in_args = inputs.iter().find_map(|t| first(t, false));
        let in_block = inputs.iter().find_map(|t| first(t, true));
        let Some(g) = in_args.clone().or(in_block.clone()).or_else(|| first(&output, true)) else {
            if found.len() < MAX_CHOICES {
                found.push((inputs, output, suffix));
            }
            return Ok(());
        };
        let own: Vec<Bound> = bounds.iter().filter(|b| b.0 == Ty::Gen(g.clone())).flat_map(|b| b.1.clone()).collect();
        let real = own.iter().filter(|b| !MARKERS.contains(&b.last())).count();
        let mut extra = vec![];
        let mut opts: Vec<(Ty, String)> = vec![];
        if let Some(f) = own.iter().find_map(|b| b.func.clone()) {
            opts.push((Ty::Fn(Box::new(f)), String::new()));
        } else if in_args.is_some() {
            // `where Uri: TryFrom<T>`
            let from = bounds.iter().find(|(t, b)| self.is_local(t) && b.iter().any(|b| matches!(b.last(), "TryFrom" | "From") && b.args.first() == Some(&Ty::Gen(g.clone()))));
            if real == 0 {
                let Some((t, _)) = from else { return Err(format!("the generic parameter {g}")) };
                opts.extend([refer(prim("str")), t.clone(), prim("i64")].map(|t| (t, String::new())));
            }
            let by_ref = inputs.iter().any(|t| *t == refer(Ty::Gen(g.clone())) || matches!(t, Ty::Ref { ty, .. } if **ty == Ty::Gen(g.clone())));
            // `Request<T>` would become a class for every candidate
            let nested = inputs.iter().any(|t| t.any(&mut |t| matches!(t, Ty::Path { args, .. } if self.is_local(t) && args.contains(&Ty::Gen(g.clone())))));
            let unit = Ty::Tuple(vec![]);
            opts.extend(self.candidates(&own, by_ref, &mut extra, &mut fresh).into_iter().filter(|t| !nested || *t == unit || *t == Ty::string()).map(|t| (t, String::new())));
        } else if in_block.is_some() {
            if real == 0 {
                fresh += 1;
                opts.push((Ty::Opaque(["T", "U", "V", "W"][(fresh - 1) % 4].into()), String::new()));
            } else if let Some(b) = own.iter().find(|b| b.last() == "From") {
                opts.extend(b.args.first().map(|t| (t.clone(), String::new())));
            } else {
                opts.extend([Ty::string(), prim("i64"), prim("f64"), prim("bool")].map(|t| (t, String::new())));
            }
        } else {
            if real == 0 {
                return Err(format!("the result type {g} cannot be known"));
            }
            opts.extend(self.w.types.iter().filter(|t| t.ends_with("::Value")).map(|t| (Ty::path(t, vec![]), String::new())));
            for (t, n) in [(prim("i64"), "_int"), (prim("f64"), "_float"), (Ty::string(), "_string"), (prim("bool"), "_bool")] {
                opts.push((t.clone(), n.into()));
                opts.push((Ty::path("core::option::Option", vec![t]), format!("{n}?")));
            }
        }
        for (t, s) in opts {
            let m = Subst::from([(g.clone(), t)]);
            let mut b: Vec<_> = bounds.iter().chain(&extra).filter(|b| b.0 != Ty::Gen(g.clone())).cloned().collect();
            for (_, v) in &mut b {
                for x in v.iter_mut() {
                    *x = x.map(&mut |t| if let Ty::Gen(n) = t { m.get(n).cloned() } else { None });
                }
            }
            self.expand(inputs.iter().map(|t| t.subst(&m)).collect(), output.subst(&m), b, (format!("{suffix}{s}"), fresh), found)?;
        }
        Ok(())
    }

    // ----- functions -----

    fn function(&mut self, f: &Function, name: &str, c: &Call) {
        if let Err(why) = self.try_function(f, name, c) {
            self.skipped.entry(c.label.clone()).or_insert(why);
        }
    }

    fn try_function(&mut self, f: &Function, name: &str, c: &Call) -> Res<()> {
        if let Some(s) = f.skip {
            return Err(s.into());
        }
        if f.generics.consts {
            return Err("it has a constant parameter".into());
        }
        let mut m = c.subst.clone();
        if let Some(t) = &c.self_ty {
            m.insert("Self".into(), t.clone());
        }
        let mut bounds: Vec<(Ty, Vec<Bound>)> = c.generics.iter().chain([&&f.generics]).flat_map(|g| g.bounds.clone()).collect();
        let mut inputs: Vec<Ty> = vec![];
        let mut n = 0;
        // `impl Trait` is one more type parameter
        for (_, t) in &f.inputs {
            inputs.push(t.map(&mut |t| {
                let Ty::Impl(b) = t else { return None };
                n += 1;
                bounds.push((Ty::Gen(format!("impl {n}")), b.clone()));
                Some(Ty::Gen(format!("impl {n}")))
            }).subst(&m));
        }
        for (t, b) in &mut bounds {
            *t = t.subst(&m);
            for x in b.iter_mut() {
                *x = x.map(&mut |t| if let Ty::Gen(n) = t { m.get(n).cloned() } else { None });
            }
        }
        let mut found = vec![];
        self.expand(inputs, f.output.subst(&m), bounds, (String::new(), 0), &mut found)?;
        let mut why = None;
        let mut any = false;
        for (inputs, output, suffix) in found {
            match self.emit(f, name, c, inputs, output, &suffix) {
                Ok(()) => any = true,
                Err(e) => why = why.or(Some(e)),
            }
        }
        match why {
            Some(e) if !any => Err(e),
            None if !any => Err("no type fits its parameters".into()),
            _ => Ok(()),
        }
    }

    /// Give every elided lifetime a name of its own.
    fn name_lifetimes(&self, t: &Ty, n: &mut usize) -> Ty {
        let mut name = || {
            *n += 1;
            format!("'#{n}")
        };
        self.with_lifetimes(t, &mut name)
    }
    fn with_lifetimes(&self, t: &Ty, name: &mut dyn FnMut() -> String) -> Ty {
        match t {
            Ty::Ref { lt, mutable, ty } => {
                let lt = lt.clone().filter(|l| l != "'_").unwrap_or_else(&mut *name);
                Ty::Ref { lt: Some(lt), mutable: *mutable, ty: Box::new(self.with_lifetimes(ty, name)) }
            }
            Ty::Path { name: p, args, lts } => {
                let want = self.w.body(p).map_or(lts.len(), |(k, _, b)| k.generics(&b["generics"]).lifetimes.len());
                let lts = (0..want.max(lts.len())).map(|i| lts.get(i).cloned().filter(|l| l != "'_").unwrap_or_else(&mut *name)).collect();
                Ty::Path { name: p.clone(), args: args.iter().map(|t| self.with_lifetimes(t, name)).collect(), lts }
            }
            Ty::Tuple(v) => Ty::Tuple(v.iter().map(|t| self.with_lifetimes(t, name)).collect()),
            Ty::Slice(x) => Ty::Slice(Box::new(self.with_lifetimes(x, name))),
            Ty::Impl(b) => Ty::Impl(b.iter().map(|b| b.map(&mut |t| Some(self.with_lifetimes(t, name)))).collect()),
            _ => t.clone(),
        }
    }

    fn emit(&mut self, f: &Function, name: &str, c: &Call, inputs: Vec<Ty>, output: Ty, suffix: &str) -> Res<()> {
        let has_self = f.inputs.first().is_some_and(|i| i.0 == "self");
        let mut n = 0;
        let inputs: Vec<Ty> = inputs.iter().map(|t| self.name_lifetimes(t, &mut n)).collect();
        let lts: Vec<_> = inputs.iter().map(lifetimes).collect();
        // What an elided lifetime in the result refers to
        let elided = match (&inputs.first(), has_self) {
            (Some(Ty::Ref { lt: Some(l), .. }), true) => l.clone(),
            _ => lts.iter().flat_map(|(a, b)| a.iter().chain(b)).next().cloned().unwrap_or("'static".into()),
        };
        let output = self.with_lifetimes(&output, &mut || elided.clone());
        // Nothing may store a borrowed argument in another one: its owner would not know
        for (i, (outer, inner)) in lts.iter().enumerate() {
            if inner.contains("'static") || outer.contains("'static") {
                return Err("a parameter that must live for the whole program".into());
            }
            if matches!(&inputs[i], Ty::Ref { mutable: true, lt: Some(l), .. } if inner.contains(l)) {
                return Err("it borrows an object for good".into());
            }
            for (j, (o, p)) in lts.iter().enumerate() {
                if i != j && inner.iter().any(|l| o.contains(l) || p.contains(l)) {
                    return Err("it ties the lifetimes of its parameters together".into());
                }
            }
        }

        // `&mut self -> &mut Self` is a chain of settings on one object
        let chain = match (&output, inputs.first()) {
            (Ty::Ref { mutable: true, ty: a, .. }, Some(Ty::Ref { mutable: true, ty: b, .. })) => has_self && a == b && !c.deref,
            _ => false,
        };
        let mut held = false;
        let res = if chain {
            let i = self.class(match &inputs[0] { Ty::Ref { ty, .. } => ty, t => t })?;
            Out { hsn: class_ref(i), rust: format!("rt::Foreign<{}>", self.rust(&self.classes[i].ty.clone(), "'static")?), conv: "{ let _ = §; this.clone() }".into() }
        } else {
            self.out(&output, &mut held)?
        };
        let held = held && !chain;
        // Borrowing values pretend to live forever, so rustc cannot judge such bounds
        if (held || lts.iter().any(|l| !l.1.is_empty())) && c.generics.iter().chain([&&f.generics]).any(|g| g.outlives) {
            return Err("it has rules for lifetimes".into());
        }
        let (louter, linner) = lifetimes(&output);
        let wanted: BTreeSet<&String> = louter.iter().chain(&linner).collect();

        let (mut hsn, mut block, mut sig, mut call, mut pre, mut values, mut names) = (vec![], None, vec![], vec![], String::new(), vec![], vec![]);
        let mut objects = String::new();
        let mut letters = 0;
        let mut generics: BTreeSet<String> = BTreeSet::new();
        for (i, t) in inputs.iter().enumerate() {
            let is_self = i == 0 && has_self;
            if *t == Ty::Tuple(vec![]) {
                names.push("()".to_string());
                continue;
            }
            if let Ty::Fn(func) = t {
                if block.is_some() {
                    return Err("it takes two closures".into());
                }
                let (h, r, e) = self.block(func)?;
                func.out.any(&mut |t| matches!(t, Ty::Opaque(n) if generics.insert(n.clone())));
                block = Some(h);
                sig.push(format!("mut block: {r}"));
                call.push("{block}".to_string());
                names.push(e);
                continue;
            }
            let var = if is_self { "this".to_string() } else { format!("p{i}") };
            let pin = held && matches!(t, Ty::Ref { lt: Some(l), .. } if wanted.contains(l));
            let mut x = if is_self && c.deref {
                // The class wraps a type that derefs to the one with the method
                let own = c.class.unwrap();
                let st = self.rust(&self.classes[own].ty.clone(), "'static")?;
                let conv = match t {
                    Ty::Ref { mutable: false, .. } if pin => "(&**keep.pin(§))",
                    Ty::Ref { mutable: false, .. } => "(&**§.get())",
                    Ty::Ref { .. } if pin => "(&mut **keep.pin_mut(§))",
                    Ty::Ref { .. } => "(&mut **§.get_mut())",
                    _ => return Err("it uses up an object that belongs to another".into()),
                };
                In { hsn: class_ref(own), rust: format!("rt::Foreign<{st}>"), conv: conv.into() }
            } else {
                self.in_(t, pin, name)?
            };
            if x.rust.contains('\u{3}') {
                letters += 1;
                let l = ["A", "B", "C"][letters % 3];
                generics.insert(format!("{l}: rt::ToScalar + Clone"));
                (x.hsn, x.rust) = (x.hsn.replace('\u{3}', l), x.rust.replace('\u{3}', l));
            }
            sig.push(format!("{var}: {}", x.rust));
            let foreign = x.rust.starts_with("rt::Foreign");
            if pin && !foreign {
                writeln!(pre, "    let {var} = keep.stash({var});").unwrap();
            } else {
                writeln!(pre, "    let {var} = &{var};").unwrap();
            }
            if foreign {
                write!(objects, "{var}.in_use(), ").unwrap();
            }
            // Whatever this value borrows from has to stay as well
            if held && !pin && (foreign && (self.w.has_lifetimes(t) || is_self)) {
                writeln!(pre, "    keep.keep({var});").unwrap();
            }
            values.push(x.conv.replace('§', &var));
            names.push(format!("v{i}"));
            if is_self {
                call.push("{self}".into());
            } else {
                let mut p = f.inputs[i].0.trim_start_matches('_').to_string();
                if p.is_empty() || !p.chars().all(|c| c.is_alphanumeric() || c == '_') {
                    p = format!("arg{i}");
                }
                if RESERVED.contains(&p.as_str()) {
                    p.push('_');
                }
                call.push(format!("{{{p}}}"));
                hsn.push((p, x.hsn));
            }
        }
        // Parameters at the end that may be nil can be left out
        let mut optional = block.is_none();
        let mut params: Vec<String> = vec![];
        for (p, t) in hsn.iter().rev() {
            optional &= t.ends_with('?');
            params.insert(0, format!("{p} : {t}{}", if optional && !name.ends_with('=') { " = nil" } else { "" }));
        }
        let key: Vec<String> = hsn.iter().map(|p| p.1.clone()).chain(block.as_ref().map(|_| "&".into())).collect();
        params.extend(block.map(|b| format!("&block : {b}")));
        let is_static = !has_self;
        let mut name = method_name(name, &output, has_self && matches!(inputs[0], Ty::Ref { mutable: false, .. }), inputs.len());
        if !suffix.is_empty() {
            name = format!("{}{suffix}", name.trim_end_matches('?'));
        }

        // Only a result of a known type can be written down; it decides `parse::<T>()`
        let mut ty = self.rust(&output, if held { "'static" } else { "'_" }).map(|t| format!(": {t}")).unwrap_or_default();
        if output.any(&mut |t| matches!(t, Ty::Opaque(_))) {
            ty.clear();
        }
        let vars: String = (0..inputs.len()).filter(|i| names[*i] == format!("v{i}")).map(|i| format!("v{i}, ")).collect();
        let vals: String = values.iter().map(|v| format!("{v}, ")).collect();
        let generics = if generics.is_empty() { String::new() } else { format!("<{}>", generics.into_iter().collect::<Vec<_>>().join(", ")) };
        // `§0` in the path stands for an argument; without it, the path is called
        let rust_call = match c.path.contains('§') {
            true => names.iter().enumerate().fold(c.path.clone(), |p, (i, n)| p.replace(&format!("§{i}"), n)).replace('§', ""),
            false => format!("{}({})", c.path, names.join(", ")),
        };
        let params = if params.is_empty() { format!(" : {}", res.hsn) } else { format!("({}) : {}", params.join(", "), res.hsn) };
        // First as a call that lets other threads go on meanwhile. Rust refuses that if one of the
        // values cannot be used without having the turn, and then the plain call is next. A field
        // or an operator is not worth it, and a block needs the turn to run
        let plain = c.label.is_empty() || sig.iter().any(|s| s.starts_with("mut block"));
        let calls = [(!plain).then(|| format!("rt::waiting_with(&[{objects}], move || {rust_call})")), Some(rust_call)];
        for rust_call in calls.into_iter().flatten() {
            let body = format!(
                "    match ({vals}) {{\n        ({vars}) => {{\n            let r{ty} = {};\n{}            {}\n        }}\n    }}\n",
                rust_call,
                if held { "            let owners = keep.done();\n" } else { "" },
                res.conv.replace('§', "r"),
            );
            let glue = format!(
                "{generics}({}) -> {} {{\n{}{pre}{body}}}\n",
                sig.join(", "),
                res.rust,
                if held { "    let mut keep = rt::Keep::default();\n" } else { "" },
            );
            let glue = if glue.contains("rt::foreign!(held") || glue.contains("keep.") || glue.contains("transmute") {
                let i = glue.find("{\n").unwrap() + 2;
                format!("{}    unsafe {{\n{}    }}\n}}\n", &glue[..i], &glue[i..glue.len() - 2])
            } else {
                glue
            };
            self.add(c.class, is_static, &name, &key, &f.docs, Alt { sig: params.clone(), call: call.join(", "), glue, ok: true });
        }
        Ok(())
    }

    fn add(&mut self, class: Option<usize>, is_static: bool, name: &str, key: &[String], docs: &str, alt: Alt) {
        let id = format!("{class:?} {is_static} {name}({})", key.join(","));
        self.names.insert(format!("{class:?} {is_static} {name}"));
        let i = *self.keys.entry(id).or_insert_with(|| {
            self.groups.push(Group { class, is_static, name: name.into(), docs: docs.into(), alts: vec![] });
            self.groups.len() - 1
        });
        self.groups[i].alts.push(alt);
    }

    fn known(&self, class: usize, is_static: bool, name: &str) -> bool {
        self.names.contains(&format!("{:?} {is_static} {name}", Some(class)))
    }

    /// A method that no signature describes, such as a field or an operator.
    #[allow(clippy::too_many_arguments)]
    fn special(&mut self, class: usize, self_ty: &Ty, name: &str, takes_self: Option<bool>, params: &[(&str, Ty)], output: Ty, path: String) {
        let mut inputs = vec![];
        if let Some(mutable) = takes_self {
            inputs.push(("self".to_string(), Ty::Ref { lt: None, mutable, ty: Box::new(Ty::Gen("Self".into())) }));
        }
        inputs.extend(params.iter().map(|(n, t)| (n.to_string(), t.clone())));
        let f = Function { id: String::new(), name: name.into(), docs: String::new(), generics: Generics::default(), inputs, output, skip: None };
        let c = Call { class: Some(class), self_ty: Some(self_ty.clone()), subst: Subst::new(), generics: vec![], path, deref: false, label: String::new() };
        let _ = self.try_function(&f, name, &c);
    }

    // ----- classes -----

    fn class_methods(&mut self, id: usize) {
        let ty = self.classes[id].ty.clone();
        let Ty::Path { name, .. } = ty.clone() else { return };
        self.methods(id, &ty, false);
        let mut seen = vec![ty.clone()];
        let mut t = ty.clone();
        // `Transaction` has the methods of `Connection`
        while let Some(d) = self.w.assoc(&t, "Deref", "Target") {
            if !self.is_local(&d) || seen.contains(&d) || seen.len() > 1 {
                break;
            }
            self.methods(id, &d, true);
            seen.push(d.clone());
            t = d;
        }
        self.traits(id, &ty, &name);
        let Some((k, kind, b)) = self.w.body(&name) else { return };
        let m: Subst = match &ty {
            Ty::Path { args, .. } => k.generics(&b["generics"]).types.iter().map(|t| t.0.clone()).zip(args.iter().cloned()).collect(),
            _ => Subst::new(),
        };
        let generic = Ty::Path { name: name.clone(), args: match &ty { Ty::Path { args, .. } => args.clone(), _ => vec![] }, lts: k.generics(&b["generics"]).lifetimes };
        let path = self.w.public(&name).unwrap_or("").to_string();
        if kind == "struct" {
            for id2 in b["kind"]["plain"]["fields"].as_array().into_iter().flatten() {
                let Some(x) = k.item(id2).filter(|x| x["visibility"] == "public") else { continue };
                let (Some(n), Some(t)) = (x["name"].as_str(), x["inner"].get("struct_field")) else { continue };
                let t = k.ty(t).subst(&m);
                if !self.known(id, false, n) {
                    self.special(id, &generic, n, Some(false), &[], refer(t.clone()), format!("&§0.{}", raw(n)));
                    self.special(id, &generic, &format!("{n}="), Some(true), &[("value", t)], Ty::Tuple(vec![]), format!("{{ §0.{} = §1; }}", raw(n)));
                }
            }
        }
        if kind == "enum" {
            for vid in b["variants"].as_array().into_iter().flatten() {
                let Some(v) = k.item(vid) else { continue };
                let Some(n) = v["name"].as_str() else { continue };
                let sn = snake(n);
                let full = format!("{path}::{n}");
                let kind = &v["inner"]["variant"]["kind"];
                if kind == "plain" {
                    self.special(id, &generic, &sn, None, &[], generic.clone(), full.clone()+"§");
                } else if let Some(fs) = kind["tuple"].as_array() {
                    let ts: Vec<Ty> = fs.iter().filter_map(|f| Some(k.ty(k.item(f)?["inner"].get("struct_field")?).subst(&m))).collect();
                    if ts.len() == fs.len() {
                        let names = ["value", "b", "c", "d"];
                        let ps: Vec<(&str, Ty)> = names.iter().copied().zip(ts.iter().cloned()).collect();
                        if ps.len() == ts.len() {
                            self.special(id, &generic, &sn, None, &ps, generic.clone(), full.clone());
                        }
                        if let ([t], false) = (ts.as_slice(), self.known(id, false, &format!("as_{sn}"))) {
                            self.special(id, &generic, &format!("as_{sn}"), Some(false), &[], Ty::path("core::option::Option", vec![refer(t.clone())]), format!("match §0 {{ {full}(v) => Some(v), _ => None }}"));
                        }
                    }
                }
                if !self.known(id, false, &format!("{sn}?")) {
                    self.special(id, &generic, &format!("{sn}?"), Some(false), &[], prim("bool"), format!("matches!(§0, {full} {{ .. }})"));
                }
            }
        }
    }

    /// Methods from the `impl` blocks of a type.
    fn methods(&mut self, id: usize, ty: &Ty, deref: bool) {
        let Ty::Path { name, .. } = ty else { return };
        let mut impls = self.w.impls(name);
        impls.sort_by_key(|i| i.trait_.is_some());
        for i in &impls {
            let Some(m) = self.w.matches(i, ty) else { continue };
            // Traits of the standard library are handled one by one
            let ufcs = match &i.trait_ {
                None => None,
                Some(t) if is_std(&t.name) => continue,
                Some(t) => match self.w.public(&t.name) {
                    Some(p) if t.args.is_empty() => Some(p.to_string()),
                    _ => continue,
                },
            };
            self.impl_methods(id, ty, deref, i, &m, ufcs);
        }
    }

    fn impl_methods(&mut self, id: usize, ty: &Ty, deref: bool, i: &Impl, m: &Subst, ufcs: Option<String>) {
        let Ty::Path { name, .. } = ty else { return };
        let Some((k, _)) = self.w.def(name) else { return };
        let short = self.classes[id].name.clone();
        let Ok(rust) = self.rust(ty, "'_") else { return };
        for item in i.items.iter().filter_map(|x| k.item(x)) {
            let Some(f) = k.function(item) else { continue };
            if ufcs.is_none() && item["visibility"] != "public" || !item["deprecation"].is_null() {
                continue;
            }
            let has_self = f.inputs.first().is_some_and(|i| i.0 == "self");
            if deref && !has_self || ufcs.is_some() && self.known(id, !has_self, &f.name) {
                continue;
            }
            if deref && self.names.contains(&format!("{:?} false {}", Some(id), method_name(&f.name, &f.output, true, f.inputs.len()))) {
                continue;
            }
            let path = match &ufcs {
                Some(t) => format!("<{rust} as {t}>::{}", raw(&f.name)),
                None => format!("<{rust}>::{}", raw(&f.name)),
            };
            // The names of lifetimes come from the `impl`, the types from this class
            let self_ty = i.for_.subst(m);
            let label = format!("{short}{}{}", if has_self { "#" } else { "." }, f.name);
            let c = Call { class: Some(id), self_ty: Some(self_ty), subst: m.clone(), generics: vec![&i.generics], path, deref, label };
            self.function(&f, &f.name, &c);
            let plain = f.generics.types.iter().all(|(g, _)| f.inputs.iter().any(|i| i.1.mentions(g)));
            if plain && f.output.std() == Some("Option") && f.name == "get" && f.inputs.len() == 2 && has_self {
                self.function(&f, "[]", &c);
            }
        }
    }

    fn traits(&mut self, id: usize, ty: &Ty, name: &str) {
        let Ok(rust) = self.rust(ty, "'_") else { return };
        let gen = match (ty, self.w.body(name)) {
            (Ty::Path { name, args, .. }, Some((k, _, b))) => Ty::Path { name: name.clone(), args: args.clone(), lts: k.generics(&b["generics"]).lifetimes },
            _ => return,
        };
        let string = Ty::string;
        let shown = self.w.has(ty, "Display");
        if shown {
            self.special(id, &gen, "to_s", Some(false), &[], string(), "::std::string::ToString::to_string".into());
        } else if self.known(id, false, "as_str") {
            self.special(id, &gen, "to_s", Some(false), &[], string(),  "§0.as_str().to_string()".into());
        }
        if self.w.has(ty, "Debug") {
            self.special(id, &gen, "inspect", Some(false), &[], string(),  "format!(\"{:?}\", §0)".into());
        }
        if self.w.has(ty, "Clone") {
            self.special(id, &gen, "dup", Some(false), &[], gen.clone(), "::std::clone::Clone::clone".into());
        }
        if self.w.has(ty, "PartialEq") {
            self.special(id, &gen, "==", Some(false), &[("other", refer(ty.clone()))], prim("bool"),  "(*§0 == *§1)".into());
        }
        if self.w.has(ty, "Ord") {
            self.special(id, &gen, "<=>", Some(false), &[("other", refer(ty.clone()))], Ty::path("core::cmp::Ordering", vec![]), "::std::cmp::Ord::cmp".into());
        }
        if self.w.has(ty, "Default") {
            let name = if self.known(id, true, "new") { "default" } else { "new" };
            self.special(id, &gen, name, None, &[], gen.clone(), format!("<{rust} as ::std::default::Default>::default"));
        }
        if let (true, Some(err)) = (!self.known(id, true, "parse"), self.w.assoc(ty, "FromStr", "Err")) {
            self.special(id, &gen, "parse", None, &[("text", Ty::str_ref())], Ty::path("core::result::Result", vec![gen.clone(), err]), format!("<{rust} as ::std::str::FromStr>::from_str"));
        }
        for i in self.w.impls(name) {
            let Some(b) = i.trait_.as_ref().filter(|b| b.name == "core::convert::From") else { continue };
            let (Some(m), Some(from)) = (self.w.matches(&i, ty), b.args.first()) else { continue };
            let from = from.subst(&m);
            if !self.is_local(&from) && i.generics.lifetimes.is_empty() {
                self.special(id, &gen, "from", None, &[("value", from)], gen.clone(), format!("<{rust} as ::std::convert::From<_>>::from"));
            }
        }
    }
}

const RESERVED: &[&str] = &["alias", "and", "begin", "break", "case", "class", "def", "do", "else", "elsif", "end", "ensure", "enum", "extern", "false", "for", "if", "in", "include", "loop", "macro", "module", "next", "nil", "not", "or", "private", "raise", "require", "rescue", "return", "self", "struct", "super", "then", "true", "unless", "until", "when", "while", "yield", "block"];

/// Names as a Ruby programmer expects them.
fn method_name(name: &str, out: &Ty, reads: bool, args: usize) -> String {
    if reads && *out == prim("bool") && name.starts_with(|c: char| c.is_alphabetic()) && !name.ends_with('?') {
        return format!("{}?", name.strip_prefix("is_").unwrap_or(name));
    }
    match name {
        "len" if reads && args == 1 => "size".into(),
        "iter" if reads && args == 1 => "to_a".into(),
        _ => name.into(),
    }
}

/// Propose bindings. `taken` are names of classes that Hesson has already.
pub fn generate(w: &World, krate: &str, taken: &HashSet<String>) -> Bindings {
    let mut g = Gen { w, krate: krate.into(), classes: vec![], index: HashMap::new(), groups: vec![], keys: HashMap::new(), names: HashSet::new(), skipped: BTreeMap::new() };
    let mut module = camel(krate);
    if taken.contains(&module) {
        module.push_str("Crate");
    }
    // The shortest path wins when two types have the same name
    let mut types = w.types.clone();
    types.sort_by_key(|t| w.public(t).map_or(9, |p| p.matches("::").count()));
    let mut seen = HashSet::new();
    for t in &types {
        let Some((k, _, b)) = w.body(t) else { continue };
        let gen = k.generics(&b["generics"]);
        if !gen.types.is_empty() || !gen.lifetimes.is_empty() || gen.consts {
            continue;
        }
        let last = t.rsplit("::").next().unwrap();
        if seen.insert(last.to_string()) {
            if let Err(e) = g.class(&Ty::path(t, vec![])) {
                g.skipped.insert(last.into(), e);
            }
        } else {
            g.skipped.insert(w.public(t).unwrap_or(t).trim_start_matches("::").into(), "another type has the same name".into());
        }
    }
    let mut i = 0;
    while i < g.classes.len() {
        g.class_methods(i);
        i += 1;
    }
    let mut names: HashMap<String, String> = HashMap::new();
    for (at, path, f) in &w.functions {
        let mut name = f.name.clone();
        let place = at[..at.len() - 1].join("_");
        // `url::form_urlencoded::parse` next to `Url.parse`
        let main = g.classes.iter().position(|c| c.name == module);
        if !place.is_empty() && (names.get(&name).is_some_and(|p| *p != place) || main.is_some_and(|c| g.known(c, true, &name))) {
            name = format!("{place}_{name}");
        }
        names.entry(name.clone()).or_insert(place);
        let rust: Vec<String> = path.split("::").map(raw).collect();
        let c = Call { class: None, self_ty: None, subst: Subst::new(), generics: vec![], path: rust.join("::"), deref: false, label: format!(".{}", at.join("::")) };
        g.function(f, &name, &c);
        while i < g.classes.len() {
            g.class_methods(i);
            i += 1;
        }
    }
    name_classes(&mut g.classes, &module, taken);
    let mut b = Bindings { krate: g.krate, module, classes: g.classes, groups: g.groups, skipped: g.skipped };
    b.reject_unreadable();
    b
}

/// `RequestBuilder<WithBody>` becomes `RequestBuilderWithBody` if there are several.
fn name_classes(classes: &mut [Class], module: &str, taken: &HashSet<String>) {
    let mut count: HashMap<String, usize> = HashMap::new();
    for c in classes.iter() {
        *count.entry(c.name.clone()).or_default() += 1;
    }
    let mut used = HashSet::new();
    let mut top = false;
    for c in classes.iter_mut() {
        let Ty::Path { args, .. } = &c.ty else { continue };
        let mut n = c.name.clone();
        if count[&c.name] > 1 {
            for a in args {
                a.map(&mut |t| {
                    match t {
                        Ty::Path { name, .. } => n.push_str(name.rsplit("::").next().unwrap()),
                        Ty::Prim(p) => n.push_str(&camel(p)),
                        _ => {}
                    }
                    None
                });
            }
        }
        if n == module && !top && args.is_empty() {
            // The crate is named after its main type: `Regex.new`, `Regex::Match`
            top = true;
            c.name = n;
            continue;
        }
        if taken.contains(&n) {
            n = format!("Rust{n}");
        }
        let base = n.clone();
        let mut i = 1;
        while !used.insert(n.clone()) {
            i += 1;
            n = format!("{base}{i}");
        }
        c.name = format!("{module}::{n}");
    }
}

/// A method and one of its alternatives.
pub type Candidate = (usize, usize);

impl Bindings {
    fn names(&self, s: &str) -> String {
        let mut out = String::new();
        let mut rest = s;
        while let Some(i) = rest.find('\u{1}') {
            out.push_str(&rest[..i]);
            let j = rest.find('\u{2}').unwrap();
            out.push_str(&self.classes[rest[i + 1..j].parse::<usize>().unwrap()].name);
            rest = &rest[j + 1..];
        }
        out + rest
    }

    fn def(&self, g: &Group, a: &Alt, glue: &str) -> String {
        let own = if g.is_static { "self." } else { "" };
        format!("extern def {own}{}{} = \"bind_{}::{glue}({})\"", g.name, self.names(&a.sig), self.krate, a.call)
    }

    /// A name that Hesson cannot parse must not spoil the rest.
    fn reject_unreadable(&mut self) {
        let bad: Vec<usize> = (0..self.groups.len()).filter(|i| {
            let g = &self.groups[*i];
            let text = format!("extern class X = \"y\"\n  {}\nend\n", self.def(g, &g.alts[0], "f"));
            let mut sm = hesson_syntax::SourceMap::default();
            let f = sm.add("binding", &text, true, None);
            hesson_syntax::parser::parse_file(&sm, f).is_err()
        }).collect();
        for i in bad {
            self.groups[i].alts.iter_mut().for_each(|a| a.ok = false);
        }
    }

    /// The Rust functions to check, and the line where each begins.
    pub fn candidates(&self) -> (String, Vec<(u32, Candidate)>) {
        let mut out = String::from(HEADER);
        let mut lines = vec![];
        let mut n = out.lines().count() as u32 + 1;
        for (i, g) in self.groups.iter().enumerate() {
            for (j, a) in g.alts.iter().enumerate().filter(|a| a.1.ok) {
                lines.push((n, (i, j)));
                let text = format!("#[track_caller]\npub fn f{i}_{j}{}", a.glue);
                n += text.lines().count() as u32;
                out.push_str(&text);
            }
        }
        (out, lines)
    }

    pub fn reject(&mut self, id: Candidate) {
        self.groups[id.0].alts[id.1].ok = false;
    }

    /// Hesson declarations and the Rust behind them.
    pub fn render(&self) -> (String, String) {
        let mut rust = String::from(HEADER);
        let mut used = HashSet::new();
        let mut per: BTreeMap<Option<usize>, Vec<String>> = BTreeMap::new();
        let mut lost: BTreeSet<String> = BTreeSet::new();
        for g in &self.groups {
            let own = g.class.map(|c| self.classes[c].name.as_str());
            let Some(a) = g.alts.iter().find(|a| a.ok) else {
                lost.insert(format!("{}{}{}", own.unwrap_or(&self.module), if g.is_static { "." } else { "#" }, g.name));
                continue;
            };
            let plain: String = g.name.chars().map(|c| match c {
                '?' => "_q".to_string(),
                '=' => "_eq".into(),
                '[' => "at".into(),
                ']' | '<' | '>' => String::new(),
                c => c.into(),
            }).collect();
            let base = match own {
                Some(c) => format!("{}_{}", snake(c.rsplit("::").next().unwrap()), plain.trim_start_matches('_')),
                None => plain,
            };
            let mut f = raw(&base);
            let mut n = 1;
            while !used.insert(f.clone()) {
                n += 1;
                f = format!("{base}_{n}");
            }
            write!(rust, "#[track_caller]\npub fn {f}{}", a.glue).unwrap();
            let docs = summary(&g.docs);
            let v = per.entry(g.class).or_default();
            if !docs.is_empty() {
                v.push(format!("# {docs}"));
            }
            v.push(self.def(g, a, &f));
        }
        lost.retain(|l| !self.groups.iter().any(|g| g.alts.iter().any(|a| a.ok) && *l == format!("{}{}{}", g.class.map_or(self.module.as_str(), |c| &self.classes[c].name), if g.is_static { "." } else { "#" }, g.name)));

        let top = self.classes.iter().position(|c| c.name == self.module);
        let mut hsn = format!("# Bindings for the crate `{}`, generated by hsn. Do not edit.\n", self.krate);
        // `rusqlite` exports hundreds of C functions
        let is_unsafe = self.skipped.values().filter(|w| *w == "it is unsafe").count();
        if is_unsafe > 0 {
            writeln!(hsn, "# Left out: {is_unsafe} unsafe functions").unwrap();
        }
        for (n, why) in self.skipped.iter().filter(|s| s.1 != "it is unsafe") {
            writeln!(hsn, "# Left out: {} ({why})", n.replace(['\u{1}', '\u{2}'], "")).unwrap();
        }
        for n in &lost {
            writeln!(hsn, "# Left out: {n} (no parameter types fit)").unwrap();
        }
        let decl = |c: &Class| -> String {
            let docs = summary(&c.docs);
            let docs = if docs.is_empty() { String::new() } else { format!("# {docs}\n") };
            format!("{docs}extern class {} = \"rt::Foreign<{}>\"\n", c.name.rsplit("::").next().unwrap(), c.rust)
        };
        let indent = |s: &str| s.lines().map(|l| format!("  {l}\n")).collect::<String>();
        match top {
            Some(t) => hsn.push_str(&decl(&self.classes[t])),
            None => writeln!(hsn, "module {}", self.module).unwrap(),
        }
        for key in BTreeSet::from([top, None]) {
            hsn.push_str(&indent(&per.get(&key).map(|v| v.join("\n")).unwrap_or_default()));
        }
        for (i, c) in self.classes.iter().enumerate().filter(|(i, _)| Some(*i) != top) {
            let body = per.get(&Some(i)).map(|v| v.join("\n")).unwrap_or_default();
            hsn.push_str(&indent(&format!("{}{}end\n", decl(c), indent(&body))));
        }
        hsn.push_str("end\n");
        (hsn, rust)
    }

    pub fn count(&self) -> usize {
        self.groups.iter().filter(|g| g.alts.iter().any(|a| a.ok)).count()
    }
}

const HEADER: &str = "// Generated by hsn. Do not edit.\n#![allow(warnings)]\nuse hesson_std as rt;\n";
