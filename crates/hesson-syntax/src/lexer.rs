use crate::diag::Diag;
use crate::source::Span;

#[derive(Clone, Debug, PartialEq)]
pub enum Piece {
    Lit(String),
    /// Source range of the code inside `#{}`
    Code(usize, usize),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Tok {
    Int(i64),
    Float(f64),
    Str(Vec<Piece>),
    Sym(String),
    /// `/pattern/` and the letters after it
    Regex(Vec<Piece>, String),
    /// `%w[a b]` / `%i[a b]`
    Words(Vec<String>, bool),
    Ident(String),
    Const(String),
    IVar(String),
    CVar(String),
    /// `name:`
    Label(String),
    Kw(&'static str),
    Op(&'static str),
    Newline,
    /// `{% ... %}` through its `{% end %}`, or `{{ ... }}`
    MacroCode,
    /// Raw body of a `macro` definition
    MacroBody,
    Eof,
}

#[derive(Clone, Debug)]
pub struct Token {
    pub tok: Tok,
    pub span: Span,
    /// Preceded by whitespace
    pub sp: bool,
}

const KEYWORDS: &[&str] = &[
    "abstract", "and", "begin", "break", "case", "class", "def", "do", "else", "elsif", "end", "ensure", "extern",
    "false", "for", "if", "in", "include", "macro", "module", "next", "nil", "not", "or", "private", "require",
    "rescue", "return", "self", "super", "then", "true", "unless", "until", "when", "while", "yield",
];

const OPS: &[&str] = &[
    "**=", "<=>", "===", "...", "<<=", ">>=", "&&=", "||=", "&.", "**", "==", "=~", "!~", "!=", "<=", ">=", "&&", "||", "<<", ">>",
    "+=", "-=", "*=", "/=", "%=", "|=", "&=", "^=", "->", "=>", "::", "..", "+", "-", "*", "/", "%", "=", "<", ">",
    "!", "&", "|", "^", "~", "?", ":", ",", ".", "(", ")", "[", "]", "{", "}",
];

pub struct Lexer<'a> {
    src: &'a str,
    b: &'a [u8],
    pos: usize,
    end: usize,
    file: u32,
    toks: Vec<Token>,
    /// Heredocs announced on this line: token index, terminator, squiggly, raw
    heredocs: Vec<(usize, String, bool, bool)>,
    /// Where the texts of heredocs are, with the line that closes them
    bodies: Vec<(usize, usize)>,
}

type R<T> = Result<T, Diag>;

pub fn is_ident(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_' || c >= 0x80
}

pub fn lex(src: &str, file: u32, lo: usize, hi: usize) -> R<Vec<Token>> {
    let mut l = Lexer { src, b: src.as_bytes(), pos: lo, end: hi, file, toks: vec![], heredocs: vec![], bodies: vec![] };
    l.run()?;
    Ok(l.toks)
}

/// Where pieces of text start and end
pub type Places = Vec<(usize, usize)>;

/// The tokens of a file, and where the texts of its heredocs are.
pub fn lex_all(src: &str) -> R<(Vec<Token>, Places)> {
    let mut l = Lexer { src, b: src.as_bytes(), pos: 0, end: src.len(), file: 0, toks: vec![], heredocs: vec![], bodies: vec![] };
    l.run()?;
    Ok((l.toks, l.bodies))
}

/// The regular expressions in a file that do not depend on `#{}`. None if it does not use any,
/// nor `Regexp` by name.
pub fn patterns(src: &str, file: u32) -> Option<Vec<(Span, String, String)>> {
    let mut out = vec![];
    let used = find_patterns(src, file, 0, src.len(), &mut out);
    used.then_some(out)
}

fn find_patterns(src: &str, file: u32, lo: usize, hi: usize, out: &mut Vec<(Span, String, String)>) -> bool {
    // Half a statement in a macro body may not have valid tokens on its own
    let Ok(toks) = lex(src, file, lo, hi) else { return ["Regexp", "=~", "MatchData"].iter().any(|w| src[lo..hi].contains(w)) };
    let mut used = false;
    let mut code = |v: &[Piece], out: &mut _| {
        for p in v {
            if let Piece::Code(a, b) = p {
                used |= find_patterns(src, file, *a, *b, out);
            }
        }
    };
    let mut named = false;
    for t in toks {
        match &t.tok {
            Tok::Regex(v, flags) => {
                named = true;
                if let [Piece::Lit(s)] = &v[..] {
                    out.push((t.span, s.clone(), flags.clone()));
                }
                code(v, out);
            }
            Tok::Str(v) => code(v, out),
            Tok::Const(n) => named |= n == "Regexp" || n == "MatchData",
            Tok::MacroBody => named |= find_patterns(src, file, t.span.lo as usize, t.span.hi as usize, &mut vec![]),
            _ => {}
        }
    }
    used || named
}

/// How many groups of a regular expression keep what they match.
pub fn groups(pattern: &str) -> usize {
    let b = pattern.as_bytes();
    let (mut n, mut i, mut class) = (0, 0, false);
    while i < b.len() {
        match b[i] {
            b'\\' => i += 1,
            b'[' => class = true,
            b']' => class = false,
            b'(' if !class => {
                let rest = &pattern[i + 1..];
                n += (!rest.starts_with('?') || (rest.starts_with("?<") && !rest.starts_with("?<=") && !rest.starts_with("?<!"))) as usize;
            }
            _ => {}
        }
        i += 1;
    }
    n
}

/// Can the pattern match without one of its groups, as in `(a)|(b)` and `(a)?b`?
pub fn groups_can_miss(pattern: &str) -> bool {
    let b = pattern.as_bytes();
    // For every open parenthesis: does it keep what it matches, are there groups in it, and has it a `|`
    let mut open = vec![(false, false, false)];
    let (mut i, mut class) = (0, false);
    while i < b.len() {
        match b[i] {
            b'\\' => i += 1,
            b'[' => class = true,
            b']' => class = false,
            b'(' if !class => open.push((groups(&pattern[i..]) > groups(&pattern[i + 1..]), false, false)),
            b'|' if !class => open.last_mut().unwrap().2 = true,
            b')' if !class && open.len() > 1 => {
                let (keeps, inside, or) = open.pop().unwrap();
                let rest = &pattern[i + 1..];
                let skips = rest.starts_with(['?', '*']) || rest.starts_with("{0") || rest.starts_with("{,");
                if inside && or || (keeps || inside) && skips {
                    return true;
                }
                open.last_mut().unwrap().1 |= keeps || inside;
            }
            _ => {}
        }
        i += 1;
    }
    open[0].1 && open[0].2
}

impl<'a> Lexer<'a> {
    fn at(&self, i: usize) -> u8 {
        let p = self.pos + i;
        if p < self.end { self.b[p] } else { 0 }
    }
    fn err<T>(&self, lo: usize, msg: &str) -> R<T> {
        let mut hi = self.pos.min(self.end).max(lo);
        while !self.src.is_char_boundary(hi) {
            hi += 1;
        }
        Err(Diag::new(Span::new(self.file, lo, hi), msg))
    }
    fn push(&mut self, tok: Tok, lo: usize, sp: bool) {
        self.toks.push(Token { tok, span: Span::new(self.file, lo, self.pos), sp });
    }
    fn prev(&self) -> Option<&Tok> {
        self.toks.last().map(|t| &t.tok)
    }
    /// After a value, an operator is binary; otherwise a new value starts here.
    fn after_value(&self) -> bool {
        matches!(
            self.prev(),
            Some(
                Tok::Int(_) | Tok::Float(_) | Tok::Str(_) | Tok::Sym(_) | Tok::Words(..) | Tok::Ident(_) | Tok::Const(_)
                    | Tok::IVar(_) | Tok::CVar(_) | Tok::MacroCode | Tok::Regex(..)
                    | Tok::Op(")" | "]" | "}")
                    | Tok::Kw("end" | "self" | "true" | "false" | "nil" | "super" | "yield")
            )
        )
    }

    fn run(&mut self) -> R<()> {
        loop {
            let start = self.pos;
            while matches!(self.at(0), b' ' | b'\t' | b'\r') || (self.at(0) == b'\\' && self.at(1) == b'\n') {
                self.pos += if self.at(0) == b'\\' { 2 } else { 1 };
            }
            let sp = self.pos > start || self.toks.is_empty() || matches!(self.prev(), Some(Tok::Newline));
            if self.at(0) == b'#' {
                while self.pos < self.end && self.at(0) != b'\n' {
                    self.pos += 1;
                }
            }
            if self.pos >= self.end {
                break;
            }
            let lo = self.pos;
            let c = self.at(0);
            match c {
                b'\n' => {
                    self.pos += 1;
                    self.read_heredocs()?;
                    if !self.continues_with_dot() {
                        self.push(Tok::Newline, lo, sp);
                    }
                }
                b';' => {
                    self.pos += 1;
                    self.push(Tok::Newline, lo, sp);
                }
                b'0'..=b'9' => self.number(lo, sp)?,
                b'"' => {
                    self.pos += 1;
                    let p = self.string(b'"', b'"', true, lo)?;
                    self.push(Tok::Str(p), lo, sp);
                }
                b'\'' => {
                    self.pos += 1;
                    let p = self.string(b'\'', b'\'', false, lo)?;
                    self.push(Tok::Str(p), lo, sp);
                }
                // A command for the shell, as a call
                b'`' => {
                    self.pos += 1;
                    let p = self.string(b'`', b'`', true, lo)?;
                    self.push(Tok::Ident("__shell".into()), lo, sp);
                    self.push(Tok::Op("("), lo, false);
                    self.push(Tok::Str(p), lo, false);
                    self.push(Tok::Op(")"), lo, false);
                }
                // `%(text with "quotes")`; a `%` after a value is the remainder operator
                b'%' if (matches!(self.at(1), b'(' | b'{' | b'[') && self.prev() != Some(&Tok::Kw("def")) && !(self.after_value() && !(sp && matches!(self.prev(), Some(Tok::Ident(_))) && self.at(2) != b' ')))
                    || (matches!(self.at(1), b'q' | b'Q') && matches!(self.at(2), b'(' | b'{' | b'[')) =>
                {
                    let raw = self.at(1) == b'q';
                    self.pos += matches!(self.at(1), b'q' | b'Q') as usize + 1;
                    let open = self.at(0);
                    let close = match open { b'[' => b']', b'(' => b')', _ => b'}' };
                    self.pos += 1;
                    let p = self.string(open, close, !raw, lo)?;
                    self.push(Tok::Str(p), lo, sp);
                }
                b'%' if matches!(self.at(1), b'w' | b'i') && matches!(self.at(2), b'[' | b'(' | b'{') => {
                    let sym = self.at(1) == b'i';
                    let close = match self.at(2) { b'[' => b']', b'(' => b')', _ => b'}' };
                    self.pos += 3;
                    let s = self.pos;
                    while self.pos < self.end && self.at(0) != close {
                        self.pos += 1;
                    }
                    if self.pos >= self.end {
                        return self.err(lo, "this word list is never closed");
                    }
                    let w = self.src[s..self.pos].split_whitespace().map(String::from).collect();
                    self.pos += 1;
                    self.push(Tok::Words(w, sym), lo, sp);
                }
                b'%' if self.at(1) == b'r' && matches!(self.at(2), b'(' | b'{' | b'[' | b'|' | b'!') && !(self.after_value() && !sp) => {
                    let open = self.at(2);
                    let close = match open { b'[' => b']', b'(' => b')', b'{' => b'}', c => c };
                    self.pos += 3;
                    self.regex(open, close, lo, sp)?;
                }
                b'/' if self.starts_regex(sp) => {
                    self.pos += 1;
                    self.regex(b'/', b'/', lo, sp)?;
                }
                b'<' if self.at(1) == b'<' && matches!(self.at(2), b'~' | b'-')
                    && (self.at(3).is_ascii_uppercase() || self.at(3) == b'\'') =>
                {
                    let squiggly = self.at(2) == b'~';
                    self.pos += 3;
                    let raw = self.at(0) == b'\'';
                    self.pos += raw as usize;
                    let s = self.pos;
                    while is_ident(self.at(0)) {
                        self.pos += 1;
                    }
                    let term = self.src[s..self.pos].to_string();
                    self.pos += raw as usize;
                    self.push(Tok::Str(vec![]), lo, sp);
                    self.heredocs.push((self.toks.len() - 1, term, squiggly, raw));
                }
                // `def -@`
                b'@' if self.prev() == Some(&Tok::Op("-")) && !sp && !is_ident(self.at(1)) && self.at(1) != b'@' => self.pos += 1,
                b'@' => {
                    let n = if self.at(1) == b'@' { 2 } else { 1 };
                    self.pos += n;
                    if self.at(0) == b'{' && self.at(1) == b'{' {
                        return self.err(lo, "`@{{...}}` is only allowed inside a macro");
                    }
                    let s = self.pos;
                    while is_ident(self.at(0)) {
                        self.pos += 1;
                    }
                    if s == self.pos {
                        return self.err(lo, "expected a variable name after `@`");
                    }
                    let name = self.src[s..self.pos].to_string();
                    self.push(if n == 2 { Tok::CVar(name) } else { Tok::IVar(name) }, lo, sp);
                }
                b':' if self.at(1) == b'"' => {
                    self.pos += 2;
                    match self.string(b'"', b'"', false, lo)?.pop() {
                        Some(Piece::Lit(s)) => self.push(Tok::Sym(s), lo, sp),
                        _ => self.push(Tok::Sym(String::new()), lo, sp),
                    }
                }
                b':' if self.at(1) != b':' && (is_ident(self.at(1)) && !self.at(1).is_ascii_digit()) => {
                    self.pos += 1;
                    let s = self.pos;
                    while is_ident(self.at(0)) {
                        self.pos += 1;
                    }
                    if matches!(self.at(0), b'?' | b'!' | b'=') && !matches!(self.at(1), b'=' | b'>' | b'~') {
                        self.pos += 1;
                    }
                    self.push(Tok::Sym(self.src[s..self.pos].to_string()), lo, sp);
                }
                // `:+` as in `reduce(:+)`
                b':' if (!self.after_value() || (sp && self.at(1) != b' ')) && b"+-*/%<>=&|^".contains(&self.at(1)) => {
                    self.pos += 1;
                    let rest = &self.src[self.pos..self.end];
                    let op = OPS.iter().find(|o| rest.starts_with(**o)).unwrap();
                    self.pos += op.len();
                    self.push(Tok::Sym(op.to_string()), lo, sp);
                }
                b'{' if self.at(1) == b'%' => self.macro_code(lo, sp)?,
                b'{' if self.at(1) == b'{' => {
                    let Some(n) = self.src[self.pos..self.end].find("}}") else {
                        return self.err(lo, "this `{{` is never closed");
                    };
                    self.pos += n + 2;
                    self.push(Tok::MacroCode, lo, sp);
                }
                _ if is_ident(c) => self.word(lo, sp)?,
                _ => {
                    let rest = &self.src[self.pos..self.end];
                    match OPS.iter().find(|o| rest.starts_with(**o)) {
                        Some(op) => {
                            self.pos += op.len();
                            self.push(Tok::Op(op), lo, sp);
                        }
                        None => {
                            let ch = rest.chars().next().unwrap();
                            self.pos += ch.len_utf8();
                            if ch == '$' && (self.at(0).is_ascii_digit() || self.at(0) == b'~') {
                                return Err(self.err::<()>(lo, "Hesson has no `$1` or `$~`").unwrap_err().help("keep the match in a variable: `if m = text.match(/(\\d+)/)`, and then `m[1]`"));
                            }
                            if ch == '$' {
                                return self.err(lo, "global variables are not supported; use a class variable such as `@@count`, or pass the value along");
                            }
                            return self.err(lo, &format!("unexpected character `{ch}`"));
                        }
                    }
                }
            }
        }
        if let Some((i, term, ..)) = self.heredocs.first() {
            return Err(Diag::new(self.toks[*i].span, format!("this heredoc is never closed with `{term}`")));
        }
        let lo = self.pos;
        self.push(Tok::Newline, lo, true);
        self.push(Tok::Eof, lo, true);
        Ok(())
    }

    /// Does the next non-blank, non-comment line start with `.method` or `&.method`?
    fn continues_with_dot(&self) -> bool {
        let mut p = self.pos;
        loop {
            while p < self.end && self.b[p].is_ascii_whitespace() {
                p += 1;
            }
            if p < self.end && self.b[p] == b'#' {
                while p < self.end && self.b[p] != b'\n' {
                    p += 1;
                }
                continue;
            }
            let r = &self.src[p..self.end];
            return (r.starts_with('.') && !r.starts_with("..")) || r.starts_with("&.");
        }
    }

    fn word(&mut self, lo: usize, sp: bool) -> R<()> {
        while is_ident(self.at(0)) {
            self.pos += 1;
        }
        let after_dot = matches!(self.prev(), Some(Tok::Op("." | "&.")));
        let after_def = matches!(self.prev(), Some(Tok::Kw("def")));
        if matches!(self.at(0), b'?' | b'!') && (self.at(1) != b'=' || self.at(2) == b'=') {
            // `x ?a : b` never reaches here because of the space
            self.pos += 1;
        }
        let w = &self.src[lo..self.pos];
        // `name:` but not `a::b`; inside `? :` people write a space before the colon
        if self.at(0) == b':' && self.at(1) != b':' && !after_dot && !matches!(self.prev(), Some(Tok::Op("?")))
            && (self.at(1).is_ascii_whitespace() || matches!(self.at(1), b',' | b')' | b'}' | 0))
        {
            let w = w.to_string();
            self.pos += 1;
            self.push(Tok::Label(w), lo, sp);
            return Ok(());
        }
        if w.as_bytes()[0].is_ascii_uppercase() {
            let w = w.trim_end_matches('?');
            self.pos = lo + w.len();
            self.push(Tok::Const(w.to_string()), lo, sp);
            return Ok(());
        }
        let kw = KEYWORDS.iter().find(|k| **k == w).copied();
        match kw {
            Some(k) if !after_dot && !(after_def && k != "self") => {
                self.push(Tok::Kw(k), lo, sp);
                if k == "macro" {
                    self.macro_def(lo)?;
                }
            }
            _ => self.push(Tok::Ident(w.to_string()), lo, sp),
        }
        Ok(())
    }

    /// Lex the header normally and take the body raw, up to the `end` that lines up with `macro`.
    fn macro_def(&mut self, lo: usize) -> R<()> {
        let bol = self.src[..lo].rfind('\n').map_or(0, |i| i + 1);
        let indent = self.src[bol..lo].len() - self.src[bol..lo].trim_start().len();
        let eol = self.src[self.pos..self.end].find('\n').map_or(self.end, |i| self.pos + i);
        let mut head = Lexer { src: self.src, b: self.b, pos: self.pos, end: eol, file: self.file, toks: vec![], heredocs: vec![], bodies: vec![] };
        head.run()?;
        head.toks.pop();
        self.toks.append(&mut head.toks);
        let body = (eol + 1).min(self.end);
        let mut p = body;
        while p < self.end {
            let e = self.src[p..self.end].find('\n').map_or(self.end, |i| p + i);
            let line = &self.src[p..e];
            let t = line.trim_start();
            if line.len() - t.len() == indent && t.trim_end() == "end" {
                self.pos = p;
                self.push(Tok::MacroBody, body, true);
                self.pos = p + indent + 3;
                self.push(Tok::Kw("end"), p + indent, true);
                return Ok(());
            }
            p = e + 1;
        }
        self.pos = eol;
        Err(match self.err::<()>(lo, "this macro is never closed") {
            Err(d) => d.help("a macro body ends at an `end` indented exactly like its `macro` keyword"),
            Ok(()) => unreachable!(),
        })
    }

    fn macro_code(&mut self, lo: usize, sp: bool) -> R<()> {
        let mut depth = 0;
        let mut p = self.pos;
        loop {
            let Some(i) = self.src[p..self.end].find("{%") else {
                return self.err(lo, "this macro block is never closed with `{% end %}`");
            };
            let s = p + i + 2;
            let Some(j) = self.src[s..self.end].find("%}") else {
                return self.err(lo, "this `{%` is never closed");
            };
            match self.src[s..s + j].split_whitespace().next().unwrap_or("") {
                "for" | "if" | "unless" | "begin" => depth += 1,
                "end" => depth -= 1,
                _ => {}
            }
            p = s + j + 2;
            if depth <= 0 {
                break;
            }
        }
        self.pos = p;
        self.push(Tok::MacroCode, lo, sp);
        Ok(())
    }

    fn number(&mut self, lo: usize, sp: bool) -> R<()> {
        for (prefix, radix) in [("0x", 16), ("0b", 2), ("0o", 8)] {
            if self.src[self.pos..self.end].starts_with(prefix) {
                self.pos += 2;
                let s = self.pos;
                while is_ident(self.at(0)) {
                    self.pos += 1;
                }
                let t = self.src[s..self.pos].replace('_', "");
                return match i64::from_str_radix(&t, radix) {
                    Ok(v) => {
                        self.push(Tok::Int(v), lo, sp);
                        Ok(())
                    }
                    Err(_) => self.err(lo, "invalid integer literal"),
                };
            }
        }
        let digits = |l: &mut Self| while l.at(0).is_ascii_digit() || (l.at(0) == b'_' && l.at(1).is_ascii_digit()) { l.pos += 1 };
        digits(self);
        let mut float = false;
        if self.at(0) == b'.' && self.at(1).is_ascii_digit() {
            float = true;
            self.pos += 1;
            digits(self);
        }
        if matches!(self.at(0), b'e' | b'E') && (self.at(1).is_ascii_digit() || (matches!(self.at(1), b'-' | b'+') && self.at(2).is_ascii_digit())) {
            float = true;
            self.pos += 2;
            digits(self);
        }
        let t = self.src[lo..self.pos].replace('_', "");
        if float {
            self.push(Tok::Float(t.parse().unwrap()), lo, sp);
        } else {
            match t.parse() {
                Ok(v) => self.push(Tok::Int(v), lo, sp),
                Err(_) => return self.err(lo, "this integer does not fit in 64 bits"),
            }
        }
        Ok(())
    }

    fn escape(&mut self, cur: &mut String) -> R<()> {
        let lo = self.pos;
        self.pos += 1;
        let c = self.src[self.pos..self.end].chars().next().unwrap_or('\\');
        self.pos += c.len_utf8();
        match c {
            'n' => cur.push('\n'),
            't' => cur.push('\t'),
            'r' => cur.push('\r'),
            '0' => cur.push('\0'),
            'e' => cur.push('\x1b'),
            's' => cur.push(' '),
            '\n' => {}
            'u' => {
                let braces = self.at(0) == b'{';
                let s = self.pos + braces as usize;
                let mut e = s;
                while e < self.end && self.b[e].is_ascii_hexdigit() && (braces || e < s + 4) {
                    e += 1;
                }
                let ch = u32::from_str_radix(&self.src[s..e], 16).ok().and_then(char::from_u32);
                self.pos = e + braces as usize;
                match ch {
                    Some(c) => cur.push(c),
                    None => return self.err(lo, "invalid unicode escape"),
                }
            }
            c => cur.push(c),
        }
        Ok(())
    }

    /// Reads a string body; the opening quote is already consumed.
    fn string(&mut self, open: u8, close: u8, interp: bool, lo: usize) -> R<Vec<Piece>> {
        let mut out = vec![];
        let mut cur = String::new();
        let mut depth = 0;
        loop {
            if self.pos >= self.end {
                self.pos = lo + 1;
                return self.err(lo, "this string is never closed");
            }
            let c = self.at(0);
            if c == open && open != close {
                depth += 1;
            } else if c == close && depth > 0 {
                depth -= 1;
            } else if c == close {
                self.pos += 1;
                break;
            }
            if c == b'\\' {
                if interp {
                    self.escape(&mut cur)?;
                } else {
                    if self.at(1) == close || self.at(1) == b'\\' {
                        self.pos += 1;
                    }
                    cur.push(self.at(0) as char);
                    self.pos += 1;
                }
            } else if interp && c == b'#' && self.at(1) == b'{' {
                self.interpolation(&mut cur, &mut out)?;
            } else {
                let ch = self.src[self.pos..].chars().next().unwrap();
                // A line break is one, also in a file from Windows
                if c != b'\r' || self.at(1) != b'\n' {
                    cur.push(ch);
                }
                self.pos += ch.len_utf8();
            }
        }
        if !cur.is_empty() || out.is_empty() {
            out.push(Piece::Lit(cur));
        }
        Ok(out)
    }

    /// `/` divides after a value. `puts /x/` is a call, though, with a space on one side only.
    fn starts_regex(&self, sp: bool) -> bool {
        if matches!(self.prev(), Some(Tok::Kw("def") | Tok::Op("." | "&."))) {
            return false;
        }
        if !self.after_value() {
            return true;
        }
        let line = self.src[self.pos + 1..self.end].lines().next().unwrap_or("");
        sp && matches!(self.prev(), Some(Tok::Ident(_))) && !line.starts_with([' ', '=']) && line.contains('/')
    }

    /// Reads a regular expression; what opens it is already consumed. Escapes stay as they are.
    fn regex(&mut self, open: u8, close: u8, lo: usize, sp: bool) -> R<()> {
        let mut out = vec![];
        let mut cur = String::new();
        let mut depth = 0;
        loop {
            if self.pos >= self.end || (self.at(0) == b'\n' && open == b'/' && !self.src[self.pos..self.end].contains('/')) {
                self.pos = lo + 1;
                return self.err(lo, "this regular expression is never closed");
            }
            let c = self.at(0);
            if c == open && open != close {
                depth += 1;
            } else if c == close && depth > 0 {
                depth -= 1;
            } else if c == close {
                self.pos += 1;
                break;
            }
            if c == b'\\' && self.at(1) == b'/' {
                self.pos += 1;
            } else if c == b'\\' {
                cur.push('\\');
                self.pos += 1;
            } else if c == b'#' && self.at(1) == b'{' {
                self.interpolation(&mut cur, &mut out)?;
                continue;
            }
            if let Some(ch) = self.src[self.pos..self.end].chars().next() {
                cur.push(ch);
                self.pos += ch.len_utf8();
            }
        }
        if !cur.is_empty() || out.is_empty() {
            out.push(Piece::Lit(cur));
        }
        let s = self.pos;
        while is_ident(self.at(0)) {
            self.pos += 1;
        }
        let flags = self.src[s..self.pos].to_string();
        if let Some(f) = flags.chars().find(|f| !matches!(f, 'i' | 'm' | 'x')) {
            return self.err(s, &format!("unknown option `{f}` after a regular expression; there are `i`, `m` and `x`"));
        }
        self.push(Tok::Regex(out, flags), lo, sp);
        Ok(())
    }

    fn interpolation(&mut self, cur: &mut String, out: &mut Vec<Piece>) -> R<()> {
        let lo = self.pos;
        self.pos += 2;
        let s = self.pos;
        let mut depth = 0;
        while self.pos < self.end {
            match self.at(0) {
                b'{' => depth += 1,
                b'}' if depth == 0 => {
                    if !cur.is_empty() {
                        out.push(Piece::Lit(std::mem::take(cur)));
                    }
                    out.push(Piece::Code(s, self.pos));
                    self.pos += 1;
                    return Ok(());
                }
                b'}' => depth -= 1,
                q @ (b'"' | b'\'') => {
                    let l = self.pos;
                    self.pos += 1;
                    self.string(q, q, q == b'"', l)?;
                    continue;
                }
                _ => {}
            }
            self.pos += 1;
        }
        self.pos = lo + 2;
        self.err(lo, "this `#{` is never closed")
    }

    fn read_heredocs(&mut self) -> R<()> {
        for (idx, term, squiggly, raw) in std::mem::take(&mut self.heredocs) {
            let start = self.pos;
            let mut lines = vec![];
            let mut p = self.pos;
            let close = loop {
                if p >= self.end {
                    return Err(Diag::new(self.toks[idx].span, format!("this heredoc is never closed with `{term}`")));
                }
                let e = self.src[p..self.end].find('\n').map_or(self.end, |i| p + i);
                if self.src[p..e].trim() == term {
                    break e;
                }
                lines.push((p, if self.src[p..e].ends_with('\r') { e - 1 } else { e }));
                p = e + 1;
            };
            let indent = if squiggly {
                lines.iter().map(|&(a, b)| &self.src[a..b]).filter(|l| !l.trim().is_empty())
                    .map(|l| l.len() - l.trim_start().len()).min().unwrap_or(0)
            } else {
                0
            };
            let (mut out, mut cur) = (vec![], String::new());
            for (a, b) in lines {
                if a < self.pos && a != start {
                    continue; // consumed by a multi-line interpolation
                }
                self.pos = (a + indent).min(b);
                while self.pos < b {
                    if !raw && self.at(0) == b'\\' {
                        self.escape(&mut cur)?;
                    } else if !raw && self.at(0) == b'#' && self.at(1) == b'{' {
                        self.interpolation(&mut cur, &mut out)?;
                    } else {
                        let ch = self.src[self.pos..].chars().next().unwrap();
                        cur.push(ch);
                        self.pos += ch.len_utf8();
                    }
                }
                cur.push('\n');
            }
            if !cur.is_empty() || out.is_empty() {
                out.push(Piece::Lit(cur));
            }
            self.toks[idx].tok = Tok::Str(out);
            self.pos = (close + 1).min(self.end);
            self.bodies.push((start, self.pos));
        }
        Ok(())
    }
}
