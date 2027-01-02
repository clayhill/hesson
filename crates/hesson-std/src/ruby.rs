//! Lets Ruby call a Hesson program that was built as an extension.
//!
//! This uses only functions of Ruby's C API, no macros or struct layouts. Those differ between
//! Ruby versions and the functions do not, so one build works for many of them.
//!
//! There are two locks. Ruby has the GVL, and Hesson the turn (see `thread.rs`). A thread of
//! Ruby takes the turn when it calls a method, and gives it up while it runs a block of Ruby.
//! Nearly every function of Ruby may let another thread have the GVL for a while. So a thread
//! can have the turn and wait for the GVL, and for that reason nobody may do the opposite:
//! [`take_turn`] gives up the GVL if it has to wait.
use crate::error::{attempt, error, resume, Failure, Report};
use crate::stack::Lines;
use crate::thread::{adopt, guest, Moved, Sleeper, World};
use crate::{Array, Hash, Range, Str, Sym};
use std::any::Any;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::{c_char, c_int, c_long, c_void, CString};
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};

/// A reference to a Ruby object. Ruby finds the ones on the stack; others have to be registered.
pub type Value = usize;
type Id = usize;

#[repr(C)]
struct DataType {
    name: *const c_char,
    mark: Option<extern "C" fn(*mut c_void)>,
    free: Option<extern "C" fn(*mut c_void)>,
    size: Option<extern "C" fn(*const c_void) -> usize>,
    compact: Option<extern "C" fn(*mut c_void)>,
    reserved: *const c_void,
    parent: *const DataType,
    data: *const c_void,
    flags: usize,
}
unsafe impl Sync for DataType {}

extern "C" {
    static rb_cObject: Value;
    static rb_cInteger: Value;
    static rb_cFloat: Value;
    static rb_cString: Value;
    static rb_cSymbol: Value;
    static rb_cArray: Value;
    static rb_cHash: Value;
    static rb_cRange: Value;
    static rb_eStandardError: Value;

    fn rb_eval_string(code: *const c_char) -> Value;
    fn rb_define_module_under(outer: Value, name: *const c_char) -> Value;
    fn rb_define_class_under(outer: Value, name: *const c_char, parent: Value) -> Value;
    fn rb_define_alloc_func(class: Value, f: extern "C" fn(Value) -> Value);
    fn rb_undef_alloc_func(class: Value);
    fn rb_define_method(class: Value, name: *const c_char, f: Entry, argc: c_int);
    fn rb_define_singleton_method(of: Value, name: *const c_char, f: Entry, argc: c_int);
    fn rb_include_module(class: Value, module: Value);
    fn rb_const_defined(class: Value, id: Id) -> c_int;
    fn rb_const_get(class: Value, id: Id) -> Value;
    fn rb_gc_register_address(at: *mut Value);
    fn rb_gc_unregister_address(at: *mut Value);
    fn rb_intern2(name: *const c_char, len: c_long) -> Id;
    fn rb_id2sym(id: Id) -> Value;
    fn rb_funcallv(of: Value, name: Id, argc: c_int, args: *const Value) -> Value;
    fn rb_obj_is_kind_of(v: Value, class: Value) -> Value;
    fn rb_obj_classname(v: Value) -> *const c_char;
    fn rb_inspect(v: Value) -> Value;
    fn rb_data_typed_object_wrap(class: Value, p: *mut c_void, t: *const DataType) -> Value;
    fn rb_typeddata_is_kind_of(v: Value, t: *const DataType) -> c_int;
    fn rb_check_typeddata(v: Value, t: *const DataType) -> *mut c_void;

    fn rb_ll2inum(n: i64) -> Value;
    fn rb_integer_pack(v: Value, words: *mut c_void, count: usize, size: usize, nails: usize, flags: c_int) -> c_int;
    fn rb_float_new(f: f64) -> Value;
    fn rb_num2dbl(v: Value) -> f64;
    fn rb_utf8_str_new(p: *const c_char, len: c_long) -> Value;
    fn rb_utf8_encoding() -> *const c_void;
    fn rb_str_export_to_enc(s: Value, encoding: *const c_void) -> Value;
    fn rb_string_value_ptr(s: *mut Value) -> *const c_char;
    fn rb_sym2str(s: Value) -> Value;
    fn rb_ary_new() -> Value;
    fn rb_ary_push(a: Value, v: Value) -> Value;
    fn rb_ary_entry(a: Value, i: c_long) -> Value;
    fn rb_hash_new() -> Value;
    fn rb_hash_aset(h: Value, k: Value, v: Value) -> Value;
    fn rb_hash_foreach(h: Value, f: extern "C" fn(Value, Value, *mut c_void) -> c_int, data: *mut c_void);
    fn rb_range_new(a: Value, b: Value, exclusive: c_int) -> Value;
    fn rb_range_values(r: Value, a: *mut Value, b: *mut Value, exclusive: *mut c_int) -> c_int;

    fn rb_block_given_p() -> c_int;
    fn rb_block_proc() -> Value;
    fn rb_proc_call(p: Value, args: Value) -> Value;
    fn rb_enumeratorize(of: Value, method: Value, argc: c_int, args: *const Value) -> Value;
    fn rb_make_backtrace() -> Value;
    fn rb_protect(f: extern "C" fn(Value) -> Value, data: Value, state: *mut c_int) -> Value;
    fn rb_thread_call_without_gvl(f: extern "C" fn(*mut c_void) -> *mut c_void, data: *mut c_void, stop: Option<extern "C" fn(*mut c_void)>, arg: *mut c_void) -> *mut c_void;
}
// These leave through the frames of the caller, which has nothing left to drop
extern "C-unwind" {
    fn rb_exc_raise(e: Value) -> !;
    fn rb_jump_tag(state: c_int) -> !;
    fn rb_exit(status: c_int) -> !;
}

