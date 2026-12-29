//! Whole-program type inference for Hesson.
//!
//! [`check`] takes parsed files and returns a [`hir::Program`]: every reachable
//! method, instantiated for the concrete types it is called with.
mod calls;
pub mod hir;
mod infer;
mod program;
mod unify;

pub use program::{check, Input};
