//! Objects of Rust crates, for the bindings that `hsn` generates.
//!
//! A `Foreign<T>` is a shared reference, like every Hesson object. A value that borrows from
//! other values, such as a `Match` that points into the searched text, keeps those alive and
//! borrowed. Its lifetimes are written as `'static`, which is only sound because:
//!
//! - the value is dropped before what it borrows from (the order of the fields in `Held`);
//! - what it borrows from stays in place and is borrowed as long as the value exists;
//! - what comes from an object that is only lent to a block is dropped when the block ends;
//! - the generator leaves out functions that could store such a value somewhere else.
use crate::thread::{id, retry, InUse};
use crate::{error, Array, Hash, Str, Sym};
use std::any::Any;
use std::cell::{Ref, RefCell, RefMut};
use std::rc::{Rc, Weak};

pub struct Foreign<T>(Rc<Held<T>>);

struct Held<T> {
    slot: RefCell<Slot<T>>,
    owners: RefCell<Option<Owners>>,
    /// Blocks that this value may not outlive
    scopes: Vec<Rc<Scope>>,
    /// The only thread that may use it, or 0 if it does not matter
    home: i64,
    in_use: InUse,
}
impl<T> Held<T> {
    fn away(&self) -> bool {
        self.home != 0 && self.home != id()
    }
}
impl<T> Drop for Held<T> {
    fn drop(&mut self) {
        if self.away() {
            // Its destructor must not run here either, so it is never freed
            std::mem::forget(self.slot.replace(Slot::Gone("")));
        }
    }
}

/// Finds out whether a type may go to another thread: the method below needs `Send`, and
/// without it the one of the trait is left.
pub struct Probe<T>(std::marker::PhantomData<T>);
impl<T> Probe<T> {
    pub fn of(_: &T) -> Probe<T> {
        Probe(std::marker::PhantomData)
    }
}
impl<T: Send> Probe<T> {
    pub fn travels(&self) -> bool {
        true
    }
}
pub trait StaysHere {
    fn travels(&self) -> bool {
        false
    }
}
impl<T> StaysHere for Probe<T> {}

/// `foreign!(own, value)` or `foreign!(held, value, &owners)`: a handle that other threads can
/// use, if the type allows that.
#[macro_export]
macro_rules! foreign {
    ($how:ident, $v:expr $(, $o:expr)?) => {{
        #[allow(unused_imports)]
        use $crate::StaysHere as _;
        let v = $v;
        let travels = $crate::foreign!(@probe $how, v).travels();
        $crate::Foreign::$how(v $(, $o)?).travels(travels)
    }};
    (@probe held_ref, $v:ident) => { $crate::Probe::of(&*$v) };
    (@probe held_mut, $v:ident) => { $crate::Probe::of(&*$v) };
    (@probe $how:ident, $v:ident) => { $crate::Probe::of(&$v) };
}

enum Slot<T> {
    Own(T),
    Ref(*const T),
    Mut(*mut T),
    Gone(&'static str),
}

#[derive(Clone)]
pub struct Owners {
    _items: Rc<Vec<Rc<dyn Any>>>,
    scopes: Vec<Rc<Scope>>,
}

/// The values that come from an object lent to a block, oldest first.
#[derive(Default)]
struct Scope(RefCell<Vec<Weak<dyn Close>>>);

trait Close {
    fn close(&self);
}
impl<T> Close for Held<T> {
    fn close(&self) {
        match retry(&self.in_use, || self.slot.try_borrow_mut().ok()) {
            Some(mut s) => *s = Slot::Gone(""),
            // Newer values, which could borrow from this one, are closed already. So this is a
            // bug, and going on would not be safe
            None => std::process::abort(),
        }
        self.owners.take();
    }
}
impl Scope {
    fn close(&self) {
        for v in self.0.take().iter().rev().filter_map(Weak::upgrade) {
            v.close();
        }
    }
}

fn kind<T>() -> &'static str {
    let n = std::any::type_name::<T>();
    let n = &n[..n.find('<').unwrap_or(n.len())];
    n.rsplit("::").next().unwrap_or(n)
}

impl<T> Clone for Foreign<T> {
    fn clone(&self) -> Self {
        Foreign(self.0.clone())
    }
}
impl<T> PartialEq for Foreign<T> {
    fn eq(&self, o: &Self) -> bool {
        Rc::ptr_eq(&self.0, &o.0)
    }
}
impl<T> Eq for Foreign<T> {}
impl<T> std::hash::Hash for Foreign<T> {
    fn hash<H: std::hash::Hasher>(&self, h: &mut H) {
        (Rc::as_ptr(&self.0) as *const () as usize).hash(h)
    }
}