/// Every method has a function of its own, because Ruby does not tell a shared one who is called.
pub type Entry = extern "C-unwind" fn(c_int, *const Value, Value) -> Value;

#[macro_export]
macro_rules! entry {
    ($n:literal) => {{
        extern "C-unwind" fn entry(argc: std::ffi::c_int, argv: *const usize, me: usize) -> usize {
            $crate::ruby::call($n, argc, argv, me)
        }
        entry as $crate::ruby::Entry
    }};
}

// ---- the two locks ----

struct Nil {
    nil: Value,
    yes: Value,
}
static KNOWN: OnceLock<Nil> = OnceLock::new();
static WORLD: OnceLock<&'static World> = OnceLock::new();

thread_local! {
    /// Does this thread of Ruby have the turn?
    static HOLDS: Cell<bool> = const { Cell::new(false) };
    /// Calls from Ruby that this thread is in
    static CALLS: Cell<u32> = const { Cell::new(0) };
    /// A jump of Ruby that came while this thread waited, for [`check`]
    static PENDING: Cell<c_int> = const { Cell::new(0) };
}

fn nil() -> Value {
    KNOWN.get().map_or(0, |k| k.nil)
}

/// Is this a thread of Ruby, and not one that Hesson made?
fn on_ruby() -> bool {
    CALLS.with(|c| c.get() > 0)
}

/// Something in Ruby ended a call early: an exception, `break` or `throw`. It continues where
/// the method was called, after every `ensure` in between.
pub(crate) struct Jump(c_int);

