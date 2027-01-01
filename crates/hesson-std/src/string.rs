use crate::{error, Array, Range};
use std::collections::HashSet;
use std::fmt;
use std::rc::Rc;

/// An immutable string. Literals do not allocate.
#[derive(Clone)]
pub struct Str(Repr);

#[derive(Clone)]
enum Repr {
    Lit(&'static str),
    Own(Rc<str>),
}

impl Str {
    #[inline]
    pub const fn lit(s: &'static str) -> Str {
        Str(Repr::Lit(s))
    }
    #[inline]
    pub fn as_str(&self) -> &str {
        match &self.0 {
            Repr::Lit(s) => s,
            Repr::Own(s) => s,
        }
    }
    /// A copy that shares nothing with this one
    pub(crate) fn separate(&self) -> Str {
        match &self.0 {
            Repr::Lit(s) => Str(Repr::Lit(s)),
            Repr::Own(s) => Str(Repr::Own(Rc::from(&**s))),
        }
    }
    pub fn size(&self) -> i64 {
        if self.is_ascii() { self.len() as i64 } else { self.chars().count() as i64 }
    }
    pub fn at(&self, i: i64) -> Option<Str> {
        let i = if i < 0 { i + self.size() } else { i };
        if i < 0 {
            return None;
        }
        self.chars().nth(i as usize).map(Str::from)
    }
    #[track_caller]
    pub fn index(&self, i: i64) -> Str {
        match self.at(i) {
            Some(s) => s,
            None => error("IndexError", format!("index {i} is outside a string of size {}", self.size())),
        }
    }
    pub fn sub(&self, start: i64, len: i64) -> Str {
        let n = self.size();
        let s = if start < 0 { start + n } else { start };
        if s < 0 || s > n || len <= 0 {
            return Str::lit("");
        }
        Str::from(self.chars().skip(s as usize).take(len as usize).collect::<String>())
    }
    pub fn slice(&self, r: Range) -> Str {
        let (a, b) = r.bounds(self.size());
        self.sub(a, b - a)
    }
    pub fn chars_a(&self) -> Array<Str> {
        Array::from(self.chars().map(Str::from).collect::<Vec<_>>())
    }
    pub fn split_a(&self, sep: &str) -> Array<Str> {
        let mut v: Vec<Str> = if sep.is_empty() {
            return self.chars_a();
        } else {
            self.as_str().split(sep).map(Str::from).collect()
        };
        // Ruby drops trailing empty parts
        while v.last().is_some_and(|s| s.is_empty()) {
            v.pop();
        }
        Array::from(v)
    }
    pub fn split_n(&self, sep: &str, limit: i64) -> Array<Str> {
        if limit == 0 || self.is_empty() {
            return self.split_a(sep);
        }
        let n = usize::try_from(limit).unwrap_or(usize::MAX);
        if sep.is_empty() {
            let mut v: Vec<Str> = self.chars().take(n - 1).map(Str::from).collect();
            v.push(Str::from(self.chars().skip(n - 1).collect::<String>()));
            return Array::from(v);
        }
        Array::from(self.as_str().splitn(n, sep).map(Str::from).collect::<Vec<_>>())
    }
    pub fn words(&self) -> Array<Str> {
        Array::from(self.split_whitespace().map(Str::from).collect::<Vec<_>>())
    }
    pub fn lines_a(&self) -> Array<Str> {
        Array::from(self.lines().map(Str::from).collect::<Vec<_>>())
    }
    pub fn capitalize(&self) -> Str {
        let mut c = self.chars();
        match c.next() {
            None => self.clone(),
            Some(f) => Str::from(f.to_uppercase().collect::<String>() + &c.as_str().to_lowercase()),
        }
    }
    pub fn swapcase(&self) -> Str {
        Str::from(self.chars().map(|c| if c.is_uppercase() { c.to_lowercase().to_string() } else { c.to_uppercase().to_string() }).collect::<String>())
    }
    #[track_caller]
    pub fn times(&self, n: i64) -> Str {
        if n < 0 {
            error("ArgumentError", "cannot repeat a string a negative number of times");
        }
        Str::from(self.repeat(n as usize))
    }
    /// side: -1 left-aligned text, 1 right-aligned, 0 centred
    pub fn pad(&self, width: i64, with: &str, side: i64) -> Str {
        let missing = (width - self.size()).max(0) as usize;
        if missing == 0 || with.is_empty() {
            return self.clone();
        }
        let fill = |n: usize| with.chars().cycle().take(n).collect::<String>();
        let left = match side { -1 => 0, 1 => missing, _ => missing / 2 };
        Str::from(format!("{}{}{}", fill(left), self.as_str(), fill(missing - left)))
    }
    pub fn find_at(&self, s: &str) -> Option<i64> {
        self.find(s).map(|b| self[..b].chars().count() as i64)
    }
    pub fn find_last(&self, s: &str) -> Option<i64> {
        self.rfind(s).map(|b| self[..b].chars().count() as i64)
    }
    fn number_prefix(&self, float: bool) -> String {
        let t = self.trim().replace('_', "");
        let mut out = String::new();
        let (mut dot, mut exp) = (false, false);
        let b: Vec<char> = t.chars().collect();
        for (i, &c) in b.iter().enumerate() {
            let next_digit = b.get(i + 1).is_some_and(|c| c.is_ascii_digit());
            let ok = c.is_ascii_digit()
                || ((c == '-' || c == '+') && (i == 0 || (exp && matches!(b[i - 1], 'e' | 'E'))))
                || (float && c == '.' && !dot && !exp && next_digit)
                || (float && (c == 'e' || c == 'E') && !exp && i > 0 && (next_digit || b.get(i + 1).is_some_and(|c| *c == '-' || *c == '+')));
            if !ok {
                break;
            }
            dot |= c == '.';
            exp |= c == 'e' || c == 'E';
            out.push(c);
        }
        out
    }
    /// Leading digits, or 0, as in Ruby.
    pub fn to_i(&self) -> i64 {
        self.number_prefix(false).parse().unwrap_or(0)
    }
    /// As much of a number in this base as the text starts with, or 0
    pub fn to_i_base(&self, base: i64) -> i64 {
        if !(2..=36).contains(&base) {
            error("ArgumentError", format!("invalid radix {base}"));
        }
        let s = self.trim_start().to_ascii_lowercase();
        let (neg, s) = match s.strip_prefix('-') {
            Some(r) => (true, r),
            None => (false, s.strip_prefix('+').unwrap_or(&s)),
        };
        let prefix = match base {
            2 => "0b",
            8 => "0o",
            16 => "0x",
            _ => "",
        };
        let mut n = 0i64;
        for d in s.strip_prefix(prefix).unwrap_or(s).chars().filter(|c| *c != '_').map_while(|c| c.to_digit(base as u32)) {
            n = n.checked_mul(base).and_then(|n| n.checked_add(d as i64)).unwrap_or_else(|| error("OverflowError", "the number is too large for Int"));
        }
        if neg { -n } else { n }
    }
    pub fn to_f(&self) -> f64 {
        self.number_prefix(true).parse().unwrap_or(0.0)
    }
    pub fn parse_i(&self) -> Option<i64> {
        self.trim().replace('_', "").parse().ok()
    }
    pub fn parse_f(&self) -> Option<f64> {
        let t = self.trim().replace('_', "");
        // Rust also accepts "inf" and "nan"
        if t.ends_with(|c: char| c.is_ascii_digit()) { t.parse().ok() } else { None }
    }
    /// `tr("a-y", "b-z")`
    pub fn tr(&self, from: &str, to: &str) -> Str {
        fn expand(s: &str) -> Vec<char> {
            let c: Vec<char> = s.chars().collect();
            let mut out = vec![];
            let mut i = 0;
            while i < c.len() {
                if i + 2 < c.len() && c[i + 1] == '-' {
                    out.extend(c[i]..=c[i + 2]);
                    i += 3;
                } else {
                    out.push(c[i]);
                    i += 1;
                }
            }
            out
        }
        let (neg, from) = if from.len() > 1 && from.starts_with('^') { (true, &from[1..]) } else { (false, from) };
        let (f, t) = (expand(from), expand(to));
        Str::from(self.chars().filter_map(|c| {
            let hit = f.iter().position(|x| *x == c);
            match (neg, hit) {
                (false, None) | (true, Some(_)) => Some(c),
                (false, Some(i)) => t.get(i).or(t.last()).copied(),
                (true, None) => t.last().copied(),
            }
        }).collect::<String>())
    }
    pub fn squeeze(&self) -> Str {
        let mut out = String::new();
        for c in self.chars() {
            if !out.ends_with(c) {
                out.push(c);
            }
        }
        Str::from(out)
    }
    pub fn inspect(&self) -> Str {
        let mut o = String::from("\"");
        for c in self.chars() {
            match c {
                '"' => o.push_str("\\\""),
                '\\' => o.push_str("\\\\"),
                '\n' => o.push_str("\\n"),
                '\t' => o.push_str("\\t"),
                '\r' => o.push_str("\\r"),
                '\x1b' => o.push_str("\\e"),
                c if c.is_control() => o.push_str(&format!("\\u{{{:x}}}", c as u32)),
                c => o.push(c),
            }
        }
        o.push('"');
        Str::from(o)
    }
    #[track_caller]
    pub fn ord(&self) -> i64 {
        match self.chars().next() {
            Some(c) => c as i64,
            None => error("ArgumentError", "empty string"),
        }
    }
}

#[track_caller]
pub fn chr(n: i64) -> Str {
    match u32::try_from(n).ok().and_then(char::from_u32) {
        Some(c) => Str::from(c),
        None => error("ArgumentError", format!("{n} is not a character")),
    }
}
pub fn join(parts: &Array<Str>, sep: &str) -> Str {
    let v: Vec<Str> = parts.to_vec();
    Str::from(v.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(sep))
}

impl std::ops::Deref for Str {
    type Target = str;
    #[inline]
    fn deref(&self) -> &str {
        self.as_str()
    }
}
impl From<String> for Str {
    fn from(s: String) -> Str {
        Str(Repr::Own(s.into()))
    }
}
impl From<&str> for Str {
    fn from(s: &str) -> Str {
        Str(Repr::Own(s.into()))
    }
}
/// Text is often read one character at a time, so the common ones take no memory.
static ASCII: [u8; 128] = {
    let mut t = [0; 128];
    let mut i = 0;
    while i < 128 {
        t[i] = i as u8;
        i += 1;
    }
    t
};
impl From<char> for Str {
    fn from(c: char) -> Str {
        match ASCII.get(c as usize..c as usize + 1).and_then(|b| std::str::from_utf8(b).ok()) {
            Some(s) => Str(Repr::Lit(s)),
            None => Str::from(c.encode_utf8(&mut [0; 4]) as &str),
        }
    }
}
impl PartialEq for Str {
    fn eq(&self, o: &Str) -> bool {
        self.as_str() == o.as_str()
    }
}
impl Eq for Str {}
impl PartialOrd for Str {
    fn partial_cmp(&self, o: &Str) -> Option<std::cmp::Ordering> {
        Some(self.cmp(o))
    }
}
impl Ord for Str {
    fn cmp(&self, o: &Str) -> std::cmp::Ordering {
        self.as_str().cmp(o.as_str())
    }
}
impl Str {
    /// The successor: the last letter or digit goes up by one and carries to the left.
    pub fn succ(&self) -> Str {
        let mut c: Vec<char> = self.as_str().chars().collect();
        let Some(mut i) = c.iter().rposition(|c| c.is_ascii_alphanumeric()) else {
            if let Some(l) = c.last_mut() {
                *l = char::from_u32(*l as u32 + 1).unwrap_or(*l);
            }
            return Str::from(c.into_iter().collect::<String>());
        };
        loop {
            let (next, more) = match c[i] {
                'z' => ('a', Some('a')),
                'Z' => ('A', Some('A')),
                '9' => ('0', Some('1')),
                x => ((x as u8 + 1) as char, None),
            };
            c[i] = next;
            let Some(more) = more else { break };
            match c[..i].iter().rposition(|c| c.is_ascii_alphanumeric()) {
                Some(j) => i = j,
                None => {
                    c.insert(i, more);
                    break;
                }
            }
        }
        Str::from(c.into_iter().collect::<String>())
    }
}
impl std::hash::Hash for Str {
    fn hash<H: std::hash::Hasher>(&self, h: &mut H) {
        self.as_str().hash(h)
    }
}
impl fmt::Display for Str {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.pad(self.as_str())
    }
}
impl fmt::Debug for Str {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), f)
    }
}

