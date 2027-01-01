//! Splits Ruby into tokens for `hsn convert`. It reads any text without complaints, and keeps
//! only what the rewrites need.
use std::collections::HashMap;
use std::ops::Range;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    /// Names, keywords included, and methods with `?` or `!`
    Ident,
    Const,
    IVar,
    Global,
    /// `:name`, also with quotes
    Symbol,
    /// `name:`
    Label,
    Num,
    Str,
    Regex,
    /// `?a`
    Char,
    /// `<<~EOS`, and the lines that belong to it
    Heredoc,
    Body,
    Comment,
    Op,
    /// The end of a line
    Line,
}

#[derive(Clone, Debug)]
pub struct Tok {
    pub kind: Kind,
    pub at: Range<usize>,
    /// Brackets and blocks around it. An opening and its closing one have the same depth
    pub depth: usize,
    /// It can be the end of a value, so a `/` after it divides
    pub value: bool,
}

const WORDS: &[&str] = &[
    "if", "unless", "elsif", "else", "while", "until", "when", "in", "case", "and", "or", "not", "return", "then", "do", "begin", "ensure", "rescue", "def", "class", "module", "yield",
    "for", "break", "next", "undef", "alias",
];

struct Lexer<'a> {
    s: &'a str,
    b: &'a [u8],
    i: usize,
    /// The main code first, and then that inside each string
    out: Vec<Vec<Tok>>,
    heredocs: Vec<(String, bool, bool)>,
}

/// The tokens of the file, and then those inside each `#{}`.
pub fn lex(s: &str) -> Vec<Vec<Tok>> {
    let mut l = Lexer { s, b: s.as_bytes(), i: 0, out: vec![vec![]], heredocs: vec![] };
    l.code(0, false);
    let mut out = l.out;
    for ts in &mut out {
        let mut depth = 0usize;
        for t in ts.iter_mut() {
            let op = if matches!(t.kind, Kind::Op) { &s[t.at.clone()] } else { "" };
            if matches!(op, ")" | "]" | "}") {
                depth = depth.saturating_sub(1);
            }
            t.depth = depth;
            if matches!(op, "(" | "[" | "{") {
                depth += 1;
            }
        }
    }
    let pairs = blocks(s, &out[0]);
    let mut change = vec![0i32; out[0].len() + 1];
    for (o, c) in &pairs {
        if &s[out[0][*o].at.clone()] != "{" {
            change[*o + 1] += 1;
            change[*c] -= 1;
        }
    }
    let mut more = 0;
    for (i, t) in out[0].iter_mut().enumerate() {
        more += change[i];
        t.depth += more.max(0) as usize;
    }
    out
}

