//! Exceptions are Rust unwinds that carry a Hesson object.
use crate::Str;
use std::any::Any;
use std::cell::{Cell, RefCell};
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe, Location};

type Payload = Box<dyn Any + Send>;

struct Raised {
    value: Box<dyn Any>,
    line: u32,
}
// SAFETY: a panic payload must be Send because panics can cross threads. A
// Hesson program runs on one thread, and `run` never lets a payload leave it.
unsafe impl Send for Raised {}

/// An error raised by this crate, turned into an exception object when rescued.
struct Native {
    kind: &'static str,
    msg: String,
    line: u32,
}

/// `break` or `return` leaving a closure.
struct Leaving {
    id: u64,
    how: u8,
}

pub const BREAK: u8 = 0;
pub const RETURN: u8 = 1;

thread_local! {
    static LAST_PANIC: RefCell<(String, u32)> = const { RefCell::new((String::new(), 0)) };
    static NEXT_ID: Cell<u64> = const { Cell::new(0) };
}

#[track_caller]
pub fn raise<E: 'static>(value: E) -> ! {
    raise_at(value, Location::caller().line())
}
pub fn raise_at<E: 'static>(value: E, line: u32) -> ! {
    resume_unwind(Box::new(Raised { value: Box::new(value), line }))
}

#[cold]
#[track_caller]
pub fn error(kind: &'static str, msg: impl Into<String>) -> ! {
    resume_unwind(Box::new(Native { kind, msg: msg.into(), line: Location::caller().line() }))
}

#[track_caller]
pub fn not_nil<T>(v: Option<T>) -> T {
    match v {
        Some(v) => v,
        None => error("NilError", "expected a value, got nil"),
    }
}

#[cold]
#[track_caller]
pub fn cast_failed(want: &str) -> ! {
    error("TypeError", format!("this value is not {} {want}", if want.starts_with(['A', 'E', 'I', 'O']) { "an" } else { "a" }))
}

pub struct Caught(Payload);

/// Run a `begin` body. Only exceptions are caught, not `break` or `return`.
pub fn catch<T>(f: impl FnOnce() -> T) -> Result<T, Caught> {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(v) => Ok(v),
        Err(p) if p.is::<Leaving>() || p.is::<Exit>() => resume_unwind(p),
        Err(p) => Err(Caught(p)),
    }
}

/// Run code that is followed by an `ensure`; continue with [`resume`].
pub fn attempt<T>(f: impl FnOnce() -> T) -> Result<T, Caught> {
    catch_unwind(AssertUnwindSafe(f)).map_err(Caught)
}
pub fn resume<T>(r: Result<T, Caught>) -> T {
    match r {
        Ok(v) => v,
        Err(c) => resume_unwind(c.0),
    }
}

fn panic_text(p: &Payload) -> (&'static str, String, u32) {
    let (msg, line) = LAST_PANIC.with(|l| l.borrow().clone());
    let msg = if let Some(s) = p.downcast_ref::<&str>() {
        s.to_string()
    } else if let Some(s) = p.downcast_ref::<String>() {
        s.clone()
    } else {
        msg
    };
    if msg.ends_with("with overflow") {
        ("OverflowError", "the result does not fit in 64 bits".into(), line)
    } else {
        ("RuntimeError", msg, line)
    }
}

impl Caught {
    /// The exception object and the line it was raised on.
    pub fn exception<E: 'static>(self, wrap: impl FnOnce(Str, Str) -> E) -> (E, u32) {
        let p = match self.0.downcast::<Raised>() {
            Ok(r) => {
                let line = r.line;
                match r.value.downcast::<E>() {
                    Ok(e) => return (*e, line),
                    Err(_) => unreachable!("only exceptions are raised"),
                }
            }
            Err(p) => p,
        };
        let (kind, msg, line) = match p.downcast_ref::<Native>() {
            Some(n) => (n.kind, n.msg.clone(), n.line),
            None => panic_text(&p),
        };
        (wrap(Str::from(kind), Str::from(msg)), line)
    }
}

/// How a `begin` body with `return`, `break` or `next` in it finished.
pub enum Flow<T, R, N> {
    Value(T),
    Return(R),
    Break,
    Next(N),
}

/// Lets a closure end the call it was passed to.
pub struct Escape(u64);

impl Escape {
    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
        Escape(NEXT_ID.with(|n| {
            n.set(n.get() + 1);
            n.get()
        }))
    }
    pub fn leave(&self, how: u8) -> ! {
        resume_unwind(Box::new(Leaving { id: self.0, how }))
    }
    pub fn run<T>(&self, f: impl FnOnce() -> T) -> Result<T, u8> {
        match catch_unwind(AssertUnwindSafe(f)) {
            Ok(v) => Ok(v),
            Err(p) => match p.downcast_ref::<Leaving>() {
                Some(l) if l.id == self.0 => Err(l.how),
                _ => resume_unwind(p),
            },
        }
    }
}

pub(crate) struct Exit(pub i32);

/// Entry point of every program. `lines` maps generated lines to source lines.
pub fn run(main: fn(), files: &'static [&'static str], lines: &'static [(u32, u32, u32)], report: fn(&dyn Any) -> Option<String>) -> ! {
    std::panic::set_hook(Box::new(|info| {
        let line = info.location().map_or(0, |l| l.line());
        LAST_PANIC.with(|l| *l.borrow_mut() = (info.payload_as_str().unwrap_or("panic").to_string(), line));
    }));
    // Recursive code needs far more stack than the default 8 MB; it is only reserved, not used
    let t = std::thread::Builder::new().stack_size(1 << 30).spawn(move || {
        let r = catch_unwind(AssertUnwindSafe(main));
        crate::flush();
        let Err(p) = r else { return 0 };
        if let Some(e) = p.downcast_ref::<Exit>() {
            return e.0;
        }
        let (text, line) = match p.downcast_ref::<Raised>() {
            Some(r) => {
                let text = catch_unwind(AssertUnwindSafe(|| report(&*r.value)));
                (text.ok().flatten().unwrap_or_else(|| "exception".into()), r.line)
            }
            None => {
                let (kind, msg, line) = match p.downcast_ref::<Native>() {
                    Some(n) => (n.kind, n.msg.clone(), n.line),
                    None => panic_text(&p),
                };
                (format!("{msg} ({kind})"), line)
            }
        };
        eprintln!("Unhandled exception: {text}");
        let i = lines.partition_point(|l| l.0 <= line);
        if line > 0 && i > 0 {
            let (_, f, l) = lines[i - 1];
            if l > 0 {
                eprintln!("  at {}:{l}", files[f as usize]);
            }
        }
        // Values still alive may be shared with the payload; skip destructors
        std::mem::forget(p);
        1
    });
    let code = t.expect("cannot start the program").join().unwrap_or(1);
    std::process::exit(code)
}
