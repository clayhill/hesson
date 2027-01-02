//! Threads that share all objects and take turns.
//!
//! Hesson objects have ordinary reference counts, so only one thread may touch them at a time:
//! the one that has the turn. A thread gives up its turn in [`waiting`], for the network or a
//! `sleep`, and in [`Waiters::wait`], for another thread. Everything else runs undisturbed.
//!
//! A [`World`] is what the threads of a program share. A worker of `Parallel` has a world of
//! its own, with copies of the objects it uses.
use crate::error::{attempt, describe, error, resume, Caught, Failure};
use crate::parallel::Memo;
use std::any::Any;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::Thread;
use std::time::{Duration, Instant};

/// Moves something to another thread that is not safe to use from two.
///
/// Who makes one has to see to it that only a thread with the turn uses what is inside, or that
/// nobody else has a reference to any part of it.
pub(crate) struct Moved<T>(pub T);
unsafe impl<T> Send for Moved<T> {}
unsafe impl<T> Sync for Moved<T> {}
impl<T> Moved<T> {
    /// A method, because a closure that names the field would only take the field along
    pub fn get(self) -> T {
        self.0
    }
    pub fn peek(&self) -> &T {
        &self.0
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

// ---- the turn ----

/// Who waits this long for the turn gets it next. Until then a thread that comes back at once
/// may go on, which saves a lot of switching.
const PATIENCE: Duration = Duration::from_millis(1);

#[derive(Default)]
pub(crate) struct Turn(Mutex<Line>);

#[derive(Default)]
struct Line {
    taken: bool,
    waiting: VecDeque<Place>,
}

struct Place {
    sleeper: Arc<Sleeper>,
    since: Instant,
}

/// A thread that sleeps until another one wakes it.
pub(crate) struct Sleeper {
    thread: Thread,
    woken: AtomicBool,
    /// It has the turn already
    given: AtomicBool,
    /// Woken because nobody else can
    stuck: AtomicBool,
}

impl Sleeper {
    fn new() -> Arc<Sleeper> {
        Arc::new(Sleeper { thread: std::thread::current(), woken: AtomicBool::new(false), given: AtomicBool::new(false), stuck: AtomicBool::new(false) })
    }
    pub fn wake(&self) {
        // The other thread may be gone as soon as it sees this
        let t = self.thread.clone();
        self.woken.store(true, Ordering::Release);
        t.unpark();
    }
    /// False if the time is up first.
    fn sleep(&self, until: Option<Instant>) -> bool {
        while !self.woken.load(Ordering::Acquire) {
            match until {
                None => std::thread::park(),
                Some(t) => match t.checked_duration_since(Instant::now()) {
                    Some(d) if !d.is_zero() => std::thread::park_timeout(d),
                    _ => return self.woken.load(Ordering::Acquire),
                },
            }
        }
        true
    }
}

impl Turn {
    /// Takes the turn if nobody has it.
    #[cfg(feature = "ruby")]
    pub fn try_take(&self) -> bool {
        !std::mem::replace(&mut lock(&self.0).taken, true)
    }
    pub fn take(&self) {
        let mut since = None;
        loop {
            let me = {
                let mut l = lock(&self.0);
                if !l.taken {
                    l.taken = true;
                    return;
                }
                let sleeper = Sleeper::new();
                let start = since.unwrap_or_else(Instant::now);
                let place = Place { sleeper: sleeper.clone(), since: start };
                // Who was woken and came too late keeps its place in the line
                if since.is_some() { l.waiting.push_front(place) } else { l.waiting.push_back(place) }
                since = Some(start);
                sleeper
            };
            me.sleep(None);
            if me.given.load(Ordering::Acquire) {
                return;
            }
        }
    }
    /// `now`: the next in line gets the turn, however short it waited.
    pub fn give(&self, now: bool) {
        let mut l = lock(&self.0);
        let next = l.waiting.pop_front();
        let given = next.as_ref().is_some_and(|n| now || n.since.elapsed() >= PATIENCE);
        l.taken = given;
        drop(l);
        if let Some(n) = next {
            n.sleeper.given.store(given, Ordering::Release);
            n.sleeper.wake();
        }
    }
    /// Does something with the objects of these threads, from a thread that is not one of them.
    pub fn during<T>(&self, f: impl FnOnce() -> T) -> T {
        thread_local!(static HELD: RefCell<Vec<*const Turn>> = const { RefCell::new(vec![]) });
        struct Back<'a>(&'a Turn);
        impl Drop for Back<'_> {
            fn drop(&mut self) {
                HELD.with(|h| h.borrow_mut().pop());
                self.0.give(false);
            }
        }
        // Copying a hash calls `hash` on its keys, and that may need another copy
        if HELD.with(|h| h.borrow().contains(&(self as *const Turn))) {
            return f();
        }
        self.take();
        HELD.with(|h| h.borrow_mut().push(self));
        let _back = Back(self);
        f()
    }
}