impl Lexer<'_> {
    fn at(&self, n: usize) -> u8 {
        self.b.get(self.i + n).copied().unwrap_or(0)
    }
    fn word(&self, mut i: usize) -> usize {
        while self.b.get(i).is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_' || *c >= 128) {
            i += 1;
        }
        i
    }
    fn push(&mut self, to: usize, kind: Kind, lo: usize) {
        let text = &self.s[lo..self.i];
        let value = match kind {
            Kind::Ident => !WORDS.contains(&text),
            Kind::Op => matches!(text, ")" | "]" | "}"),
            Kind::Label | Kind::Line | Kind::Comment => false,
            _ => true,
        };
        self.out[to].push(Tok { kind, at: lo..self.i, depth: 0, value });
    }

    /// Up to the end, or to the `}` that ends a `#{`.
    fn code(&mut self, to: usize, nested: bool) {
        let mut braces = 0;
        while self.i < self.b.len() {
            let (lo, c) = (self.i, self.b[self.i]);
            let prev = self.out[to].last().cloned();
            let value = prev.as_ref().is_some_and(|p| p.value);
            let space = lo > 0 && self.b[lo - 1].is_ascii_whitespace();
            let word = prev.as_ref().is_some_and(|p| p.kind == Kind::Ident && p.value);
            let after_dot = prev.as_ref().is_some_and(|p| matches!(&self.s[p.at.clone()], "." | "&." | "def"));
            // `puts /x/` and `puts %w[a]`, but `a / b`
            let literal = !value || word && space && !self.at(1).is_ascii_whitespace() && self.at(1) != b'=';
            match c {
                b'\n' => {
                    self.i += 1;
                    // `list.` goes on below
                    if !prev.as_ref().is_some_and(|p| matches!(&self.s[p.at.clone()], "." | "&.")) {
                        self.push(to, Kind::Line, lo);
                    }
                    self.bodies(to);
                    if self.s[self.i..].starts_with("=begin") {
                        let lo = self.i;
                        self.i = self.s[lo..].find("\n=end").map_or(self.b.len(), |n| lo + n + 5);
                        while self.i < self.b.len() && self.b[self.i] != b'\n' {
                            self.i += 1;
                        }
                        self.push(to, Kind::Comment, lo);
                    }
                }
                b'\\' if self.at(1) == b'\n' => self.i += 2,
                c if c.is_ascii_whitespace() => self.i += 1,
                b'#' => {
                    while self.i < self.b.len() && self.b[self.i] != b'\n' {
                        self.i += 1;
                    }
                    self.push(to, Kind::Comment, lo);
                }
                b'=' if lo == 0 && self.s.starts_with("=begin") => {
                    self.i = self.s.find("\n=end").map_or(self.b.len(), |n| n + 5);
                    self.push(to, Kind::Comment, lo);
                }
                b'"' | b'`' if !after_dot => self.quoted(to, lo, c, c, true, Kind::Str),
                b'\'' => self.quoted(to, lo, c, c, false, Kind::Str),
                b'/' if literal && !after_dot => {
                    self.quoted(to, lo, b'/', b'/', true, Kind::Regex);
                    self.flags(to);
                }
                b'%' if literal && !after_dot && (self.at(1).is_ascii_punctuation() && !matches!(self.at(1), b'=') || matches!(self.at(1), b'w' | b'W' | b'i' | b'I' | b'q' | b'Q' | b'r' | b's' | b'x') && self.at(2).is_ascii_punctuation()) => {
                    let kind = self.at(1);
                    self.i += if kind.is_ascii_punctuation() { 1 } else { 2 };
                    let open = self.b[self.i];
                    let close = match open {
                        b'(' => b')',
                        b'[' => b']',
                        b'{' => b'}',
                        b'<' => b'>',
                        c => c,
                    };
                    let inner = !matches!(kind, b'w' | b'i' | b'q' | b's');
                    self.quoted(to, lo, open, close, inner, if kind == b'r' { Kind::Regex } else { Kind::Str });
                    if kind == b'r' {
                        self.flags(to);
                    }
                }
                b'<' if self.at(1) == b'<' && (literal || word) && self.heredoc(to, lo) => {}
                b'?' if !value && self.at(1) > 32 && !(self.at(2).is_ascii_alphanumeric() || self.at(2) == b'_') => {
                    self.i += if self.at(1) == b'\\' { 3 } else { 1 + self.s[lo + 1..].chars().next().map_or(1, char::len_utf8) };
                    self.push(to, Kind::Char, lo);
                }
                b':' if matches!(self.at(1), b'"' | b'\'') && !value => {
                    self.i += 1;
                    let q = self.b[self.i];
                    self.quoted(to, lo, q, q, q == b'"', Kind::Symbol);
                }
                b':' if self.at(1) != b':' && (self.at(1).is_ascii_alphabetic() || self.at(1) == b'_') && !(value && !space) => {
                    self.i = self.word(lo + 1);
                    if matches!(self.at(0), b'?' | b'!') || self.at(0) == b'=' && !matches!(self.at(1), b'>' | b'=' | b'~') {
                        self.i += 1;
                    }
                    self.push(to, Kind::Symbol, lo);
                }
                b':' if !value && !matches!(self.at(1), b':' | b' ' | b'\n') => {
                    self.i += 1;
                    let n = ["[]=", "[]", "<=>", "===", "==", "=~", "!=", "**", "<<", ">>", "<=", ">=", "+@", "-@"].iter().find(|o| self.s[self.i..].starts_with(**o)).map_or(1, |o| o.len());
                    self.i = (self.i + n).min(self.b.len());
                    while !self.s.is_char_boundary(self.i) {
                        self.i += 1;
                    }
                    self.push(to, Kind::Symbol, lo);
                }
                b'@' => {
                    self.i = self.word(lo + 1 + (self.at(1) == b'@') as usize);
                    self.push(to, Kind::IVar, lo);
                }
                b'$' => {
                    self.i = self.word(lo + 1);
                    if self.i == lo + 1 {
                        self.i += 1 + (self.at(1) == b'-') as usize;
                        self.i = self.i.min(self.b.len());
                    }
                    self.push(to, Kind::Global, lo);
                }
                b'0'..=b'9' => {
                    self.i = self.word(lo);
                    if self.at(0) == b'.' && self.at(1).is_ascii_digit() {
                        self.i = self.word(self.i + 1);
                    }
                    if self.s[lo..self.i].ends_with(['e', 'E']) && !self.s[lo..].starts_with("0x") && matches!(self.at(0), b'-' | b'+') {
                        self.i = self.word(self.i + 1);
                    }
                    self.push(to, Kind::Num, lo);
                }
                c if c.is_ascii_alphabetic() || c == b'_' || c >= 128 => {
                    self.i = self.word(lo);
                    if matches!(self.at(0), b'?' | b'!') && (self.at(1) != b'=' || self.at(2) == b'=') && !(self.at(0) == b'?' && self.at(1) == b':' && self.at(2) != b':') {
                        self.i += 1;
                    }
                    // `a ? b : c` has a space before its colon
                    let ternary = prev.as_ref().is_some_and(|p| &self.s[p.at.clone()] == "?");
                    if self.at(0) == b':' && self.at(1) != b':' && !after_dot && !ternary {
                        self.i += 1;
                        self.push(to, Kind::Label, lo);
                    } else {
                        let kind = if c.is_ascii_uppercase() { Kind::Const } else { Kind::Ident };
                        self.push(to, kind, lo);
                        if after_dot && !self.s[lo..self.i].starts_with("self") {
                            // `x.class`, `def print`
                            self.out[to].last_mut().unwrap().value = true;
                        }
                    }
                }
                _ => {
                    if nested && c == b'}' && braces == 0 {
                        return;
                    }
                    braces += (c == b'{') as i32 - (c == b'}') as i32;
                    const OPS: [&str; 33] = [
                        "<<=", ">>=", "**=", "&&=", "||=", "<=>", "===", "...", "::", "&.", "=>", "->", "==", "!=", "=~", "!~", "<=", ">=", "&&", "||", "<<", ">>", "**", "..", "+=", "-=", "*=", "/=", "%=", "|=", "&=", "^=", ";;",
                    ];
                    let n = OPS.iter().find(|o| self.s[lo..].starts_with(**o)).map_or(1, |o| o.len());
                    self.i += n;
                    self.push(to, Kind::Op, lo);
                }
            }
        }
    }

    fn flags(&mut self, to: usize) {
        while self.at(0).is_ascii_alphabetic() {
            self.i += 1;
        }
        self.out[to].last_mut().unwrap().at.end = self.i;
    }

    /// Text from the opening sign to the closing one.
    fn quoted(&mut self, to: usize, lo: usize, open: u8, close: u8, inner: bool, kind: Kind) {
        self.i += 1;
        let mut depth = 0;
        while self.i < self.b.len() {
            let c = self.b[self.i];
            if c == b'\\' {
                self.i += 2;
            } else if c == close && depth == 0 {
                self.i += 1;
                break;
            } else if inner && c == b'#' && matches!(self.at(1), b'{' | b'$' | b'@') {
                self.inner();
            } else {
                depth += (c == open && open != close) as i32 - (c == close) as i32;
                self.i += 1;
            }
        }
        self.end_at_char();
        self.push(to, kind, lo);
    }
    fn end_at_char(&mut self) {
        self.i = self.i.min(self.b.len());
        while !self.s.is_char_boundary(self.i) {
            self.i += 1;
        }
    }
    fn inner(&mut self) {
        let n = self.out.len();
        if self.at(1) == b'{' {
            self.i += 2;
            self.out.push(vec![]);
            self.code(n, true);
            self.i += 1;
        } else if self.at(1) == b'$' && (self.at(2).is_ascii_alphanumeric() || self.at(2) == b'~') {
            // `"#$1"`
            self.i += 1;
            let lo = self.i;
            self.i = self.word(lo + 1).max(lo + 2);
            self.out.push(vec![]);
            self.push(n, Kind::Global, lo);
        } else {
            self.i += 1;
        }
    }

    fn heredoc(&mut self, to: usize, lo: usize) -> bool {
        let mut i = lo + 2;
        let indented = matches!(self.b.get(i), Some(b'~' | b'-'));
        i += indented as usize;
        let quote = self.b.get(i).copied().filter(|c| matches!(c, b'"' | b'\'' | b'`'));
        i += quote.is_some() as usize;
        let end = self.word(i);
        // `list <<x` is not one
        if end == i || quote.is_none() && !self.b[i].is_ascii_uppercase() && !indented || self.b[i].is_ascii_digit() {
            return false;
        }
        if quote.is_some() && self.b.get(end).copied() != quote {
            return false;
        }
        self.heredocs.push((self.s[i..end].into(), indented, quote != Some(b'\'')));
        self.i = end + quote.is_some() as usize;
        self.push(to, Kind::Heredoc, lo);
        true
    }
    /// The lines of the heredocs that started on the line before.
    fn bodies(&mut self, to: usize) {
        for (name, indented, inner) in std::mem::take(&mut self.heredocs) {
            let lo = self.i;
            while self.i < self.b.len() {
                let end = self.s[self.i..].find('\n').map_or(self.b.len(), |n| self.i + n);
                let line = &self.s[self.i..end];
                if (if indented { line.trim_start() } else { line }) == name {
                    self.i = (end + 1).min(self.b.len());
                    break;
                }
                while self.i < end.min(self.b.len()) {
                    if self.b[self.i] == b'\\' {
                        self.i += 2;
                    } else if inner && self.b[self.i] == b'#' && matches!(self.at(1), b'{' | b'$') {
                        self.inner();
                    } else {
                        self.i += 1;
                    }
                }
                self.i += 1;
                self.end_at_char();
            }
            self.i = self.i.min(self.b.len());
            self.push(to, Kind::Body, lo);
        }
    }
}

