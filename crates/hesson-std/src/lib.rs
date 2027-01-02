//! Runtime for compiled Hesson programs.
//!
//! Only primitives live here; most of the core library is written in Hesson
//! itself (`prelude.hsn`). One rule holds throughout: no `RefCell` borrow is
//! ever held while code from the program runs, so borrow panics cannot happen.

mod array;
mod convert;
pub mod csv;
mod error;
mod file;
mod foreign;
mod hash;
pub mod heap;
mod io;
mod num;
pub mod parallel;
pub mod play;
pub mod process;
pub mod replay;
#[cfg(any(feature = "http", feature = "http-ring"))]
pub mod http;
#[cfg(feature = "json")]
pub mod json;
#[cfg(feature = "regex")]
mod pattern;
#[cfg(feature = "regex")]
pub mod re;
pub mod debug;
pub mod profile;
pub mod stack;
mod string;
#[cfg(feature = "ruby")]
pub mod ruby;
pub mod thread;
pub mod time;

pub use array::*;
pub use convert::*;
pub use error::*;
pub use file::*;
pub use foreign::*;
pub use hash::Hash;
pub use heap::Weak;
pub use io::*;
pub use num::*;
pub use stack::{At, Lines};
pub use string::*;
pub use thread::{waiting, waiting_with, Slot};

use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// An instance variable holding a plain number, bool or symbol.
pub struct Plain<T: Copy>(Cell<Option<T>>);

impl<T: Copy> Plain<T> {
    pub fn unset() -> Self {
        Plain(Cell::new(None))
    }
    pub fn new(v: T) -> Self {
        Plain(Cell::new(Some(v)))
    }
    #[inline]
    #[track_caller]
    pub fn get(&self) -> T {
        match self.0.get() {
            Some(v) => v,
            None => unset(),
        }
    }
    #[inline]
    pub fn set(&self, v: T) {
        self.0.set(Some(v));
    }
    pub(crate) fn peek(&self) -> Option<T> {
        self.0.get()
    }
}

/// An instance variable of any other type.
pub struct Field<T: Clone>(RefCell<Option<T>>);

impl<T: Clone> Field<T> {
    pub fn unset() -> Self {
        Field(RefCell::new(None))
    }
    pub fn new(v: T) -> Self {
        Field(RefCell::new(Some(v)))
    }
    #[inline]
    #[track_caller]
    pub fn get(&self) -> T {
        match &*self.0.borrow() {
            Some(v) => v.clone(),
            None => unset(),
        }
    }
    #[inline]
    pub fn set(&self, v: T) {
        // The old value is dropped after the borrow ends
        let _old = self.0.replace(Some(v));
    }
    pub(crate) fn peek(&self) -> Option<T> {
        self.0.borrow().clone()
    }
}

#[cold]
#[track_caller]
fn unset() -> ! {
    error("RuntimeError", "this variable was read before it was given a value")
}

/// A local variable shared between a method and the procs it creates.
pub struct Shared<T: Clone>(Rc<Field<T>>);

impl<T: Clone> Clone for Shared<T> {
    fn clone(&self) -> Self {
        Shared(self.0.clone())
    }
}
impl<T: Clone> Shared<T> {
    pub fn unset() -> Self {
        Shared(Rc::new(Field::unset()))
    }
    pub fn new(v: T) -> Self {
        Shared(Rc::new(Field::new(v)))
    }
    #[inline]
    #[track_caller]
    pub fn get(&self) -> T {
        self.0.get()
    }
    #[inline]
    pub fn set(&self, v: T) {
        self.0.set(v)
    }
    pub(crate) fn id(&self) -> usize {
        Rc::as_ptr(&self.0) as *const () as usize
    }
    pub(crate) fn copy_from(&self, o: &Self, m: &mut parallel::Memo)
    where
        T: parallel::Carry,
    {
        self.0.carry_from(&o.0, m);
    }
}

/// Makes a class a shared reference: compared and hashed by identity.
#[macro_export]
macro_rules! reference {
    ($name:ident, $data:ident) => {
        $crate::reference!($name, $data, |this, other| std::rc::Rc::ptr_eq(&this.0, &other.0), |this| std::rc::Rc::as_ptr(&this.0) as usize);
    };
    // With its own `==` and `hash`, for classes that define them
    ($name:ident, $data:ident, |$a:ident, $b:ident| $eq:expr, |$h:ident| $hash:expr) => {
        impl std::ops::Deref for $name {
            type Target = $data;
            #[inline]
            fn deref(&self) -> &$data {
                &self.0
            }
        }
        impl PartialEq for $name {
            fn eq(&self, other: &Self) -> bool {
                let ($a, $b) = (self, other);
                $eq
            }
        }
        impl Eq for $name {}
        impl $crate::heap::Fade for $name {
            type Weak = std::rc::Weak<$data>;
            fn fade(&self) -> Self::Weak {
                std::rc::Rc::downgrade(&self.0)
            }
            fn back(w: &Self::Weak) -> Option<Self> {
                w.upgrade().map($name)
            }
        }
        impl std::hash::Hash for $name {
            fn hash<H: std::hash::Hasher>(&self, h: &mut H) {
                let $h = self;
                ($hash).hash(h)
            }
        }
    };
}

/// What `value.hash` returns. The same for equal values within one run.
pub fn hash_of<T: std::hash::Hash>(v: &T) -> i64 {
    use std::hash::Hasher;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    v.hash(&mut h);
    h.finish() as i64
}

pub fn hash_float(x: f64) -> i64 {
    // 0.0 and -0.0 are equal
    hash_of(&(x + 0.0).to_bits())
}

thread_local!(static INSPECTING: RefCell<Vec<usize>> = const { RefCell::new(vec![]) });

/// Guards `inspect` against objects that contain themselves.
pub fn inspect_enter(id: usize) -> bool {
    INSPECTING.with(|v| {
        let fresh = !v.borrow().contains(&id);
        if fresh {
            v.borrow_mut().push(id);
        }
        fresh
    })
}
pub(crate) fn inspecting() -> Vec<usize> {
    INSPECTING.with(|v| v.borrow().clone())
}
pub(crate) fn set_inspecting(all: Vec<usize>) {
    INSPECTING.with(|v| *v.borrow_mut() = all);
}
pub fn inspect_leave() {
    INSPECTING.with(|v| v.borrow_mut().pop());
}
