//! Bindings for Rust crates.
//!
//! `Api` reads what rustdoc knows about a crate, `generate` proposes bindings for it, and
//! the caller lets the Rust compiler reject the ones that do not hold. That way the
//! generator can try several types for a generic parameter without knowing all trait rules,
//! and a mistake here costs one method and never a broken program.
mod api;
mod gen;
mod world;

pub use gen::{generate, Bindings};
pub use world::World;