/// Runs the work of a method with the turn.
fn inside<T>(f: impl FnOnce() -> T) -> T {
    struct Back(&'static World, bool);
    impl Drop for Back {
        fn drop(&mut self) {
            CALLS.with(|c| c.set(c.get() - 1));
            HOLDS.with(|h| h.set(self.1));
            if !self.1 {
                self.0.turn.give(false);
            }
        }
    }
    let w = WORLD.get().expect("started");
    let held = HOLDS.with(|h| h.replace(true));
    CALLS.with(|c| c.set(c.get() + 1));
    if !held {
        adopt(w);
        take_turn(w);
    }
    let _back = Back(w, held);
    check();
    bury();
    f()
}

/// Calls Ruby, which may run any code there is, so others get the turn.
fn outside(f: impl FnOnce() -> Value) -> Value {
    struct Back(&'static World);
    impl Drop for Back {
        fn drop(&mut self) {
            take_turn(self.0);
            HOLDS.with(|h| h.set(true));
        }
    }
    let held = HOLDS.with(|h| h.replace(false));
    let back = held.then(|| {
        let w = WORLD.get().expect("started");
        w.turn.give(false);
        Back(w)
    });
    let v = protect(f);
    drop(back);
    check();
    v
}

/// Ruby leaves a function with `longjmp`, which must not skip any frame of Rust.
fn protect(f: impl FnOnce() -> Value) -> Value {
    let (v, state) = protected(f);
    if state != 0 {
        resume_unwind(Box::new(Jump(state)));
    }
    v
}
fn protected(f: impl FnOnce() -> Value) -> (Value, c_int) {
    extern "C" fn run<F: FnOnce() -> Value>(data: Value) -> Value {
        let (f, _) = unsafe { &mut *(data as *mut (Option<F>, ())) };
        f.take().map_or(0, |f| f())
    }
    fn start<F: FnOnce() -> Value>(f: F, state: &mut c_int) -> Value {
        let mut data = (Some(f), ());
        unsafe { rb_protect(run::<F>, &mut data as *mut _ as Value, state) }
    }
    let mut state = 0;
    let v = start(f, &mut state);
    (v, state)
}

/// Waits for the turn, on any kind of thread.
pub(crate) fn take_turn(w: &'static World) {
    if !w.turn.try_take() {
        unlocked(None, || w.turn.take());
    }
}

/// Continues a jump that came while this thread waited. Only to be called with the turn.
pub(crate) fn check() {
    if !std::thread::panicking() {
        let state = PENDING.with(|p| p.take());
        if state != 0 {
            resume_unwind(Box::new(Jump(state)));
        }
    }
}

/// Runs something that takes a while, without the GVL. Ruby can wake the sleeper, for Ctrl-C.
/// The caller has to call [`check`] when it has the turn again.
pub(crate) fn unlocked<T>(sleeper: Option<&Sleeper>, f: impl FnOnce() -> T) -> T {
    if !on_ruby() {
        return f();
    }
    struct Work<F, T>(Option<F>, Option<std::thread::Result<T>>);
    extern "C" fn run<F: FnOnce() -> T, T>(data: *mut c_void) -> *mut c_void {
        let w = unsafe { &mut *(data as *mut Work<F, T>) };
        if let Some(f) = w.0.take() {
            w.1 = Some(catch_unwind(AssertUnwindSafe(f)));
        }
        std::ptr::null_mut()
    }
    extern "C" fn stop(s: *mut c_void) {
        unsafe { &*(s as *const Sleeper) }.wake();
    }
    fn go<F: FnOnce() -> T, T>(w: &mut Work<F, T>, sleeper: Option<&Sleeper>) {
        let data = w as *mut Work<F, T> as *mut c_void;
        let (wake, arg): (Option<extern "C" fn(*mut c_void)>, _) = match sleeper {
            Some(s) => (Some(stop), s as *const Sleeper as *mut c_void),
            None => (None, std::ptr::null_mut()),
        };
        let (_, state) = protected(|| unsafe { rb_thread_call_without_gvl(run::<F, T>, data, wake, arg) } as Value);
        if state != 0 {
            PENDING.with(|p| p.set(state));
        }
    }
    let mut w = Work(Some(f), None);
    go(&mut w, sleeper);
    match w.1 {
        Some(Ok(v)) => v,
        Some(Err(p)) => resume_unwind(p),
        // It jumps only after the work
        None => unreachable!(),
    }
}

/// Objects that Ruby no longer uses. Its garbage collector may run while another thread has the
/// turn, so they wait here until the next call.
static DEAD: Mutex<Vec<Moved<Box<dyn Any>>>> = Mutex::new(vec![]);
static ANY_DEAD: AtomicBool = AtomicBool::new(false);

fn dies(v: Box<dyn Any>) {
    DEAD.lock().unwrap_or_else(PoisonError::into_inner).push(Moved(v));
    ANY_DEAD.store(true, Ordering::Release);
}
fn bury() {
    if ANY_DEAD.swap(false, Ordering::AcqRel) {
        let dead = std::mem::take(&mut *DEAD.lock().unwrap_or_else(PoisonError::into_inner));
        let _ = attempt(move || drop(dead));
    }
}

/// What the program prints goes to `$stdout`, also when that is a `StringIO`. False if this
/// thread cannot do that.
pub(crate) fn print(text: &[u8]) -> bool {
    if !on_ruby() {
        return false;
    }
    outside(|| unsafe {
        let io = rb_eval_string(c"$stdout".as_ptr());
        let s = rb_utf8_str_new(text.as_ptr().cast(), text.len() as c_long);
        rb_funcallv(io, id("write"), 1, &s)
    });
    true
}

// ---- values ----

fn id(name: &str) -> Id {
    unsafe { rb_intern2(name.as_ptr().cast(), name.len() as c_long) }
}
fn is(v: Value, class: Value) -> bool {
    unsafe { rb_obj_is_kind_of(v, class) != 0 }
}
fn length(v: Value) -> i64 {
    static LENGTH: OnceLock<Id> = OnceLock::new();
    let name = *LENGTH.get_or_init(|| id("length"));
    int(protect(|| unsafe { rb_funcallv(v, name, 0, std::ptr::null()) })).unwrap_or(0)
}

/// None if it does not fit in 64 bits.
fn int(v: Value) -> Option<i64> {
    const TWOS_COMPLEMENT: c_int = 0x80;
    const NATIVE: c_int = 0x40 | 0x01;
    let mut n = 0i64;
    let sign = unsafe { rb_integer_pack(v, &mut n as *mut i64 as *mut c_void, 1, 8, 0, TWOS_COMPLEMENT | NATIVE) };
    match sign {
        0 => Some(0),
        1 if n > 0 => Some(n),
        -1 if n < 0 => Some(n),
        _ => None,
    }
}

fn bytes(v: Value) -> Result<String, std::str::Utf8Error> {
    static SIZE: OnceLock<Id> = OnceLock::new();
    unsafe {
        let mut s = rb_str_export_to_enc(v, rb_utf8_encoding());
        let n = int(rb_funcallv(s, *SIZE.get_or_init(|| id("bytesize")), 0, std::ptr::null())).unwrap_or(0);
        let p = rb_string_value_ptr(&mut s);
        let text = if n == 0 { &[][..] } else { std::slice::from_raw_parts(p.cast::<u8>(), n as usize) };
        let r = std::str::from_utf8(text).map(String::from);
        // Keeps the string alive until here
        std::hint::black_box(&s);
        r
    }
}

/// Which parameter a value is for, to name it in an error.
#[derive(Clone, Copy)]
pub struct Place<'a> {
    name: &'a str,
    /// It is an item of a list or hash
    item: bool,
    /// It comes from a block, where everything but nil and false counts as true
    block: bool,
}

impl<'a> Place<'a> {
    fn item(self) -> Place<'a> {
        Place { item: true, ..self }
    }
    fn wrong(self, want: &str, v: Value) -> ! {
        let mut got = unsafe { std::ffi::CStr::from_ptr(rb_obj_classname(v)) }.to_string_lossy().into_owned();
        if v == nil() {
            got = "nil".into();
        } else if is(v, unsafe { rb_cArray }) {
            got = format!("an Array of {}", length(v));
        } else if [unsafe { rb_cInteger }, unsafe { rb_cFloat }, unsafe { rb_cString }, unsafe { rb_cSymbol }].iter().any(|c| is(v, *c)) {
            let text = bytes(protect(|| unsafe { rb_inspect(v) })).unwrap_or_default();
            if text.chars().count() <= 40 {
                got = format!("{text} ({got})");
            }
        }
        let inside = if self.item { "has to contain" } else { "has to be" };
        error("TypeError", format!("{} {inside} {want}, not {got}", self.name))
    }
}

/// Types that can go from Ruby to Hesson and back.
pub trait Ruby: Sized {
    /// As a Ruby programmer would call it
    fn name() -> String;
    /// `exact`: without turning an integer into a float
    fn fits(v: Value, exact: bool) -> bool;
    /// Only the outside of `v` is known to fit
    fn take(v: Value, at: Place) -> Self;
    fn give(&self) -> Value;
    /// An object, as Ruby holds it
    fn held(&self) -> Option<Box<dyn Any>> {
        None
    }
}

pub type Fits = fn(Value, bool) -> bool;
pub type Take<T> = fn(Value, Place) -> T;

/// For unions: the first type that fits exactly, or else the first that fits.
pub fn pick<T>(v: Value, at: Place, name: &str, options: &[(Fits, Take<T>)]) -> T {
    match [true, false].iter().find_map(|e| options.iter().find(|o| o.0(v, *e))) {
        Some(o) => o.1(v, at),
        None => at.wrong(name, v),
    }
}

