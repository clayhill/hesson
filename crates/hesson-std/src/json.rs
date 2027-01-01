//! `JSON::Value`, read with `serde_json`.
use crate::{error, Array, Hash, Str};
use serde::de::{Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};

/// Lists and objects are ordinary Hesson ones, so `as_a` and `as_h` do not copy.
#[derive(Clone, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(Str),
    List(Array<Json>),
    Object(Hash<Str, Json>),
}

impl crate::parallel::Carry for Json {
    fn carry(&self, m: &mut crate::parallel::Memo) -> Self {
        match self {
            Json::Str(s) => Json::Str(s.carry(m)),
            Json::List(l) => Json::List(l.carry(m)),
            Json::Object(o) => Json::Object(o.carry(m)),
            simple => simple.clone(),
        }
    }
}

struct Read;

impl<'de> Visitor<'de> for Read {
    type Value = Json;
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("a JSON value")
    }
    fn visit_unit<E>(self) -> Result<Json, E> {
        Ok(Json::Null)
    }
    fn visit_bool<E>(self, b: bool) -> Result<Json, E> {
        Ok(Json::Bool(b))
    }
    fn visit_i64<E>(self, i: i64) -> Result<Json, E> {
        Ok(Json::Int(i))
    }
    fn visit_u64<E>(self, i: u64) -> Result<Json, E> {
        // An Int has 64 bits, one of them for the sign
        Ok(i64::try_from(i).map_or(Json::Float(i as f64), Json::Int))
    }
    fn visit_f64<E>(self, f: f64) -> Result<Json, E> {
        Ok(Json::Float(f))
    }
    fn visit_str<E>(self, s: &str) -> Result<Json, E> {
        Ok(Json::Str(Str::from(s)))
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut a: A) -> Result<Json, A::Error> {
        let mut v = vec![];
        while let Some(x) = a.next_element()? {
            v.push(x);
        }
        Ok(Json::List(Array::from(v)))
    }
    fn visit_map<A: MapAccess<'de>>(self, mut a: A) -> Result<Json, A::Error> {
        let h = Hash::new();
        while let Some((k, v)) = a.next_entry::<String, Json>()? {
            h.set(Str::from(k), v);
        }
        Ok(Json::Object(h))
    }
}

impl<'de> Deserialize<'de> for Json {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Json, D::Error> {
        d.deserialize_any(Read)
    }
}

impl Json {
    #[track_caller]
    pub fn parse(text: &str) -> Json {
        match serde_json::from_str(text) {
            Ok(v) => v,
            Err(e) => error("RuntimeError", e.to_string()),
        }
    }
    /// What it is, for error messages.
    pub fn kind(&self) -> Str {
        Str::lit(match self {
            Json::Null => "null",
            Json::Bool(_) => "true or false",
            Json::Int(_) | Json::Float(_) => "a number",
            Json::Str(_) => "a string",
            Json::List(_) => "a list",
            Json::Object(_) => "an object",
        })
    }
    pub fn is_null(&self) -> bool {
        matches!(self, Json::Null)
    }
    pub fn as_bool(&self) -> Option<bool> {
        if let Json::Bool(b) = self { Some(*b) } else { None }
    }
    pub fn as_int(&self) -> Option<i64> {
        if let Json::Int(i) = self { Some(*i) } else { None }
    }
    pub fn as_float(&self) -> Option<f64> {
        match self {
            Json::Int(i) => Some(*i as f64),
            Json::Float(f) => Some(*f),
            _ => None,
        }
    }
    pub fn as_str(&self) -> Option<Str> {
        if let Json::Str(s) = self { Some(s.clone()) } else { None }
    }
    pub fn as_list(&self) -> Option<Array<Json>> {
        if let Json::List(a) = self { Some(a.clone()) } else { None }
    }
    pub fn as_object(&self) -> Option<Hash<Str, Json>> {
        if let Json::Object(h) = self { Some(h.clone()) } else { None }
    }
}

pub fn quote(s: &str) -> Str {
    Str::from(serde_json::to_string(s).unwrap())
}

/// Lays out JSON over several lines, as Ruby's `JSON.pretty_generate` does.
pub fn pretty(json: &str) -> Str {
    let mut out = String::new();
    let mut depth = 0;
    let mut quoted = false;
    let mut chars = json.chars().peekable();
    let line = |out: &mut String, depth: usize| {
        out.push('\n');
        out.push_str(&"  ".repeat(depth));
    };
    while let Some(c) = chars.next() {
        if quoted {
            out.push(c);
            match c {
                '\\' => out.extend(chars.next()),
                '"' => quoted = false,
                _ => {}
            }
            continue;
        }
        match c {
            '"' => {
                quoted = true;
                out.push(c);
            }
            '{' | '[' => {
                out.push(c);
                if matches!(chars.peek(), Some('}' | ']')) {
                    out.extend(chars.next());
                } else {
                    depth += 1;
                    line(&mut out, depth);
                }
            }
            '}' | ']' => {
                depth -= 1;
                line(&mut out, depth);
                out.push(c);
            }
            ',' => {
                out.push(c);
                line(&mut out, depth);
            }
            ':' => out.push_str(": "),
            c => out.push(c),
        }
    }
    Str::from(out)
}
