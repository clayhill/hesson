use crate::error;
use std::cell::RefCell;
use std::rc::Rc;

/// A shared, growable list.
pub struct Array<T>(pub(crate) Rc<RefCell<Vec<T>>>);

impl<T> Clone for Array<T> {
    #[inline]
    fn clone(&self) -> Self {
        Array(self.0.clone())
    }
}
impl<T> From<Vec<T>> for Array<T> {
    fn from(v: Vec<T>) -> Self {
        Array(Rc::new(RefCell::new(v)))
    }
}
// By identity; Hesson's `==` on arrays compares items and is in the prelude
impl<T: PartialEq> PartialEq for Array<T> {
    fn eq(&self, o: &Self) -> bool {
        Rc::ptr_eq(&self.0, &o.0) || *self.0.borrow() == *o.0.borrow()
    }
}
impl<T: Eq> Eq for Array<T> {}
impl<T: std::hash::Hash> std::hash::Hash for Array<T> {
    fn hash<H: std::hash::Hasher>(&self, h: &mut H) {
        self.0.borrow().hash(h)
    }
}

impl<T: Clone> Array<T> {
    pub fn new() -> Self {
        Array::from(vec![])
    }
    #[track_caller]
    pub fn filled(n: i64, v: T) -> Self {
        if n < 0 {
            error("ArgumentError", "negative array size");
        }
        Array::from(vec![v; n as usize])
    }
    pub fn to_vec(&self) -> Vec<T> {
        self.0.borrow().clone()
    }
    pub fn id(&self) -> usize {
        Rc::as_ptr(&self.0) as *const () as usize
    }
    #[inline]
    pub fn size(&self) -> i64 {
        self.0.borrow().len() as i64
    }
    #[inline]
    fn pos(&self, i: i64) -> Option<usize> {
        let n = self.size();
        let i = if i < 0 { i + n } else { i };
        (i >= 0 && i < n).then_some(i as usize)
    }
    #[inline]
    pub fn at(&self, i: i64) -> Option<T> {
        self.pos(i).map(|i| self.0.borrow()[i].clone())
    }
    #[inline]
    #[track_caller]
    pub fn index(&self, i: i64) -> T {
        match self.at(i) {
            Some(v) => v,
            None => self.outside(i),
        }
    }
    #[cold]
    #[track_caller]
    fn outside(&self, i: i64) -> ! {
        error("IndexError", format!("index {i} is outside an array of size {}", self.size()))
    }
    #[inline]
    #[track_caller]
    pub fn set(&self, i: i64, v: T) {
        match self.pos(i) {
            Some(i) => {
                let _old = std::mem::replace(&mut self.0.borrow_mut()[i], v);
            }
            None if i == self.size() => self.push(v),
            None => self.outside(i),
        }
    }
    #[inline]
    pub fn push(&self, v: T) {
        self.0.borrow_mut().push(v);
    }
    pub fn append(&self, v: T) -> Self {
        self.push(v);
        self.clone()
    }
    pub fn pop(&self) -> Option<T> {
        self.0.borrow_mut().pop()
    }
    pub fn shift(&self) -> Option<T> {
        let mut v = self.0.borrow_mut();
        if v.is_empty() { None } else { Some(v.remove(0)) }
    }
    #[track_caller]
    pub fn insert(&self, i: i64, x: T) {
        let n = self.size();
        let j = if i < 0 { i + n + 1 } else { i };
        if j < 0 || j > n {
            self.outside(i);
        }
        self.0.borrow_mut().insert(j as usize, x);
    }
    pub fn remove(&self, i: i64) -> Option<T> {
        self.pos(i).map(|i| self.0.borrow_mut().remove(i))
    }
    pub fn clear(&self) {
        let _old = std::mem::take(&mut *self.0.borrow_mut());
    }
    pub fn replace(&self, o: &Self) {
        let new = o.to_vec();
        let _old = std::mem::replace(&mut *self.0.borrow_mut(), new);
    }
    pub fn plus(&self, o: &Self) -> Self {
        let mut v = self.to_vec();
        v.extend(o.0.borrow().iter().cloned());
        Array::from(v)
    }
    pub fn slice(&self, r: Range) -> Self {
        let (a, b) = r.bounds(self.size());
        self.sub(a, b - a)
    }
    pub fn sub(&self, start: i64, len: i64) -> Self {
        let v = self.0.borrow();
        let n = v.len() as i64;
        let a = if start < 0 { start + n } else { start };
        if a < 0 || a >= n || len <= 0 {
            return Array::from(vec![]);
        }
        Array::from(v[a as usize..a.saturating_add(len).min(n) as usize].to_vec())
    }
    pub fn reverse(&self) -> Self {
        let mut v = self.to_vec();
        v.reverse();
        Array::from(v)
    }
    /// Stable sort. The comparison runs on a copy, so it may touch the array.
    pub fn sort_with(&self, mut f: impl FnMut(T, T) -> i64) -> Self {
        let mut v = self.to_vec();
        v.sort_by(|a, b| f(a.clone(), b.clone()).cmp(&0));
        Array::from(v)
    }
    pub fn shuffle(&self) -> Self {
        let mut v = self.to_vec();
        for i in (1..v.len()).rev() {
            v.swap(i, crate::rand_int(i as i64 + 1) as usize);
        }
        Array::from(v)
    }
    /// Visits items by position, so the array may change while iterating.
    #[inline]
    pub fn iter(&self) -> ArrayIter<T> {
        ArrayIter { a: self.clone(), i: 0 }
    }
}

impl<T: Clone> Default for Array<T> {
    fn default() -> Self {
        Self::new()
    }
}

pub struct ArrayIter<T> {
    a: Array<T>,
    i: usize,
}
impl<T: Clone> Iterator for ArrayIter<T> {
    type Item = T;
    #[inline]
    fn next(&mut self) -> Option<T> {
        let v = self.a.0.borrow().get(self.i).cloned();
        self.i += 1;
        v
    }
}

/// A range of integers.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Range {
    pub lo: i64,
    pub hi: i64,
    pub excl: bool,
}

impl Range {
    pub fn new(lo: i64, hi: i64, excl: bool) -> Self {
        Range { lo, hi, excl }
    }
    pub fn last(self) -> i64 {
        if self.excl { self.hi - 1 } else { self.hi }
    }
    pub fn iter(self) -> impl DoubleEndedIterator<Item = i64> {
        // An empty exclusive range must not underflow
        let hi = if self.excl { self.hi.checked_sub(1) } else { Some(self.hi) };
        hi.map(|hi| self.lo..=hi).into_iter().flatten()
    }
    pub fn size(self) -> i64 {
        (self.last().saturating_sub(self.lo)).saturating_add(1).max(0)
    }
    pub fn has(self, i: i64) -> bool {
        i >= self.lo && if self.excl { i < self.hi } else { i <= self.hi }
    }
    /// Start and end (exclusive) within something of size `n`; negative counts from the end.
    pub fn bounds(self, n: i64) -> (i64, i64) {
        let a = if self.lo < 0 { self.lo + n } else { self.lo };
        let b = if self.hi < 0 { self.hi + n } else { self.hi };
        (a, if self.excl { b } else { b.saturating_add(1) }.min(n))
    }
}
