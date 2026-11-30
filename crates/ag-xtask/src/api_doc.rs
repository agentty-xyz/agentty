//! API reference pages: tables between markers in opted-in documentation
//! pages, generated from committed JSON Schemas and from Rust source,
//! numbers bound to Rust constants, and the check that keeps them current.

mod block;
mod constant;
mod module_tree;
mod number;
mod render;
mod rust_text;
mod source;
mod task;

pub(crate) use task::{Options, run};
