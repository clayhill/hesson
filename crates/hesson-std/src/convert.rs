//! Conversions between Rust and Hesson values for `extern def`.
use crate::{error, Array, Str};

/// Implemented by Rust types that an `extern def` may return as a `T`.
pub trait ToHesson<T> {
    fn to_hesson(self) -> T;
}

macro_rules! ints {
    ($($t:ty)*) => {$(
        impl ToHesson<i64> for $t {
            #[track_caller]
            fn to_hesson(self) -> i64 {
                match i64::try_from(self) {
                    Ok(v) => v,
                    Err(_) => error("OverflowError", format!("{self} does not fit in an Int")),
                }
            }
        }
    )*};
}
ints!(i8 i16 i32 i64 i128 isize u8 u16 u32 u64 u128 usize);

macro_rules! same {
    ($($a:ty => $b:ty),* $(,)?) => {$(
        impl ToHesson<$b> for $a {
            fn to_hesson(self) -> $b {
                self.into()
            }
        }
    )*};
}
same!(f32 => f64, f64 => f64, bool => bool, String => Str, &str => Str, Str => Str, () => (), crate::Sym => crate::Sym, crate::Range => crate::Range);

impl ToHesson<Str> for std::borrow::Cow<'_, str> {
    fn to_hesson(self) -> Str {
        Str::from(&*self)
    }
}
impl ToHesson<Str> for char {
    fn to_hesson(self) -> Str {
        Str::from(self.to_string())
    }
}
impl<A: ToHesson<B>, B> ToHesson<Option<B>> for Option<A> {
    fn to_hesson(self) -> Option<B> {
        self.map(A::to_hesson)
    }
}
impl<A: ToHesson<B>, B> ToHesson<Array<B>> for Vec<A> {
    fn to_hesson(self) -> Array<B> {
        Array::from(self.into_iter().map(A::to_hesson).collect::<Vec<_>>())
    }
}
impl<T> ToHesson<Array<T>> for Array<T> {
    fn to_hesson(self) -> Array<T> {
        self
    }
}
impl<K, V> ToHesson<crate::Hash<K, V>> for crate::Hash<K, V> {
    fn to_hesson(self) -> crate::Hash<K, V> {
        self
    }
}
/// An `Err` raises a RuntimeError.
impl<A: ToHesson<B>, B, E: std::fmt::Display> ToHesson<B> for Result<A, E> {
    #[track_caller]
    fn to_hesson(self) -> B {
        check(self).to_hesson()
    }
}

/// Unwrap a Rust `Result`, raising its error as an exception.
#[track_caller]
pub fn check<T, E: std::fmt::Display>(r: Result<T, E>) -> T {
    match r {
        Ok(v) => v,
        Err(e) => error("RuntimeError", e.to_string()),
    }
}

/// The result of a template whose type `ToHesson` does not know, such as a crate's own
/// struct. `take` unwraps a `Result` and passes anything else through: the inherent
/// method wins where it applies, and the trait method covers the rest.
pub struct Outcome<T>(pub T);

impl<T, E: std::fmt::Display> Outcome<Result<T, E>> {
    #[track_caller]
    pub fn take(self) -> T {
        check(self.0)
    }
}

pub trait Take<T> {
    fn take(self) -> T;
}
impl<T> Take<T> for Outcome<T> {
    fn take(self) -> T {
        self.0
    }
}
