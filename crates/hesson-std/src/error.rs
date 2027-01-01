//! Exceptions are Rust unwinds that carry a Hesson object.
use crate::Str;
use std::any::Any;
use std::cell::{Cell, RefCell};
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe, Location};
use std::sync::OnceLock;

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
            What::Raised(r) => What::Raised(Raised { value: (r.copy)(&*r.value), ..*r }),
            What::Native(n) => What::Native(Native { msg: n.msg.clone(), ..*n }),
        })
    }
    /// A copy that shares no objects with this one
    pub fn separate(self) -> Failure {
        match &self.0 {
            What::Raised(r) => match crate::parallel::exception(&*r.value) {
                Some(value) => Failure(What::Raised(Raised { value, ..*r })),
                None => Failure(What::Native(Native { kind: "RuntimeError", msg: describe(&self), at: r.at })),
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
static PROGRAM: OnceLock<(&'static [&'static str], Lines, Report)> = OnceLock::new();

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
    /// Class, message, and the file and line
    pub fn parts(&self) -> (String, String, Option<(&'static str, u32)>) {
        let text = describe(self);
        let (at, first) = match &self.0 {
            What::Raised(r) => (r.at, text),
            What::Native(n) => (n.at, format!("{} ({})", n.msg, n.kind)),
        };
        let at = PROGRAM.get().and_then(|p| at.source(p.0, p.1));
        let first = at.and_then(|(f, l)| first.strip_suffix(&format!("\n  at {f}:{l}")).map(String::from)).unwrap_or(first);
        match first.strip_suffix(')').and_then(|t| t.rsplit_once('(')) {
            Some((m, class)) => (class.into(), m.trim_end().into(), at),
            None => ("StandardError".into(), first, at),
        }
    }
}

/// The message and class of an exception, and where it was raised.
pub(crate) fn describe(f: &Failure) -> String {
    let program = PROGRAM.get();
    let (text, at) = match &f.0 {
        What::Raised(r) => {
            let text = catch_unwind(AssertUnwindSafe(|| program?.2(&*r.value)));
            (text.ok().flatten().unwrap_or_else(|| "exception".into()), r.at)
        }
        What::Native(n) => (format!("{} ({})", n.msg, n.kind), n.at),
    };
    match program.and_then(|p| at.source(p.0, p.1)) {
        Some((file, line)) => format!("{text}\n  at {file}:{line}"),
        None => text,
    }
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
                Err(p) if p.is::<Leaving>() => Native { kind: "ThreadError", msg: "`break` and `return` cannot leave a thread".into(), at: At("", 0) },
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

pub(crate) fn prepare(files: &'static [&'static str], lines: Lines, report: Report) {
    let _ = PROGRAM.set((files, lines, report));
    std::panic::set_hook(Box::new(|info| {
        let at = info.location().map_or(At("", 0), |l| At(l.file(), l.line()));
        LAST_PANIC.with(|l| *l.borrow_mut() = (info.payload_as_str().unwrap_or("panic").to_string(), at));
    }));
}

/// Entry point of every program.
pub fn run(main: fn(), files: &'static [&'static str], lines: Lines, report: Report) -> ! {
    prepare(files, lines, report);
    // Recursive code needs far more stack than the default 8 MB; it is only reserved, not used
    let t = std::thread::Builder::new().stack_size(1 << 30).spawn(move || {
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
    std::process::exit(code)
}
