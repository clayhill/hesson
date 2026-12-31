//! Reads the public API of crates from rustdoc's JSON output.
//!
//! The format is not stable, so this looks at values by name and gives up on a single
//! method, not on the whole crate, when something is not as expected.
use serde_json::Value;
use std::collections::{BTreeSet, HashMap};

/// A Rust type. Paths are the place where a type is defined, such as `core::option::Option`.
#[derive(Clone, Debug, PartialEq)]
pub enum Ty {
    Prim(String),
    Gen(String),
    /// Chosen by the block that the program passes
    Opaque(String),
    Path { name: String, args: Vec<Ty>, lts: Vec<String> },
    Ref { lt: Option<String>, mutable: bool, ty: Box<Ty> },
    Slice(Box<Ty>),
    Array(Box<Ty>),
    Tuple(Vec<Ty>),
    /// `dyn Trait`, by the path of the trait
    Dyn(String),
    Impl(Vec<Bound>),
    Fn(Box<FnTy>),
    Unknown(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct FnTy {
    pub kind: String,
    pub ins: Vec<Ty>,
    pub out: Ty,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Bound {
    pub name: String,
    pub args: Vec<Ty>,
    pub item: Option<Ty>,
    pub func: Option<FnTy>,
}

impl Ty {
    pub fn path(name: &str, args: Vec<Ty>) -> Ty {
        Ty::Path { name: name.into(), args, lts: vec![] }
    }
    pub fn string() -> Ty {
        Ty::path("alloc::string::String", vec![])
    }
    pub fn str_ref() -> Ty {
        Ty::Ref { lt: None, mutable: false, ty: Box::new(Ty::Prim("str".into())) }
    }
    /// The last part of the name of a type from the standard library
    pub fn std(&self) -> Option<&str> {
        match self {
            Ty::Path { name, .. } if is_std(name) => name.rsplit("::").next(),
            _ => None,
        }
    }
    pub fn map(&self, f: &mut dyn FnMut(&Ty) -> Option<Ty>) -> Ty {
        if let Some(t) = f(self) {
            return t;
        }
        let mut all = |v: &[Ty]| v.iter().map(|t| t.map(f)).collect::<Vec<_>>();
        match self {
            Ty::Path { name, args, lts } => Ty::Path { name: name.clone(), args: all(args), lts: lts.clone() },
            Ty::Tuple(v) => Ty::Tuple(all(v)),
            Ty::Ref { lt, mutable, ty } => Ty::Ref { lt: lt.clone(), mutable: *mutable, ty: Box::new(ty.map(f)) },
            Ty::Slice(t) => Ty::Slice(Box::new(t.map(f))),
            Ty::Array(t) => Ty::Array(Box::new(t.map(f))),
            Ty::Impl(bs) => Ty::Impl(bs.iter().map(|b| b.map(f)).collect()),
            Ty::Fn(x) => Ty::Fn(Box::new(FnTy { kind: x.kind.clone(), ins: x.ins.iter().map(|t| t.map(f)).collect(), out: x.out.map(f) })),
            t => t.clone(),
        }
    }
    pub fn any(&self, f: &mut dyn FnMut(&Ty) -> bool) -> bool {
        let mut hit = false;
        self.map(&mut |t| {
            hit |= f(t);
            None
        });
        hit
    }
    pub fn subst(&self, m: &HashMap<String, Ty>) -> Ty {
        self.map(&mut |t| if let Ty::Gen(n) = t { m.get(n).cloned() } else { None })
    }
    pub fn mentions(&self, g: &str) -> bool {
        self.any(&mut |t| matches!(t, Ty::Gen(n) if n == g))
    }
}

impl Bound {
    pub fn map(&self, f: &mut dyn FnMut(&Ty) -> Option<Ty>) -> Bound {
        Bound {
            name: self.name.clone(),
            args: self.args.iter().map(|t| t.map(f)).collect(),
            item: self.item.as_ref().map(|t| t.map(f)),
            func: self.func.as_ref().map(|x| FnTy { kind: x.kind.clone(), ins: x.ins.iter().map(|t| t.map(f)).collect(), out: x.out.map(f) }),
        }
    }
    pub fn last(&self) -> &str {
        self.name.rsplit("::").next().unwrap()
    }
}

pub fn is_std(path: &str) -> bool {
    matches!(path.split("::").next(), Some("core" | "alloc" | "std"))
}

#[derive(Clone, Default, Debug)]
pub struct Generics {
    /// Type parameters with their default
    pub types: Vec<(String, Option<Ty>)>,
    pub lifetimes: Vec<String>,
    pub consts: bool,
    /// Has bounds on lifetimes, such as `T: 'static` or `'a: 'b`
    pub outlives: bool,
    pub bounds: Vec<(Ty, Vec<Bound>)>,
}

pub struct Krate {
    json: Value,
    ids: HashMap<String, String>,
}

pub struct Function {
    pub id: String,
    pub name: String,
    pub docs: String,
    pub generics: Generics,
    pub inputs: Vec<(String, Ty)>,
    pub output: Ty,
    pub skip: Option<&'static str>,
}

pub struct Impl {
    pub for_: Ty,
    pub trait_: Option<Bound>,
    pub generics: Generics,
    pub negative: bool,
    pub blanket: bool,
    pub synthetic: bool,
    pub items: Vec<Value>,
}

fn text(v: &Value) -> Option<String> {
    v.as_str().map(String::from)
}

impl Krate {
    pub fn parse(json: &str) -> Result<Krate, String> {
        let json: Value = serde_json::from_str(json).map_err(|e| e.to_string())?;
        let paths = json["paths"].as_object().ok_or("this version of rustdoc is not supported")?;
        let ids = paths.iter().filter(|(_, p)| p["path"].is_array() && matches!(p["kind"].as_str(), Some("struct" | "enum" | "union" | "trait"))).map(|(id, p)| (p["path"].as_array().unwrap().iter().filter_map(|s| s.as_str()).collect::<Vec<_>>().join("::"), id.clone())).collect();
        Ok(Krate { json, ids })
    }

    pub fn item(&self, id: &Value) -> Option<&Value> {
        let v = &self.json["index"][id.to_string().trim_matches('"')];
        v.is_object().then_some(v)
    }
    pub fn root(&self) -> &Value {
        self.item(&self.json["root"]).unwrap_or(&Value::Null)
    }
    pub fn canonical(&self, id: &Value) -> Option<String> {
        let p = self.json["paths"][id.to_string().trim_matches('"')]["path"].as_array()?;
        Some(p.iter().filter_map(|s| s.as_str()).collect::<Vec<_>>().join("::"))
    }
    pub fn path_kind(&self, id: &Value) -> &str {
        self.json["paths"][id.to_string().trim_matches('"')]["kind"].as_str().unwrap_or("")
    }
    pub fn by_path(&self, path: &str) -> Option<&Value> {
        let id = self.ids.get(path)?;
        let v = &self.json["index"][id];
        v.is_object().then_some(v)
    }
    pub fn external_names(&self) -> BTreeSet<String> {
        self.json["external_crates"].as_object().into_iter().flatten().filter_map(|(_, c)| text(&c["name"])).collect()
    }

    pub fn ty(&self, t: &Value) -> Ty {
        let Some((k, v)) = t.as_object().and_then(|o| o.iter().next()) else {
            return if t.is_null() { Ty::Tuple(vec![]) } else { Ty::Unknown(t.to_string()) };
        };
        match k.as_str() {
            "primitive" => Ty::Prim(text(v).unwrap_or_default()),
            "generic" => Ty::Gen(text(v).unwrap_or_default()),
            "slice" => Ty::Slice(Box::new(self.ty(v))),
            "array" => Ty::Array(Box::new(self.ty(&v["type"]))),
            "tuple" => Ty::Tuple(v.as_array().into_iter().flatten().map(|t| self.ty(t)).collect()),
            "borrowed_ref" => Ty::Ref { lt: text(&v["lifetime"]), mutable: v["is_mutable"] == true, ty: Box::new(self.ty(&v["type"])) },
            "impl_trait" => Ty::Impl(v.as_array().into_iter().flatten().filter_map(|b| self.bound(b)).collect()),
            "dyn_trait" => {
                let id = &v["traits"][0]["trait"]["id"];
                self.canonical(id).map_or(Ty::Unknown("a trait object".into()), Ty::Dyn)
            }
            "resolved_path" => self.path(v),
            "qualified_path" => Ty::Unknown("an associated type".into()),
            "raw_pointer" => Ty::Unknown("a raw pointer".into()),
            "function_pointer" => Ty::Unknown("a function pointer".into()),
            _ => Ty::Unknown(k.clone()),
        }
    }

    fn args(&self, v: &Value) -> (Vec<Ty>, Vec<String>) {
        let mut types = vec![];
        let mut lts = vec![];
        for a in v["angle_bracketed"]["args"].as_array().into_iter().flatten() {
            if let Some(l) = a.get("lifetime") {
                lts.extend(text(l));
            } else if let Some(t) = a.get("type") {
                types.push(self.ty(t));
            } else {
                types.push(Ty::Unknown("a constant".into()));
            }
        }
        (types, lts)
    }

    fn path(&self, v: &Value) -> Ty {
        let (args, lts) = self.args(&v["args"]);
        if let Some(a) = self.item(&v["id"]).and_then(|i| i["inner"].get("type_alias")) {
            let g = self.generics(&a["generics"]);
            let mut m = HashMap::new();
            for (i, (n, d)) in g.types.iter().enumerate() {
                if let Some(t) = args.get(i).cloned().or(d.clone()) {
                    m.insert(n.clone(), t);
                }
            }
            return self.ty(&a["type"]).subst(&m);
        }
        match self.canonical(&v["id"]) {
            Some(name) if name.starts_with("core::ffi::") => Ty::Prim(match name.rsplit("::").next().unwrap() {
                "c_char" | "c_schar" => "i8",
                "c_uchar" => "u8",
                "c_short" => "i16",
                "c_ushort" => "u16",
                "c_int" => "i32",
                "c_uint" => "u32",
                "c_longlong" => "i64",
                "c_ulonglong" => "u64",
                "c_double" => "f64",
                "c_float" => "f32",
                _ => return Ty::path(&name, vec![]),
            }.into()),
            Some(name) => Ty::Path { name, args, lts },
            None => Ty::Unknown(format!("the private type {}", v["path"].as_str().unwrap_or("?"))),
        }
    }

    fn bound(&self, b: &Value) -> Option<Bound> {
        self.trait_(&b.get("trait_bound")?["trait"])
    }

    pub fn trait_(&self, t: &Value) -> Option<Bound> {
        let name = self.canonical(&t["id"]).or_else(|| text(&t["path"]))?;
        let (args, _) = self.args(&t["args"]);
        let mut out = Bound { name, args, ..Bound::default() };
        for c in t["args"]["angle_bracketed"]["constraints"].as_array().into_iter().flatten() {
            if c["name"] == "Item" {
                out.item = c["binding"]["equality"].get("type").map(|t| self.ty(t));
            }
        }
        if let Some(p) = t["args"].get("parenthesized") {
            let ins = p["inputs"].as_array().into_iter().flatten().map(|t| self.ty(t)).collect();
            out.func = Some(FnTy { kind: out.last().to_string(), ins, out: self.ty(&p["output"]) });
        }
        Some(out)
    }

    pub fn generics(&self, g: &Value) -> Generics {
        let mut out = Generics::default();
        let outlives = |b: &Value| b.as_array().into_iter().flatten().any(|b| b.get("outlives").is_some());
        for p in g["params"].as_array().into_iter().flatten() {
            let name = text(&p["name"]).unwrap_or_default();
            if let Some(t) = p["kind"].get("type") {
                out.outlives |= outlives(&t["bounds"]);
                let bounds = t["bounds"].as_array().into_iter().flatten().filter_map(|b| self.bound(b)).collect();
                out.bounds.push((Ty::Gen(name.clone()), bounds));
                if t["is_synthetic"] != true {
                    let d = if t["default"].is_null() { None } else { Some(self.ty(&t["default"])) };
                    out.types.push((name, d));
                }
            } else if let Some(l) = p["kind"].get("lifetime") {
                out.outlives |= l["outlives"].as_array().is_some_and(|o| !o.is_empty());
                out.lifetimes.push(name);
            } else {
                out.consts = true;
            }
        }
        for w in g["where_predicates"].as_array().into_iter().flatten() {
            if let Some(b) = w.get("bound_predicate") {
                out.outlives |= outlives(&b["bounds"]);
                let bounds = b["bounds"].as_array().into_iter().flatten().filter_map(|b| self.bound(b)).collect();
                out.bounds.push((self.ty(&b["type"]), bounds));
            } else if w.get("lifetime_predicate").is_some() {
                out.outlives = true;
            }
        }
        out
    }

    pub fn function(&self, item: &Value) -> Option<Function> {
        let f = item["inner"].get("function")?;
        let h = &f["header"];
        Some(Function {
            id: item["id"].to_string(),
            name: text(&item["name"])?,
            docs: text(&item["docs"]).unwrap_or_default(),
            generics: self.generics(&f["generics"]),
            inputs: f["sig"]["inputs"].as_array().into_iter().flatten().map(|i| (text(&i[0]).unwrap_or_default(), self.ty(&i[1]))).collect(),
            output: self.ty(&f["sig"]["output"]),
            skip: if h["is_unsafe"] == true { Some("it is unsafe") } else if h["is_async"] == true { Some("it is async") } else { None },
        })
    }

    pub fn impl_(&self, id: &Value) -> Option<Impl> {
        let i = self.item(id)?["inner"].get("impl")?;
        Some(Impl {
            for_: self.ty(&i["for"]),
            trait_: if i["trait"].is_null() { None } else { Some(self.trait_(&i["trait"])?) },
            generics: self.generics(&i["generics"]),
            negative: i["is_negative"] == true,
            blanket: !i["blanket_impl"].is_null(),
            synthetic: i["is_synthetic"] == true,
            items: i["items"].as_array().cloned().unwrap_or_default(),
        })
    }
}