impl<T> Foreign<T> {
    fn make(slot: Slot<T>, owners: Option<Owners>, scopes: Vec<Rc<Scope>>) -> Self
    where
        T: 'static,
    {
        let held = Rc::new(Held { slot: RefCell::new(slot), owners: RefCell::new(owners), scopes, home: id(), in_use: InUse::default() });
        for s in &held.scopes {
            let weak: Weak<dyn Close> = Rc::<Held<T>>::downgrade(&held);
            s.0.borrow_mut().push(weak);
        }
        Foreign(held)
    }
    /// For `foreign!`, right after making one
    pub fn travels(mut self, yes: bool) -> Self {
        // A value in a scope is known there already, and stays
        if let (true, Some(h)) = (yes, Rc::get_mut(&mut self.0)) {
            h.home = 0;
        }
        self
    }
    /// For [`crate::waiting_with`]
    pub fn in_use(&self) -> &InUse {
        &self.0.in_use
    }
    #[track_caller]
    fn check(&self) {
        if self.0.away() {
            error("ThreadError", format!("this {} can only be used by the thread that made it", kind::<T>()));
        }
    }
    pub fn own(v: T) -> Self
    where
        T: 'static,
    {
        Self::make(Slot::Own(v), None, vec![])
    }
    /// # Safety
    /// Whatever `v` borrows from must be among `owners`.
    pub unsafe fn held(v: T, owners: &Owners) -> Self
    where
        T: 'static,
    {
        Self::make(Slot::Own(v), Some(owners.clone()), owners.scopes.clone())
    }
    /// # Safety
    /// As for `held`.
    pub unsafe fn held_ref(v: &'static T, owners: &Owners) -> Self {
        Self::make(Slot::Ref(v), Some(owners.clone()), owners.scopes.clone())
    }
    /// # Safety
    /// As for `held`.
    pub unsafe fn held_mut(v: &'static mut T, owners: &Owners) -> Self {
        Self::make(Slot::Mut(v), Some(owners.clone()), owners.scopes.clone())
    }
    #[track_caller]
    pub fn get(&self) -> Ref<'_, T> {
        self.check();
        let Some(r) = retry(&self.0.in_use, || self.0.slot.try_borrow().ok()) else { busy::<T>() };
        Ref::map(r, |s| match s {
            Slot::Own(v) => v,
            // Safety: the owners keep it alive, or `lend` clears the slot in time
            Slot::Ref(p) => unsafe { &**p },
            Slot::Mut(p) => unsafe { &**p },
            Slot::Gone(by) => gone::<T>(by),
        })
    }
    #[track_caller]
    pub fn get_mut(&self) -> RefMut<'_, T> {
        self.check();
        let Some(r) = retry(&self.0.in_use, || self.0.slot.try_borrow_mut().ok()) else { busy::<T>() };
        RefMut::map(r, |s| match s {
            Slot::Own(v) => v,
            Slot::Ref(_) => error("RuntimeError", format!("this {} belongs to another object and cannot be changed", kind::<T>())),
            Slot::Mut(p) => unsafe { &mut **p },
            Slot::Gone(by) => gone::<T>(by),
        })
    }
    /// Move the value out, for a Rust method that uses it up.
    #[track_caller]
    pub fn take(&self, by: &'static str) -> T {
        self.check();
        let Some(mut r) = retry(&self.0.in_use, || self.0.slot.try_borrow_mut().ok()) else { busy::<T>() };
        match std::mem::replace(&mut *r, Slot::Gone(by)) {
            Slot::Own(v) => v,
            Slot::Gone(by) => {
                *r = Slot::Gone(by);
                gone::<T>(by)
            }
            other => {
                *r = other;
                error("RuntimeError", format!("this {} belongs to another object, so `{by}` cannot use it up", kind::<T>()))
            }
        }
    }
}

#[cold]
#[track_caller]
fn busy<T>() -> ! {
    error("RuntimeError", format!("this {} is still in use by an object that was made from it", kind::<T>()))
}
#[cold]
#[track_caller]
fn gone<T>(by: &str) -> ! {
    match by {
        "" => error("RuntimeError", format!("this {} can only be used inside the block", kind::<T>())),
        _ => error("RuntimeError", format!("this {} was used up by `{by}`", kind::<T>())),
    }
}

