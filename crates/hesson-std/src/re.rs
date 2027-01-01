//! `Regexp` and `MatchData`, on top of the `regex` crate.
use crate::pattern::translate;
use crate::{error, Array, Str};
use regex::{Captures, Regex};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

#[derive(Clone)]
pub struct Regexp(Rc<Inner>);

struct Inner {
    re: Regex,
    source: Str,
    flags: Str,
}

thread_local!(static LITERALS: RefCell<HashMap<(Str, Str), Regexp>> = RefCell::new(HashMap::new()));

/// Before a thread ends, while it may still touch objects
pub(crate) fn forget() {
    let _old = LITERALS.with(|l| l.take());
}

impl crate::parallel::Carry for Regexp {
    fn carry(&self, _: &mut crate::parallel::Memo) -> Self {
        Regexp(Rc::new(Inner { re: self.0.re.clone(), source: self.0.source.separate(), flags: self.0.flags.separate() }))
    }
}

impl Regexp {
    #[track_caller]
    pub fn new(source: Str, flags: Str) -> Regexp {
        match Regex::new(&translate(&source, &flags)) {
            Ok(re) => Regexp(Rc::new(Inner { re, source, flags })),
            Err(e) => {
                // The last line says what is wrong; the ones before it draw our version of the pattern
                let text = e.to_string();
                let why = text.lines().last().unwrap_or("").trim_start_matches("error: ").to_string();
                error("RegexpError", format!("{why}: /{source}/"))
            }
        }
    }
    /// A `/literal/`, which is compiled only once.
    #[track_caller]
    pub fn literal(source: Str, flags: Str) -> Regexp {
        let key = (source, flags);
        if let Some(r) = LITERALS.with(|l| l.borrow().get(&key).cloned()) {
            return r;
        }
        let r = Regexp::new(key.0.clone(), key.1.clone());
        LITERALS.with(|l| {
            let mut l = l.borrow_mut();
            // `/#{word}/` can give a new pattern every time
            if l.len() > 500 {
                l.clear();
            }
            l.insert(key, r.clone());
        });
        r
    }
    pub fn escape(text: &str) -> Str {
        Str::from(regex::escape(text))
    }
    pub fn source(&self) -> Str {
        self.0.source.clone()
    }
    pub fn flags(&self) -> Str {
        self.0.flags.clone()
    }
    pub fn groups(&self) -> i64 {
        self.0.re.captures_len() as i64 - 1
    }
    pub fn names(&self) -> Array<Str> {
        Array::from(self.0.re.capture_names().flatten().map(Str::from).collect::<Vec<_>>())
    }
    pub fn is_match(&self, text: &str) -> bool {
        self.0.re.is_match(text)
    }
    pub fn find(&self, text: &Str, from: i64) -> Option<Match> {
        let from = if from < 0 { from + text.size() } else { from };
        let at = match usize::try_from(from).ok()? {
            0 => 0,
            n => text.char_indices().map(|c| c.0).chain([text.len()]).nth(n)?,
        };
        self.0.re.captures_at(text, at).map(|c| Match::new(self, text, &c))
    }
    pub fn all(&self, text: &Str) -> Array<Match> {
        Array::from(self.0.re.captures_iter(text).map(|c| Match::new(self, text, &c)).collect::<Vec<_>>())
    }
    /// The text of every match, without its groups.
    pub fn texts(&self, text: &str) -> Array<Str> {
        Array::from(self.0.re.find_iter(text).map(|m| Str::from(m.as_str())).collect::<Vec<_>>())
    }
    /// `with` may refer to groups as `\1`, `\0` and `\k<name>`.
    pub fn replace(&self, text: &str, with: &str, limit: i64) -> Str {
        let out = self.0.re.replacen(text, limit as usize, |c: &Captures| {
            let mut out = String::new();
            let mut rest = with;
            while let Some(i) = rest.find('\\') {
                out.push_str(&rest[..i]);
                rest = &rest[i + 1..];
                let next = rest.chars().next();
                if let Some(d) = next.and_then(|c| c.to_digit(10)) {
                    out.push_str(c.get(d as usize).map_or("", |m| m.as_str()));
                    rest = &rest[1..];
                } else if let Some((name, after)) = rest.strip_prefix("k<").and_then(|r| r.split_once('>')) {
                    out.push_str(c.name(name).map_or("", |m| m.as_str()));
                    rest = after;
                } else if next == Some('\\') {
                    out.push('\\');
                    rest = &rest[1..];
                } else {
                    out.push('\\');
                }
            }
            out + rest
        });
        Str::from(&*out)
    }
    pub fn split(&self, text: &str, limit: i64) -> Array<Str> {
        if text.is_empty() {
            return Array::from(vec![]);
        }
        let mut out = vec![];
        let mut from = 0;
        for c in self.0.re.captures_iter(text) {
            let m = c.get(0).unwrap();
            if limit > 0 && out.len() as i64 >= limit - 1 {
                break;
            }
            // `"abc".split(//)` gives the letters, without empty parts around them
            if m.is_empty() && (m.start() == 0 || m.start() == text.len()) {
                continue;
            }
            out.push(Str::from(&text[from..m.start()]));
            out.extend(c.iter().skip(1).flatten().map(|g| Str::from(g.as_str())));
            from = m.end();
        }
        out.push(Str::from(&text[from..]));
        if limit == 0 {
            while out.last().is_some_and(|s| s.is_empty()) {
                out.pop();
            }
        }
        Array::from(out)
    }
}