// ---- what threads share ----

type Made = Box<dyn Any>;

enum Global {
    /// By this thread
    Making(u64),
    Done(Made),
}

pub(crate) struct World {
    pub turn: Turn,
    /// Are there threads to give the turn to? If not, waiting costs nothing extra
    others: Cell<bool>,
    /// Threads of the program, and those that wait for another thread
    alive: Cell<usize>,
    blocked: Cell<usize>,
    /// The main thread, while it is one of the blocked
    main: RefCell<Option<Arc<Sleeper>>>,
    globals: RefCell<HashMap<u32, Global>>,
    /// In the order they were made
    order: RefCell<Vec<u32>>,
    making: Waiters,
    pub files: RefCell<Vec<std::rc::Weak<crate::file::Handle>>>,
    pub seed: Cell<u64>,
    pub heap: crate::heap::Heap,
    /// Ruby has threads of its own, which may call this program and wake any other. So nobody
    /// can tell that all threads are stuck
    guest: bool,
    /// For a worker of `Parallel`: the world it copies from
    parent: Option<&'static World>,
}

thread_local! {
    static WORLD: Cell<Option<&'static World>> = const { Cell::new(None) };
    static ID: Cell<u64> = const { Cell::new(0) };
    /// Constants that this thread has looked up
    static FILLED: RefCell<Vec<*const Cell<*const ()>>> = const { RefCell::new(vec![]) };
}

// SAFETY: only a thread that has the turn uses what is inside, except for the turn itself and
// `parent`, which never changes
unsafe impl Sync for World {}

impl World {
    fn new(parent: Option<&'static World>, guest: bool) -> World {
        World {
            turn: Turn::default(),
            others: Cell::new(false),
            alive: Cell::new(1),
            blocked: Cell::new(0),
            main: RefCell::new(None),
            globals: RefCell::new(HashMap::new()),
            order: RefCell::new(vec![]),
            making: Waiters::new(),
            files: RefCell::new(vec![]),
            seed: Cell::new(crate::num::new_seed()),
            heap: crate::heap::Heap::new(),
            guest,
            parent,
        }
    }
    pub fn is_parallel(&self) -> bool {
        self.parent.is_some()
    }
    /// From here on, others may ask for the turn.
    pub fn share(&self) {
        self.others.set(true);
    }

    /// Drops what the constants hold, newest first. This thread has the turn and keeps it, and
    /// there is nobody left who will use them.
    fn clear(&self) {
        // Code that runs now, in a crate, finds no constants and makes them again
        FILLED.with(|f| f.borrow_mut().drain(..).for_each(|c| unsafe { (*c).set(std::ptr::null()) }));
        for id in self.order.take().into_iter().rev() {
            let old = self.globals.borrow_mut().remove(&id);
            drop(old);
        }
    }
}

/// The world of this thread. Tests have none until they need it.
pub(crate) fn world() -> &'static World {
    WORLD.with(|w| w.get().unwrap_or_else(|| {
        let new: &'static World = Box::leak(Box::new(World::new(None, false)));
        w.set(Some(new));
        ID.with(|i| i.set(new_id()));
        new.turn.take();
        new
    }))
}

/// The world of an extension of Ruby. Nobody has the turn yet.
#[cfg(feature = "ruby")]
pub(crate) fn guest() -> &'static World {
    let w: &'static World = Box::leak(Box::new(World::new(None, true)));
    w.share();
    w
}
/// This thread becomes one of `w`, if it is not yet.
#[cfg(feature = "ruby")]
pub(crate) fn adopt(w: &'static World) {
    if WORLD.with(|x| x.replace(Some(w))).is_none() {
        ID.with(|i| i.set(new_id()));
    }
}

