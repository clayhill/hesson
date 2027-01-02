//! `Parallel`: work on copies, on all processor cores at once.
use crate::error::{attempt, Caught, Failure};
use crate::heap::{export, Exported};
use crate::thread::{separate, waiting, world, Moved};
use crate::{error, Array, Hash, Range, Str, Sym};
use std::any::Any;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};

/// Something that can be copied so completely that the copy may go to another thread.
pub trait Carry: Sized {
    fn carry(&self, m: &mut Memo) -> Self;
}

/// What has been copied already, so that two references to one object stay that.
#[derive(Default)]
pub struct Memo(HashMap<usize, Box<dyn Any>>);

impl Memo {
    pub fn get<T: Clone + 'static>(&self, id: usize) -> Option<T> {
        self.0.get(&id)?.downcast_ref().cloned()
    }
    pub fn put<T: 'static>(&mut self, id: usize, copy: T) {
        self.0.insert(id, Box::new(copy));
    }
}

macro_rules! plain {
    ($($t:ty),*) => { $(impl Carry for $t {
        #[inline]
        fn carry(&self, _: &mut Memo) -> Self {
            *self
        }
    })* };
}
plain!(i64, f64, bool, (), Sym, Range);

macro_rules! tuples {
    ($($($n:ident $i:tt),+;)*) => { $(impl<$($n: Carry),+> Carry for ($($n,)+) {
        fn carry(&self, m: &mut Memo) -> Self {
            ($(self.$i.carry(m),)+)
        }
    })* };
}
tuples! {
    A 0;
    A 0, B 1;
    A 0, B 1, C 2;
    A 0, B 1, C 2, D 3;
    A 0, B 1, C 2, D 3, E 4;
    A 0, B 1, C 2, D 3, E 4, F 5;
    A 0, B 1, C 2, D 3, E 4, F 5, G 6;
    A 0, B 1, C 2, D 3, E 4, F 5, G 6, H 7;
    A 0, B 1, C 2, D 3, E 4, F 5, G 6, H 7, I 8;
    A 0, B 1, C 2, D 3, E 4, F 5, G 6, H 7, I 8, J 9;
    A 0, B 1, C 2, D 3, E 4, F 5, G 6, H 7, I 8, J 9, K 10;
    A 0, B 1, C 2, D 3, E 4, F 5, G 6, H 7, I 8, J 9, K 10, L 11;
}

impl Carry for crate::At {
    fn carry(&self, _: &mut Memo) -> Self {
        self.clone()
    }
}
impl Carry for Str {
    fn carry(&self, _: &mut Memo) -> Self {
        self.separate()
    }
}
impl<T: Carry> Carry for Option<T> {
    fn carry(&self, m: &mut Memo) -> Self {
        self.as_ref().map(|v| v.carry(m))
    }
}
impl<T: Carry + Clone + 'static> Carry for Array<T> {
    fn carry(&self, m: &mut Memo) -> Self {
        if let Some(a) = m.get(self.id()) {
            return a;
        }
        // Known before its items, which may refer back to it
        let new = Array::new();
        m.put(self.id(), new.clone());
        new.replace(&Array::from(self.to_vec().iter().map(|x| x.carry(m)).collect::<Vec<_>>()));
        new
    }
}
impl<K: Carry + Clone + Eq + std::hash::Hash + 'static, V: Carry + Clone + 'static> Carry for Hash<K, V> {
    fn carry(&self, m: &mut Memo) -> Self {
        if let Some(h) = m.get(self.id()) {
            return h;
        }
        let new = match self.default_value() {
            Some(v) => Hash::with_default(v.carry(m)),
            None => Hash::new(),
        };
        m.put(self.id(), new.clone());
        for (k, v) in self.iter() {
            new.set(k.carry(m), v.carry(m));
        }
        new
    }
}
impl<T: Clone + Copy + Carry> crate::Plain<T> {
    pub fn carry_from(&self, o: &Self, _: &mut Memo) {
        if let Some(v) = o.peek() {
            self.set(v);
        }
    }
}
impl<T: Clone + Carry> crate::Field<T> {
    pub fn carry_from(&self, o: &Self, m: &mut Memo) {
        if let Some(v) = o.peek() {
            self.set(v.carry(m));
        }
    }
}
impl<T: Clone + Carry + 'static> Carry for crate::Shared<T> {
    fn carry(&self, m: &mut Memo) -> Self {
        if let Some(s) = m.get(self.id()) {
            return s;
        }
        let new = crate::Shared::unset();
        m.put(self.id(), new.clone());
        new.copy_from(self, m);
        new
    }
}

/// Copies an exception object, if it is one. The generated code knows how.
pub type CopyException = fn(&dyn Any, &mut Memo) -> Option<Box<dyn Any>>;
static EXCEPTIONS: OnceLock<CopyException> = OnceLock::new();

pub fn exceptions(f: CopyException) {
    let _ = EXCEPTIONS.set(f);
}
pub(crate) fn exception(e: &dyn Any) -> Option<Box<dyn Any>> {
    EXCEPTIONS.get()?(e, &mut Memo::default())
}

type Block<A, B> = Rc<dyn Fn(A) -> B>;
/// Makes the same block again, with copies of the variables it uses
type Again<A, B> = Rc<dyn Fn(&mut Memo) -> Block<A, B>>;

