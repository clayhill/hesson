//! Frees objects that refer to each other in a circle, and weak references.
//!
//! Reference counts free everything else at once. The compiler knows which classes can be part
//! of a circle, and only their objects are listed here, together with the variables of stored
//! blocks that can be. `collect` counts the references that the listed ones have to each other.
//! An object with more references than that is in use somewhere else, and so is everything it
//! leads to. The rest is garbage.
//!
//! A reference that `trace` does not find, such as one on the stack, counts as use from
//! elsewhere. So what is missed here can keep garbage alive, but never frees too much.
use crate::thread::world;
use crate::{Array, Field, Hash, Shared, Str};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::{Rc, Weak as RcWeak};
use std::sync::atomic::{AtomicU32, Ordering};

/// The place of an object in the list. It leaves the list when the object goes.
pub struct Link {
    at: Cell<u32>,
    /// Which list, because `Parallel` has one for each worker. 0 if it is in none
    heap: Cell<u32>,
}

impl Link {
    #[allow(clippy::new_without_default)]
    pub const fn new() -> Link {
        Link { at: Cell::new(0), heap: Cell::new(0) }
    }
}
impl Drop for Link {
    #[inline]
    fn drop(&mut self) {
        if self.heap.get() != 0 {
            let h = &world().heap;
            if h.id == self.heap.get() {
                h.remove(self.at.get());
            }
        }
    }
}

/// Something that can be part of a circle. The compiler writes this for classes.
pub trait Node {
    fn link(&self) -> &Link;
    /// Shows every reference to an object that can be part of the same circle.
    fn trace(&self, t: &mut Trace);
    /// Lets go of those references.
    fn clear(&self);
    /// For the variables of a block: the address of that block
    fn block(&self) -> usize {
        0
    }
}

enum Place {
    /// The next free one
    Free(u32),
    Used(RcWeak<dyn Node>),
}

/// Fewer new objects than this are not worth a search
const FEW: usize = 1000;
const NONE: u32 = u32::MAX;

pub(crate) struct Heap {
    id: u32,
    places: RefCell<Vec<Place>>,
    free: Cell<u32>,
    size: Cell<usize>,
    /// Collect when there are this many
    limit: Cell<usize>,
    busy: Cell<bool>,
    off: Cell<bool>,
    runs: Cell<i64>,
    freed: Cell<i64>,
}

impl Heap {
    pub fn new() -> Heap {
        static LAST: AtomicU32 = AtomicU32::new(0);
        Heap {
            id: LAST.fetch_add(1, Ordering::Relaxed).wrapping_add(1),
            places: RefCell::new(vec![]),
            free: Cell::new(NONE),
            size: Cell::new(0),
            limit: Cell::new(FEW),
            busy: Cell::new(false),
            off: Cell::new(false),
            runs: Cell::new(0),
            freed: Cell::new(0),
        }
    }

    fn insert(&self, n: RcWeak<dyn Node>, link: &Link) {
        let mut all = self.places.borrow_mut();
        let at = self.free.get();
        if let Some(p) = all.get_mut(at as usize) {
            if let Place::Free(next) = p {
                self.free.set(*next);
            }
            *p = Place::Used(n);
            link.at.set(at);
        } else if all.len() < NONE as usize {
            link.at.set(all.len() as u32);
            all.push(Place::Used(n));
        } else {
            return;
        }
        link.heap.set(self.id);
        self.size.set(self.size.get() + 1);
    }

    fn remove(&self, at: u32) {
        let old = std::mem::replace(&mut self.places.borrow_mut()[at as usize], Place::Free(self.free.get()));
        self.free.set(at);
        self.size.set(self.size.get() - 1);
        drop(old);
    }

