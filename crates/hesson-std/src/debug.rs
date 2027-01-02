//! The side of `hsn debug` that is in the program.
//!
//! A program built for the debugger calls `stop` before every statement. That is cheap until
//! there is a breakpoint on the line or somebody is stepping. Then it tells `hsn`, over a
//! connection on this computer, where the program is and what the variables are, and waits.
use crate::stack::At;
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::thread::ThreadId;

struct Link {
    out: TcpStream,
    commands: Receiver<String>,
}

enum How {
    Go,
    /// At the next statement
    Step,
    /// At the next statement of this method, or of one that it returns to. The thread, the
    /// call, and how many calls there were
    Next(ThreadId, u64, usize),
    Finish(ThreadId, u64, usize),
}

static LINK: Mutex<Option<Link>> = Mutex::new(None);
static HOW: Mutex<How> = Mutex::new(How::Go);
static BREAKS: Mutex<Option<HashSet<(u32, u32)>>> = Mutex::new(None);
/// A bit for each breakpoint. Different lines can share one
static MAYBE: [AtomicU64; 64] = [const { AtomicU64::new(0) }; 64];
static ON: AtomicBool = AtomicBool::new(false);
static STEPPING: AtomicBool = AtomicBool::new(false);
static CALLS: AtomicU64 = AtomicU64::new(1);

thread_local! {
    /// The calls of methods that this thread is in
    static FRAMES: RefCell<Vec<u64>> = const { RefCell::new(vec![]) };
    /// `inspect` runs code of the program, which must not stop
    static BUSY: Cell<bool> = const { Cell::new(false) };
    /// Held while this thread is stopped, so that others wait
    static HELD: RefCell<Option<MutexGuard<'static, Option<Link>>>> = const { RefCell::new(None) };
    static HERE: Cell<u64> = const { Cell::new(0) };
}