thread_local!(static BLOCKS: RefCell<Vec<(usize, Box<dyn Any>)>> = const { RefCell::new(vec![]) });

/// A block that goes to `Parallel` comes with a way to copy it.
pub fn portable<A: 'static, B: 'static>(again: Again<A, B>, block: Block<A, B>) -> Block<A, B> {
    BLOCKS.with(|b| b.borrow_mut().push((Rc::as_ptr(&block) as *const () as usize, Box::new(again))));
    block
}

pub fn cores() -> i64 {
    std::thread::available_parallelism().map_or(1, |n| n.get() as i64)
}

/// More than one item at a time, so that small ones are worth it, but few enough to end together
fn batch(items: usize, workers: usize) -> usize {
    (items / (workers * 8)).clamp(1, 1000)
}

/// The first item that failed, with its exception or the status it wanted to exit with
type First = (usize, Moved<Result<Failure, i32>>);

/// The results from some item on, with the objects in them
type Batch<B> = (usize, Moved<(Vec<B>, Vec<Exported>)>);

#[track_caller]
pub fn map<A: Carry + Clone + 'static, B: Carry + Clone + 'static>(items: &Array<A>, workers: i64, block: Block<A, B>) -> Array<B> {
    let id = Rc::as_ptr(&block) as *const () as usize;
    let again = BLOCKS.with(|b| {
        let mut b = b.borrow_mut();
        let i = b.iter().rposition(|x| x.0 == id)?;
        Some(b.remove(i).1)
    });
    let again: Again<A, B> = *again.and_then(|a| a.downcast().ok()).expect("the compiler gives every block of Parallel a copier");
    if workers < 1 {
        error("ArgumentError", format!("Parallel needs at least one worker, not {workers}"));
    }
    let items = items.to_vec();
    if items.is_empty() {
        return Array::new();
    }
    let here = world();
    // Inside another `Parallel` the cores are busy already
    let workers = if here.is_parallel() { 1 } else { (workers as usize).min(items.len()) };
    let size = batch(items.len(), workers);
    let next = AtomicUsize::new(0);
    // The first item that failed. Items before it still run, so the outcome is always the same
    let limit = AtomicUsize::new(items.len());
    let done: Mutex<Vec<Batch<B>>> = Mutex::new(vec![]);
    let failure: Mutex<Option<First>> = Mutex::new(None);
    here.share();
    // SAFETY: workers only use these two with the turn of `here`, in `during`
    let shared = Moved((&items, &again));
    let failed = |at: usize, e: Caught| {
        let e = e.failure().map(|f| f.separate());
        let mut f = failure.lock().unwrap_or_else(PoisonError::into_inner);
        if f.as_ref().is_none_or(|f| at < f.0) {
            *f = Some((at, Moved(e)));
            limit.fetch_min(at, Ordering::Relaxed);
        }
    };
    let work = || {
        let (items, again) = *shared.peek();
        separate(here, || {
            let block = match attempt(|| here.turn.during(|| again(&mut Memo::default()))) {
                Ok(b) => b,
                Err(e) => return failed(0, e),
            };
            loop {
                let from = next.fetch_add(size, Ordering::Relaxed);
                if from >= limit.load(Ordering::Relaxed) {
                    break;
                }
                let to = (from + size).min(items.len());
                let copy = || here.turn.during(|| items[from..to].iter().map(|x| x.carry(&mut Memo::default())).collect::<Vec<A>>());
                let args = match attempt(copy) {
                    Ok(a) => a,
                    Err(e) => return failed(from, e),
                };
                let mut out = Vec::with_capacity(args.len());
                let mut new = vec![];
                for (i, a) in args.into_iter().enumerate() {
                    if from + i >= limit.load(Ordering::Relaxed) {
                        return;
                    }
                    // The result may share objects with this worker, so another copy goes back
                    match attempt(|| {
                        let v = block(a);
                        export(|| v.carry(&mut Memo::default()))
                    }) {
                        Ok((v, n)) => {
                            out.push(v);
                            new.push(n);
                        }
                        Err(e) => return failed(from + i, e),
                    }
                }
                done.lock().unwrap_or_else(PoisonError::into_inner).push((from, Moved((out, new))));
            }
        })
    };
    let started = waiting(|| std::thread::scope(|s| {
        let mut n = 0;
        for _ in 0..workers {
            // With fewer than asked for, the others do the work
            n += std::thread::Builder::new().stack_size(1 << 30).spawn_scoped(s, work).is_ok() as usize;
        }
        n
    }));
    if started == 0 {
        error("ThreadError", "cannot start any worker for Parallel");
    }
    if let Some((_, e)) = failure.into_inner().unwrap_or_else(PoisonError::into_inner) {
        match e.get() {
            Ok(f) => f.raise(),
            Err(code) => crate::exit(code as i64),
        }
    }
    let mut done = done.into_inner().unwrap_or_else(PoisonError::into_inner);
    done.sort_by_key(|d| d.0);
    Array::from(done.into_iter().flat_map(|d| {
        let (out, new) = d.1.get();
        new.into_iter().for_each(Exported::arrive);
        out
    }).collect::<Vec<_>>())
}