impl Ruby for i64 {
    fn name() -> String {
        "an Integer".into()
    }
    fn fits(v: Value, _: bool) -> bool {
        is(v, unsafe { rb_cInteger })
    }
    fn take(v: Value, at: Place) -> i64 {
        if !Self::fits(v, true) {
            at.wrong(&Self::name(), v);
        }
        int(v).unwrap_or_else(|| error("RangeError", format!("{} does not fit in 64 bits", at.name)))
    }
    fn give(&self) -> Value {
        unsafe { rb_ll2inum(*self) }
    }
}
impl Ruby for f64 {
    fn name() -> String {
        "a Float".into()
    }
    fn fits(v: Value, exact: bool) -> bool {
        is(v, unsafe { rb_cFloat }) || !exact && is(v, unsafe { rb_cInteger })
    }
    fn take(v: Value, at: Place) -> f64 {
        if !Self::fits(v, false) {
            at.wrong(&Self::name(), v);
        }
        unsafe { rb_num2dbl(v) }
    }
    fn give(&self) -> Value {
        unsafe { rb_float_new(*self) }
    }
}
impl Ruby for bool {
    fn name() -> String {
        "true or false".into()
    }
    fn fits(v: Value, _: bool) -> bool {
        v == 0 || KNOWN.get().is_some_and(|k| k.yes == v)
    }
    fn take(v: Value, at: Place) -> bool {
        if at.block && !at.item {
            return v != 0 && v != nil();
        }
        if !Self::fits(v, true) {
            at.wrong(&Self::name(), v);
        }
        v != 0
    }
    fn give(&self) -> Value {
        if *self { KNOWN.get().map_or(0, |k| k.yes) } else { 0 }
    }
}
impl Ruby for () {
    fn name() -> String {
        "nil".into()
    }
    fn fits(_: Value, _: bool) -> bool {
        true
    }
    fn take(_: Value, _: Place) {}
    fn give(&self) -> Value {
        nil()
    }
}
impl Ruby for Str {
    fn name() -> String {
        "a String".into()
    }
    fn fits(v: Value, _: bool) -> bool {
        is(v, unsafe { rb_cString })
    }
    fn take(v: Value, at: Place) -> Str {
        if !Self::fits(v, true) {
            at.wrong(&Self::name(), v);
        }
        match bytes(v) {
            Ok(s) => Str::from(s),
            Err(_) => error("ArgumentError", format!("{} is not valid UTF-8", at.name)),
        }
    }
    fn give(&self) -> Value {
        text(self)
    }
}
fn text(s: &str) -> Value {
    unsafe { rb_utf8_str_new(s.as_ptr().cast(), s.len() as c_long) }
}
impl Ruby for Sym {
    fn name() -> String {
        "a Symbol".into()
    }
    fn fits(v: Value, _: bool) -> bool {
        is(v, unsafe { rb_cSymbol })
    }
    fn take(v: Value, at: Place) -> Sym {
        if !Self::fits(v, true) {
            at.wrong(&Self::name(), v);
        }
        Sym::intern(&bytes(unsafe { rb_sym2str(v) }).unwrap_or_default())
    }
    fn give(&self) -> Value {
        unsafe { rb_id2sym(id(self.0)) }
    }
}
impl Ruby for Range {
    fn name() -> String {
        "a Range of integers".into()
    }
    fn fits(v: Value, _: bool) -> bool {
        is(v, unsafe { rb_cRange })
    }
    fn take(v: Value, at: Place) -> Range {
        if !Self::fits(v, true) {
            at.wrong(&Self::name(), v);
        }
        let (mut a, mut b, mut exclusive) = (0, 0, 0);
        unsafe { rb_range_values(v, &mut a, &mut b, &mut exclusive) };
        Range::new(i64::take(a, at.item()), i64::take(b, at.item()), exclusive != 0)
    }
    fn give(&self) -> Value {
        unsafe { rb_range_new(self.lo.give(), self.hi.give(), self.excl as c_int) }
    }
}
impl<T: Ruby> Ruby for Option<T> {
    fn name() -> String {
        format!("{} or nil", T::name())
    }
    fn fits(v: Value, exact: bool) -> bool {
        v == nil() || T::fits(v, exact)
    }
    fn take(v: Value, at: Place) -> Option<T> {
        if v == nil() {
            return None;
        }
        if !T::fits(v, false) {
            at.wrong(&Self::name(), v);
        }
        Some(T::take(v, at))
    }
    fn give(&self) -> Value {
        self.as_ref().map_or_else(nil, T::give)
    }
}
impl<T: Ruby + Clone> Ruby for Array<T> {
    fn name() -> String {
        "an Array".into()
    }
    fn fits(v: Value, exact: bool) -> bool {
        // The first item tells `Array(Int) | Array(String)` apart
        is(v, unsafe { rb_cArray }) && (length(v) == 0 || T::fits(unsafe { rb_ary_entry(v, 0) }, exact))
    }
    fn take(v: Value, at: Place) -> Array<T> {
        if !is(v, unsafe { rb_cArray }) {
            at.wrong(&Self::name(), v);
        }
        let n = length(v);
        let items: Vec<T> = (0..n).map(|i| T::take(unsafe { rb_ary_entry(v, i as c_long) }, at.item())).collect();
        Array::from(items)
    }
    fn give(&self) -> Value {
        let a = unsafe { rb_ary_new() };
        for v in self.iter() {
            unsafe { rb_ary_push(a, v.give()) };
        }
        a
    }
}
impl<K: Ruby + Clone + Eq + std::hash::Hash, V: Ruby + Clone> Ruby for Hash<K, V> {
    fn name() -> String {
        "a Hash".into()
    }
    fn fits(v: Value, exact: bool) -> bool {
        is(v, unsafe { rb_cHash }) && pairs(v).first().is_none_or(|(k, v)| K::fits(*k, exact) && V::fits(*v, exact))
    }
    fn take(v: Value, at: Place) -> Hash<K, V> {
        if !is(v, unsafe { rb_cHash }) {
            at.wrong(&Self::name(), v);
        }
        let h = Hash::new();
        for (k, v) in pairs(v) {
            h.set(K::take(k, at.item()), V::take(v, at.item()));
        }
        h
    }
    fn give(&self) -> Value {
        let h = unsafe { rb_hash_new() };
        for (k, v) in self.iter() {
            let (k, v) = (k.give(), v.give());
            // May call `hash` on a key
            outside(|| unsafe { rb_hash_aset(h, k, v) });
        }
        h
    }
}
/// The hash keeps these alive, so it has to be on the stack of a caller.
fn pairs(h: Value) -> Vec<(Value, Value)> {
    extern "C" fn add(k: Value, v: Value, out: *mut c_void) -> c_int {
        unsafe { &mut *(out as *mut Vec<(Value, Value)>) }.push((k, v));
        0
    }
    let mut out: Vec<(Value, Value)> = vec![];
    unsafe { rb_hash_foreach(h, add, &mut out as *mut _ as *mut c_void) };
    out
}

