//! The crates at hand: which types are public, and what they implement.
use crate::api::{is_std, Bound, Function, Impl, Krate, Ty};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

pub type Subst = HashMap<String, Ty>;

pub struct World {
    /// The crate itself comes first, then crates whose types it exports
    krates: Vec<Krate>,
    /// Name to use for a type or trait, by the place of its definition
    public: HashMap<String, String>,
    /// Canonical names of public types in the first crate
    pub types: Vec<String>,
    /// Module path, canonical path and declaration of free functions
    pub functions: Vec<(Vec<String>, String, Function)>,
    /// Crates that the first one exports as a module, by their own name
    pub exported: Vec<(String, String)>,
}

fn depth(p: &str) -> usize {
    p.matches("::").count()
}

impl World {
    /// `name` is what the program calls the crate.
    pub fn new(name: &str, json: &str) -> Result<World, String> {
        let k = Krate::parse(json)?;
        let mut w = World { krates: vec![], public: HashMap::new(), types: vec![], functions: vec![], exported: vec![] };
        w.walk(&k, k.root(), &format!("::{name}"), &mut HashSet::new(), true);
        w.functions.sort_by_key(|f| f.0.len());
        w.krates.push(k);
        Ok(w)
    }

    /// Add a crate from `exported`.
    pub fn add(&mut self, path: &str, json: &str) -> Result<(), String> {
        let k = Krate::parse(json)?;
        self.walk(&k, k.root(), path, &mut HashSet::new(), false);
        self.krates.push(k);
        Ok(())
    }

    fn walk(&mut self, k: &Krate, module: &Value, prefix: &str, seen: &mut HashSet<String>, main: bool) {
        // The same module can be reached under several names, but not through itself
        let key = module["id"].to_string();
        if !seen.insert(key.clone()) {
            return;
        }
        let list = module["inner"]["module"]["items"].as_array().cloned().unwrap_or_default();
        for id in &list {
            let Some(item) = k.item(id) else { continue };
            if item["visibility"] != "public" {
                continue;
            }
            let (target, tid, name) = match item["inner"].get("use") {
                Some(u) if u["is_glob"] == true => {
                    if let Some(m) = k.item(&u["id"]).filter(|m| m["inner"].get("module").is_some()) {
                        self.walk(k, m, prefix, seen, main);
                    }
                    continue;
                }
                Some(u) => (k.item(&u["id"]), &u["id"], u["name"].as_str().unwrap_or("")),
                None => (Some(item), id, item["name"].as_str().unwrap_or("")),
            };
            let path = format!("{prefix}::{name}");
            let kind = target.and_then(|t| t["inner"].as_object()?.keys().next().cloned()).unwrap_or_else(|| k.path_kind(tid).to_string());
            match kind.as_str() {
                "module" => match target {
                    Some(m) => self.walk(k, m, &path, seen, main),
                    None => self.exported.extend(k.canonical(tid).filter(|c| !c.contains("::") && !is_std(c)).map(|c| (c, path))),
                },
                "function" => {
                    if let Some(f) = target.and_then(|t| k.function(t)) {
                        let at: Vec<String> = path.split("::").skip(2).map(String::from).collect();
                        let same = |o: &(Vec<String>, String, Function)| o.2.id == f.id;
                        match self.functions.iter_mut().find(|o| same(o)) {
                            Some(o) if o.0.len() > at.len() => *o = (at, path, f),
                            Some(_) => {}
                            None => self.functions.push((at, path, f)),
                        }
                    }
                }
                "struct" | "enum" | "union" | "trait" => {
                    let Some(c) = k.canonical(tid) else { continue };
                    if is_std(&c) {
                        continue;
                    }
                    if main && kind != "trait" && !self.types.contains(&c) {
                        self.types.push(c.clone());
                    }
                    let old = self.public.entry(c).or_insert_with(|| path.clone());
                    if depth(&path) < depth(old) {
                        *old = path;
                    }
                }
                _ => {}
            }
        }
        seen.remove(&key);
    }

    pub fn public(&self, canonical: &str) -> Option<&str> {
        self.public.get(canonical).map(String::as_str)
    }

    pub fn def(&self, canonical: &str) -> Option<(&Krate, &Value)> {
        self.krates.iter().find_map(|k| Some((k, k.by_path(canonical)?)))
    }

    /// The body of a struct, enum, union or trait.
    pub fn body(&self, canonical: &str) -> Option<(&Krate, &str, &Value)> {
        let (k, d) = self.def(canonical)?;
        let (kind, v) = d["inner"].as_object()?.iter().next()?;
        Some((k, kind.as_str(), v))
    }

