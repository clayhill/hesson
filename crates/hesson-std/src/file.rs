//! Files, paths and directories.
// `keep` takes the answer of everything, also of what has none
#![allow(clippy::unit_arg)]
use crate::replay::{active, keep, known, past, Bytes};
use crate::thread::world;
use crate::{error, waiting, Array, Str};
use std::cell::RefCell;
use std::fs;
use std::io::{BufRead, BufReader, BufWriter, Cursor, ErrorKind, Write};
use std::path::{Component, Path, PathBuf};
use std::rc::{Rc, Weak};

/// An open file, or one of the three standard streams.
#[derive(Clone)]
pub struct File(Rc<Handle>);

pub(crate) struct Handle {
    path: Str,
    kind: RefCell<Kind>,
}

enum Kind {
    In,
    Out,
    Err,
    Read(BufReader<fs::File>),
    Write(BufWriter<fs::File>),
    /// In `hsn repl`: all of a file, and a file to continue with when there is something new
    Whole(Cursor<Vec<u8>>),
    Later(PathBuf),
    Closed,
}

/// Text that may not be on the disk yet when the program ends
pub(crate) fn flush_files() {
    let files = world().files.take();
    for f in files.iter().filter_map(Weak::upgrade) {
        if let Ok(mut k) = f.kind.try_borrow_mut() {
            if let Kind::Write(w) = &mut *k {
                let _ = w.flush();
            }
        }
    }
}

/// `cannot read notes.txt: there is no such file`
#[cold]
#[track_caller]
fn fail(what: &str, path: &str, e: std::io::Error) -> ! {
    let why = match e.kind() {
        ErrorKind::NotFound => "there is no such file or directory".into(),
        ErrorKind::PermissionDenied => "permission denied".into(),
        ErrorKind::AlreadyExists => "it already exists".into(),
        ErrorKind::InvalidData => "it is not UTF-8 text".into(),
        _ => e.to_string(),
    };
    error("IOError", format!("cannot {what} {path}: {why}"))
}

/// Paths have `/` between their parts, on Windows too.
fn text(p: &Path) -> Str {
    let s = p.to_string_lossy();
    Str::from(if cfg!(windows) { s.replace('\\', "/") } else { s.into_owned() })
}

