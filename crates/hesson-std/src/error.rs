//! Exceptions are Rust unwinds that carry a Hesson object.
use crate::stack::{self, At, Lines};
use crate::Str;
use std::any::Any;
use std::cell::{Cell, RefCell};
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};
use std::sync::OnceLock;

type Payload = Box<dyn Any + Send>;

struct Raised {
    value: Box<dyn Any>,
    copy: fn(&dyn Any) -> Box<dyn Any>,
    at: At,
}
// SAFETY: a panic payload must be Send because panics can cross threads. These do not: each
// thread catches its own, and passes the exception on as a `Failure`.
unsafe impl Send for Raised {}

/// An error raised by this crate, turned into an exception object when rescued.
struct Native {
    kind: &'static str,
    msg: String,
    at: At,
}

/// An exception outside of any unwinding, so that it can be raised again, more than once.
pub(crate) struct Failure(What);

enum What {
    Raised(Raised),
    Native(Native),
}

impl Failure {
    pub fn again(&self) -> Failure {
        Failure(match &self.0 {
            What::Raised(r) => What::Raised(Raised { value: (r.copy)(&*r.value), copy: r.copy, at: r.at.clone() }),
            What::Native(n) => What::Native(Native { kind: n.kind, msg: n.msg.clone(), at: n.at.clone() }),
        })
    }
    /// A copy that shares no objects with this one
    pub fn separate(self) -> Failure {
        match &self.0 {
            What::Raised(r) => match crate::parallel::exception(&*r.value) {
                Some(value) => Failure(What::Raised(Raised { value, copy: r.copy, at: r.at.clone() })),
                None => Failure(What::Native(Native { kind: "RuntimeError", msg: text(&self), at: r.at.clone() })),
            },
            What::Native(_) => self,
        }
    }
    pub fn raise(self) -> ! {
        match self.0 {
            What::Raised(r) => resume_unwind(Box::new(r)),
            What::Native(n) => resume_unwind(Box::new(n)),
        }
    }
}

pub(crate) type Report = fn(&dyn Any) -> Option<String>;
static REPORT: OnceLock<Report> = OnceLock::new();

#[cfg(feature = "ruby")]
pub(crate) fn caught(p: Payload) -> Caught {
    Caught(p)
}
#[cfg(feature = "ruby")]
impl Failure {
    /// The name of its class, if the runtime raised it
    pub fn kind(&self) -> &str {
        match &self.0 {
            What::Native(n) => n.kind,
            What::Raised(_) => "",
        }
    }
    /// Class, message, and the lines that led to it
    pub fn parts(&self) -> (String, String, Vec<String>) {
        let first = text(self);
        let at = place(self).places().iter().map(stack::Place::ruby).collect();
        match first.strip_suffix(')').and_then(|t| t.rsplit_once('(')) {
            Some((m, class)) => (class.into(), m.trim_end().into(), at),
            None => ("StandardError".into(), first, at),
        }
    }
}

/// The message and class of an exception.
fn text(f: &Failure) -> String {
    match &f.0 {
        What::Raised(r) => {
            let text = catch_unwind(AssertUnwindSafe(|| REPORT.get()?(&*r.value)));
            text.ok().flatten().unwrap_or_else(|| "exception".into())
        }
        What::Native(n) => format!("{} ({})", n.msg, n.kind),
    }
}
fn place(f: &Failure) -> &At {
    match &f.0 {
        What::Raised(r) => &r.at,
        What::Native(n) => &n.at,
    }
}

/// The message and class of an exception, and the calls that led to it.
pub(crate) fn describe(f: &Failure) -> String {
    text(f) + &place(f).show()
}

/// `break` or `return` leaving a closure.
struct Leaving {
    id: u64,
    how: u8,
}

pub const BREAK: u8 = 0;
pub const RETURN: u8 = 1;