/// Collects what a borrowing value needs to stay alive.
#[derive(Default)]
pub struct Keep {
    items: Vec<Rc<dyn Any>>,
    scopes: Vec<Rc<Scope>>,
}

/// The guard comes first: it must be dropped before what it points to.
struct Pinned<G, T: 'static>(#[allow(dead_code)] G, #[allow(dead_code)] Foreign<T>);

impl Keep {
    fn scopes<T>(&mut self, f: &Foreign<T>) {
        for s in &f.0.scopes {
            if !self.scopes.iter().any(|o| Rc::ptr_eq(o, s)) {
                self.scopes.push(s.clone());
            }
        }
    }
    pub fn keep<T: 'static>(&mut self, f: &Foreign<T>) {
        self.scopes(f);
        self.items.push(Rc::new(f.clone()));
    }
    /// # Safety
    /// The result may only be used while the owners from `done` exist.
    #[track_caller]
    pub unsafe fn pin<T: 'static>(&mut self, f: &Foreign<T>) -> &'static T {
        self.scopes(f);
        let r: Ref<'static, T> = std::mem::transmute::<Ref<'_, T>, Ref<'static, T>>(f.get());
        let p: *const T = &*r;
        self.items.push(Rc::new(Pinned(r, f.clone())));
        &*p
    }
    /// # Safety
    /// As for `pin`.
    #[track_caller]
    pub unsafe fn pin_mut<T: 'static>(&mut self, f: &Foreign<T>) -> &'static mut T {
        self.scopes(f);
        let mut r: RefMut<'static, T> = std::mem::transmute::<RefMut<'_, T>, RefMut<'static, T>>(f.get_mut());
        let p: *mut T = &mut *r;
        self.items.push(Rc::new(Pinned(r, f.clone())));
        &mut *p
    }
    /// # Safety
    /// As for `pin`.
    pub unsafe fn stash<V: 'static>(&mut self, v: V) -> &'static V {
        let v = Rc::new(v);
        let p = Rc::as_ptr(&v);
        self.items.push(v);
        &*p
    }
    pub fn done(self) -> Owners {
        Owners { _items: Rc::new(self.items), scopes: self.scopes }
    }
}

/// A reference that a crate passes to a block. When the block ends, the handle stops working,
/// and so does everything that was made from it.
pub struct Lent<T: 'static>(Foreign<T>, Rc<Scope>);

fn lent<T>(slot: Slot<T>) -> Lent<T> {
    let scope = Rc::new(Scope::default());
    Lent(Foreign::make(slot, None, vec![scope.clone()]), scope)
}
pub fn lend<T>(v: &T) -> Lent<T> {
    lent(Slot::Ref(v))
}
pub fn lend_mut<T>(v: &mut T) -> Lent<T> {
    lent(Slot::Mut(v))
}
impl<T> Lent<T> {
    pub fn handle(&self) -> Foreign<T> {
        self.0.clone()
    }
}
impl<T> Drop for Lent<T> {
    fn drop(&mut self) {
        self.1.close();
    }
}

/// An Int for a Rust parameter of a smaller type.
#[track_caller]
pub fn narrow<T: TryFrom<i64>>(v: i64) -> T {
    match T::try_from(v) {
        Ok(v) => v,
        Err(_) => error("OverflowError", format!("{v} does not fit in {}", std::any::type_name::<T>())),
    }
}

#[track_caller]
pub fn one_char(s: &str) -> char {
    let mut c = s.chars();
    match (c.next(), c.next()) {
        (Some(c), None) => c,
        _ => error("ArgumentError", format!("expected one character, not {s:?}")),
    }
}

#[track_caller]
pub fn duration(seconds: f64) -> std::time::Duration {
    match std::time::Duration::try_from_secs_f64(seconds) {
        Ok(d) => d,
        Err(_) => error("ArgumentError", format!("{seconds} is not a length of time")),
    }
}

/// Simple values of any type, for parameters such as `&[&dyn ToSql]`.
pub enum Scalar {
    Int(i64),
    Float(f64),
    Str(Str),
    Bool(bool),
    Nil,
}

