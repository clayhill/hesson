use crate::error::Exit;
use crate::replay::{known, past};
use crate::Str;
use std::io::{BufRead, BufWriter, IsTerminal, Stdout, Write};
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

struct Out {
    text: BufWriter<Stdout>,
    /// Someone is watching, so show each line at once
    watched: bool,
    /// In an extension of Ruby: what goes to its `$stdout` later
    kept: Option<Vec<u8>>,
}

/// Workers of `Parallel` write here too, a line at a time
static OUT: LazyLock<Mutex<Out>> = LazyLock::new(|| Mutex::new(Out {
    text: BufWriter::with_capacity(1 << 16, std::io::stdout()),
    watched: std::io::stdout().is_terminal() || std::env::var_os("HESSON_PLAY").is_some(),
    kept: None,
}));

fn out() -> MutexGuard<'static, Out> {
    OUT.lock().unwrap_or_else(PoisonError::into_inner)
}

fn write(s: &str, newline: bool) {
    if past() {
        return;
    }
    let mut o = out();
    if let Some(k) = &mut o.kept {
        k.extend_from_slice(s.as_bytes());
        k.extend(newline.then_some(b'\n'));
        return;
    }
    // A closed pipe (`hsn run x | head`) ends the program quietly
    let r = o.text.write_all(s.as_bytes()).and_then(|_| if newline { o.text.write_all(b"\n") } else { Ok(()) });
    let r = if o.watched { r.and_then(|_| o.text.flush()) } else { r };
    if r.is_err() {
        std::process::exit(0);
    }
}

pub fn puts(s: &str) {
    write(s, !s.ends_with('\n'))
}
pub fn print(s: &str) {
    write(s, false)
}
pub fn warn(s: &str) {
    if past() {
        return;
    }
    flush();
    eprintln!("{s}");
}
pub fn flush() {
    #[cfg(feature = "ruby")]
    {
        // Ruby may print with this too, so the lock is free by then
        let text = out().kept.as_mut().map(std::mem::take).unwrap_or_default();
        if text.is_empty() || crate::ruby::print(&text) {
            return;
        }
        let _ = out().text.write_all(&text);
    }
    let _ = out().text.flush();
}
#[cfg(feature = "ruby")]
pub(crate) fn keep() {
    out().kept = Some(vec![]);
}
#[cfg(feature = "ruby")]
pub(crate) fn has_text() -> bool {
    out().kept.as_ref().is_some_and(|k| !k.is_empty())
}
pub fn gets() -> Option<Str> {
    if let Some(v) = known(|| "gets".into()) {
        return v;
    }
    flush();
    let line = crate::waiting(|| {
        let mut s = String::new();
        std::io::stdin().lock().read_line(&mut s).is_ok_and(|n| n > 0).then_some(s)
    });
    crate::replay::keep(line.map(Str::from))
}
/// Ends the program after running every `ensure`.
pub fn exit(code: i64) -> ! {
    std::panic::resume_unwind(Box::new(Exit(code as i32)))
}
pub fn args() -> crate::Array<Str> {
    crate::Array::from(std::env::args().skip(1).map(Str::from).collect::<Vec<_>>())
}
/// The name of the running program, for usage texts.
pub fn program_name() -> Str {
    let name = std::env::current_exe().ok().and_then(|p| Some(p.file_stem()?.to_string_lossy().into_owned())).unwrap_or_default();
    // Loose scripts are built as `name_1234abcd`
    Str::from(match name.rsplit_once('_') {
        Some((a, b)) if b.len() == 8 && b.chars().all(|c| c.is_ascii_hexdigit()) => a,
        _ => &name,
    })
}