impl PartialEq for File {
    fn eq(&self, other: &File) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl File {
    fn make(path: &str, kind: Kind) -> File {
        File(Rc::new(Handle { path: Str::from(path), kind: RefCell::new(kind) }))
    }
    /// 0, 1 and 2 are the standard streams
    pub fn standard(n: i64) -> File {
        match n {
            0 => File::make("<STDIN>", Kind::In),
            1 => File::make("<STDOUT>", Kind::Out),
            _ => File::make("<STDERR>", Kind::Err),
        }
    }
    #[track_caller]
    pub fn open(path: &str, mode: &str) -> File {
        let mut o = fs::OpenOptions::new();
        let read = match mode.trim_end_matches('t') {
            "r" => true,
            "w" => {
                o.write(true).create(true).truncate(true);
                false
            }
            "a" => {
                o.append(true).create(true);
                false
            }
            _ => error("ArgumentError", format!("a file opens with mode \"r\", \"w\" or \"a\", not {mode:?}")),
        };
        if active() {
            return File::open_kept(path, read, o);
        }
        if read {
            // Unix opens a directory and only fails when it is read
            if Path::new(path).is_dir() {
                error("IOError", format!("cannot open {path}: it is a directory"));
            }
            return match fs::File::open(path) {
                Ok(f) => File::make(path, Kind::Read(BufReader::new(f))),
                Err(e) => fail("open", path, e),
            };
        }
        match o.open(path) {
            Ok(f) => File::make(path, Kind::Write(BufWriter::new(f))).registered(),
            Err(e) => fail("open", path, e),
        }
    }
    /// So that it is written to the end, also if the program does not close it
    fn registered(self) -> File {
        let mut o = world().files.borrow_mut();
        if o.len() == o.capacity() {
            o.retain(|w: &Weak<Handle>| w.strong_count() > 0);
        }
        o.push(Rc::downgrade(&self.0));
        self
    }
    /// For `hsn repl`. The file may have changed since an earlier line opened it.
    #[track_caller]
    fn open_kept(path: &str, read: bool, how: fs::OpenOptions) -> File {
        if read {
            let b = known(|| format!("open {path}")).unwrap_or_else(|| keep(Bytes(fs::read(path).unwrap_or_else(|e| fail("open", path, e)))));
            return File::make(path, Kind::Whole(Cursor::new(b.0)));
        }
        let whole = std::path::absolute(path).unwrap_or(path.into());
        known(|| format!("open to write {path}")).unwrap_or_else(|| {
            how.open(path).unwrap_or_else(|e| fail("open", path, e));
            keep(())
        });
        File::make(path, Kind::Later(whole)).registered()
    }
    pub fn path(&self) -> Str {
        self.0.path.clone()
    }
    pub fn is_closed(&self) -> bool {
        matches!(*self.0.kind.borrow(), Kind::Closed)
    }
    #[track_caller]
    pub fn close(&self) {
        let old = std::mem::replace(&mut *self.0.kind.borrow_mut(), Kind::Closed);
        if let Kind::Write(mut w) = old {
            if let Err(e) = w.flush() {
                fail("write", &self.0.path, e)
            }
        }
    }
    #[track_caller]
    pub fn flush(&self) {
        match &mut *self.0.kind.borrow_mut() {
            Kind::Write(w) => {
                if let Err(e) = w.flush() {
                    fail("write", &self.0.path, e)
                }
            }
            Kind::Out => crate::flush(),
            _ => {}
        }
    }
    #[track_caller]
    pub fn write(&self, s: &str) {
        let mut kind = self.0.kind.borrow_mut();
        if let Kind::Later(p) = &*kind {
            if past() {
                return;
            }
            match fs::OpenOptions::new().append(true).create(true).open(p) {
                Ok(f) => *kind = Kind::Write(BufWriter::new(f)),
                Err(e) => fail("write", &self.0.path, e),
            }
        }
        let r = match &mut *kind {
            Kind::Later(_) => Ok(()),
            Kind::Out => {
                crate::print(s);
                Ok(())
            }
            Kind::Err if past() => Ok(()),
            Kind::Err => {
                crate::flush();
                std::io::stderr().write_all(s.as_bytes())
            }
            Kind::Write(w) => w.write_all(s.as_bytes()),
            Kind::Closed => error("IOError", format!("{} is closed", self.0.path)),
            Kind::In | Kind::Read(_) | Kind::Whole(_) => error("IOError", format!("{} is not open for writing", self.0.path)),
        };
        if let Err(e) = r {
            fail("write", &self.0.path, e)
        }
    }
    #[track_caller]
    fn reading<T: Send>(&self, f: impl FnOnce(&mut dyn BufRead) -> std::io::Result<T> + Send) -> T {
        // Someone who types may take a while, so other threads go on, and may use this too
        if matches!(*self.0.kind.borrow(), Kind::In) {
            crate::flush();
            return waiting(|| f(&mut std::io::stdin().lock())).unwrap_or_else(|e| fail("read", &self.0.path, e));
        }
        let r = match &mut *self.0.kind.borrow_mut() {
            Kind::Read(r) => f(r),
            Kind::Whole(r) => f(r),
            Kind::Closed => error("IOError", format!("{} is closed", self.0.path)),
            _ => error("IOError", format!("{} is not open for reading", self.0.path)),
        };
        r.unwrap_or_else(|e| fail("read", &self.0.path, e))
    }
    /// The rest of the file
    #[track_caller]
    pub fn read(&self) -> Str {
        let typed = matches!(*self.0.kind.borrow(), Kind::In);
        if let Some(v) = typed.then(|| known(|| "read".into())).flatten() {
            return v;
        }
        let s = self.reading(|r| {
            let mut s = String::new();
            r.read_to_string(&mut s).map(|_| s)
        }).into();
        if typed { keep(s) } else { s }
    }
    /// The next line with its line break
    #[track_caller]
    pub fn gets(&self) -> Option<Str> {
        if matches!(*self.0.kind.borrow(), Kind::In) {
            return crate::gets();
        }
        self.reading(|r| {
            let mut s = String::new();
            Ok(if r.read_line(&mut s)? == 0 { None } else { Some(s) })
        }).map(Str::from)
    }
}

#[track_caller]
pub fn read_file(path: &str) -> Str {
    if let Some(v) = known(|| format!("read {path}")) {
        return v;
    }
    keep(waiting(|| fs::read_to_string(path)).map_or_else(|e| fail("read", path, e), Str::from))
}
#[track_caller]
pub fn write_file(path: &str, text: &str) {
    if let Some(v) = known(|| format!("write {path}")) {
        return v;
    }
    keep(waiting(|| fs::write(path, text)).unwrap_or_else(|e| fail("write", path, e)))
}
#[track_caller]
pub fn delete_file(path: &str) {
    if let Some(v) = known(|| format!("delete {path}")) {
        return v;
    }
    keep(fs::remove_file(path).unwrap_or_else(|e| fail("delete", path, e)))
}

pub mod path {
    use super::*;