macro_rules! tuples {
    ($($n:literal: $($t:ident $i:tt),+;)*) => { $(impl<$($t: Ruby),+> Ruby for ($($t,)+) {
        fn name() -> String {
            concat!("an Array of ", $n).into()
        }
        fn fits(v: Value, exact: bool) -> bool {
            is(v, unsafe { rb_cArray }) && length(v) == $n $(&& $t::fits(unsafe { rb_ary_entry(v, $i) }, exact))+
        }
        fn take(v: Value, at: Place) -> Self {
            if !is(v, unsafe { rb_cArray }) || length(v) != $n {
                at.wrong(&Self::name(), v);
            }
            ($($t::take(unsafe { rb_ary_entry(v, $i) }, at.item()),)+)
        }
        fn give(&self) -> Value {
            let a = unsafe { rb_ary_new() };
            $(unsafe { rb_ary_push(a, self.$i.give()) };)+
            a
        }
    })* };
}
tuples! {
    1: A 0;
    2: A 0, B 1;
    3: A 0, B 1, C 2;
    4: A 0, B 1, C 2, D 3;
    5: A 0, B 1, C 2, D 3, E 4;
    6: A 0, B 1, C 2, D 3, E 4, F 5;
    7: A 0, B 1, C 2, D 3, E 4, F 5, G 6;
    8: A 0, B 1, C 2, D 3, E 4, F 5, G 6, H 7;
}

/// What a list has in it, which Rust needs to be told for `*` parameters
pub trait List {
    type Item;
}
impl<T> List for Array<T> {
    type Item = T;
}

// ---- objects ----

/// What a Ruby object of a Hesson class holds. Empty between `allocate` and `initialize`.
struct Holder(RefCell<Option<Box<dyn Any>>>);

extern "C" fn free(p: *mut c_void) {
    let holder = unsafe { Box::from_raw(p as *mut Holder) };
    if let Some(v) = holder.0.into_inner() {
        dies(v);
    }
}
static OBJECT: DataType = DataType {
    name: c"Hesson".as_ptr(),
    mark: None,
    free: Some(free),
    size: None,
    compact: None,
    reserved: std::ptr::null(),
    parent: std::ptr::null(),
    data: std::ptr::null(),
    flags: 0,
};

fn hold(class: Value, v: Option<Box<dyn Any>>) -> Value {
    let p = Box::into_raw(Box::new(Holder(RefCell::new(v))));
    unsafe { rb_data_typed_object_wrap(class, p.cast(), &OBJECT) }
}
extern "C" fn allocate(class: Value) -> Value {
    hold(class, None)
}
fn holder(v: Value) -> Option<&'static Holder> {
    // SAFETY: the callers use it only while `v` is alive, on the stack of Ruby
    unsafe { (rb_typeddata_is_kind_of(v, &OBJECT) != 0).then(|| &*(rb_check_typeddata(v, &OBJECT) as *const Holder)) }
}

/// The Hesson object in a Ruby one, if it is a `T`.
pub fn object<T: Clone + 'static>(v: Value) -> Option<T> {
    holder(v)?.0.borrow().as_ref()?.downcast_ref::<T>().cloned()
}
pub fn expect_object<T: Clone + 'static>(v: Value, at: Place, name: &str) -> T {
    if holder(v).is_some_and(|h| h.0.borrow().is_none()) {
        error("TypeError", format!("{} was never initialized; `initialize` has to call `super`", at.name));
    }
    object(v).unwrap_or_else(|| at.wrong(name, v))
}

/// A Ruby object for a Hesson one. A method that returns `self` gives back the same object.
pub fn wrap<T: Clone + PartialSame + 'static>(class: &str, v: &T) -> Value {
    let me = ME.with(|m| m.get());
    if me != 0 && object::<T>(me).is_some_and(|o| o.same(v)) {
        return me;
    }
    let class = TABLE.with_it(|t| t.classes.get(class).copied());
    hold(class.expect("every class is known to Ruby"), Some(Box::new(v.clone())))
}
/// "a Cat", "an Animal"
pub fn named(class: &str) -> String {
    let n = if class.starts_with(['A', 'E', 'I', 'O']) { "an" } else { "a" };
    format!("{n} {class}")
}