pub trait ToScalar {
    fn scalar(&self) -> Scalar;
}
impl ToScalar for i64 {
    fn scalar(&self) -> Scalar {
        Scalar::Int(*self)
    }
}
impl ToScalar for f64 {
    fn scalar(&self) -> Scalar {
        Scalar::Float(*self)
    }
}
impl ToScalar for bool {
    fn scalar(&self) -> Scalar {
        Scalar::Bool(*self)
    }
}
impl ToScalar for Str {
    fn scalar(&self) -> Scalar {
        Scalar::Str(self.clone())
    }
}
impl ToScalar for Sym {
    fn scalar(&self) -> Scalar {
        Scalar::Str(Str::lit(self.0))
    }
}
impl ToScalar for () {
    fn scalar(&self) -> Scalar {
        Scalar::Nil
    }
}
impl<T: ToScalar> ToScalar for Option<T> {
    fn scalar(&self) -> Scalar {
        self.as_ref().map_or(Scalar::Nil, T::scalar)
    }
}

/// Hashes to and from a list of pairs.
pub fn pairs<K: Clone + Eq + std::hash::Hash, V: Clone>(h: &Hash<K, V>) -> Vec<(K, V)> {
    h.iter().collect()
}
pub fn to_hash<K: Clone + Eq + std::hash::Hash, V: Clone>(items: impl Iterator<Item = (K, V)>) -> Hash<K, V> {
    let h = Hash::new();
    items.for_each(|(k, v)| h.set(k, v));
    h
}
pub fn list<T>(items: impl Iterator<Item = T>) -> Array<T> {
    Array::from(items.collect::<Vec<_>>())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::panic::{catch_unwind, AssertUnwindSafe};

    struct Loud(Rc<RefCell<Vec<&'static str>>>, &'static str);
    impl Drop for Loud {
        fn drop(&mut self) {
            self.0.borrow_mut().push(self.1);
        }
    }

    fn raises(f: impl FnOnce()) -> bool {
        catch_unwind(AssertUnwindSafe(f)).is_err()
    }

    #[test]
    fn owner_outlives_borrower() {
        let log: Rc<RefCell<Vec<&'static str>>> = Rc::default();
        struct Part(&'static Loud, #[allow(dead_code)] Loud);
        let owner = Foreign::own(Loud(log.clone(), "owner"));
        let mut k = Keep::default();
        let r = unsafe { k.pin(&owner) };
        let part = unsafe { Foreign::held(Part(r, Loud(log.clone(), "part")), &k.done()) };
        assert!(raises(|| drop(owner.get_mut())));
        assert!(raises(|| drop(owner.take("close"))));
        drop(owner);
        assert!(log.borrow().is_empty());
        assert_eq!(part.get().0 .1, "owner");
        drop(part);
        assert_eq!(*log.borrow(), ["part", "owner"]);
    }

    #[test]
    fn exclusive_borrow_ends_with_the_borrower() {
        let owner = Foreign::own(vec![1]);
        let mut k = Keep::default();
        let r = unsafe { k.pin_mut(&owner) };
        let part = unsafe { Foreign::held_mut(r, &k.done()) };
        part.get_mut().push(2);
        assert!(raises(|| drop(owner.get())));
        drop(part);
        assert_eq!(*owner.get(), [1, 2]);
    }

    #[test]
    fn a_block_takes_back_what_it_lent() {
        let log: Rc<RefCell<Vec<&'static str>>> = Rc::default();
        struct Part(&'static Loud, #[allow(dead_code)] Loud);
        let derive = |f: &Foreign<Part>, name| unsafe {
            let mut k = Keep::default();
            let r = k.pin(f);
            Foreign::held(Part(r.0, Loud(log.clone(), name)), &k.done())
        };
        let v = Loud(log.clone(), "lent");
        let l = lend(&v);
        let h = l.handle();
        let first = unsafe {
            let mut k = Keep::default();
            let r = k.pin(&h);
            Foreign::held(Part(r, Loud(log.clone(), "first")), &k.done())
        };
        let second = derive(&first, "second");
        assert_eq!(second.get().0 .1, "lent");
        drop(l);
        assert_eq!(*log.borrow(), ["second", "first"]);
        assert!(raises(|| drop(h.get())));
        assert!(raises(|| drop(first.get())));
        assert!(raises(|| drop(second.get())));
    }

    #[test]
    fn used_up() {
        let o = Foreign::own(1);
        assert_eq!(o.take("eat"), 1);
        assert!(raises(|| {
            o.take("eat");
        }));
    }
}