    pub fn exists(p: &str) -> bool {
        if let Some(v) = known(|| format!("exists {p}")) {
            return v;
        }
        keep(Path::new(p).exists())
    }
    pub fn is_file(p: &str) -> bool {
        if let Some(v) = known(|| format!("is_file {p}")) {
            return v;
        }
        keep(Path::new(p).is_file())
    }
    pub fn is_dir(p: &str) -> bool {
        if let Some(v) = known(|| format!("is_dir {p}")) {
            return v;
        }
        keep(Path::new(p).is_dir())
    }
    pub fn is_link(p: &str) -> bool {
        if let Some(v) = known(|| format!("is_symlink {p}")) {
            return v;
        }
        keep(Path::new(p).is_symlink())
    }
    #[cfg(unix)]
    pub fn is_executable(p: &str) -> bool {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    pub fn is_executable(p: &str) -> bool {
        let e = Path::new(p).extension().map(|e| e.to_string_lossy().to_lowercase());
        is_file(p) && e.is_some_and(|e| ["exe", "bat", "cmd", "com"].contains(&e.as_str()))
    }
    #[track_caller]
    pub fn size(p: &str) -> i64 {
        if let Some(v) = known(|| format!("size {p}")) {
            return v;
        }
        keep(fs::metadata(p).map_or_else(|e| fail("read", p, e), |m| m.len() as i64))
    }
    /// Seconds and nanoseconds since 1970
    #[track_caller]
    pub fn modified(p: &str) -> (i64, i64) {
        if let Some(v) = known(|| format!("modified {p}")) {
            return v;
        }
        match fs::metadata(p).and_then(|m| m.modified()) {
            Ok(t) => keep(crate::time::since_epoch(t)),
            Err(e) => fail("read", p, e),
        }
    }
    #[track_caller]
    pub fn rename(from: &str, to: &str) {
        if let Some(v) = known(|| format!("rename {from} {to}")) {
            return v;
        }
        keep(fs::rename(from, to).unwrap_or_else(|e| fail("rename", from, e)))
    }
    /// Copies a file with its permissions
    #[track_caller]
    pub fn copy(from: &str, to: &str) {
        if let Some(v) = known(|| format!("copy {from} {to}")) {
            return v;
        }
        let to = into_dir(from, to);
        // Copying a file to itself would leave it empty
        if let (Ok(a), Ok(b)) = (fs::canonicalize(from), fs::canonicalize(&to)) {
            if a == b {
                error("ArgumentError", format!("{from} and {} are the same file", to.display()));
            }
        }
        if let Err(e) = waiting(|| fs::copy(from, &to)) {
            fail("copy", from, e)
        }
        keep(())
    }
    /// `to`, or a place in it when it is a directory
    fn into_dir(from: &str, to: &str) -> PathBuf {
        match Path::new(from).file_name() {
            Some(n) if Path::new(to).is_dir() => Path::new(to).join(n),
            _ => to.into(),
        }
    }
    /// Moves a file or directory, to another disk if needed
    #[track_caller]
    pub fn shift(from: &str, to: &str) {
        if let Some(v) = known(|| format!("move {from} {to}")) {
            return v;
        }
        let to = into_dir(from, to);
        match fs::rename(from, &to) {
            Ok(()) => {}
            Err(e) if e.kind() == ErrorKind::CrossesDevices => {
                copy_all(Path::new(from), &to).unwrap_or_else(|e| fail("copy", from, e));
                remove_all(from, false);
            }
            Err(e) => fail("move", from, e),
        }
        keep(())
    }
    #[track_caller]
    pub fn copy_tree(from: &str, to: &str) {
        if let Some(v) = known(|| format!("copy all {from} {to}")) {
            return v;
        }
        let to = into_dir(from, to);
        let whole = |p: &Path| std::path::absolute(p).map(|p| tidy(&p)).unwrap_or_default();
        if Path::new(from).is_dir() && whole(&to).starts_with(whole(Path::new(from))) {
            error("ArgumentError", format!("cannot copy {from} into itself"));
        }
        keep(waiting(|| copy_all(Path::new(from), &to)).unwrap_or_else(|e| fail("copy", from, e)))
    }
    fn copy_all(from: &Path, to: &Path) -> std::io::Result<()> {
        #[cfg(unix)]
        if from.is_symlink() {
            return std::os::unix::fs::symlink(fs::read_link(from)?, to);
        }
        if !from.is_dir() {
            return fs::copy(from, to).map(|_| ());
        }
        fs::create_dir_all(to)?;
        for e in fs::read_dir(from)? {
            let e = e?;
            copy_all(&e.path(), &to.join(e.file_name()))?;
        }
        Ok(())
    }
    /// Deletes a file, or a directory with everything in it. Links are not followed.
    #[track_caller]
    pub fn remove_all(p: &str, force: bool) {
        if let Some(v) = known(|| format!("delete all {p}")) {
            return v;
        }
        let path = Path::new(p);
        let r = match fs::symlink_metadata(path) {
            Ok(m) if m.is_dir() => fs::remove_dir_all(path),
            Ok(_) => fs::remove_file(path),
            Err(e) => Err(e),
        };
        match r {
            Err(e) if !(force && e.kind() == ErrorKind::NotFound) => fail("delete", p, e),
            _ => keep(()),
        }
    }
    /// Creates the file or sets the time it was changed to now
    #[track_caller]
    pub fn touch(p: &str) {
        if let Some(v) = known(|| format!("touch {p}")) {
            return v;
        }
        let r = fs::OpenOptions::new().append(true).create(true).open(p);
        if let Err(e) = r.and_then(|f| f.set_modified(std::time::SystemTime::now())) {
            fail("change", p, e)
        }
        keep(())
    }
    pub fn join(parts: &Array<Str>) -> Str {
        let mut out = String::new();
        for (i, p) in parts.iter().enumerate() {
            let p = p.as_str();
            if i == 0 {
                out.push_str(p);
                continue;
            }
            out.truncate(out.trim_end_matches('/').len());
            out.push('/');
            out.push_str(p.trim_start_matches('/'));
        }
        Str::from(out)
    }
    pub fn dirname(p: &str) -> Str {
        match Path::new(p).parent() {
            Some(d) if d.as_os_str().is_empty() => Str::from("."),
            Some(d) => text(d),
            None if p.is_empty() => Str::from("."),
            None => Str::from(p),
        }
    }
    pub fn basename(p: &str, suffix: &str) -> Str {
        let name = Path::new(p).components().next_back().map_or(String::new(), |c| c.as_os_str().to_string_lossy().into_owned());
        let cut = if suffix == ".*" { extname(&name).to_string() } else { suffix.to_string() };
        match name.strip_suffix(&cut) {
            Some(n) if !n.is_empty() => Str::from(n),
            _ => Str::from(name),
        }
    }
    pub fn extname(p: &str) -> Str {
        Path::new(p).extension().map_or(Str::from(""), |e| Str::from(format!(".{}", e.to_string_lossy())))
    }
    /// Resolves `.` and `..` without looking at the disk
    fn tidy(p: &Path) -> PathBuf {
        let mut out = PathBuf::new();
        for c in p.components() {
            match c {
                Component::ParentDir => {
                    out.pop();
                }
                Component::CurDir => {}
                c => out.push(c),
            }
        }
        out
    }
    #[track_caller]
    pub fn expand(p: &str, dir: &str) -> Str {
        let home = |p: &str| match p.strip_prefix('~') {
            Some(rest) if rest.is_empty() || rest.starts_with(['/', '\\']) => PathBuf::from(format!("{}{rest}", dir::home())),
            _ => p.into(),
        };
        let p = home(dir).join(home(p));
        let p = if p.is_absolute() { p } else { Path::new(dir::pwd().as_str()).join(p) };
        text(&tidy(&p))
    }
    #[track_caller]
    pub fn real(p: &str) -> Str {
        match fs::canonicalize(p) {
            Ok(r) => Str::from(text(&r).trim_start_matches("//?/")),
            Err(e) => fail("find", p, e),
        }
    }
}

pub mod dir {
    use super::*;

