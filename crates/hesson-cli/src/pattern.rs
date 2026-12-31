//! Checks regular expressions before the program runs.
use hesson_syntax::{Diag, Span};

#[path = "../../hesson-std/src/pattern.rs"]
mod translate;

pub struct Problem {
    what: String,
    help: Option<&'static str>,
}

impl Problem {
    pub fn at(self, sp: Span) -> Diag {
        let d = Diag::new(sp, self.what);
        match self.help {
            Some(h) => d.help(h),
            None => d,
        }
    }
}

pub fn check(source: &str, flags: &str) -> Result<(), Problem> {
    use regex_syntax::{ast, hir, Error};
    let Err(e) = regex_syntax::parse(&translate::translate(source, flags)) else { return Ok(()) };
    let (what, help) = match &e {
        Error::Parse(e) => (e.kind().to_string(), match e.kind() {
            ast::ErrorKind::UnsupportedLookAround => Some("match a bit more than you need, and take the part you want with a group"),
            ast::ErrorKind::UnsupportedBackreference => Some("match both parts as groups and compare them afterwards"),
            _ => None,
        }),
        Error::Translate(e) => (match e.kind() {
            hir::ErrorKind::UnicodePropertyNotFound => "unknown Unicode property".into(),
            k => k.to_string(),
        }, None),
        e => (e.to_string(), None),
    };
    Err(Problem { what: format!("this regular expression is not valid: {what}"), help })
}
