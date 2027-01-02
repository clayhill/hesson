//! Indents generated code and extracts the line table.
use hesson_syntax::{SourceMap, Span};

const OPEN: char = '\u{E000}';
const CLOSE: char = '\u{E001}';
const NAME: char = '\u{E002}';

/// Text that gives the name of the method that starts on this line.
pub fn method(name: &str) -> String {
    format!("{NAME}{name}{CLOSE}")
}

/// Generated code, and where it came from
#[derive(Default)]
pub struct Laid {
    pub rust: String,
    /// Rust line, file and source line
    pub lines: Vec<(u32, u32, u32)>,
    /// Rust line and name
    pub methods: Vec<(u32, String)>,
}

/// Text that records where the following code came from.
pub fn mark(s: Span) -> String {
    format!("{OPEN}{}:{}{CLOSE}", s.file, s.lo)
}

pub fn layout(src: &str, sm: &SourceMap) -> Laid {
    let mut out = String::with_capacity(src.len() * 2);
    let mut lines: Vec<(u32, u32, u32)> = vec![];
    let mut methods: Vec<(u32, String)> = vec![];
    let mut depth = 0i32;
    let mut n = 0u32;
    let mut blank = true;
    for line in src.split('\n') {
        // Take the markers out, remembering the first one
        let mut text = String::new();
        let mut pos = None;
        let mut rest = line;
        if let Some((name, r)) = rest.strip_prefix(NAME).and_then(|r| r.split_once(CLOSE)) {
            if methods.last().is_none_or(|m| m.1 != name) {
                methods.push((n + 1, name.into()));
            }
            rest = r;
        }
        while let Some(i) = rest.find(OPEN) {
            text.push_str(&rest[..i]);
            let j = rest.find(CLOSE).unwrap();
            let (f, lo) = rest[i + OPEN.len_utf8()..j].split_once(':').unwrap();
            if pos.is_none() {
                pos = Some(Span::new(f.parse().unwrap(), lo.parse().unwrap(), lo.parse().unwrap()));
            }
            rest = &rest[j + CLOSE.len_utf8()..];
        }
        text.push_str(rest);
        let text = text.trim();
        if text.is_empty() {
            if !blank {
                out.push('\n');
                n += 1;
            }
            blank = true;
            continue;
        }
        blank = false;
        n += 1;
        if let Some(p) = pos {
            let p = sm.origin(p);
            let l = sm.line_col(p).0 as u32;
            if lines.last().is_none_or(|x| (x.1, x.2) != (p.file, l)) {
                lines.push((n, p.file, l));
            }
        }
        let (delta, lead) = nesting(text);
        out.push_str(&"    ".repeat((depth - lead).max(0) as usize));
        out.push_str(text);
        out.push('\n');
        depth = (depth + delta).max(0);
    }
    Laid { rust: out, lines, methods }
}

/// Net bracket nesting of a line, and how many brackets it closes first.
fn nesting(t: &str) -> (i32, i32) {
    let (mut d, mut min) = (0, 0);
    let b: Vec<char> = t.chars().collect();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            '"' => {
                i += 1;
                while i < b.len() && b[i] != '"' {
                    i += if b[i] == '\\' { 2 } else { 1 };
                }
            }
            '\'' if i + 2 < b.len() && b[i + 2] == '\'' => i += 2,
            '/' if b.get(i + 1) == Some(&'/') => break,
            '{' | '(' | '[' => d += 1,
            '}' | ')' | ']' => {
                d -= 1;
                min = min.min(d);
            }
            _ => {}
        }
        i += 1;
    }
    (d, -min)
}