/// For a class without subclasses: objects of Ruby hold this type.
#[macro_export]
macro_rules! ruby_object {
    ($name:ident, $class:literal) => {
        impl $crate::ruby::PartialSame for $name {
            fn same(&self, other: &Self) -> bool {
                std::rc::Rc::ptr_eq(&self.0, &other.0)
            }
        }
        impl $crate::ruby::Ruby for $name {
            fn name() -> String {
                $crate::ruby::named($class)
            }
            fn fits(v: usize, _: bool) -> bool {
                $crate::ruby::object::<Self>(v).is_some()
            }
            fn take(v: usize, at: $crate::ruby::Place) -> Self {
                $crate::ruby::expect_object(v, at, &$crate::ruby::named($class))
            }
            fn give(&self) -> usize {
                $crate::ruby::wrap($class, self)
            }
            fn held(&self) -> Option<Box<dyn std::any::Any>> {
                Some(Box::new(self.clone()))
            }
        }
    };
}
/// For a union, or a class with subclasses.
#[macro_export]
macro_rules! ruby_enum {
    ($name:ident, [$($class:literal)?], $($v:ident($t:ty)),+) => {
        impl $crate::ruby::Ruby for $name {
            fn name() -> String {
                $(return $crate::ruby::named($class);)?
                [$(<$t as $crate::ruby::Ruby>::name()),+].join(" or ")
            }
            fn fits(v: usize, exact: bool) -> bool {
                $(<$t as $crate::ruby::Ruby>::fits(v, exact))||+
            }
            fn take(v: usize, at: $crate::ruby::Place) -> Self {
                $crate::ruby::pick(v, at, &<Self as $crate::ruby::Ruby>::name(), &[$((<$t as $crate::ruby::Ruby>::fits, |v, at| $name::$v(<$t as $crate::ruby::Ruby>::take(v, at)))),+])
            }
            fn give(&self) -> usize {
                match self {
                    $($name::$v(v) => $crate::ruby::Ruby::give(v)),+
                }
            }
            fn held(&self) -> Option<Box<dyn std::any::Any>> {
                match self {
                    $($name::$v(v) => $crate::ruby::Ruby::held(v)),+
                }
            }
        }
    };
}
pub trait PartialSame {
    fn same(&self, other: &Self) -> bool;
}

thread_local!(static ME: Cell<Value> = const { Cell::new(0) });

// ---- methods ----

#[derive(Default)]
struct Table {
    classes: HashMap<String, Value>,
    methods: HashMap<usize, Rc<Method>>,
}
struct Method {
    label: String,
    name: String,
    params: Vec<String>,
    required: usize,
    splat: bool,
    /// 0: takes no block, 1: may have one, 2: needs one
    block: i64,
    creates: bool,
    work: Rc<dyn Fn(Call)>,
}

/// Only changed while the extension is loaded, and read by threads that have the GVL.
struct Shared(OnceLock<Moved<RefCell<Table>>>);
static TABLE: Shared = Shared(OnceLock::new());
impl Shared {
    fn with_it<T>(&self, f: impl FnOnce(&mut Table) -> T) -> T {
        f(&mut self.0.get_or_init(|| Moved(RefCell::default())).peek().borrow_mut())
    }
}

/// The arguments of one call, and its result.
#[derive(Clone)]
pub struct Call(Rc<CallData>);

struct CallData {
    me: Value,
    method: Rc<Method>,
    args: Vec<Option<Value>>,
    rest: Vec<Value>,
    block: Option<Block>,
    result: Cell<Value>,
}
impl PartialEq for Call {
    fn eq(&self, o: &Self) -> bool {
        Rc::ptr_eq(&self.0, &o.0)
    }
}

impl Call {
    /// Ruby passes named arguments as a hash at the end.
    fn new(method: Rc<Method>, me: Value, given: &[Value]) -> Call {
        let n = method.params.len();
        let mut given = given;
        let mut args: Vec<Option<Value>> = vec![];
        if let Some((last, before)) = given.split_last().filter(|(l, b)| is(**l, unsafe { rb_cHash }) && b.len() <= n) {
            let named: Vec<(Option<usize>, Value)> = pairs(*last).into_iter().map(|(k, v)| {
                let name = if Sym::fits(k, true) { bytes(unsafe { rb_sym2str(k) }).ok() } else { None };
                (name.and_then(|k| method.params.iter().skip(before.len()).position(|p| *p == k)), v)
            }).collect();
            if !named.is_empty() && named.iter().all(|n| n.0.is_some()) {
                args = before.iter().map(|v| Some(*v)).collect();
                args.resize(n, None);
                named.iter().for_each(|(i, v)| args[before.len() + i.unwrap()] = Some(*v));
                given = &[];
            }
        }
        let count = args.iter().flatten().count() + given.len();
        if args.is_empty() {
            args = given.iter().take(n).map(|v| Some(*v)).collect();
            args.resize(n, None);
        }
        if given.len() > n && !method.splat || args[..method.required].iter().any(|a| a.is_none()) {
            let want = match (method.splat, method.required == n) {
                (true, _) => format!("{}+", method.required),
                (_, true) => n.to_string(),
                _ => format!("{}..{n}", method.required),
            };
            error("ArgumentError", format!("wrong number of arguments for {} (given {count}, expected {want})", method.label));
        }
        // They are left out from the end
        if let Some(i) = args.iter().position(|a| a.is_none()).filter(|i| args[*i..].iter().any(|a| a.is_some())) {
            error("ArgumentError", format!("{} needs `{}` too, because a later argument is given", method.label, method.params[i]));
        }
        let rest = given.get(n..).unwrap_or_default().to_vec();
        let block = (method.block > 0 && unsafe { rb_block_given_p() } != 0).then(|| Block::new(unsafe { rb_block_proc() }));
        if method.block == 2 && block.is_none() {
            error("LocalJumpError", format!("{} needs a block", method.label));
        }
        Call(Rc::new(CallData { me, args, rest, block, result: Cell::new(nil()), method }))
    }

