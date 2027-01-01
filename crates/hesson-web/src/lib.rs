//! The type checker as WebAssembly, for the page `play.html` on the website.
//!
//! A page calls `room` for a place to put the program in UTF-8, and then `check`. The answer
//! is JSON as `hsn play` sends it, after its length in four bytes. Each check gets a new
//! instance, so nothing is ever freed.
#[path = "../../hesson-cli/src/libs.rs"]
#[allow(dead_code)]
mod libs;
#[path = "../../hesson-cli/src/pattern.rs"]
mod pattern;
#[path = "../../hesson-cli/src/report.rs"]
mod report;

use hesson_syntax::ast::{Expr, ExprKind};
use hesson_syntax::{lexer, parser, Diag, SourceMap, Span};
use hesson_typeck::{check as check_types, Failure, Input};
use serde_json::{json, Value};

#[derive(Default)]
struct Loader {
    sm: SourceMap,
    prelude: Vec<Vec<Expr>>,
    seen: Vec<String>,
}

impl Loader {
    /// Something from the library, once
    fn library(&mut self, name: &str, text: &str) -> Result<(), Diag> {
        if self.seen.iter().any(|s| s == name) {
            return Ok(());
        }
        self.seen.push(name.into());
        let f = self.sm.add(&format!("<{name}>"), text, true, None);
        let ast = parser::parse_file(&self.sm, f)?;
        self.requires(&ast)?;
        self.prelude.push(ast);
        Ok(())
    }
    fn requires(&mut self, ast: &[Expr]) -> Result<(), Diag> {
        for e in ast {
            if let ExprKind::Require(r) = &e.kind {
                match libs::LIBS.iter().find(|l| l.0 == r && r != "ruby") {
                    Some((name, text)) => self.library(name, text)?,
                    None => return Err(self.missing(r, e.span)),
                }
            }
        }
        Ok(())
    }
    fn missing(&self, r: &str, at: Span) -> Diag {
        let libs: Vec<&str> = libs::LIBS.iter().map(|l| l.0).filter(|l| *l != "ruby").collect();
        Diag::new(at, format!("this page cannot load `{r}`")).help(format!("it only has the libraries that come with Hesson: {}", libs.join(", ")))
    }
    fn program(&mut self, code: &str) -> Result<Vec<Expr>, Diag> {
        self.library("prelude", libs::PRELUDE)?;
        let f = self.sm.add("main.hsn", code, false, None);
        let ast = parser::parse_file(&self.sm, f)?;
        self.requires(&ast)?;
        if let Some(found) = lexer::patterns(code, f) {
            for (at, source, flags) in found {
                pattern::check(&source, &flags).map_err(|why| why.at(at))?;
            }
            self.library("regexp", libs::REGEXP)?;
        }
        Ok(ast)
    }
}

fn answer(code: &str) -> Value {
    let mut l = Loader::default();
    let (error, sm, notes) = match l.program(code) {
        Err(d) => (Some(d), l.sm, vec![]),
        Ok(ast) => match check_types(Input { sm: l.sm, prelude: l.prelude, user: vec![ast], notes: true, probe: None }) {
            Ok(p) => (None, p.sm, p.notes),
            Err(Failure { diag, sm, notes }) => (Some(diag), sm, notes),
        },
    };
    let me = sm.files.iter().position(|f| f.name == "main.hsn" && !f.internal);
    let notes: Vec<Value> = notes.iter().map(report::note).collect();
    let mut out = json!({ "lines": report::lines(&json!({ "notes": notes }), me, code) });
    if let Some(d) = error {
        let e = report::problem(&d, &sm);
        let here = me.is_some() && e["at"][0].as_u64() == me.map(|m| m as u64);
        out["line"] = here.then(|| report::line(code, e["at"][1].as_u64().unwrap_or(0) as usize)).into();
        out["error"] = e["text"].clone();
    }
    out
}

/// A place for `len` bytes.
#[no_mangle]
pub extern "C" fn room(len: usize) -> *mut u8 {
    Box::leak(vec![0; len].into_boxed_slice()).as_mut_ptr()
}

/// # Safety
/// `at` must come from `room(len)`.
#[no_mangle]
pub unsafe extern "C" fn check(at: *const u8, len: usize) -> *const u8 {
    let code = String::from_utf8_lossy(std::slice::from_raw_parts(at, len));
    let text = answer(&code).to_string();
    let mut out = (text.len() as u32).to_le_bytes().to_vec();
    out.extend(text.as_bytes());
    Box::leak(out.into_boxed_slice()).as_ptr()
}

#[cfg(test)]
mod tests {
    use super::answer;

    #[test]
    fn answers() {
        let a = answer("x = 1\ny = [x, 2]\nputs y.sum\n");
        assert!(a["error"].is_null(), "{a}");
        assert_eq!(a["lines"][1]["types"][0], "Array(Int)");
        let a = answer("def f(x) = x.upcase\nputs f(\"a\")\n\nputs f(1)\n");
        assert_eq!(a["line"], 0, "{a}");
        assert!(a["error"].as_str().unwrap().contains("undefined method `upcase` for Int"), "{a}");
        assert_eq!(answer("x = (1")["line"], 0);
        assert!(answer("require \"json\"\nputs JSON.generate([1]) =~ /1/\n")["error"].is_null());
        assert!(answer("require \"./other\"")["error"].as_str().unwrap().contains("cannot load"));
        assert!(answer("p(/(/)")["error"].as_str().unwrap().contains("not valid"));
        assert!(answer("")["error"].is_null());
    }
}
