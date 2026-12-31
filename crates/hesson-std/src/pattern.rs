//! Turns a Ruby regular expression into one for the `regex` crate.
//!
//! `hesson-cli` includes this file too, to check literals before the program runs.

/// The same pattern as the `regex` crate writes it. `flags` are the letters after `/.../`.
///
/// Differences: `^` and `$` match at every line, `/m` lets `.` match a newline, and `\d`,
/// `\w` and `\s` only match ASCII.
pub fn translate(pattern: &str, flags: &str) -> String {
    let mut out = String::from("(?m");
    for f in flags.chars() {
        out.push(if f == 'm' { 's' } else { f });
    }
    out.push(')');
    let mut chars = pattern.chars().peekable();
    // How many `[` are open
    let mut class = 0;
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next() {
                Some('d') => out.push_str("[0-9]"),
                Some('D') => out.push_str("[^0-9]"),
                Some('w') => out.push_str("[a-zA-Z0-9_]"),
                Some('W') => out.push_str("[^a-zA-Z0-9_]"),
                Some('s') => out.push_str("[\\x20\\t\\r\\n\\x0C\\x0B]"),
                Some('S') => out.push_str("[^\\x20\\t\\r\\n\\x0C\\x0B]"),
                Some('h') => out.push_str("[0-9a-fA-F]"),
                Some('H') => out.push_str("[^0-9a-fA-F]"),
                Some('Z') if class == 0 => out.push_str("(?:\\n?\\z)"),
                Some('e') => out.push_str("\\x1B"),
                Some('0') => out.push_str("\\x00"),
                // Ruby lets any character be escaped
                Some(c) if !c.is_ascii_alphanumeric() && !c.is_ascii_punctuation() && c != ' ' => out.push(c),
                Some(' ') if !flags.contains('x') => out.push(' '),
                Some(c) => out.extend(['\\', c]),
                None => out.push('\\'),
            },
            '[' => {
                class += 1;
                out.push(c);
                if class == 1 {
                    if chars.peek() == Some(&'^') {
                        out.extend(chars.next());
                    }
                    // `[]abc]` starts with a plain `]`
                    if chars.peek() == Some(&']') {
                        chars.next();
                        out.push_str("\\]");
                    }
                }
            }
            ']' if class > 0 => {
                class -= 1;
                out.push(c);
            }
            // Inline flags, where `m` means the same as after the literal
            '(' if class == 0 && chars.peek() == Some(&'?') => {
                out.push(c);
                out.extend(chars.next());
                while let Some(f) = chars.next_if(|c| matches!(c, 'i' | 'm' | 'x' | '-')) {
                    out.push(if f == 'm' { 's' } else { f });
                }
            }
            // `[a&&b]`, `[a--b]` and `[a~~b]`: only the first means the same in Ruby
            '-' | '~' if class > 0 && chars.peek() == Some(&c) => out.extend(['\\', c]),
            c => out.push(c),
        }
    }
    out
}