    #[track_caller]
    pub fn pwd() -> Str {
        std::env::current_dir().map_or_else(|e| fail("read", "the current directory", e), |p| text(&p))
    }
    #[track_caller]
    pub fn change(p: &str) {
        std::env::set_current_dir(p).unwrap_or_else(|e| fail("go to", p, e))
    }
    #[track_caller]
    pub fn home() -> Str {
        match std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")) {
            Ok(h) => text(Path::new(&h)),
            Err(_) => error("IOError", "this user has no home directory"),
        }
    }
    pub fn temporary() -> Str {
        let t = text(&std::env::temp_dir());
        Str::from(if t.len() > 1 { t.trim_end_matches('/') } else { &t })
    }
    /// Makes a directory with a name that nobody else has, readable by this user only
    #[track_caller]
    pub fn unique(prefix: &str) -> Str {
        if let Some(v) = known(|| format!("unique {prefix}")) {
            return v;
        }
        for _ in 0..100 {
            // The hasher starts from a random number
            use std::hash::{BuildHasher, Hasher};
            let n = std::collections::hash_map::RandomState::new().build_hasher().finish();
            let p = format!("{}/{prefix}{}-{n:016x}", temporary(), std::process::id());
            #[allow(unused_mut)]
            let mut b = fs::DirBuilder::new();
            #[cfg(unix)]
            std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
            match b.create(&p) {
                Ok(()) => return keep(Str::from(p)),
                Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
                Err(e) => fail("create", &p, e),
            }
        }
        error("IOError", "cannot make a temporary directory")
    }
    #[track_caller]
    pub fn make(p: &str, all: bool) {
        if let Some(v) = known(|| format!("make {p}")) {
            return v;
        }
        let r = if all { fs::create_dir_all(p) } else { fs::create_dir(p) };
        keep(r.unwrap_or_else(|e| fail("create", p, e)))
    }
    #[track_caller]
    pub fn remove(p: &str) {
        if let Some(v) = known(|| format!("remove {p}")) {
            return v;
        }
        keep(fs::remove_dir(p).unwrap_or_else(|e| fail("delete", p, e)))
    }
    /// The names in a directory, sorted
    #[track_caller]
    pub fn children(p: &str) -> Array<Str> {
        if let Some(v) = known::<Vec<Str>>(|| format!("list {p}")) {
            return Array::from(v);
        }
        match names(Path::new(p)) {
            Ok(v) => Array::from(keep(v.into_iter().map(Str::from).collect::<Vec<_>>())),
            Err(e) => fail("read", p, e),
        }
    }
    fn names(p: &Path) -> std::io::Result<Vec<String>> {
        let mut v = vec![];
        for e in fs::read_dir(p)? {
            v.push(e?.file_name().to_string_lossy().into_owned());
        }
        v.sort();
        Ok(v)
    }

