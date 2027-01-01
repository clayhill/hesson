use crate::error;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

/// A shared hash that remembers insertion order.
pub struct Hash<K, V>(Rc<Inner<K, V>>);

type Block<K, V> = Rc<dyn Fn(Hash<K, V>, K) -> V>;

/// What a missing key gives
enum Default<K, V> {
    Value(V),
    Block(Block<K, V>),
}
impl<K, V: Clone> Clone for Default<K, V> {
    fn clone(&self) -> Self {
        match self {
            Default::Value(v) => Default::Value(v.clone()),
            Default::Block(b) => Default::Block(b.clone()),
        }
    }
}
impl<K, V: Clone> Default<K, V> {
    #[inline(never)]
    fn give(&self, h: &Hash<K, V>, k: K) -> V {
        match self {
            Default::Value(v) => v.clone(),
            Default::Block(b) => b(h.clone(), k),
        }
    }
}

struct Inner<K, V> {
    data: RefCell<Data<K, V>>,
    default: Option<Default<K, V>>,
}

struct Data<K, V> {
    index: HashMap<K, usize>,
    /// Deleted entries leave a gap so positions stay valid during iteration
    entries: Vec<Option<(K, V)>>,
}

impl<K, V> Clone for Hash<K, V> {
    #[inline]
    fn clone(&self) -> Self {
        Hash(self.0.clone())
    }
}

impl<K: Clone + Eq + std::hash::Hash, V: Clone> Hash<K, V> {
    fn make(default: Option<Default<K, V>>) -> Self {
        Hash(Rc::new(Inner { data: RefCell::new(Data { index: HashMap::new(), entries: vec![] }), default }))
    }
    pub fn new() -> Self {
        Self::make(None)
    }
    pub fn with_default(v: V) -> Self {
        Self::make(Some(Default::Value(v)))
    }
    pub fn with_proc(f: Block<K, V>) -> Self {
        Self::make(Some(Default::Block(f)))
    }
    pub(crate) fn default_value(&self) -> Option<&V> {
        match &self.0.default {
            Some(Default::Value(v)) => Some(v),
            _ => None,
        }
    }
    pub fn of<const N: usize>(items: [(K, V); N]) -> Self {
        let h = Self::new();
        for (k, v) in items {
            h.set(k, v);
        }
        h
    }
    pub fn id(&self) -> usize {
        Rc::as_ptr(&self.0) as *const () as usize
    }
    pub fn at(&self, k: &K) -> Option<V> {
        let d = self.0.data.borrow();
        d.index.get(k).map(|i| d.entries[*i].as_ref().unwrap().1.clone())
    }
    #[track_caller]
    pub fn index(&self, k: K) -> V
    where
        K: 'static,
    {
        if let Some(v) = self.at(&k) {
            return v;
        }
        match &self.0.default {
            Some(d) => d.give(self, k),
            None => {
                // Only simple keys can be shown from here
                let any: &dyn std::any::Any = &k;
                let text = if let Some(s) = any.downcast_ref::<crate::Str>() {
                    format!(": {}", s.inspect())
                } else if let Some(s) = any.downcast_ref::<crate::Sym>() {
                    format!(": :{}", s.0)
                } else if let Some(i) = any.downcast_ref::<i64>() {
                    format!(": {i}")
                } else {
                    String::new()
                };
                error("KeyError", format!("key not found{text}"))
            }
        }
    }
    /// The value or the default; None if there is neither.
    pub fn get(&self, k: K) -> Option<V> {
        self.at(&k).or_else(|| self.0.default.as_ref().map(|d| d.give(self, k)))
    }
    pub fn set(&self, k: K, v: V) {
        let mut d = self.0.data.borrow_mut();
        let _old = match d.index.get(&k).copied() {
            Some(i) => d.entries[i].replace((k, v)),
            None => {
                let i = d.entries.len();
                d.index.insert(k.clone(), i);
                d.entries.push(Some((k, v)));
                None
            }
        };
        drop(d);
    }
    pub fn has(&self, k: &K) -> bool {
        self.0.data.borrow().index.contains_key(k)
    }
    pub fn delete(&self, k: &K) -> Option<V> {
        let mut d = self.0.data.borrow_mut();
        let i = d.index.remove(k)?;
        let old = d.entries[i].take();
        // Trailing gaps can go at once; the rest when most of the list is gaps
        while matches!(d.entries.last(), Some(None)) {
            d.entries.pop();
        }
        if d.entries.len() > 32 && d.index.len() * 4 < d.entries.len() {
            d.entries.retain(|e| e.is_some());
            let Data { index, entries } = &mut *d;
            for (i, e) in entries.iter().enumerate() {
                *index.get_mut(&e.as_ref().unwrap().0).unwrap() = i;
            }
        }
        old.map(|e| e.1)
    }
    pub fn size(&self) -> i64 {
        self.0.data.borrow().index.len() as i64
    }
    pub fn clear(&self) {
        let mut d = self.0.data.borrow_mut();
        let old = std::mem::replace(&mut *d, Data { index: HashMap::new(), entries: vec![] });
        drop(d);
        drop(old);
    }
    /// A copy with the same default.
    pub fn dup(&self) -> Self {
        let d = self.0.data.borrow();
        Hash(Rc::new(Inner {
            data: RefCell::new(Data { index: d.index.clone(), entries: d.entries.clone() }),
            default: self.0.default.clone(),
        }))
    }
    pub fn iter(&self) -> HashIter<K, V> {
        HashIter { h: self.clone(), i: 0 }
    }
}