fn open<T>(m: &'static Mutex<T>) -> MutexGuard<'static, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One call of a method. Blocks in the method belong to it, wherever they run.
pub struct Call(pub u64);

pub fn enter() -> Call {
    let n = CALLS.fetch_add(1, Relaxed);
    FRAMES.with_borrow_mut(|f| f.push(n));
    Call(n)
}
impl Drop for Call {
    fn drop(&mut self) {
        let _ = FRAMES.try_with(|f| f.borrow_mut().retain(|x| *x != self.0));
    }
}

/// Connects to `hsn`, and waits for the first breakpoints.
pub fn start() {
    let Some(to) = std::env::var("HESSON_DEBUG").ok() else { return };
    let Some((port, key)) = to.split_once(' ') else { return };
    let Ok(mut out) = TcpStream::connect(("127.0.0.1", port.parse().unwrap_or(0))) else { return };
    let _ = out.set_nodelay(true);
    let (Ok(()), Ok(input)) = (writeln!(out, "{key}"), out.try_clone()) else { return };
    let (send, commands) = channel();
    std::thread::spawn(move || {
        for line in BufReader::new(input).lines().map_while(Result::ok) {
            let w: Vec<&str> = line.split(' ').collect();
            match w[..] {
                [what @ ("break" | "clear"), f, l] => {
                    let (Ok(f), Ok(l)) = (f.parse(), l.parse()) else { continue };
                    let mut all = open(&BREAKS);
                    let all = all.get_or_insert_default();
                    if what == "break" { all.insert((f, l)) } else { all.remove(&(f, l)) };
                    let mut bits = [0u64; 64];
                    for (f, l) in all.iter() {
                        let (i, bit) = place(*f, *l);
                        bits[i] |= bit;
                    }
                    MAYBE.iter().zip(bits).for_each(|(m, b)| m.store(b, Relaxed));
                }
                ["pause"] => step(How::Step),
                _ => {
                    if send.send(line).is_err() {
                        return;
                    }
                }
            }
        }
        // Without a debugger the program just goes on
        ON.store(false, Relaxed);
    });
    let first = commands.recv();
    *open(&LINK) = Some(Link { out, commands });
    ON.store(true, Relaxed);
    obey(first.as_deref().unwrap_or("go"));
}

fn place(f: u32, l: u32) -> (usize, u64) {
    let n = f.wrapping_mul(977).wrapping_add(l) % 4096;
    (n as usize / 64, 1 << (n % 64))
}

fn step(how: How) {
    let mut h = open(&HOW);
    STEPPING.store(!matches!(how, How::Go), Relaxed);
    *h = how;
}

fn obey(command: &str) {
    let here = HERE.with(|h| h.get());
    let me = std::thread::current().id();
    let calls = FRAMES.with_borrow(|f| f.len());
    step(match command {
        "step" => How::Step,
        "next" => How::Next(me, here, calls),
        "finish" => How::Finish(me, here, calls),
        _ => How::Go,
    });
}

/// `debugger` in a program: stop at the statement after it.
pub fn debugger() {
    if ON.load(Relaxed) {
        step(How::Step);
    }
}

/// Before the statement on line `l` of file `f`, in the method call `frame`. If this is true,
/// `show` and `pause` follow.
#[inline]
#[track_caller]
pub fn stop(frame: u64, f: u32, l: u32) -> bool {
    if !ON.load(Relaxed) {
        return false;
    }
    let (i, bit) = place(f, l);
    if !STEPPING.load(Relaxed) && MAYBE[i].load(Relaxed) & bit == 0 {
        return false;
    }
    wanted(frame, f, l)
}

#[track_caller]
fn wanted(frame: u64, f: u32, l: u32) -> bool {
    if BUSY.with(|b| b.get()) {
        return false;
    }
    let mut link = open(&LINK);
    let broke = open(&BREAKS).as_ref().is_some_and(|b| b.contains(&(f, l)));
    let now = FRAMES.with_borrow(|all| {
        let me = std::thread::current().id();
        // Has the call ended that the last command was about?
        let left = |of: u64, calls: usize| all.len() < calls || all.len() == calls && !all.contains(&of);
        match *open(&HOW) {
            How::Go => false,
            How::Step => true,
            How::Next(t, of, calls) => t == me && (frame == of || left(of, calls)),
            How::Finish(t, of, calls) => t == me && left(of, calls),
        }
    });
    if !broke && !now {
        return false;
    }
    let Some(to) = link.as_mut() else { return false };
    crate::flush();
    BUSY.with(|b| b.set(true));
    HERE.with(|h| h.set(frame));
    let mut text = format!("stop {}\n", if broke { "breakpoint" } else { "step" });
    for p in At::caller().places() {
        text.push_str(&format!("at {} {} {}\n", p.number, p.line, escape(&p.name)));
    }
    if to.out.write_all(text.as_bytes()).is_err() {
        ON.store(false, Relaxed);
        BUSY.with(|b| b.set(false));
        return false;
    }
    HELD.with(|h| *h.borrow_mut() = Some(link));
    true
}

fn escape(text: &str) -> String {
    text.replace('\\', "\\\\").replace('\n', "\\n").replace('\r', "\\r").replace(' ', "\\s")
}

/// A variable. Its `inspect` can raise, such as in an object that is not complete yet.
pub fn show(name: crate::Str, text: impl FnOnce() -> crate::Str) {
    const LONG: usize = 2000;
    let busy = crate::inspecting();
    let value = catch_unwind(AssertUnwindSafe(text));
    crate::set_inspecting(busy);
    let Ok(value) = value else { return };
    let mut short: String = value.chars().take(LONG).collect();
    if short.len() < value.len() {
        short.push_str("...");
    }
    HELD.with_borrow_mut(|h| if let Some(Some(l)) = h.as_deref_mut() {
        let _ = l.out.write_all(format!("var {} {}\n", escape(&name), escape(&short)).as_bytes());
    });
}

/// Waits for what to do next.
pub fn pause() {
    let command = HELD.with_borrow_mut(|h| {
        let l = h.as_deref_mut()?.as_mut()?;
        l.out.write_all(b"ready\n").ok()?;
        l.commands.recv().ok()
    });
    BUSY.with(|b| b.set(false));
    obey(command.as_deref().unwrap_or("go"));
    HELD.with(|h| h.borrow_mut().take());
}
