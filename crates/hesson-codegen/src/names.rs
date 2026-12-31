//! Turning Hesson names into Rust names.
use std::collections::{HashMap, HashSet};

/// Rust prelude names that a class must not shadow.
pub const TYPES: &[&str] = &[
    "Option", "Some", "None", "Result", "Ok", "Err", "Vec", "Box", "Rc", "String", "Fn", "FnMut", "FnOnce", "Clone", "Copy", "Drop", "Send",
    "Sync", "Sized", "Iterator", "Into", "From", "Default", "Eq", "Ord", "PartialEq", "PartialOrd", "Hash", "Debug", "ToString", "AsRef", "Self",
];
/// Methods the generated code relies on.
pub const METHODS: &[&str] = &["alloc", "new", "clone", "eq", "ne", "hash", "deref", "borrow", "into", "from", "try_into", "type_id"];

const KEYWORDS: &[&str] = &[
    "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern", "false", "fn", "for", "gen", "if", "impl",
    "in", "let", "loop", "match", "mod", "move", "mut", "pub", "ref", "return", "self", "Self", "static", "struct", "super", "trait", "true",
    "type", "unsafe", "use", "where", "while", "abstract", "become", "box", "do", "final", "macro", "override", "priv", "try", "typeof",
    "unsized", "virtual", "yield", "blk", "this", "rt",
];

pub fn ident(n: &str) -> String {
    if KEYWORDS.contains(&n) { format!("{n}_") } else if n == "_" { "_unused".into() } else { n.into() }
}

pub fn snake(s: &str) -> String {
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

pub fn method(n: &str) -> String {
    let op = match n {
        "+" => "add",
        "-" => "sub",
        "*" => "mul",
        "/" => "div",
        "%" => "rem",
        "**" => "pow",
        "==" => "equals",
        "===" => "case_eq",
        "=~" => "match_op",
        "<=>" => "compare",
        "<" => "lt",
        ">" => "gt",
        "<=" => "le",
        ">=" => "ge",
        "<<" => "push_op",
        ">>" => "shr",
        "&" => "and",
        "|" => "or",
        "^" => "xor",
        "~" => "invert",
        "-@" => "neg",
        "[]" => "index",
        "[]?" => "get",
        "[]=" => "set_index",
        _ => "",
    };
    if !op.is_empty() {
        return op.into();
    }
    if let Some(b) = n.strip_suffix('?') {
        return if b.starts_with("is_") || b.starts_with("has_") { b.into() } else { format!("is_{b}") };
    }
    if let Some(b) = n.strip_suffix('!') {
        return format!("{b}_bang");
    }
    if let Some(b) = n.strip_suffix('=') {
        return format!("set_{b}");
    }
    ident(n)
}

pub fn constant(n: &str) -> String {
    n.replace("::", "_").replace('@', "").to_uppercase()
}

/// Hands out unique names.
pub struct Names {
    taken: HashSet<String>,
    /// The number to try next, by name
    next: HashMap<String, usize>,
}

impl Names {
    pub fn new(reserved: &[&str]) -> Self {
        Names { taken: reserved.iter().map(|s| s.to_string()).collect(), next: HashMap::new() }
    }
    pub fn pick(&mut self, base: &str) -> String {
        if self.taken.insert(base.into()) {
            return base.into();
        }
        let i = self.next.entry(base.into()).or_insert(2);
        loop {
            let n = format!("{base}_{i}");
            *i += 1;
            if self.taken.insert(n.clone()) {
                return n;
            }
        }
    }
}
