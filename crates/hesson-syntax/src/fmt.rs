//! `hsn fmt`: one layout for all code.
//!
//! Line breaks stay where they are, apart from superfluous empty lines. Indentation and the
//! spaces inside a line follow from what each token is for, which the parser tells. Columns
//! that are lined up in the source stay lined up. Strings, and the bodies of macros and
//! heredocs, are left alone.
//!
//! A space can change the meaning of a program: `puts -1` is a call and `puts - 1` is not. So
//! the result only counts if it has the same text apart from spaces, and the same syntax tree.

use crate::ast::Expr;
use crate::diag::Diag;
use crate::lexer::{lex_all, Tok};
use crate::parser::{parse_roles, Role, Roles};
use crate::source::Span;

/// A piece of text with everything that decides the space before it
struct Part<'a> {
    text: &'a str,
    /// Spaces in the source, and the column where it starts there
    had: usize,
    col: usize,
    /// Spaces in the result
    gap: usize,
    /// Parts of lines below each other only line up if they are of one kind
    kind: &'a str,
}

enum Line<'a> {
    Code { indent: usize, parts: Vec<Part<'a>>, more: bool },
    /// As it is in the source
    Raw(&'a str),
    Blank,
}

/// A bracket, or a word such as `def` up to its `end`
struct Level {
    /// The indentation of the line that opened it, and of what is in it
    base: usize,
    inner: usize,
    /// A list of things between brackets, where a comma does not continue a statement
    list: bool,
    /// The indentation of the statement that is being read, and of its latest line
    stmt: usize,
    cur: usize,
    /// Still on the first statement of `if` or `def`, which is its condition or its parameters
    head: bool,
    /// Nothing in it yet
    fresh: bool,
    /// `{` of a literal that needs a space, because `{{` and `{%` are macro code
    wide: bool,
}

pub fn format(src: &str) -> Result<String, Diag> {
    let (ast, roles) = parse_roles(src)?;
    let out = layout(src, &roles)?;
    let same = solid(src) == solid(&out) && parse_roles(&out).is_ok_and(|(new, _)| shape(&ast) == shape(&new));
    if same {
        // Lines keep ending the way they do
        return Ok(if src.contains("\r\n") { out.replace("\r\n", "\n").replace('\n', "\r\n") } else { out });
    }
    let at = src.bytes().zip(out.bytes()).take_while(|(a, b)| a == b).count().min(src.len().saturating_sub(1));
    let at = (0..=at).rev().find(|i| src.is_char_boundary(*i)).unwrap_or(0);
    Err(Diag::new(Span::new(0, at, at), "hsn fmt would change what this file does, so it left the file alone").help("this is a mistake in hsn fmt; please report it with the code from around this line"))
}

/// Everything but the spaces
fn solid(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace()).collect()
}

/// The syntax tree without the places in the text.
fn shape(ast: &[Expr]) -> String {
    // `first, *rest = list` uses a variable that is named after its place
    let drop = |s: String, from: &str, to: char| {
        let mut parts = s.split(from);
        let mut out = parts.next().unwrap_or("").to_string();
        for p in parts {
            out.push_str(p.split_once(to).map_or("", |x| x.1));
        }
        out
    };
    drop(drop(format!("{ast:?}"), "Span {", '}'), "\"__splat", '"')
}

/// Can a call or an index follow this, so that a space before `(` or `[` says something?
fn value(t: &Tok) -> bool {
    matches!(t, Tok::Ident(_) | Tok::Const(_) | Tok::IVar(_) | Tok::CVar(_) | Tok::Str(_) | Tok::Words(..) | Tok::Int(_) | Tok::Float(_) | Tok::Sym(_) | Tok::Regex(..)
        | Tok::Op(")" | "]" | "}") | Tok::Kw("self" | "super" | "yield" | "end" | "nil" | "true" | "false"))
}