    /// Paths that match a pattern with `*`, `**/`, `?`, `[a-z]` and `{a,b}`, sorted. A name that
    /// starts with a dot only matches a pattern that does too.
    pub fn glob(pattern: &str, base: &str) -> Array<Str> {
        if let Some(v) = known::<Vec<Str>>(|| format!("glob {pattern} {base}")) {
            return Array::from(v);
        }
        let mut out: Vec<Str> = vec![];
        for p in braces(pattern) {
            let mut found = vec![];
            let (start, rest) = match p.find(|c: char| c != '/') {
                Some(0) => (String::new(), &p[..]),
                Some(n) => ("/".into(), &p[n..]),
                None => continue,
            };
            let parts: Vec<&str> = rest.split('/').filter(|s| !s.is_empty()).collect();
            search(base, start, &parts, p.ends_with('/'), &mut found);
            found.sort();
            for f in found {
                let f = Str::from(f);
                if !out.contains(&f) {
                    out.push(f);
                }
            }
        }
        Array::from(keep(out))
    }

    fn search(base: &str, at: String, parts: &[&str], only_dirs: bool, out: &mut Vec<String>) {
        let here = |p: &str| if base.is_empty() || p.starts_with('/') { PathBuf::from(if p.is_empty() { "." } else { p }) } else { Path::new(base).join(p) };
        let below = |n: &str| if at.is_empty() || at.ends_with('/') { format!("{at}{n}") } else { format!("{at}/{n}") };
        let Some((first, rest)) = parts.split_first() else {
            if !only_dirs || here(&at).is_dir() {
                out.push(if only_dirs { at + "/" } else { at });
            }
            return;
        };
        if *first == "**" && !rest.is_empty() {
            search(base, at.clone(), rest, only_dirs, out);
            for n in names(&here(&at)).unwrap_or_default() {
                let p = below(&n);
                // Following links could go round in circles
                if !n.starts_with('.') && here(&p).is_dir() && !here(&p).is_symlink() {
                    search(base, p, parts, only_dirs, out);
                }
            }
            return;
        }
        if !first.contains(['*', '?', '[', '\\']) {
            let p = below(first);
            if here(&p).exists() {
                search(base, p, rest, only_dirs, out);
            }
            return;
        }
        let pattern: Vec<char> = first.chars().collect();
        for n in names(&here(&at)).unwrap_or_default() {
            if (!n.starts_with('.') || first.starts_with('.')) && matches(&pattern, &n.chars().collect::<Vec<_>>()) {
                let p = below(&n);
                if rest.is_empty() || here(&p).is_dir() {
                    search(base, p, rest, only_dirs, out);
                }
            }
        }
    }

