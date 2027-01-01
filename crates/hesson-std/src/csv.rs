//! Reads CSV as RFC 4180 describes it.
use crate::file::File;
use crate::{error, Array, Str};
use std::cell::Cell;
use std::rc::Rc;

#[derive(Clone)]
pub struct Reader(Rc<Data>);

struct Data {
    source: Source,
    sep: char,
    line: Cell<i64>,
}

enum Source {
    File(File),
    Text { text: Str, at: Cell<usize> },
}

impl Reader {
    #[track_caller]
    fn new(source: Source, sep: &str) -> Reader {
        let mut c = sep.chars();
        match (c.next(), c.next()) {
            (Some(sep), None) if !matches!(sep, '"' | '\n' | '\r') => Reader(Rc::new(Data { source, sep, line: Cell::new(0) })),
            _ => error("ArgumentError", format!("{sep:?} cannot separate the columns; use one character")),
        }
    }
    #[track_caller]
    pub fn text(text: Str, sep: &str) -> Reader {
        Reader::new(Source::Text { text, at: Cell::new(0) }, sep)
    }
    #[track_caller]
    pub fn file(f: File, sep: &str) -> Reader {
        Reader::new(Source::File(f), sep)
    }
    /// The line where the last row ends
    pub fn line(&self) -> i64 {
        self.0.line.get()
    }
    #[track_caller]
    fn next_line(&self) -> Option<Str> {
        let l = match &self.0.source {
            Source::File(f) => f.gets(),
            Source::Text { text, at } => {
                let rest = &text.as_str()[at.get()..];
                let n = rest.find('\n').map_or(rest.len(), |n| n + 1);
                at.set(at.get() + n);
                (n > 0).then(|| Str::from(&rest[..n]))
            }
        }?;
        self.0.line.set(self.0.line.get() + 1);
        // Excel puts this mark at the start of a file
        Some(match l.strip_prefix('\u{feff}') {
            Some(r) if self.0.line.get() == 1 => Str::from(r),
            _ => l,
        })
    }
    /// The next row; empty lines are skipped
    #[track_caller]
    pub fn row(&self) -> Option<Array<Str>> {
        let bad = |why: &str| -> ! { error("CSV", format!("line {}: {why}", self.0.line.get())) };
        let mut line = self.next_line()?;
        while line.trim_end_matches(['\r', '\n']).is_empty() {
            line = self.next_line()?;
        }
        let mut out = vec![];
        let mut at = 0;
        loop {
            let rest = &line.as_str()[at..];
            if !rest.starts_with('"') {
                let end = rest.find([self.0.sep, '\n']).unwrap_or(rest.len());
                let more = rest[end..].starts_with(self.0.sep);
                let field = if more { &rest[..end] } else { rest[..end].trim_end_matches('\r') };
                if field.contains('"') {
                    bad("there is a `\"` in a field that does not start with one");
                }
                out.push(Str::from(field));
                if !more {
                    return Some(Array::from(out));
                }
                at += end + self.0.sep.len_utf8();
                continue;
            }
            let start = self.0.line.get();
            let mut field = String::new();
            at += 1;
            loop {
                let rest = &line.as_str()[at..];
                let Some(q) = rest.find('"') else {
                    field.push_str(rest);
                    at = 0;
                    line = match self.next_line() {
                        Some(l) => l,
                        None => error("CSV", format!("line {start}: a `\"` is never closed")),
                    };
                    continue;
                };
                field.push_str(&rest[..q]);
                at += q + 1;
                if !rest[q + 1..].starts_with('"') {
                    break;
                }
                field.push('"');
                at += 1;
            }
            out.push(Str::from(field));
            let rest = &line.as_str()[at..];
            if rest.starts_with(self.0.sep) {
                at += self.0.sep.len_utf8();
            } else if rest.trim_end_matches(['\r', '\n']).is_empty() {
                return Some(Array::from(out));
            } else {
                bad("there is text after a closing `\"`");
            }
        }
    }
}

/// One line of CSV, with quotes where they are needed
pub fn line(fields: &Array<Str>, sep: &str) -> Str {
    let mut out = String::new();
    let alone = fields.iter().count() == 1;
    for (i, f) in fields.iter().enumerate() {
        if i > 0 {
            out.push_str(sep);
        }
        // An empty line would be skipped, so one empty field needs quotes
        if f.contains(['"', '\n', '\r']) || (!sep.is_empty() && f.contains(sep)) || f.starts_with(' ') || f.ends_with(' ') || (alone && f.is_empty()) {
            out.push('"');
            out.push_str(&f.replace('"', "\"\""));
            out.push('"');
        } else {
            out.push_str(&f);
        }
    }
    out.push('\n');
    Str::from(out)
}