/// The spaces between two tokens of a line. `had` is how many there are now.
fn gap(p: (&Tok, Role), t: (&Tok, Role), had: usize, wide: bool) -> usize {
    use Tok::{Kw, Op};
    let keep = had.min(1);
    match (p, t) {
        ((Tok::MacroCode, _), _) | (_, (Tok::MacroCode, _)) => had,
        ((Tok::Newline, _), _) => 1,
        (_, (Tok::Newline, _)) => 0,
        // `& : Int -> T`, a block without a name
        ((_, Role::Prefix), (Op(":"), _)) => 1,
        ((_, Role::Prefix), _) | (_, (_, Role::Suffix)) => 0,
        (_, (Op(","), _)) => 0,
        ((Op("(" | "["), _), _) | (_, (Op(")" | "]"), _)) => 0,
        ((Op("{"), Role::Block), (Op("}"), Role::Block)) => 0,
        ((Op("{"), Role::Block), _) | (_, (Op("}"), Role::Block)) => 1,
        ((Op("{"), _), (Op("}"), _)) => 0,
        ((Op("{"), _), _) | (_, (Op("}"), _)) => wide as usize,
        ((_, Role::Before), _) | (_, (_, Role::After)) => 0,
        ((_, Role::After), _) | (_, (_, Role::Before)) => 1,
        ((Op(","), _), _) => 1,
        ((Op("." | "&." | "::"), _), _) => 0,
        ((Op(".." | "..."), _), (Kw("then" | "do"), _)) => 1,
        ((Op(".." | "..."), _), _) => 0,
        (_, (_, Role::Prefix)) => 1,
        (_, (Op("." | "&."), _)) => 0,
        ((p, _), (Op("::"), _)) => if value(p) { keep } else { 1 },
        ((p, _), (Op(".." | "..."), _)) => !value(p) as usize,
        ((_, Role::Lambda), (Op("("), _)) => 0,
        ((p, _), (Op("(" | "["), _)) if value(p) => keep,
        _ => 1,
    }
}

/// Does a statement go on after this, at the end of a line?
fn goes_on(t: &Tok, r: Role, opens: bool, list: bool) -> bool {
    match t {
        _ if matches!(r, Role::Suffix | Role::After | Role::Before | Role::Block | Role::Name) => false,
        Tok::Op(",") => !list,
        Tok::Op("(" | "[" | "{" | ")" | "]" | "}" | "->" | ".." | "...") => false,
        Tok::Op(_) | Tok::Kw("and" | "or" | "not") => true,
        // `puts x if` with the condition on the next line
        Tok::Kw("if" | "unless" | "while" | "until" | "when") => !opens,
        Tok::Label(_) => !list,
        _ => false,
    }
}

/// What is between two tokens, other than spaces
enum Between<'a> {
    Comment { text: &'a str, at: usize },
    Break,
    /// A backslash at the end of a line
    Slash,
    Raw(&'a str),
    /// Something the lexer skips, such as the `@` of `-@`
    Other(&'a str),
}

fn between<'a>(src: &'a str, lo: usize, hi: usize, bodies: &[(usize, usize)]) -> Vec<Between<'a>> {
    let b = src.as_bytes();
    let (mut out, mut i) = (vec![], lo);
    while i < hi {
        if let Some((_, end)) = bodies.iter().find(|x| x.0 == i && x.1 > i) {
            out.push(Between::Raw(&src[i..*end]));
            i = *end;
            continue;
        }
        match b[i] {
            b'\n' => out.push(Between::Break),
            b'\\' if b.get(i + 1) == Some(&b'\n') => {
                out.push(Between::Slash);
                i += 1;
            }
            b'#' => {
                let end = src[i..hi].find('\n').map_or(hi, |n| i + n);
                out.push(Between::Comment { text: src[i..end].trim_end(), at: i });
                i = end;
                continue;
            }
            b' ' | b'\t' | b'\r' => {}
            _ => {
                let end = src[i..hi].find(char::is_whitespace).map_or(hi, |n| i + n);
                out.push(Between::Other(&src[i..end]));
                i = end;
                continue;
            }
        }
        i += 1;
    }
    out
}