    /// Frees the circles that nobody uses any more, and returns how many objects that were.
    fn collect(&self) -> usize {
        if self.busy.replace(true) {
            return 0;
        }
        let garbage = self.garbage();
        let found = garbage.as_ref().map_or(0, |g| g.len());
        // All of them are held until the last one has let go, so none of them drops another
        for n in garbage.iter().flatten() {
            n.clear();
        }
        drop(garbage);
        self.runs.set(self.runs.get() + 1);
        self.freed.set(self.freed.get() + found as i64);
        // The next time is after as many new objects as there are now, so that all this work
        // stays in proportion to the number of objects that are made
        self.limit.set(FEW.max(self.size.get() * 2));
        self.busy.set(false);
        found
    }

    fn garbage(&self) -> Option<Vec<Rc<dyn Node>>> {
        let all = self.places.borrow();
        let node = |i: usize| match &all[i] {
            Place::Used(w) => w.upgrade(),
            Place::Free(_) => None,
        };
        let mut t = Trace { heap: self.id, inside: vec![0; all.len()], live: vec![false; all.len()], ..Trace::default() };
        for i in 0..all.len() {
            let b = node(i).map_or(0, |n| n.block());
            if b != 0 {
                t.blocks.insert(b, i as u32);
            }
        }
        for i in 0..all.len() {
            if let Some(n) = node(i) {
                n.trace(&mut t);
            }
        }
        if t.stop {
            return None;
        }
        t.marking = true;
        for (i, p) in all.iter().enumerate() {
            if matches!(p, Place::Used(w) if w.strong_count() > t.inside[i] as usize) {
                t.reach(i as u32);
            }
        }
        for i in 0..t.shared.len() {
            if t.shared[i].count > t.shared[i].inside {
                t.reach_shared(i);
            }
        }
        while let Some(next) = t.todo.pop() {
            match next {
                To::Object(i) => if let Some(n) = node(i as usize) {
                    n.trace(&mut t);
                },
                To::Shared(i) => for to in std::mem::take(&mut t.shared[i].to) {
                    match to {
                        To::Object(i) => t.reach(i),
                        To::Shared(i) => t.reach_shared(i),
                    }
                },
            }
        }
        if t.stop {
            return None;
        }
        Some((0..all.len()).filter(|i| !t.live[*i]).filter_map(node).collect())
    }
}

enum To {
    Object(u32),
    /// Index in `Trace::shared`
    Shared(usize),
}

/// A list, hash, variable or block that more than one place refers to
struct Common {
    count: usize,
    inside: usize,
    to: Vec<To>,
    live: bool,
}

/// A search through the objects: first it counts references, then it marks what is in use.
#[derive(Default)]
pub struct Trace {
    heap: u32,
    marking: bool,
    /// How many references to each object come from the others
    inside: Vec<u32>,
    live: Vec<bool>,
    shared: Vec<Common>,
    /// Index in `shared`, by address
    at: HashMap<usize, usize>,
    /// The listed variables of a block, by its address
    blocks: HashMap<usize, u32>,
    /// The one in `shared` that is being looked at
    now: Option<usize>,
    todo: Vec<To>,
    /// Something was in use and could not be looked at, so nothing is certain
    stop: bool,
}

impl Trace {
    fn reach(&mut self, i: u32) {
        if !std::mem::replace(&mut self.live[i as usize], true) {
            self.todo.push(To::Object(i));
        }
    }
    fn reach_shared(&mut self, i: usize) {
        if !std::mem::replace(&mut self.shared[i].live, true) {
            self.todo.push(To::Shared(i));
        }
    }
    fn found(&mut self, i: u32) {
        if self.marking {
            return self.reach(i);
        }
        self.inside[i as usize] += 1;
        if let Some(c) = self.now {
            self.shared[c].to.push(To::Object(i));
        }
    }