/// An interned name such as `:red`.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub struct Sym(pub &'static str);

thread_local!(static SYMS: std::cell::RefCell<HashSet<&'static str>> = std::cell::RefCell::new(HashSet::new()));

impl Sym {
    /// Symbols made at run time are kept for the life of the program.
    pub fn intern(s: &str) -> Sym {
        SYMS.with(|t| {
            let found = t.borrow().get(s).copied();
            Sym(found.unwrap_or_else(|| {
                let l: &'static str = Box::leak(s.to_string().into_boxed_str());
                t.borrow_mut().insert(l);
                l
            }))
        })
    }
}

/// An argument of `"%05.2f" % value`.
pub enum Value {
    Int(i64),
    Float(f64),
    Str(Str),
}

/// Supports flags `-`, `0`, `+`, width, precision, and `d i f s x o b e %`.
#[track_caller]
pub fn sprintf(f: &str, v: Vec<Value>) -> Str {
    let mut out = String::new();
    let mut it = f.chars().peekable();
    let mut v = v.into_iter();
    while let Some(c) = it.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        if it.peek() == Some(&'%') {
            it.next();
            out.push('%');
            continue;
        }
        let (mut left, mut zero, mut plus) = (false, false, false);
        while let Some(c) = it.next_if(|c| "-0+".contains(*c)) {
            match c {
                '-' => left = true,
                '0' => zero = true,
                _ => plus = true,
            }
        }
        let number = |it: &mut std::iter::Peekable<std::str::Chars>| {
            let mut n = None;
            while let Some(d) = it.next_if(|c| c.is_ascii_digit()) {
                n = Some(n.unwrap_or(0) * 10 + d as usize - '0' as usize);
            }
            n
        };
        let width = number(&mut it).unwrap_or(0);
        let prec = if it.next_if_eq(&'.').is_some() { Some(number(&mut it).unwrap_or(0)) } else { None };
        let Some(arg) = v.next() else { error("ArgumentError", "too few values for this format") };
        let kind = it.next().unwrap_or(' ');
        let (int, float) = match &arg {
            Value::Int(i) => (*i, *i as f64),
            Value::Float(f) => (*f as i64, *f),
            Value::Str(_) => (0, 0.0),
        };
        let mut s = match kind {
            's' => {
                let s = match &arg {
                    Value::Int(i) => i.to_string(),
                    Value::Float(f) => crate::float_to_s(*f).to_string(),
                    Value::Str(s) => s.to_string(),
                };
                match prec {
                    Some(p) => s.chars().take(p).collect(),
                    None => s,
                }
            }
            _ if matches!(arg, Value::Str(_)) => error("ArgumentError", format!("%{kind} needs a number")),
            'd' | 'i' => int.to_string(),
            'x' => format!("{int:x}"),
            'o' => format!("{int:o}"),
            'b' => format!("{int:b}"),
            'f' => format!("{float:.*}", prec.unwrap_or(6)),
            'e' => {
                // Rust writes 1.5e4, Ruby 1.5e+04
                let s = format!("{float:.*e}", prec.unwrap_or(6));
                match s.split_once('e') {
                    Some((m, x)) => match x.strip_prefix('-') {
                        Some(x) => format!("{m}e-{x:0>2}"),
                        None => format!("{m}e+{x:0>2}"),
                    },
                    None => s,
                }
            }
            _ => error("ArgumentError", format!("unknown format %{kind}")),
        };
        if plus && kind != 's' && !s.starts_with('-') {
            s.insert(0, '+');
        }
        let n = s.chars().count();
        if n >= width {
            out.push_str(&s);
        } else if left {
            out.push_str(&s);
            out.extend(std::iter::repeat_n(' ', width - n));
        } else if zero && kind != 's' {
            let sign = s.starts_with(['-', '+']) as usize;
            out.push_str(&s[..sign]);
            out.extend(std::iter::repeat_n('0', width - n));
            out.push_str(&s[sign..]);
        } else {
            out.extend(std::iter::repeat_n(' ', width - n));
            out.push_str(&s);
        }
    }
    Str::from(out)
}