    pub fn has(&self, i: i64) -> bool {
        self.0.args[i as usize].is_some()
    }
    pub fn take<T: Ruby>(&self, i: i64) -> T {
        let name = format!("`{}` of {}", self.0.method.params[i as usize], self.0.method.label);
        T::take(self.0.args[i as usize].unwrap_or_else(nil), Place { name: &name, item: false, block: false })
    }
    pub fn rest<T: Ruby + Clone>(&self) -> Array<T> {
        let name = format!("every argument of {}", self.0.method.label);
        Array::from(self.0.rest.iter().map(|v| T::take(*v, Place { name: &name, item: false, block: false })).collect::<Vec<T>>())
    }
    pub fn me<T: Ruby>(&self) -> T {
        T::take(self.0.me, Place { name: &format!("the object of {}", self.0.method.label), item: false, block: false })
    }
    pub fn give<T: Ruby>(&self, v: T) {
        self.0.result.set(v.give());
    }
    /// The object that `new` made
    pub fn keep<T: Ruby>(&self, v: T) {
        if let Some(h) = holder(self.0.me) {
            let old = h.0.replace(v.held());
            drop(old);
        }
    }
    pub fn has_block(&self) -> bool {
        self.0.block.is_some()
    }
    pub fn block(&self) -> Block {
        self.0.block.clone().expect("checked before")
    }
}

/// A block of Ruby. Hesson may keep it longer than the call.
#[derive(Clone)]
pub struct Block(Rc<Registered>);
struct Registered(Box<Value>);

impl PartialEq for Block {
    fn eq(&self, o: &Self) -> bool {
        Rc::ptr_eq(&self.0, &o.0)
    }
}
impl Drop for Registered {
    fn drop(&mut self) {
        let mut at = std::mem::take(&mut self.0);
        if on_ruby() {
            unsafe { rb_gc_unregister_address(&mut *at) };
        } else if *at != 0 {
            dies(Box::new(Registered(at)));
        }
    }
}

impl Block {
    fn new(v: Value) -> Block {
        let mut at = Box::new(v);
        unsafe { rb_gc_register_address(&mut *at) };
        Block(Rc::new(Registered(at)))
    }
    /// `spread`: `args` is a tuple with an item for each parameter
    #[track_caller]
    pub fn call<A: Ruby, T: Ruby>(&self, args: A, spread: bool) -> T {
        if !on_ruby() {
            error("ThreadError", "a block of Ruby cannot run in a thread of Hesson");
        }
        let mut list = args.give();
        if !spread {
            let one = list;
            list = unsafe { rb_ary_new() };
            unsafe { rb_ary_push(list, one) };
        }
        let p = *self.0 .0;
        let me = ME.with(|m| m.get());
        let r = attempt(|| outside(|| unsafe { rb_proc_call(p, list) }));
        ME.with(|m| m.set(me));
        T::take(resume(r), Place { name: "the result of the block", item: false, block: true })
    }
}

/// What Ruby has to do after a call. Nothing in it needs dropping.
enum End {
    Value(Value),
    Raise(Value),
    Jump(c_int),
    Exit(c_int),
}

fn end(r: std::thread::Result<Value>, method: Option<&Method>) -> End {
    match r.map_err(|p| match p.downcast::<Jump>() {
        Ok(j) => End::Jump(j.0),
        Err(p) => match crate::error::caught(p).failure() {
            Err(code) => End::Exit(code),
            Ok(f) => {
                // An object of another class is just not equal
                if method.is_some_and(|m| m.name == "==") && f.kind() == "TypeError" {
                    return End::Value(0);
                }
                // Making the exception can fail too, with another one
                match catch_unwind(AssertUnwindSafe(|| exception(&f))) {
                    Ok(e) => End::Raise(e),
                    Err(p) => p.downcast::<Jump>().map_or(End::Jump(6), |j| End::Jump(j.0)),
                }
            }
        },
    }) {
        Ok(v) => End::Value(v),
        Err(e) => e,
    }
}

/// The exception as a Ruby one, with the lines in the Hesson files at the top of its backtrace.
fn exception(f: &Failure) -> Value {
    let (class, message, at) = f.parts();
    let class = TABLE.with_it(|t| t.classes.get(&class).copied()).unwrap_or_else(|| known_error(&class));
    protect(|| unsafe {
        let s = text(&message);
        let e = rb_funcallv(class, id("new"), 1, &s);
        if !at.is_empty() {
            let list = rb_make_backtrace();
            for line in at.iter().rev() {
                let line = text(line);
                rb_funcallv(list, id("unshift"), 1, &line);
            }
            rb_funcallv(e, id("set_backtrace"), 1, &list);
        }
        e
    })
}

/// A class of Ruby with the name of one from Hesson's library.
fn known_error(name: &str) -> Value {
    let name = match name {
        "OverflowError" => "RangeError",
        "NilError" => "TypeError",
        n => n,
    };
    unsafe {
        // `JSON::ParserError` is there if the program uses JSON of Ruby too
        let found = name.split("::").try_fold(rb_cObject, |c, n| {
            let n = id(n);
            (rb_const_defined(c, n) != 0).then(|| rb_const_get(c, n))
        });
        if let Some(c) = found {
            let parent = rb_eval_string(c"Exception".as_ptr());
            if rb_funcallv(c, self::id("<="), 1, &parent) == KNOWN.get().map_or(0, |k| k.yes) {
                return c;
            }
        }
        rb_eStandardError
    }
}