    /// A reference to an object
    pub fn object(&mut self, l: &Link) {
        if l.heap.get() == self.heap {
            self.found(l.at.get());
        }
    }
    /// A reference to something that leads to objects, but is not listed
    fn through(&mut self, id: usize, count: usize, look: impl FnOnce(&mut Trace)) {
        if count == 1 {
            // It belongs to who refers to it
            return look(self);
        }
        if self.marking {
            if let Some(i) = self.at.get(&id) {
                self.reach_shared(*i);
            }
            return;
        }
        let (i, new) = match self.at.get(&id) {
            Some(i) => (*i, false),
            None => {
                self.at.insert(id, self.shared.len());
                self.shared.push(Common { count, inside: 0, to: vec![], live: false });
                (self.shared.len() - 1, true)
            }
        };
        self.shared[i].inside += 1;
        if let Some(c) = self.now {
            self.shared[c].to.push(To::Shared(i));
        }
        if new {
            let before = self.now.replace(i);
            look(self);
            self.now = before;
        }
    }
    /// A reference to a stored block
    pub fn block<F: ?Sized>(&mut self, b: &Rc<F>) {
        let id = address(b);
        self.through(id, Rc::strong_count(b), |t| if let Some(i) = t.blocks.get(&id).copied() {
            t.found(i);
        });
    }
}

fn address<F: ?Sized>(b: &Rc<F>) -> usize {
    Rc::as_ptr(b) as *const () as usize
}

impl<T: Clone> Field<T> {
    pub fn trace(&self, t: &mut Trace, f: impl FnOnce(&T, &mut Trace)) {
        match self.0.try_borrow() {
            Ok(v) => if let Some(v) = &*v {
                f(v, t);
            },
            Err(_) => t.stop = true,
        }
    }
    pub fn clear(&self) {
        let _old = self.0.try_borrow_mut().ok().and_then(|mut v| v.take());
    }
}
impl<T: Clone> Shared<T> {
    pub fn trace(&self, t: &mut Trace, f: impl FnOnce(&T, &mut Trace)) {
        t.through(self.id(), Rc::strong_count(&self.0), |t| self.0.trace(t, f));
    }
}
impl<T> Array<T> {
    pub fn trace(&self, t: &mut Trace, f: impl Fn(&T, &mut Trace)) {
        t.through(Rc::as_ptr(&self.0) as *const () as usize, Rc::strong_count(&self.0), |t| match self.0.try_borrow() {
            Ok(v) => v.iter().for_each(|x| f(x, t)),
            Err(_) => t.stop = true,
        });
    }
}
impl<K, V> Hash<K, V> {
    pub fn trace(&self, t: &mut Trace, key: impl Fn(&K, &mut Trace), value: impl Fn(&V, &mut Trace), default: impl Fn(&mut Trace, &Rc<dyn Fn(Hash<K, V>, K) -> V>)) {
        let (id, count) = self.address();
        t.through(id, count, |t| if !self.look(&mut |k, v, b| {
            k.into_iter().for_each(|k| key(k, t));
            v.into_iter().for_each(|v| value(v, t));
            b.into_iter().for_each(|b| default(t, b));
        }) {
            t.stop = true;
        });
    }
}

// ---- objects ----

thread_local! {
    /// New objects that go to another world: see `export`
    static LEAVING: RefCell<Option<Vec<RcWeak<dyn Node>>>> = const { RefCell::new(None) };
}

/// Lists a new object.
pub fn add<N: Node + 'static>(o: &Rc<N>) {
    let h = &world().heap;
    if h.size.get() >= h.limit.get() && !h.off.get() {
        h.collect();
    }
    let w: RcWeak<dyn Node> = Rc::downgrade(o) as RcWeak<dyn Node>;
    if let Some(l) = LEAVING.with(|l| l.borrow_mut().as_mut().map(|l| l.push(w.clone()))) {
        return l;
    }
    h.insert(w, o.link());
}

/// Objects that were copied for another world, and have to be listed there
#[derive(Default)]
pub(crate) struct Exported(Vec<RcWeak<dyn Node>>);

/// Runs `f`, which makes copies for another world.
pub(crate) fn export<T>(f: impl FnOnce() -> T) -> (T, Exported) {
    struct Back(Option<Vec<RcWeak<dyn Node>>>);
    impl Drop for Back {
        fn drop(&mut self) {
            LEAVING.with(|l| *l.borrow_mut() = self.0.take());
        }
    }
    let _back = Back(LEAVING.with(|l| l.borrow_mut().replace(vec![])));
    let r = f();
    let new = LEAVING.with(|l| l.borrow_mut().take()).unwrap_or_default();
    (r, Exported(new))
}
impl Exported {
    pub fn arrive(self) {
        for w in self.0 {
            if let Some(n) = w.upgrade() {
                world().heap.insert(w, n.link());
            }
        }
    }
}

