//! The embedding boundary: the model that turns a task's text into a vector,
//! chosen by composition, what of a task and of a decision is embedded, and the
//! background worker that fills the vectors. Nothing on a write's path calls a
//! model.

mod cpu;
pub mod engine;
mod memory;
mod port;
pub mod query;
pub mod routed;
pub mod worker;

pub use port::{
    EmbedError, Embedder, FakeEmbedder, Pending, PendingDecision, Position, Source, on_own_thread,
};

#[cfg(test)]
#[path = "embedding_test.rs"]
mod tests;
