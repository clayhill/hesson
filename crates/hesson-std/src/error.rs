//! Exceptions are Rust unwinds that carry a Hesson object.
use crate::Str;
use std::any::Any;
use std::cell::{Cell, RefCell};
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe, Location};

type Payload = Box<dyn Any + Send>;

/// Per generated file, by its name without `.rs`: a line, and the file and line it came from.
pub type Lines = &'static [(&'static str, &'static [(u32, u32, u32)])];

/// A place in the generated code.
#[derive(Clone, Copy)]
pub struct At(&'static str, u32);

impl At {
    #[track_caller]
    fn caller() -> At {
        let l = Location::caller();
        At(l.file(), l.line())
    }

    fn source(self, files: &[&'static str], lines: Lines) -> Option<(&'static str, u32)> {
        let name = self.0.rsplit(['/', '\\']).next()?.strip_suffix(".rs")?;
        let lines = lines.iter().find(|l| l.0 == name)?.1;
        let (_, f, l) = *lines.get(lines.partition_point(|l| l.0 <= self.1).checked_sub(1)?)?;
        // Library code has line 0
        (l > 0).then(|| (files[f as usize], l))
    }
}

struct Raised {
    value: Box<dyn Any>,
    at: At,
}
// SAFETY: a panic payload must be Send because panics can cross threads. A
// Hesson program runs on one thread, and `run` never lets a payload leave it.
unsafe impl Send for Raised {}

/// An error raised by this crate, turned into an exception object when rescued.
struct Native {
    kind: &'static str,
    msg: String,
    at: At,
}

/// `break` or `return` leaving a closure.
struct Leaving {
    id: u64,
    how: u8,
}

pub const BREAK: u8 = 0;
pub const RETURN: u8 = 1;

thread_local! {
    static LAST_PANIC: RefCell<(String, At)> = const { RefCell::new((String::new(), At("", 0))) };
    static NEXT_ID: Cell<u64> = const { Cell::new(0) };
}

#[track_caller]
pub fn raise<E: 'static>(value: E) -> ! {
    raise_at(value, At::caller())
}
pub fn raise_at<E: 'static>(value: E, at: At) -> ! {
    resume_unwind(Box::new(Raised { value: Box::new(value), at }))
}

#[cold]
#[track_caller]
pub fn error(kind: &'static str, msg: impl Into<String>) -> ! {
    resume_unwind(Box::new(Native { kind, msg: msg.into(), at: At::caller() }))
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

fn panic_text(p: &Payload) -> (&'static str, String, At) {
    let (msg, at) = LAST_PANIC.with(|l| l.borrow().clone());
    let msg = if let Some(s) = p.downcast_ref::<&str>() {
        s.to_string()
    } else if let Some(s) = p.downcast_ref::<String>() {
        s.clone()
    } else {
        msg
    };
    if msg.ends_with("with overflow") {
        ("OverflowError", "the result does not fit in 64 bits".into(), at)
    } else {
        ("RuntimeError", msg, at)
    }
}

impl Caught {
    /// The exception object and the line it was raised on.
    pub fn exception<E: 'static>(self, wrap: impl FnOnce(Str, Str) -> E) -> (E, At) {
        let p = match self.0.downcast::<Raised>() {
            Ok(r) => {
                let at = r.at;
                match r.value.downcast::<E>() {
                    Ok(e) => return (*e, at),
                    Err(_) => unreachable!("only exceptions are raised"),
                }
            }
            Err(p) => p,
        };
        let (kind, msg, at) = match p.downcast_ref::<Native>() {
            Some(n) => (n.kind, n.msg.clone(), n.at),
            None => panic_text(&p),
        };
        (wrap(Str::from(kind), Str::from(msg)), at)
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

/// Entry point of every program.
pub fn run(main: fn(), files: &'static [&'static str], lines: Lines, report: fn(&dyn Any) -> Option<String>) -> ! {
    std::panic::set_hook(Box::new(|info| {
        let at = info.location().map_or(At("", 0), |l| At(l.file(), l.line()));
        LAST_PANIC.with(|l| *l.borrow_mut() = (info.payload_as_str().unwrap_or("panic").to_string(), at));
    }));
    // Recursive code needs far more stack than the default 8 MB; it is only reserved, not used
    let t = std::thread::Builder::new().stack_size(1 << 30).spawn(move || {
        let r = catch_unwind(AssertUnwindSafe(main));
        crate::flush();
        crate::play::finish();
        let Err(p) = r else { return 0 };
        if let Some(e) = p.downcast_ref::<Exit>() {
            return e.0;
        }
        let (text, at) = match p.downcast_ref::<Raised>() {
            Some(r) => {
                let text = catch_unwind(AssertUnwindSafe(|| report(&*r.value)));
                (text.ok().flatten().unwrap_or_else(|| "exception".into()), r.at)
            }
            None => {
                let (kind, msg, at) = match p.downcast_ref::<Native>() {
                    Some(n) => (n.kind, n.msg.clone(), n.at),
                    None => panic_text(&p),
                };
                (format!("{msg} ({kind})"), at)
            }
        };
        eprintln!("Unhandled exception: {text}");
        if let Some((file, line)) = at.source(files, lines) {
            eprintln!("  at {file}:{line}");
        }
        // Values still alive may be shared with the payload; skip destructors
        std::mem::forget(p);
        1
    });
    let code = t.expect("cannot start the program").join().unwrap_or(1);
    std::process::exit(code)
}
