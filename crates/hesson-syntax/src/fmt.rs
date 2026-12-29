//! `hsn fmt`: fixes indentation and whitespace at line ends.
//!
//! It never moves code between lines or changes spacing inside a line, so
//! formatting cannot change what a program does.

use crate::diag::Diag;
use crate::lexer::{lex, Tok};
use std::collections::HashSet;

pub fn format(src: &str) -> Result<String, Diag> {
    let toks = lex(src, 0, 0, src.len())?;
    let mut starts = vec![0];
    starts.extend(src.bytes().enumerate().filter(|(_, b)| *b == b'\n').map(|(i, _)| i + 1));
    let line_of = |p: usize| starts.partition_point(|&s| s <= p) - 1;
    let lines: Vec<&str> = src.lines().collect();
    let n = lines.len();
    // Net nesting change, and how far the line itself is pulled back
    let mut delta = vec![0i32; n + 1];
    let mut dedent = vec![0i32; n + 1];
    let mut keep: HashSet<usize> = HashSet::new();
    let mut dot = vec![false; n + 1];
    let mut first = true;
    let mut prev: Option<&Tok> = None;
    let mut pending_do = false; // `while x do` opens once
    for (i, t) in toks.iter().enumerate() {
        let (lo, hi) = (t.span.lo as usize, t.span.hi as usize);
        let l = line_of(lo.min(src.len().saturating_sub(1)));
        let last = line_of(hi.max(lo + 1) - 1);
        let new_line = first || i > 0 && line_of(toks[i - 1].span.lo as usize) != l;
        let stmt_start = matches!(prev, None | Some(Tok::Newline | Tok::Op("=" | "(" | "[" | "{" | "," | "|" | "||=" | "=>" | "->" | "<<" | "+=" | "&&" | "||" | "?" | ":") | Tok::Kw("then" | "else" | "do" | "return" | "and" | "or" | "not")));
        let (mut open, mut close) = (0, 0);
        match &t.tok {
            Tok::MacroBody | Tok::MacroCode | Tok::Str(_) => {
                keep.extend(if matches!(t.tok, Tok::MacroBody) { l..=last } else { l + 1..=last });
            }
            Tok::Kw("class" | "module" | "macro" | "begin" | "case") => open = 1,
            Tok::Kw("def") => {
                // Endless, extern and abstract definitions have no `end`
                let abs = i > 0 && matches!(toks[i - 1].tok, Tok::Kw("abstract" | "extern"));
                let mut d = 0;
                let mut endless = false;
                for t in &toks[i + 1..] {
                    match t.tok {
                        Tok::Newline if d == 0 => break,
                        Tok::Op("(") => d += 1,
                        Tok::Op(")") => d -= 1,
                        Tok::Op("=") if d == 0 && t.sp => endless = true,
                        _ => {}
                    }
                }
                open = (!abs && !endless) as i32;
            }
            Tok::Kw("if" | "unless") if stmt_start => open = 1,
            Tok::Kw("while" | "until" | "for") if stmt_start => {
                open = 1;
                pending_do = true;
            }
            Tok::Kw("do") => {
                open = !pending_do as i32;
                pending_do = false;
            }
            Tok::Newline => pending_do = false,
            Tok::Kw("end") => close = 1,
            Tok::Kw("else" | "elsif" | "when" | "rescue" | "ensure") if new_line => dedent[l] = 1,
            Tok::Op("(" | "[" | "{") => open = 1,
            Tok::Op(")" | "]" | "}") => close = 1,
            Tok::Op("." | "&.") if new_line => dot[l] = true,
            _ => {}
        }
        if close == 1 && delta[l] <= 0 && src[starts[l]..lo].chars().all(|c| " \t)]}".contains(c)) {
            dedent[l] += 1;
        }
        delta[l] += open - close;
        if !matches!(t.tok, Tok::Newline) {
            first = false;
        }
        prev = Some(&t.tok);
    }
    // Heredoc bodies are not covered by any token span: keep gaps between tokens
    // that contain neither blanks nor comments.
    let mut covered = vec![false; n + 1];
    for t in &toks {
        for l in line_of(t.span.lo as usize)..=line_of((t.span.hi as usize).saturating_sub(1).max(t.span.lo as usize)) {
            covered[l.min(n)] = true;
        }
    }
    let mut out = String::new();
    let mut depth = 0i32;
    let mut blank = true;
    for (i, line) in lines.iter().enumerate() {
        let t = line.trim();
        if keep.contains(&i) || (!covered[i] && !t.is_empty() && !t.starts_with('#')) {
            out.push_str(line);
            out.push('\n');
            blank = false;
            depth += delta[i];
            continue;
        }
        if t.is_empty() {
            if !blank {
                out.push('\n');
            }
            blank = true;
            continue;
        }
        let d = (depth - dedent[i]).max(0) + dot[i] as i32;
        out.push_str(&"  ".repeat(d as usize));
        out.push_str(t);
        out.push('\n');
        blank = false;
        depth = (depth + delta[i]).max(0);
    }
    while out.ends_with("\n\n") {
        out.pop();
    }
    Ok(out)
}