/// One match. It keeps the text, so that `pre_match` and `begin` can be worked out later.
#[derive(Clone)]
pub struct Match(Rc<Found>);

struct Found {
    text: Str,
    by: Regexp,
    groups: Vec<Option<(usize, usize)>>,
}

impl Match {
    fn new(by: &Regexp, text: &Str, c: &Captures) -> Match {
        Match(Rc::new(Found { text: text.clone(), by: by.clone(), groups: c.iter().map(|g| g.map(|g| (g.start(), g.end()))).collect() }))
    }
    fn range(&self, i: i64) -> Option<(usize, usize)> {
        let i = if i < 0 { i + self.size() } else { i };
        *self.0.groups.get(usize::try_from(i).ok()?)?
    }
    pub fn size(&self) -> i64 {
        self.0.groups.len() as i64
    }
    pub fn at(&self, i: i64) -> Option<Str> {
        self.range(i).map(|(a, b)| Str::from(&self.0.text[a..b]))
    }
    #[track_caller]
    pub fn index(&self, i: i64) -> Str {
        match self.at(i) {
            Some(s) => s,
            None if i.abs() < self.size() => error("IndexError", format!("group {i} is not part of this match; `[{i}]?` gives nil then")),
            None => error("IndexError", format!("there is no group {i} in /{}/", self.0.by.source())),
        }
    }
    #[track_caller]
    fn number(&self, name: &str) -> i64 {
        match self.0.by.0.re.capture_names().position(|n| n == Some(name)) {
            Some(i) => i as i64,
            None => error("IndexError", format!("there is no group {name} in /{}/", self.0.by.source())),
        }
    }
    #[track_caller]
    pub fn at_name(&self, name: &str) -> Option<Str> {
        self.at(self.number(name))
    }
    #[track_caller]
    pub fn named(&self, name: &str) -> Str {
        match self.at_name(name) {
            Some(s) => s,
            None => error("IndexError", format!("group {name} is not part of this match; `[{name:?}]?` gives nil then")),
        }
    }
    pub fn before(&self) -> Str {
        Str::from(&self.0.text[..self.0.groups[0].unwrap().0])
    }
    pub fn after(&self) -> Str {
        Str::from(&self.0.text[self.0.groups[0].unwrap().1..])
    }
    pub fn start(&self, i: i64) -> Option<i64> {
        self.range(i).map(|r| self.0.text[..r.0].chars().count() as i64)
    }
    pub fn end(&self, i: i64) -> Option<i64> {
        self.range(i).map(|r| self.0.text[..r.1].chars().count() as i64)
    }
    pub fn regexp(&self) -> Regexp {
        self.0.by.clone()
    }
}

/// Puts `with[i]` in the place of match `i`.
pub fn replace_matches(text: &Str, found: &Array<Match>, with: &Array<Str>) -> Str {
    let mut out = String::with_capacity(text.len());
    let mut from = 0;
    for (m, w) in found.iter().zip(with.iter()) {
        let (a, b) = m.0.groups[0].unwrap();
        out.push_str(&text[from..a]);
        out.push_str(&w);
        from = b;
    }
    out.push_str(&text[from..]);
    Str::from(out)
}
