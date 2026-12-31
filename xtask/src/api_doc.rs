//! Numbers in opted-in documentation pages bound to Rust constants, and the
//! check that keeps them current.

mod constant;
mod number;
mod rust_source;
mod task;

pub(crate) use task::{Options, run};
