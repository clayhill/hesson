use crate::error::Exit;
use crate::Str;
use std::cell::RefCell;
use std::io::{BufRead, BufWriter, IsTerminal, Stdout, Write};

thread_local! {
    static OUT: RefCell<BufWriter<Stdout>> = RefCell::new(BufWriter::with_capacity(1 << 16, std::io::stdout()));
    /// Someone is watching, so show each line at once
    static TTY: bool = std::io::stdout().is_terminal() || std::env::var_os("HESSON_PLAY").is_some();
}

fn write(s: &str, newline: bool) {
    OUT.with(|o| {
        let mut o = o.borrow_mut();
        // A closed pipe (`hsn run x | head`) ends the program quietly
        let r = o.write_all(s.as_bytes()).and_then(|_| if newline { o.write_all(b"\n") } else { Ok(()) });
        let r = if TTY.with(|t| *t) { r.and_then(|_| o.flush()) } else { r };
        if r.is_err() {
            std::process::exit(0);
        }
    })
}

pub fn puts(s: &str) {
    write(s, !s.ends_with('\n'))
}
pub fn print(s: &str) {
    write(s, false)
}
pub fn warn(s: &str) {
    flush();
    eprintln!("{s}");
}
pub fn flush() {
    OUT.with(|o| {
        let _ = o.borrow_mut().flush();
    })
}
pub fn gets() -> Option<Str> {
    flush();
    let mut s = String::new();
    match std::io::stdin().lock().read_line(&mut s) {
        Ok(0) | Err(_) => None,
        Ok(_) => Some(Str::from(s)),
    }
}
/// Ends the program after running every `ensure`.
pub fn exit(code: i64) -> ! {
    std::panic::resume_unwind(Box::new(Exit(code as i32)))
}
#[track_caller]
pub fn read_file(path: &str) -> Str {
    match std::fs::read_to_string(path) {
        Ok(s) => Str::from(s),
        Err(e) => crate::error("IOError", format!("cannot read {path}: {e}")),
    }
}
#[track_caller]
pub fn write_file(path: &str, text: &str) {
    if let Err(e) = std::fs::write(path, text) {
        crate::error("IOError", format!("cannot write {path}: {e}"))
    }
}
#[track_caller]
pub fn delete_file(path: &str) {
    if let Err(e) = std::fs::remove_file(path) {
        crate::error("IOError", format!("cannot delete {path}: {e}"))
    }
}
pub fn now() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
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
