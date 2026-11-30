//! API reference pages: tables between markers in opted-in documentation
//! pages, generated from committed JSON Schemas, and the check that keeps
//! them current.

mod block;
mod render;
mod task;

pub(crate) use task::{Options, run};