    pub fn has_lifetimes(&self, t: &Ty) -> bool {
        t.any(&mut |t| match t {
            Ty::Path { name, lts, .. } => !lts.is_empty() || self.body(name).is_some_and(|(k, _, b)| !k.generics(&b["generics"]).lifetimes.is_empty()),
            Ty::Ref { .. } => true,
            _ => false,
        })
    }

    pub fn impls(&self, canonical: &str) -> Vec<Impl> {
        let Some((k, _, b)) = self.body(canonical) else { return vec![] };
        b["impls"].as_array().into_iter().flatten().filter_map(|id| k.impl_(id)).filter(|i| !i.negative && !i.blanket && !i.synthetic).collect()
    }

    pub fn implementors(&self, trait_: &str) -> Vec<Impl> {
        let Some((k, "trait", b)) = self.body(trait_) else { return vec![] };
        b["implementations"].as_array().into_iter().flatten().filter_map(|id| k.impl_(id)).filter(|i| !i.negative).collect()
    }

    /// Does an `impl` apply to this type? Returns its type parameters.
    pub fn matches(&self, i: &Impl, t: &Ty) -> Option<Subst> {
        let mut m = Subst::new();
        if !unify(&i.for_, t, &mut m) {
            return None;
        }
        // A closure type decides the types in its bound: `F: FnMut(&Row) -> Result<T>`
        for (g, bounds) in &i.generics.bounds {
            let Ty::Fn(f) = g.subst(&m) else { continue };
            for b in bounds.iter().filter_map(|b| b.func.as_ref()) {
                unify(&b.out, &f.out, &mut m);
            }
        }
        Some(m)
    }

    pub fn find_impl(&self, t: &Ty, trait_: &str) -> Option<(Impl, Subst)> {
        let Ty::Path { name, .. } = t else { return None };
        self.impls(name).into_iter().find_map(|i| {
            let hit = i.trait_.as_ref().is_some_and(|b| b.last() == trait_ && is_std(&b.name));
            let m = if hit { self.matches(&i, t) } else { None }?;
            // `impl<T: Clone> Clone for Response<T>`
            let holds = i.generics.bounds.iter().all(|(g, bounds)| match g.subst(&m) {
                t @ Ty::Path { .. } if t.std().is_none() => bounds.iter().all(|b| !matches!(b.last(), "Clone" | "Copy" | "Debug" | "Default" | "PartialEq") || self.has(&t, b.last())),
                _ => true,
            });
            if !holds {
                return None;
            }
            Some((i, m))
        })
    }
    pub fn has(&self, t: &Ty, trait_: &str) -> bool {
        self.find_impl(t, trait_).is_some()
    }
    /// An associated type of a standard trait.
    pub fn assoc(&self, t: &Ty, trait_: &str, name: &str) -> Option<Ty> {
        let (i, m) = self.find_impl(t, trait_)?;
        let Ty::Path { name: canonical, .. } = t else { return None };
        let (k, _) = self.def(canonical)?;
        i.items.iter().filter_map(|id| k.item(id)).find(|x| x["name"] == name).and_then(|x| Some(k.ty(x["inner"].get("assoc_type")?.get("type")?).subst(&m)))
    }

    /// Lifetime-free types of the first crate that implement a trait.
    pub fn local_implementors(&self, b: &Bound) -> Vec<Ty> {
        let mut v: Vec<Ty> = self.types.iter().filter_map(|c| {
            let (k, _, body) = self.body(c)?;
            let g = k.generics(&body["generics"]);
            let plain = g.types.is_empty() && g.lifetimes.is_empty() && !g.consts;
            (plain && self.impls(c).iter().any(|i| i.trait_.as_ref().is_some_and(|t| t.name == b.name))).then(|| Ty::path(c, vec![]))
        }).collect();
        v.truncate(4);
        v
    }
}

pub fn unify(pat: &Ty, t: &Ty, m: &mut Subst) -> bool {
    let all = |a: &[Ty], b: &[Ty], m: &mut Subst| a.len() == b.len() && a.iter().zip(b).all(|(a, b)| unify(a, b, m));
    match (pat, t) {
        (Ty::Gen(n), _) => match m.get(n) {
            Some(old) => old == t,
            None => {
                m.insert(n.clone(), t.clone());
                true
            }
        },
        (Ty::Path { name: a, args: x, .. }, Ty::Path { name: b, args: y, .. }) => a == b && all(x, y, m),
        (Ty::Ref { mutable: a, ty: x, .. }, Ty::Ref { mutable: b, ty: y, .. }) => a == b && unify(x, y, m),
        (Ty::Slice(a), Ty::Slice(b)) | (Ty::Array(a), Ty::Array(b)) => unify(a, b, m),
        (Ty::Tuple(a), Ty::Tuple(b)) => all(a, b, m),
        _ => pat == t,
    }
}
