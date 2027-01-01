//! For `hsn repl`, which runs the earlier lines again before each new one.
//!
//! Whatever touches the world outside the program is written down the first time. When the
//! line runs again, that gives the same answer, and nothing is printed, changed or sent twice.
//! In any other program all of this is off, and costs one look at a flag.
use crate::{error, Str};
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

struct Journal {
    /// What happened in the earlier lines, by what was asked
    old: HashMap<String, VecDeque<String>>,
    new: File,
}

/// `HESSON_REPL` names the journal to read. The next one goes to the same name with `.new`.
static JOURNAL: LazyLock<Option<Mutex<Journal>>> = LazyLock::new(|| {
    let path = std::env::var("HESSON_REPL").ok()?;
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    let (mut rest, mut old) = (&text[..], HashMap::<String, VecDeque<String>>::new());
    while let Some((key, answer)) = String::get(&mut rest).zip(String::get(&mut rest)) {
        old.entry(key).or_default().push_back(answer);
    }
    PAST.store(true, Ordering::Relaxed);
    Some(Mutex::new(Journal { old, new: File::create(format!("{path}.new")).ok()? }))
});
/// The earlier lines are running
static PAST: AtomicBool = AtomicBool::new(false);

thread_local! {
    /// What is being done now. Only the outermost is written down
    static DOING: RefCell<Vec<String>> = const { RefCell::new(vec![]) };
}

fn journal() -> Option<MutexGuard<'static, Journal>> {
    JOURNAL.as_ref().map(|j| j.lock().unwrap_or_else(PoisonError::into_inner))
}
pub(crate) fn active() -> bool {
    JOURNAL.is_some()
}
pub(crate) fn past() -> bool {
    active() && PAST.load(Ordering::Relaxed)
}
/// The new line starts here.
pub fn now() {
    PAST.store(false, Ordering::Relaxed);
}
/// The new line has run to its end.
pub fn done() {
    write("done", "");
}

fn write(key: &str, answer: &str) {
    if let Some(mut j) = journal() {
        let mut s = String::new();
        key.to_string().put(&mut s);
        answer.to_string().put(&mut s);
        let _ = j.new.write_all(s.as_bytes());
    }
}

/// The answer from before, if an earlier line did the same. Otherwise `keep` has to follow.
#[track_caller]
pub(crate) fn known<T: Kept>(key: impl FnOnce() -> String) -> Option<T> {
    if !active() {
        return None;
    }
    let key = key();
    if past() && DOING.with_borrow(|d| d.is_empty()) {
        let answer = journal().and_then(|mut j| j.old.get_mut(&key)?.pop_front());
        if let Some(a) = answer {
            write(&key, &a);
            let mut rest = &a[..];
            return match String::get(&mut rest).as_deref() {
                Some("") => T::get(&mut rest),
                Some(kind) => error(Box::leak(kind.to_string().into_boxed_str()), rest),
                None => None,
            };
        }
    }
    DOING.with_borrow_mut(|d| d.push(key));
    None
}
pub(crate) fn keep<T: Kept>(v: T) -> T {
    if active() {
        let key = DOING.with_borrow_mut(|d| d.pop().filter(|_| d.is_empty()));
        if let Some(key) = key {
            let mut s = String::new();
            String::new().put(&mut s);
            v.put(&mut s);
            write(&key, &s);
        }
    }
    v
}
/// It went wrong, and will go wrong in the same way next time.
pub(crate) fn failed(kind: &str, msg: &str) {
    if !active() {
        return;
    }
    if let Some(key) = DOING.take().into_iter().next() {
        let mut s = String::new();
        kind.to_string().put(&mut s);
        write(&key, &(s + msg));
    }
}

/// An answer that can be written down.
pub(crate) trait Kept: Sized {
    fn put(&self, out: &mut String);
    fn get(s: &mut &str) -> Option<Self>;
}
impl Kept for String {
    fn put(&self, out: &mut String) {
        *out += &format!("{}:{self}", self.len());
    }
    fn get(s: &mut &str) -> Option<String> {
        let (n, rest) = s.split_once(':')?;
        let n = n.parse().ok()?;
        *s = rest.get(n..)?;
        Some(rest[..n].into())
    }
}
macro_rules! as_text {
    ($($t:ty)*) => { $(impl Kept for $t {
        fn put(&self, out: &mut String) {
            self.to_string().put(out)
        }
        fn get(s: &mut &str) -> Option<$t> {
            String::get(s)?.parse().ok()
        }
    })* };
}
as_text!(i64 u64 f64 bool);
impl Kept for Str {
    fn put(&self, out: &mut String) {
        self.to_string().put(out)
    }
    fn get(s: &mut &str) -> Option<Str> {
        String::get(s).map(Str::from)
    }
}
impl Kept for () {
    fn put(&self, _: &mut String) {}
    fn get(_: &mut &str) -> Option<()> {
        Some(())
    }
}
/// The contents of a file, which may not be text
pub(crate) struct Bytes(pub Vec<u8>);
impl Kept for Bytes {
    fn put(&self, out: &mut String) {
        self.0.iter().map(|b| *b as char).collect::<String>().put(out)
    }
    fn get(s: &mut &str) -> Option<Bytes> {
        Some(Bytes(String::get(s)?.chars().map(|c| c as u8).collect()))
    }
}
impl<T: Kept> Kept for Option<T> {
    fn put(&self, out: &mut String) {
        self.is_some().put(out);
        if let Some(v) = self {
            v.put(out)
        }
    }
    fn get(s: &mut &str) -> Option<Option<T>> {
        Some(if bool::get(s)? { Some(T::get(s)?) } else { None })
    }
}
impl<T: Kept> Kept for Vec<T> {
    fn put(&self, out: &mut String) {
        (self.len() as i64).put(out);
        self.iter().for_each(|v| v.put(out))
    }
    fn get(s: &mut &str) -> Option<Vec<T>> {
        (0..i64::get(s)?).map(|_| T::get(s)).collect()
    }
}
impl<A: Kept, B: Kept> Kept for (A, B) {
    fn put(&self, out: &mut String) {
        self.0.put(out);
        self.1.put(out)
    }
    fn get(s: &mut &str) -> Option<(A, B)> {
        Some((A::get(s)?, B::get(s)?))
    }
}
impl<A: Kept, B: Kept, C: Kept> Kept for (A, B, C) {
    fn put(&self, out: &mut String) {
        self.0.put(out);
        self.1.put(out);
        self.2.put(out)
    }
    fn get(s: &mut &str) -> Option<(A, B, C)> {
        Some((A::get(s)?, B::get(s)?, C::get(s)?))
    }
}