fn finish(e: End) -> Value {
    unsafe {
        match e {
            End::Value(v) => v,
            End::Raise(e) => rb_exc_raise(e),
            End::Jump(state) => rb_jump_tag(state),
            End::Exit(code) => rb_exit(code),
        }
    }
}

/// Every method that Ruby calls comes here.
pub fn call(n: usize, argc: c_int, argv: *const Value, me: Value) -> Value {
    finish(run(n, argc, argv, me))
}

fn run(n: usize, argc: c_int, argv: *const Value, me: Value) -> End {
    let given = if argc == 0 { &[][..] } else { unsafe { std::slice::from_raw_parts(argv, argc as usize) } };
    let method = TABLE.with_it(|t| t.methods[&n].clone());
    // `each` without a block gives an enumerator, as in Ruby
    if method.block == 2 && method.name.starts_with("each") && unsafe { rb_block_given_p() } == 0 {
        let r = catch_unwind(AssertUnwindSafe(|| protect(|| unsafe { rb_enumeratorize(me, rb_id2sym(id(&method.name)), argc, argv) })));
        return end(r, None);
    }
    let old = ME.with(|m| m.replace(if method.creates { 0 } else { me }));
    let r = catch_unwind(AssertUnwindSafe(|| {
        inside(|| {
            let c = Call::new(method.clone(), me, given);
            (method.work)(c.clone());
            let v = c.0.result.get();
            drop(c);
            v
        })
    }));
    // Also what it printed before an exception
    let r = match (r, catch_unwind(flush)) {
        (Ok(_), Err(e)) => Err(e),
        (r, _) => r,
    };
    ME.with(|m| m.set(old));
    let mut e = end(r, Some(&method));
    let state = PENDING.with(|p| p.take());
    if state != 0 {
        e = End::Jump(state);
    }
    drop(method);
    e
}

/// What the method printed
fn flush() {
    if crate::io::has_text() {
        CALLS.with(|c| c.set(c.get() + 1));
        let r = attempt(crate::flush);
        CALLS.with(|c| c.set(c.get() - 1));
        resume(r);
    }
}

// ---- loading ----

/// Where `Init_` begins: runs the code of the file, and then what tells Ruby about its methods.
pub fn start(main: fn(), files: &'static [&'static str], lines: Lines, report: Report) {
    finish(load(main, files, lines, report));
}
fn load(main: fn(), files: &'static [&'static str], lines: Lines, report: Report) -> End {
    crate::error::prepare(files, lines, report);
    crate::io::keep();
    let _ = KNOWN.set(unsafe { Nil { nil: rb_eval_string(c"nil".as_ptr()), yes: rb_eval_string(c"true".as_ptr()) } });
    let w = guest();
    let _ = WORLD.set(w);
    let r = catch_unwind(|| {
        inside(main);
        flush();
        nil()
    });
    end(r, None)
}

fn c(s: &str) -> CString {
    CString::new(s).expect("names have no zero bytes")
}

/// Module that a name is in, and the last part of the name.
fn outer(path: &str) -> (Value, &str) {
    match path.rsplit_once("::") {
        Some((o, n)) => (TABLE.with_it(|t| t.classes[o]), n),
        None => (unsafe { rb_cObject }, path),
    }
}
fn known(path: &str, v: Value) {
    TABLE.with_it(|t| t.classes.insert(path.into(), v));
}

pub fn module(path: &str) {
    let (o, n) = outer(path);
    known(path, protect(|| unsafe { rb_define_module_under(o, c(n).as_ptr()) }));
}

/// `parent`: a class that is known already, one of Ruby, or nothing
pub fn class(path: &str, parent: &str, includes: &str, creates: bool) {
    let (o, n) = outer(path);
    let of = TABLE.with_it(|t| t.classes.get(parent).copied());
    let is_error = of.is_none() && !parent.is_empty();
    let p = of.unwrap_or_else(|| if is_error { known_error(parent) } else { unsafe { rb_cObject } });
    let class = protect(|| unsafe { rb_define_class_under(o, c(n).as_ptr(), p) });
    known(path, class);
    let raises = protect(|| unsafe { rb_funcallv(class, id("<="), 1, &rb_eval_string(c"Exception".as_ptr())) }) == true.give();
    if !raises {
        unsafe { if creates { rb_define_alloc_func(class, allocate) } else { rb_undef_alloc_func(class) } };
    }
    for m in includes.split(' ').filter(|m| !m.is_empty()) {
        protect(|| unsafe {
            rb_include_module(class, rb_const_get(rb_cObject, id(m)));
            0
        });
    }
}

/// `kind`: 0 for a method of the class, 1 for one of its objects, 2 for `initialize`.
#[allow(clippy::too_many_arguments)]
pub fn define(n: i64, entry: Entry, class: &str, name: &str, kind: i64, params: &str, required: i64, splat: bool, block: i64, work: Rc<dyn Fn(Call)>) {
    let label = match kind {
        0 => format!("{class}.{name}"),
        1 => format!("{class}#{name}"),
        _ => format!("{class}.new"),
    };
    let to = TABLE.with_it(|t| {
        let params = params.split(' ').filter(|p| !p.is_empty()).map(String::from).collect();
        t.methods.insert(n as usize, Rc::new(Method { label, name: name.into(), params, required: required as usize, splat, block, creates: kind == 2, work }));
        t.classes[class]
    });
    protect(|| unsafe {
        let name = c(name);
        if kind == 0 { rb_define_singleton_method(to, name.as_ptr(), entry, -1) } else { rb_define_method(to, name.as_ptr(), entry, -1) };
        0
    });
}
