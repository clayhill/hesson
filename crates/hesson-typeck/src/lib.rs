//! Whole-program type inference for Hesson.
//!
//! [`check`] takes parsed files and returns a [`hir::Program`]: every reachable
//! method, instantiated for the concrete types it is called with.
mod calls;
pub mod cycles;
pub mod hir;
mod infer;
pub mod notes;
mod parallel;
mod program;
mod trace;
mod unify;

pub use program::{check, Failure, Input, Probe, Watch};