/// Lets Ruby go on with other threads, if this is an extension. `sleeper` is for Ctrl-C.
fn unlocked<T>(_sleeper: Option<&Sleeper>, f: impl FnOnce() -> T) -> T {
    #[cfg(feature = "ruby")]
    return crate::ruby::unlocked(_sleeper, f);
    #[cfg(not(feature = "ruby"))]
    f()
}

/// Waits for the turn. After that comes [`go_on`], where it may panic.
fn take(w: &'static World) {
    #[cfg(feature = "ruby")]
    crate::ruby::take_turn(w);
    #[cfg(not(feature = "ruby"))]
    w.turn.take();
}
/// In an extension, Ruby may have ended the wait to raise something.
fn go_on() {
    #[cfg(feature = "ruby")]
    crate::ruby::check();
}

fn new_id() -> u64 {
    static LAST: AtomicU64 = AtomicU64::new(0);
    LAST.fetch_add(1, Ordering::Relaxed) + 1
}

/// Every thread has another number, and no number is used twice.
pub fn id() -> i64 {
    world();
    ID.with(|i| i.get()) as i64
}

/// Before the last reference to the world goes: whatever else this thread has with objects in it.
fn forget() {
    #[cfg(feature = "regex")]
    crate::re::forget();
}

/// The end of the program: nobody gets the turn any more.
pub(crate) fn end() {
    crate::flush();
    crate::flush_files();
    crate::play::finish();
}
pub(crate) fn clear() {
    let _ = attempt(|| world().clear());
}

/// A worker of `Parallel`: runs `f` on this new thread, in a world of its own.
pub(crate) fn separate<T>(parent: &'static World, f: impl FnOnce() -> T) -> T {
    let mine = Box::into_raw(Box::new(World::new(Some(parent), false)));
    // SAFETY: it is freed below, when nothing on this thread can use it any more
    let world: &'static World = unsafe { &*mine };
    crate::stack::begin();
    world.turn.take();
    WORLD.with(|w| w.set(Some(world)));
    ID.with(|i| i.set(new_id()));
    let r = attempt(f);
    crate::flush_files();
    forget();
    clear();
    let _ = attempt(crate::heap::collect);
    WORLD.with(|w| w.set(None));
    drop(unsafe { Box::from_raw(mine) });
    resume(r)
}

// ---- constants and class variables ----

type Copier<T> = fn(&T, &mut Memo) -> T;

/// How one thread finds a constant or class variable, which all threads share.
pub struct Slot<T: 'static> {
    found: Cell<*const T>,
    id: u32,
    make: fn() -> T,
    /// For `Parallel`, if the value can be copied. If not, each worker makes its own
    copy: Option<Copier<T>>,
}

impl<T: 'static> Slot<T> {
    pub const fn new(id: u32, make: fn() -> T, copy: Option<Copier<T>>) -> Self {
        Slot { found: Cell::new(std::ptr::null()), id, make, copy }
    }
    #[inline]
    #[track_caller]
    pub fn get(&self) -> &'static T {
        // SAFETY: it stays where it is until `World::clear`, which empties this slot
        match unsafe { self.found.get().as_ref() } {
            Some(v) => v,
            None => self.find(),
        }
    }

    #[cold]
    #[track_caller]
    fn find(&self) -> &'static T {
        let w = world();
        let me = ID.with(|i| i.get());
        loop {
            match w.globals.borrow().get(&self.id) {
                Some(Global::Done(v)) => {
                    let v: &T = v.downcast_ref().expect("one type per constant");
                    self.found.set(v);
                    let slot: *const Cell<*const T> = &self.found;
                    FILLED.with(|f| f.borrow_mut().push(slot.cast()));
                    // SAFETY: as in `get`
                    return unsafe { &*self.found.get() };
                }
                Some(Global::Making(t)) if *t == me => error("RuntimeError", "this constant needs its own value to be made"),
                // Another thread waits for something halfway
                Some(Global::Making(_)) => {}
                None => break,
            }
            w.making.wait(None);
        }
        w.globals.borrow_mut().insert(self.id, Global::Making(me));
        struct Undo(&'static World, u32);
        impl Drop for Undo {
            fn drop(&mut self) {
                self.0.globals.borrow_mut().remove(&self.1);
                self.0.making.wake_all();
            }
        }
        let undo = Undo(w, self.id);
        let v = self.copied(w).unwrap_or_else(self.make);
        std::mem::forget(undo);
        w.globals.borrow_mut().insert(self.id, Global::Done(Box::new(v)));
        w.order.borrow_mut().push(self.id);
        w.making.wake_all();
        self.find()
    }

    /// The value in the nearest world outside `Parallel` that has one.
    fn copied(&self, w: &World) -> Option<T> {
        let (copy, mut from) = (self.copy?, w.parent);
        while let Some(p) = from {
            let v = p.turn.during(|| match p.globals.borrow().get(&self.id) {
                Some(Global::Done(v)) => v.downcast_ref().map(|v| copy(v, &mut Memo::default())),
                _ => None,
            });
            if v.is_some() {
                return v;
            }
            from = p.parent;
        }
        None
    }
}