/// Where each block, class, method or `if` ends, from the index of its first word.
pub fn blocks(s: &str, ts: &[Tok]) -> HashMap<usize, usize> {
    let text = |i: usize| ts.get(i).map_or("", |t| &s[t.at.clone()]);
    let mut out = HashMap::new();
    let (mut open, mut braces): (Vec<usize>, Vec<usize>) = (vec![], vec![]);
    let mut loops = false;
    for (i, t) in ts.iter().enumerate() {
        let w = text(i);
        if t.kind == Kind::Op {
            match w {
                "{" => braces.push(i),
                "}" => if let Some(o) = braces.pop() {
                    out.insert(o, i);
                },
                _ => {}
            }
        }
        if t.kind == Kind::Line {
            loops = false;
        }
        if t.kind != Kind::Ident {
            continue;
        }
        let prev = i.checked_sub(1).map(|p| &ts[p]);
        let before = prev.map_or("\n", |p| &s[p.at.clone()]);
        if matches!(before, "." | "&." | "::" | "def" | "alias") {
            continue;
        }
        let starts = prev.is_none_or(|p| !p.value && !matches!(before, "return" | "break" | "next" | "yield") || p.kind == Kind::Body);
        match w {
            "class" | "module" | "begin" | "case" => open.push(i),
            "if" | "unless" if starts => open.push(i),
            "while" | "until" | "for" if starts => {
                open.push(i);
                loops = true;
            }
            "do" if loops => loops = false,
            "do" => open.push(i),
            "def" => {
                // `def name(a) = b` has no end
                let mut n = i + 2;
                if text(i + 2) == "." {
                    n = i + 4;
                }
                if text(n) == "(" {
                    let mut d = 0;
                    while n < ts.len() {
                        d += (text(n) == "(") as i32 - (text(n) == ")") as i32;
                        n += 1;
                        if d == 0 {
                            break;
                        }
                    }
                }
                // `def name=(v)` has its sign next to the name
                let setter = text(n.wrapping_sub(1)) != ")" && ts.get(n).zip(ts.get(n - 1)).is_some_and(|(e, m)| e.at.start == m.at.end);
                if text(n) != "=" || setter {
                    open.push(i);
                }
            }
            "end" => if let Some(o) = open.pop() {
                out.insert(o, i);
            },
            _ => {}
        }
    }
    out
}
