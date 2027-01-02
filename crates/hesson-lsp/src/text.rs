//! Positions and file names, the way editors write them.
use std::path::{Path, PathBuf};

/// Editors count lines from 0, and in a line they count UTF-16 units.
pub fn position(text: &str, offset: usize) -> (usize, usize) {
    let mut offset = offset.min(text.len());
    while !text.is_char_boundary(offset) {
        offset -= 1;
    }
    let before = &text[..offset];
    let start = before.rfind('\n').map_or(0, |i| i + 1);
    (before.matches('\n').count(), before[start..].encode_utf16().count())
}

pub fn offset(text: &str, line: usize, character: usize) -> usize {
    let start = if line == 0 { 0 } else { text.match_indices('\n').nth(line - 1).map_or(text.len(), |(i, _)| i + 1) };
    let mut units = 0;
    for (i, c) in text[start..].char_indices() {
        if units >= character || c == '\n' {
            return start + i;
        }
        units += c.len_utf16();
    }
    text.len()
}

/// Where a place in `old` is in `new`, if it is outside the part that was edited.
pub fn shift(old: &str, new: &str, at: usize) -> Option<usize> {
    if old == new {
        return Some(at);
    }
    let (a, b) = (old.as_bytes(), new.as_bytes());
    let start = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    if at <= start {
        return Some(at);
    }
    let most = a.len().min(b.len()) - start;
    let end = a.iter().rev().zip(b.iter().rev()).take(most).take_while(|(x, y)| x == y).count();
    (at >= a.len() - end).then(|| at + b.len() - a.len())
}

pub fn path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let rest = &rest[rest.find('/')?..];
    let (mut out, mut bytes) = (vec![], rest.bytes());
    while let Some(b) = bytes.next() {
        out.push(if b == b'%' {
            let hex = [bytes.next()?, bytes.next()?];
            u8::from_str_radix(std::str::from_utf8(&hex).ok()?, 16).ok()?
        } else {
            b
        });
    }
    let s = String::from_utf8(out).ok()?;
    // `/C:/code` on Windows
    let s = if cfg!(windows) && s.as_bytes().get(2) == Some(&b':') { &s[1..] } else { &s };
    let p = PathBuf::from(s);
    Some(hesson_syntax::canonical(&p).unwrap_or(p))
}

pub fn uri(p: &Path) -> String {
    let s = p.display().to_string();
    let s = if cfg!(windows) { format!("/{}", s.replace('\\', "/").trim_start_matches('/')) } else { s };
    let mut out = String::from("file://");
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"/-._~:".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn positions() {
        let t = "a = \"é😀\"\nb\n";
        let b = t.find("\nb").unwrap() + 1;
        assert_eq!(position(t, b), (1, 0));
        assert_eq!(offset(t, 1, 0), b);
        // The emoji is two units and four bytes
        let quote = t.rfind('"').unwrap();
        assert_eq!(position(t, quote), (0, 8));
        assert_eq!(offset(t, 0, 8), quote);
        assert_eq!(offset(t, 0, 99), t.find('\n').unwrap());
        assert_eq!(offset(t, 9, 0), t.len());
        assert_eq!(position(t, 6), (0, 5), "inside a character");
    }

    #[test]
    fn edits() {
        let (old, new) = ("one two three", "one 2222 three");
        assert_eq!(shift(old, new, 2), Some(2));
        assert_eq!(shift(old, new, 8), Some(9));
        assert_eq!(shift(old, new, 5), None);
        assert_eq!(shift("aa", "aaa", 2), Some(2));
        assert_eq!(shift("", "x", 0), Some(0));
    }

    #[test]
    fn names() {
        let p = Path::new("/nowhere/my file é.hsn");
        assert_eq!(uri(p), "file:///nowhere/my%20file%20%C3%A9.hsn");
        assert_eq!(path(&uri(p)).unwrap(), p);
        #[cfg(windows)]
        {
            assert_eq!(uri(Path::new(r"D:\nowhere\a b.hsn")), "file:///D:/nowhere/a%20b.hsn");
            // The way VS Code writes it
            assert_eq!(path("file:///d%3A/nowhere/a.hsn").unwrap(), Path::new(r"d:\nowhere\a.hsn"));
        }
        assert_eq!(path("untitled:1"), None);
        assert_eq!(path("file:///a%2"), None);
    }
}
