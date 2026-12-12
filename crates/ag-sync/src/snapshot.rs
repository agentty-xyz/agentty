//! The repository boundary: the port that gives a read-only snapshot of one
//! repository a project lists, the tools that read a snapshot, and the
//! adapters a program composes. The port knows no forge, host, or visibility
//! rule: an adapter decides which repositories it serves and where their
//! files come from.

mod fake;
mod local;
mod path;
mod port;
pub mod tool;

pub use fake::FakeSnapshots;
pub use local::{LocalCheckouts, UNKNOWN_COMMIT};
pub use port::{RepositorySnapshots, Snapshot, Unavailable};

#[cfg(test)]
#[path = "snapshot_test_support_test.rs"]
pub(crate) mod test_support;