thread_local! {
    static LAST_PANIC: RefCell<(String, At)> = const { RefCell::new((String::new(), At::NOWHERE)) };
    /// A block can run on another thread than the one it comes from, so these never repeat
    static NEXT_ID: Cell<u64> = Cell::new((crate::thread::id() as u64) << 40);
}

#[track_caller]
pub fn raise<E: Clone + 'static>(value: E) -> ! {
    raise_at(value, At::caller())
}
pub fn raise_at<E: Clone + 'static>(value: E, at: At) -> ! {
    let copy = |v: &dyn Any| -> Box<dyn Any> { Box::new(v.downcast_ref::<E>().expect("it was one").clone()) };
    resume_unwind(Box::new(Raised { value: Box::new(value), copy, at }))
}

#[cold]
#[track_caller]
pub fn error(kind: &'static str, msg: impl Into<String>) -> ! {
    let msg = msg.into();
    crate::replay::failed(kind, &msg);
    resume_unwind(Box::new(Native { kind, msg, at: At::caller() }))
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
        // `break` or an exception in Ruby, on its way out
        #[cfg(feature = "ruby")]
        Err(p) if p.is::<crate::ruby::Jump>() => resume_unwind(p),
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
    /// The exception, or the status if the program wants to end.
    pub(crate) fn failure(self) -> Result<Failure, i32> {
        if let Some(e) = self.0.downcast_ref::<Exit>() {
            return Err(e.0);
        }
        let what = match self.0.downcast::<Raised>() {
            Ok(r) => What::Raised(*r),
            Err(p) => What::Native(match p.downcast::<Native>() {
                Ok(n) => *n,
                Err(p) if p.is::<Leaving>() => Native { kind: "ThreadError", msg: "`break` and `return` cannot leave a thread".into(), at: At::NOWHERE },
                Err(p) => {
                    let (kind, msg, at) = panic_text(&p);
                    Native { kind, msg, at }
                }
            }),
        };
        Ok(Failure(what))
    }
    /// The exception object and the line it was raised on.
    pub fn exception<E: 'static>(self, wrap: impl FnOnce(Str, Str) -> E) -> (E, At) {
        let p = match self.0.downcast::<Raised>() {
            Ok(r) => {
                let at = r.at.clone();
                match r.value.downcast::<E>() {
                    Ok(e) => return (*e, at),
                    Err(_) => unreachable!("only exceptions are raised"),
                }
            }
            Err(p) => p,
        };
        let (kind, msg, at) = match p.downcast_ref::<Native>() {
            Some(n) => (n.kind, n.msg.clone(), n.at.clone()),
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

pub(crate) fn prepare(files: &'static [&'static str], lines: Lines, report: Report) {
    let _ = stack::SOURCE.set((files, lines));
    let _ = REPORT.set(report);
    std::panic::set_hook(Box::new(|info| {
        let at = info.location().map_or(At::NOWHERE, At::new);
        LAST_PANIC.with(|l| *l.borrow_mut() = (info.payload_as_str().unwrap_or("panic").to_string(), at));
    }));
}

/// Entry point of every program.
pub fn run(main: fn(), files: &'static [&'static str], lines: Lines, report: Report) -> ! {
    prepare(files, lines, report);
    // Recursive code needs far more stack than the default 8 MB; it is only reserved, not used
    let t = std::thread::Builder::new().stack_size(1 << 30).spawn(move || {
        stack::begin();
        crate::thread::id();
        let r = attempt(main);
        crate::thread::end();
        let code = match r.map_err(Caught::failure) {
            Ok(()) => 0,
            Err(Err(code)) => code,
            Err(Ok(f)) => {
                eprintln!("Unhandled exception: {}", describe(&f));
                // Its objects may be in a state that nobody expects; skip destructors
                std::mem::forget(f);
                return 1;
            }
        };
        crate::thread::clear();
        code
    });
    let code = t.expect("cannot start the program").join().unwrap_or(1);
    crate::profile::finish();
    std::process::exit(code)
}