fn layout(src: &str, roles: &Roles) -> Result<String, Diag> {
    let (toks, bodies) = lex_all(src)?;
    let place = |at: usize| {
        let start = src[..at].rfind('\n').map_or(0, |i| i + 1);
        let before = &src[start..at];
        (before.chars().count(), before.chars().rev().take_while(|c| *c == ' ' || *c == '\t').count())
    };
    let level = |base: usize, inner: usize, list: bool, head: bool| Level { base, inner, list, stmt: inner, cur: base, head, fresh: true, wide: false };
    let mut levels = vec![level(0, 0, false, false)];
    let mut lines: Vec<Line> = vec![];
    let mut parts: Vec<Part> = vec![];
    let mut indent = 0;
    // The token before this one, and where it ends
    let mut prev: Option<(usize, usize)> = None;
    let mut end = 0;
    // Has the statement ended since?
    let mut ended = true;
    let mut i = 0;
    while i < toks.len() {
        let t = &toks[i];
        let (lo, mut hi) = (t.span.lo as usize, t.span.hi as usize);
        let eof = matches!(t.tok, Tok::Eof);
        if matches!(t.tok, Tok::Newline) && src[lo..hi] != *";" {
            ended = true;
            i += 1;
            continue;
        }
        // A command between backticks is four tokens in one place
        let mut last = i;
        while toks.get(last + 1).is_some_and(|n| n.span.lo == t.span.lo) && !matches!(t.tok, Tok::MacroBody | Tok::Eof) && !matches!(toks[last + 1].tok, Tok::Newline | Tok::Eof) {
            last += 1;
            hi = hi.max(toks[last].span.hi as usize);
        }
        let role = roles.of[i];
        let closes = match &t.tok {
            Tok::Op(")" | "]" | "}") | Tok::Kw("end") => levels.len() > 1,
            _ => false,
        };
        let middle = matches!(t.tok, Tok::Kw("else" | "elsif" | "when" | "rescue" | "ensure"));

        // What comes before it: the rest of the line, comments and empty lines
        let all = between(src, end, lo, &bodies);
        let breaks = prev.is_none() || all.iter().any(|b| matches!(b, Between::Break | Between::Slash | Between::Raw(_))) || matches!(t.tok, Tok::MacroBody);
        if breaks {
            let top = levels.last().unwrap();
            let before = prev.map(|(p, _)| (&toks[p].tok, roles.of[p], roles.opens[p] > 0));
            let slash = all.iter().any(|b| matches!(b, Between::Slash));
            let on = before.is_some_and(|(p, r, o)| goes_on(p, r, o, top.list)) || matches!(t.tok, Tok::Op("." | "&.")) && role == Role::Plain || slash;
            let (base, inner) = (top.base, top.inner);
            let new = if closes || middle && !on {
                base
            } else if on {
                if top.head { base + 2 } else { top.stmt + 1 }
            } else {
                inner
            };
            let source = place(lo).0;
            let mut started = prev.is_none();
            let mut empty = 0;
            // No empty line after what opens something, such as `def name(a)` or `do |x|`
            let opened = before.is_some_and(|(p, r, _)| r == Role::After || matches!(p, Tok::Kw("do" | "then" | "else" | "begin" | "ensure")));
            let fresh = prev.is_none() || !on && (top.fresh || top.head || opened);
            let mut shown = false;
            for b in all {
                match b {
                    Between::Comment { text, at } if !started => {
                        let (col, had) = place(at);
                        parts.push(Part { text, had, col, gap: had.clamp(1, 2), kind: "#" });
                    }
                    Between::Comment { text, at } => {
                        end_line(&mut lines, indent, &mut parts);
                        if empty > 1 && !(fresh && !shown) {
                            lines.push(Line::Blank);
                        }
                        empty = 0;
                        shown = true;
                        // Above `when` or `else` it can belong to that, or to what is before it
                        let col = place(at).0;
                        let to = if closes || middle && col > source { inner } else { new };
                        lines.push(Line::Code { indent: to, parts: vec![Part { text, had: 0, col, gap: 0, kind: "" }], more: false });
                    }
                    Between::Break => {
                        end_line(&mut lines, indent, &mut parts);
                        started = true;
                        empty += 1;
                    }
                    Between::Slash => {
                        parts.push(Part { text: "\\", had: 1, col: 0, gap: 1, kind: "" });
                        end_line(&mut lines, indent, &mut parts);
                        started = true;
                    }
                    Between::Raw(text) => {
                        end_line(&mut lines, indent, &mut parts);
                        lines.push(Line::Raw(text));
                        started = true;
                        empty = 1;
                    }
                    Between::Other(text) => parts.push(Part { text, had: 0, col: 0, gap: 0, kind: "" }),
                }
            }
            end_line(&mut lines, indent, &mut parts);
            if eof {
                break;
            }
            if let Tok::MacroBody = t.tok {
                if lo < hi {
                    lines.push(Line::Raw(&src[lo..hi]));
                }
                prev = Some((i, i));
                end = hi;
                i += 1;
                continue;
            }
            if empty > 1 && !(fresh && !shown) && !(closes || middle && !matches!(t.tok, Tok::Kw("when" | "rescue" | "ensure"))) {
                lines.push(Line::Blank);
            }
            indent = new;
            let top = levels.last_mut().unwrap();
            if !closes && !middle {
                if !on {
                    top.head = false;
                    top.stmt = new;
                }
                top.cur = new;
            }
            if middle {
                top.stmt = base;
                top.cur = base;
                // What follows `when` on the next line is still part of it
                top.head = matches!(t.tok, Tok::Kw("when" | "elsif" | "rescue"));
            }
        } else {
            for b in all {
                if let Between::Other(text) = b {
                    parts.push(Part { text, had: 0, col: 0, gap: 0, kind: "" });
                }
            }
            if eof {
                break;
            }
        }
        let top = levels.last_mut().unwrap();
        if ended && !breaks {
            top.head = false;
        }
        top.fresh = false;
        ended = false;

        let (col, had) = place(lo);
        let text = &src[lo..hi];
        let kind = match &t.tok {
            Tok::Op(o) => *o,
            Tok::Kw(k) => *k,
            _ => "value",
        };
        let space = match prev {
            Some((_, p)) if !parts.is_empty() => gap((&toks[p].tok, roles.of[p]), (&t.tok, role), had, top.wide),
            _ => 0,
        };
        parts.push(Part { text, had, col, gap: space, kind });

        // What it opens and closes
        if closes {
            let old = levels.pop().unwrap();
            let top = levels.last_mut().unwrap();
            if breaks {
                top.cur = old.base;
            }
        }
        for t in &toks[i..=last] {
            if let (Tok::Op(o @ ("(" | "[" | "{")), true) = (&t.tok, last == i) {
                let cur = levels.last().unwrap().cur;
                let block = role == Role::Block;
                let mut new = level(cur, cur + 1, !block, false);
                new.wide = *o == "{" && !block && toks.get(i + 1).is_some_and(|n| matches!(&src[n.span.lo as usize..][..1], "{" | "%"));
                levels.push(new);
            }
        }
        for _ in 0..roles.opens[i] {
            let cur = levels.last().unwrap().cur;
            let head = !matches!(t.tok, Tok::Kw("do" | "begin" | "case"));
            levels.push(level(cur, cur + 1, false, head));
        }
        prev = Some((i, last));
        end = hi;
        i = last + 1;
    }
    line_up(&mut lines);
    Ok(print(&lines))
}