// ---- waiting ----

/// Runs something that takes a while and does not touch any object, while others have the turn.
/// Rust checks the part about the objects: they are not `Send`.
pub fn waiting<T: Send>(f: impl FnOnce() -> T + Send) -> T {
    let w = world();
    if !w.others.get() {
        return f();
    }
    away(w, f)
}

fn away<T>(w: &'static World, f: impl FnOnce() -> T) -> T {
    /// Also when `f` panics
    struct Back(&'static World);
    impl Drop for Back {
        fn drop(&mut self) {
            take(self.0);
        }
    }
    w.turn.give(false);
    let back = Back(w);
    let r = unlocked(None, f);
    drop(back);
    go_on();
    r
}

/// Counts the calls that use an object without having the turn.
#[derive(Default)]
pub struct InUse(Cell<u32>);

/// Like [`waiting`], for a call that uses these objects. Other threads that need them wait.
pub fn waiting_with<T: Send>(objects: &[&InUse], f: impl FnOnce() -> T + Send) -> T {
    if !world().others.get() {
        return f();
    }
    struct Back<'a>(&'a [&'a InUse]);
    impl Drop for Back<'_> {
        fn drop(&mut self) {
            self.0.iter().for_each(|o| o.0.set(o.0.get() - 1));
        }
    }
    objects.iter().for_each(|o| o.0.set(o.0.get() + 1));
    let _back = Back(objects);
    waiting(f)
}

/// Tries until it works, as long as another thread is using the object in such a call. None if
/// that is not why it fails.
pub(crate) fn retry<T>(object: &InUse, mut f: impl FnMut() -> Option<T>) -> Option<T> {
    let mut pause = Duration::from_micros(20);
    loop {
        let r = f();
        let w = world();
        if r.is_some() || object.0.get() == 0 {
            return r;
        }
        w.turn.give(true);
        unlocked(None, || std::thread::sleep(pause));
        take(w);
        go_on();
        pause = (pause * 2).min(Duration::from_millis(5));
    }
}

#[track_caller]
pub fn sleep(seconds: f64) {
    let d = crate::duration(seconds);
    if crate::replay::past() {
        return pass();
    }
    if world().guest {
        // Ruby can interrupt this kind of waiting
        let end = Instant::now().checked_add(d);
        while let Some(left) = end.and_then(|e| e.checked_duration_since(Instant::now())).filter(|l| !l.is_zero()) {
            Waiters::new().wait(Some(left.as_secs_f64()));
        }
        return;
    }
    waiting(|| std::thread::sleep(d))
}

/// Lets the other threads go first.
pub fn pass() {
    let w = world();
    if w.others.get() {
        w.turn.give(true);
        unlocked(None, || ());
        take(w);
        go_on();
    }
}

/// Threads that wait until another one has something for them. `Queue`, `Mutex` and
/// `ConditionVariable` are made with this, in Hesson.
#[derive(Clone)]
pub struct Waiters(Rc<RefCell<VecDeque<Waiter>>>);

struct Waiter {
    sleeper: Arc<Sleeper>,
    /// Among `World::blocked`: only another thread can wake it
    counted: bool,
}

impl PartialEq for Waiters {
    fn eq(&self, o: &Self) -> bool {
        Rc::ptr_eq(&self.0, &o.0)
    }
}

impl Waiters {
    #[allow(clippy::new_without_default)]
    pub fn new() -> Waiters {
        Waiters(Rc::default())
    }
    pub fn size(&self) -> i64 {
        self.0.borrow().len() as i64
    }
    /// False if nothing came in time. What was announced may be gone again, so look first.
    #[track_caller]
    pub fn wait(&self, seconds: Option<f64>) -> bool {
        let w = world();
        let until = seconds.and_then(|s| Instant::now().checked_add(crate::duration(s.max(0.0))));
        let counted = until.is_none() && !w.guest;
        let me = Sleeper::new();
        if counted {
            if w.blocked.get() + 1 == w.alive.get() {
                // This is the last one. The main thread gets the error, because that ends the program
                match w.main.take() {
                    None => stuck(),
                    Some(main) => {
                        w.blocked.set(w.blocked.get() - 1);
                        main.stuck.store(true, Ordering::Release);
                        main.wake();
                    }
                }
            }
            w.blocked.set(w.blocked.get() + 1);
            if is_main() {
                *w.main.borrow_mut() = Some(me.clone());
            }
        }
        self.0.borrow_mut().push_back(Waiter { sleeper: me.clone(), counted });
        w.turn.give(false);
        unlocked(Some(&me), || me.sleep(until));
        take(w);
        if w.guest {
            // Ruby may have woken it, for a signal or to end the thread
            self.leave(&me);
        }
        go_on();
        if me.stuck.load(Ordering::Acquire) {
            self.leave(&me);
            stuck();
        }
        if !me.woken.load(Ordering::Acquire) {
            self.leave(&me);
            return false;
        }
        true
    }
    fn leave(&self, me: &Arc<Sleeper>) {
        self.0.borrow_mut().retain(|w| !Arc::ptr_eq(&w.sleeper, me));
    }
    /// The one that waits longest
    pub fn wake(&self) {
        let next = self.0.borrow_mut().pop_front();
        let Some(n) = next else { return };
        if n.counted {
            let w = world();
            w.blocked.set(w.blocked.get() - 1);
            let mut main = w.main.borrow_mut();
            if main.as_ref().is_some_and(|m| Arc::ptr_eq(m, &n.sleeper)) {
                *main = None;
            }
        }
        n.sleeper.wake();
    }
    pub fn wake_all(&self) {
        while self.size() > 0 {
            self.wake();
        }
    }
}

#[track_caller]
fn stuck() -> ! {
    error("ThreadError", "every thread is waiting for another one, so none can go on")
}

thread_local!(static STARTED: Cell<bool> = const { Cell::new(false) });

/// Not one that `Thread.new` made
fn is_main() -> bool {
    !STARTED.with(|s| s.get())
}

// ---- Thread ----

/// The work of a `Thread`.
#[derive(Clone)]
pub struct Job(Rc<State>);

struct State {
    done: Cell<bool>,
    failure: RefCell<Option<Failure>>,
    waiters: Waiters,
    /// Say it at once when the thread fails, because nobody may ask
    report: Cell<bool>,
}

/// A deep recursion in a thread is rarer than many threads. The memory is only reserved
const STACK: usize = 1 << 26;

impl PartialEq for Job {
    fn eq(&self, o: &Self) -> bool {
        Rc::ptr_eq(&self.0, &o.0)
    }
}

impl Job {
    #[track_caller]
    pub fn start(work: Rc<dyn Fn()>) -> Job {
        let w = world();
        if w.is_parallel() {
            error("ThreadError", "a block of Parallel cannot start threads");
        }
        w.share();
        let job = Job(Rc::new(State { done: Cell::new(false), failure: RefCell::new(None), waiters: Waiters::new(), report: Cell::new(true) }));
        // SAFETY: the thread only opens it when it has the turn, and keeps the turn until it is gone
        let load = Moved((work, job.clone(), w));
        let t = std::thread::Builder::new().stack_size(STACK).spawn(move || {
            crate::stack::begin();
            let (work, job, w) = load.get_with_turn();
            WORLD.with(|x| x.set(Some(w)));
            ID.with(|i| i.set(new_id()));
            STARTED.with(|s| s.set(true));
            let r = attempt(|| work());
            // This may drop the last reference to something, which can raise as well
            let _ = attempt(move || drop(work));
            if let Err(e) = r {
                job.failed(e);
            }
            job.0.done.set(true);
            job.0.waiters.wake_all();
            w.alive.set(w.alive.get() - 1);
            if w.alive.get() == w.blocked.get() {
                if let Some(main) = w.main.take() {
                    w.blocked.set(w.blocked.get() - 1);
                    main.stuck.store(true, Ordering::Release);
                    main.wake();
                }
            }
            let _ = attempt(move || drop(job));
            forget();
            w.turn.give(false);
        });
        if let Err(e) = t {
            error("ThreadError", format!("cannot start another thread: {e}"));
        }
        w.alive.set(w.alive.get() + 1);
        job
    }

    fn failed(&self, e: Caught) {
        let f = match e.failure() {
            Ok(f) => f,
            // `exit` ends the program, whoever calls it
            Err(code) => {
                end();
                crate::profile::finish();
                std::process::exit(code)
            }
        };
        if self.0.report.get() && self.0.waiters.size() == 0 {
            crate::flush();
            eprintln!("A thread ended with an exception: {}", describe(&f));
        }
        *self.0.failure.borrow_mut() = Some(f);
    }
    pub fn is_done(&self) -> bool {
        self.0.done.get()
    }
    pub fn has_failed(&self) -> bool {
        self.0.failure.borrow().is_some()
    }
    pub fn set_report(&self, on: bool) {
        self.0.report.set(on);
    }
    pub fn report(&self) -> bool {
        self.0.report.get()
    }
    /// Waits for the end, and raises what the thread raised. False if the time is up first.
    #[track_caller]
    pub fn join(&self, seconds: Option<f64>) -> bool {
        let until = seconds.map(|s| (Instant::now(), s));
        while !self.is_done() {
            let left = until.map(|(t, s)| s - t.elapsed().as_secs_f64());
            if left.is_some_and(|l| l <= 0.0) {
                return false;
            }
            self.0.waiters.wait(left);
        }
        let failure = self.0.failure.borrow().as_ref().map(Failure::again);
        match failure {
            Some(f) => f.raise(),
            None => true,
        }
    }
}

type Load = (Rc<dyn Fn()>, Job, &'static World);

impl Moved<Load> {
    fn get_with_turn(self) -> Load {
        self.0 .2.turn.take();
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spawn(f: impl Fn() + 'static) -> Job {
        Job::start(Rc::new(f))
    }

    /// Objects survive many threads that share them and wait in between.
    #[test]
    fn turns() {
        let count = Rc::new(Cell::new(0));
        let words = crate::Array::from(vec![crate::Str::from("a".to_string())]);
        let jobs: Vec<Job> = (0..20).map(|i| {
            let (count, words) = (count.clone(), words.clone());
            spawn(move || {
                for j in 0..200 {
                    let old = count.get();
                    words.append(words.index(0));
                    count.set(old + 1);
                    match (i + j) % 3 {
                        0 => waiting(std::thread::yield_now),
                        1 => pass(),
                        _ => {}
                    }
                }
            })
        }).collect();
        jobs.iter().for_each(|j| assert!(j.join(None)));
        assert_eq!((count.get(), words.size()), (4000, 4001));
        drop(jobs);
        assert_eq!(Rc::strong_count(&count), 1);
    }

    #[test]
    fn time_limits() {
        let w = Waiters::new();
        assert!(!w.wait(Some(0.01)));
        assert_eq!(w.size(), 0);
        let j = spawn(|| sleep(0.2));
        assert!(!j.join(Some(0.01)));
        assert!(j.join(Some(10.0)));
    }

    #[test]
    fn nobody_left() {
        let r = attempt(|| Waiters::new().wait(None));
        assert!(r.is_err());
        let (a, b) = (Waiters::new(), Waiters::new());
        let j = spawn(move || {
            b.wait(None);
        });
        assert!(attempt(|| a.wait(None)).is_err(), "both wait");
        assert!(!j.is_done());
        assert_eq!(world().blocked.get(), 1);
    }

    #[test]
    fn constants() {
        thread_local!(static N: Slot<Rc<Cell<i64>>> = const { Slot::new(1, || { sleep(0.01); Rc::new(Cell::new(5)) }, None) });
        let get = || N.with(|n| n.get().clone());
        let jobs: Vec<Job> = (0..5).map(|_| spawn(move || get().set(get().get() + 1))).collect();
        jobs.iter().for_each(|j| assert!(j.join(None)));
        assert_eq!(get().get(), 10, "made once");
    }
}
