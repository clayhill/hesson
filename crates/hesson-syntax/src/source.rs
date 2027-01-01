use std::rc::Rc;

/// A byte range in one file of the [`SourceMap`].
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct Span {
    pub file: u32,
    pub lo: u32,
    pub hi: u32,
}

impl Span {
    pub fn new(file: u32, lo: usize, hi: usize) -> Self {
        Span { file, lo: lo as u32, hi: hi as u32 }
    }
    pub fn to(self, end: Span) -> Span {
        if self.file != end.file {
            return self;
        }
        Span { file: self.file, lo: self.lo.min(end.lo), hi: self.hi.max(end.hi) }
    }
}

#[derive(Clone)]
pub struct SourceFile {
    pub name: String,
    pub text: Rc<str>,
    /// Shipped with the compiler, so errors should point at its callers instead.
    pub internal: bool,
    /// For macro output: the call that produced this text.
    pub expanded_from: Option<Span>,
    line_starts: Vec<usize>,
}

#[derive(Default)]
pub struct SourceMap {
    pub files: Vec<SourceFile>,
}

impl SourceMap {
    pub fn add(&mut self, name: &str, text: &str, internal: bool, expanded_from: Option<Span>) -> u32 {
        let mut line_starts = vec![0];
        line_starts.extend(text.bytes().enumerate().filter(|(_, b)| *b == b'\n').map(|(i, _)| i + 1));
        let name = if cfg!(windows) { name.replace('\\', "/") } else { name.into() };
        self.files.push(SourceFile { name, text: text.into(), internal, expanded_from, line_starts });
        (self.files.len() - 1) as u32
    }
    pub fn file(&self, id: u32) -> &SourceFile {
        &self.files[id as usize]
    }
    pub fn text(&self, s: Span) -> &str {
        &self.file(s.file).text[s.lo as usize..s.hi as usize]
    }
    /// 1-based line and column (in characters).
    pub fn line_col(&self, s: Span) -> (usize, usize) {
        let f = self.file(s.file);
        let line = f.line_starts.partition_point(|&b| b <= s.lo as usize);
        let start = f.line_starts[line - 1];
        (line, f.text[start..s.lo as usize].chars().count() + 1)
    }
    pub fn line_text(&self, file: u32, line: usize) -> &str {
        let f = self.file(file);
        let lo = f.line_starts[line - 1];
        let hi = f.line_starts.get(line).copied().unwrap_or(f.text.len());
        f.text[lo..hi].trim_end_matches(['\n', '\r'])
    }
    /// The span in a real file that a possibly macro-generated span came from.
    pub fn origin(&self, mut s: Span) -> Span {
        while let Some(p) = self.file(s.file).expanded_from {
            s = p;
        }
        s
    }
}

/// The one path of a file, without links. Windows gives it as `\\?\C:\...`, which most programs do
/// not understand.
pub fn canonical(p: &std::path::Path) -> std::io::Result<std::path::PathBuf> {
    let p = p.canonicalize()?;
    Ok(match p.to_str().and_then(|s| s.strip_prefix(r"\\?\")).filter(|s| !s.starts_with("UNC")) {
        Some(s) if cfg!(windows) => s.into(),
        _ => p,
    })
}