/// Ends a line of code, if there is one.
fn end_line<'a>(lines: &mut Vec<Line<'a>>, indent: usize, parts: &mut Vec<Part<'a>>) {
    if !parts.is_empty() {
        lines.push(Line::Code { indent, parts: std::mem::take(parts), more: true });
    }
}

fn width(s: &str) -> usize {
    s.chars().count()
}

/// Keeps columns: if parts of a kind start at the same place in lines below each other, and one
/// of them has more than one space before it, then they start at the same place again.
fn line_up(lines: &mut [Line]) {
    // (column in the source, line and part of each)
    let mut groups: Vec<(usize, Vec<(usize, usize)>)> = vec![];
    let mut open: Vec<usize> = vec![];
    let mut before = None;
    for (i, l) in lines.iter().enumerate() {
        let Line::Code { indent, parts, more: true } = l else {
            open.clear();
            before = None;
            continue;
        };
        if before != Some(*indent) || parts.iter().any(|p| p.text.contains('\n')) {
            open.clear();
        }
        before = Some(*indent);
        let mut now = vec![];
        for (j, p) in parts.iter().enumerate().filter(|(j, p)| *j > 0 && p.had > 0 && p.gap > 0) {
            let same = |g: &&usize| {
                let (at, of) = &groups[**g];
                let (a, b) = of[of.len() - 1];
                let Line::Code { parts, .. } = &lines[a] else { return false };
                *at == p.col && parts[b].kind == p.kind
            };
            match open.iter().find(same) {
                Some(g) => {
                    let g = *g;
                    groups[g].1.push((i, j));
                    now.push(g);
                }
                None => {
                    groups.push((p.col, vec![(i, j)]));
                    now.push(groups.len() - 1);
                }
            }
        }
        open = now;
    }
    groups.sort_by_key(|g| g.0);
    for (_, of) in groups {
        let start = |lines: &[Line], (a, b): (usize, usize)| {
            let Line::Code { parts, .. } = &lines[a] else { return (0, 0) };
            (parts[..b].iter().map(|p| p.gap + width(p.text)).sum::<usize>(), parts[b].had)
        };
        if of.len() < 2 || of.iter().all(|x| start(lines, *x).1 < 2) {
            continue;
        }
        let comment = matches!(&lines[of[0].0], Line::Code { parts, .. } if parts[of[0].1].kind == "#");
        let least = if comment { of.iter().map(|x| start(lines, *x).1).min().unwrap_or(1).clamp(1, 2) } else { 1 };
        let to = of.iter().map(|x| start(lines, *x).0 + least).max().unwrap_or(0);
        for x in of {
            let at = start(lines, x).0;
            if let Line::Code { parts, .. } = &mut lines[x.0] {
                parts[x.1].gap = to - at;
            }
        }
    }
}

fn print(lines: &[Line]) -> String {
    let mut out = String::new();
    for l in lines {
        match l {
            Line::Blank => out.push('\n'),
            Line::Raw(t) => {
                out.push_str(t);
                if !t.ends_with('\n') {
                    out.push('\n');
                }
            }
            Line::Code { indent, parts, .. } => {
                out.push_str(&"  ".repeat(*indent));
                for p in parts {
                    out.push_str(&" ".repeat(p.gap));
                    out.push_str(p.text);
                }
                out.push('\n');
            }
        }
    }
    out
}