/// The variables of a stored block that can lead back to the block
struct Env<T: Clone> {
    values: Field<T>,
    look: fn(&T, &mut Trace),
    block: Cell<usize>,
    link: Link,
}
impl<T: Clone> Node for Env<T> {
    fn link(&self) -> &Link {
        &self.link
    }
    fn trace(&self, t: &mut Trace) {
        self.values.trace(t, self.look);
    }
    fn clear(&self) {
        self.values.clear();
    }
    fn block(&self) -> usize {
        self.block.get()
    }
}

pub struct Held<T: Clone>(Rc<Env<T>>);
impl<T: Clone> Held<T> {
    #[inline]
    pub fn get(&self) -> T {
        self.0.values.get()
    }
}

/// Makes a stored block. `look` traces the variables that it uses.
pub fn block<T: Clone + 'static, F: ?Sized>(values: T, look: fn(&T, &mut Trace), make: impl FnOnce(Held<T>) -> Rc<F>) -> Rc<F> {
    let env = Rc::new(Env { values: Field::new(values), look, block: Cell::new(0), link: Link::new() });
    add(&env);
    let w = Rc::downgrade(&env);
    let b = make(Held(env));
    if let Some(e) = w.upgrade() {
        e.block.set(address(&b));
    }
    b
}

// ---- the module GC ----

pub fn collect() -> i64 {
    // Freeing one circle can show that another is garbage
    let mut n = 0;
    loop {
        match world().heap.collect() {
            0 => return n,
            found => n += found as i64,
        }
    }
}
/// Returns whether it was off.
pub fn turn_off(off: bool) -> bool {
    world().heap.off.replace(off)
}
pub fn runs() -> i64 {
    world().heap.runs.get()
}
pub fn freed() -> i64 {
    world().heap.freed.get()
}
pub fn listed() -> i64 {
    world().heap.size.get() as i64
}

// ---- weak references ----

/// A value that can be held without keeping it alive
pub trait Fade: Sized {
    type Weak: Clone;
    fn fade(&self) -> Self::Weak;
    fn back(w: &Self::Weak) -> Option<Self>;
}

/// A reference that does not keep its object alive
pub struct Weak<T: Fade>(T::Weak);
impl<T: Fade> Clone for Weak<T> {
    fn clone(&self) -> Self {
        Weak(self.0.clone())
    }
}
impl<T: Fade> Weak<T> {
    pub fn new(v: &T) -> Self {
        Weak(v.fade())
    }
    pub fn get(&self) -> Option<T> {
        T::back(&self.0)
    }
}

impl<F: ?Sized> Fade for Rc<F> {
    type Weak = RcWeak<F>;
    fn fade(&self) -> RcWeak<F> {
        Rc::downgrade(self)
    }
    fn back(w: &RcWeak<F>) -> Option<Self> {
        w.upgrade()
    }
}
impl<T> Fade for Array<T> {
    type Weak = RcWeak<RefCell<Vec<T>>>;
    fn fade(&self) -> Self::Weak {
        Rc::downgrade(&self.0)
    }
    fn back(w: &Self::Weak) -> Option<Self> {
        w.upgrade().map(Array)
    }
}
/// Plain values are copied, so they are always there
macro_rules! stays {
    ($($t:ty),*) => { $(impl Fade for $t {
        type Weak = $t;
        fn fade(&self) -> $t {
            self.clone()
        }
        fn back(w: &$t) -> Option<$t> {
            Some(w.clone())
        }
    })* };
}
#[allow(clippy::clone_on_copy)]
mod plain {
    use super::*;
    stays!(Str, crate::Sym, crate::Range, i64, f64, bool);
}
