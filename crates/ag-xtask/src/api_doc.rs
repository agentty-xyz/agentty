//! API reference pages: tables between markers in opted-in documentation
//! pages, generated from committed JSON Schemas and from Rust source, and
//! the check that keeps them current.

mod block;
mod module_tree;
mod render;
mod rust_text;
mod source;
mod task;

pub(crate) use task::{Options, run};