    /// `a{b,c}` as `ab` and `ac`
    fn braces(p: &str) -> Vec<String> {
        let Some(lo) = p.find('{') else { return vec![p.into()] };
        let (mut depth, mut from, mut options) = (0, lo + 1, vec![]);
        for (i, c) in p[lo..].char_indices().map(|(i, c)| (lo + i, c)) {
            match c {
                '{' => depth += 1,
                ',' if depth == 1 => {
                    options.push(&p[from..i]);
                    from = i + 1;
                }
                '}' if depth == 1 => {
                    options.push(&p[from..i]);
                    return options.iter().flat_map(|o| braces(&format!("{}{o}{}", &p[..lo], &p[i + 1..]))).collect();
                }
                '}' => depth -= 1,
                _ => {}
            }
        }
        vec![p.into()]
    }

    /// One part of a path. Goes back to the last `*` only, so it takes no exponential time.
    pub(super) fn matches(p: &[char], s: &[char]) -> bool {
        let (mut i, mut j, mut star) = (0, 0, None);
        while j < s.len() {
            if p.get(i) == Some(&'*') {
                star = Some((i, j));
                i += 1;
                continue;
            }
            match one(&p[i..], s[j]) {
                Some(n) => {
                    i += n;
                    j += 1;
                }
                None => match star {
                    Some((a, b)) => {
                        star = Some((a, b + 1));
                        i = a + 1;
                        j = b + 1;
                    }
                    None => return false,
                },
            }
        }
        p[i..].iter().all(|c| *c == '*')
    }
    /// How much of the pattern `c` uses up, if it matches
    fn one(p: &[char], c: char) -> Option<usize> {
        match p.first()? {
            '?' => Some(1),
            '\\' if p.len() > 1 => (p[1] == c).then_some(2),
            '[' => {
                let not = matches!(p.get(1), Some('^' | '!'));
                let lo = 1 + not as usize;
                let Some(end) = p[lo..].iter().skip(1).position(|c| *c == ']').map(|n| lo + n + 1) else { return (c == '[').then_some(1) };
                let (mut i, mut hit) = (lo, false);
                while i < end {
                    if i + 2 < end && p[i + 1] == '-' {
                        hit |= (p[i]..=p[i + 2]).contains(&c);
                        i += 3;
                    } else {
                        hit |= p[i] == c;
                        i += 1;
                    }
                }
                (hit != not).then_some(end + 1)
            }
            x => (*x == c).then_some(1),
        }
    }
    /// `File.fnmatch?` for a name without `/`
    pub fn fits(pattern: &str, name: &str) -> bool {
        let n: Vec<char> = name.chars().collect();
        braces(pattern).iter().any(|p| matches(&p.chars().collect::<Vec<_>>(), &n))
    }
}