impl<K: Clone + Eq + std::hash::Hash, V: Clone> std::default::Default for Hash<K, V> {
    fn default() -> Self {
        Self::new()
    }
}
impl<K: Eq + std::hash::Hash, V: PartialEq> PartialEq for Hash<K, V> {
    fn eq(&self, o: &Self) -> bool {
        if Rc::ptr_eq(&self.0, &o.0) {
            return true;
        }
        let (a, b) = (self.0.data.borrow(), o.0.data.borrow());
        a.index.len() == b.index.len()
            && a.entries.iter().flatten().all(|(k, v)| b.index.get(k).is_some_and(|i| b.entries[*i].as_ref().unwrap().1 == *v))
    }
}
impl<K: Eq + std::hash::Hash, V: Eq> Eq for Hash<K, V> {}
impl<K: std::hash::Hash, V> std::hash::Hash for Hash<K, V> {
    fn hash<H: std::hash::Hasher>(&self, h: &mut H) {
        self.0.data.borrow().index.len().hash(h)
    }
}

/// For `heap`: what there is to look at, and weak references
impl<K, V> Hash<K, V> {
    pub(crate) fn address(&self) -> (usize, usize) {
        (Rc::as_ptr(&self.0) as *const () as usize, Rc::strong_count(&self.0))
    }
    /// Every reference in it. False if it is being changed.
    #[allow(clippy::type_complexity)]
    pub(crate) fn look(&self, f: &mut dyn FnMut(Option<&K>, Option<&V>, Option<&Block<K, V>>)) -> bool {
        let Ok(d) = self.0.data.try_borrow() else { return false };
        d.index.keys().for_each(|k| f(Some(k), None, None));
        d.entries.iter().flatten().for_each(|(k, v)| f(Some(k), Some(v), None));
        match &self.0.default {
            Some(Default::Value(v)) => f(None, Some(v), None),
            Some(Default::Block(b)) => f(None, None, Some(b)),
            None => {}
        }
        true
    }
}
pub struct WeakHash<K, V>(std::rc::Weak<Inner<K, V>>);
impl<K, V> Clone for WeakHash<K, V> {
    fn clone(&self) -> Self {
        WeakHash(self.0.clone())
    }
}
impl<K, V> crate::heap::Fade for Hash<K, V> {
    type Weak = WeakHash<K, V>;
    fn fade(&self) -> Self::Weak {
        WeakHash(Rc::downgrade(&self.0))
    }
    fn back(w: &Self::Weak) -> Option<Self> {
        w.0.upgrade().map(Hash)
    }
}

pub struct HashIter<K, V> {
    h: Hash<K, V>,
    i: usize,
}
impl<K: Clone, V: Clone> Iterator for HashIter<K, V> {
    type Item = (K, V);
    fn next(&mut self) -> Option<(K, V)> {
        let d = self.h.0.data.borrow();
        while let Some(e) = d.entries.get(self.i) {
            self.i += 1;
            if let Some((k, v)) = e {
                return Some((k.clone(), v.clone()));
            }
        }
        None
    }
}
