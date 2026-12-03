//! Runtime module router.
//!
//! This parent module intentionally exposes child modules and re-exports
//! runtime entry APIs.

pub mod auth;
mod core;
mod event;
pub mod headless;
mod key_handler;
mod latency;
pub mod mode;
mod presentation;
mod screen_selection;
pub mod self_update;
mod synchronized_writer;
mod terminal;
mod timing;

pub(crate) use core::{EventResult, TuiTerminal, backend_err};
pub use core::{run, run_with_backend};

pub(crate) use presentation::PresentationState;
pub(crate) use timing::FRAME_INTERVAL;
