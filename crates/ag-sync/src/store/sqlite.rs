//! The `SQLite` store: everything Sync keeps, in one file on one machine.
//!
//! Each operation of the port is one transaction on the file. A write takes
//! the database's write lock before it reads, so writes to a project follow
//! one another, as a database store's row lock makes them. Inside it, the
//! operation reads the rows of the projects and tokens it concerns, runs
//! unchanged on the in-memory store over them, so every rule is the same
//! one, and writes back the rows that changed. A refused operation changes
//! nothing: its transaction is rolled back.
//!
//! The file holds a table per entity, apart from the values the domain
//! defines as structured, which are JSON text. A task's vector is a blob of
//! little-endian `f32` values. `SQLite` has no vector index, so a search
//! reads the vectors of its project's open tasks and compares them to the
//! query's by cosine similarity in Rust, as the in-memory store does; that
//! is exact, and it suits the thousands of tasks one project keeps.
//!
//! A file is created and migrated by [`SqliteStore::open`], and opening an
//! existing one keeps what it holds, except for what a migration deletes. The
//! store reads the whole of a project to change it, which a project of one
//! machine's size can afford.
//!
//! The tables mirror what the in-memory store keeps. A new thing it keeps
//! needs its column or table and a new migration here, because a row the
//! tables lack is dropped when an operation writes back.

mod error;
mod ledger;
mod row;
mod scope;
mod session;
mod store;

pub use error::SqliteError;
pub use store::SqliteStore;

#[cfg(test)]
#[path = "sqlite_decided_test.rs"]
mod decided_tests;
#[cfg(test)]
#[path = "sqlite_dropped_idea_test.rs"]
mod dropped_idea_tests;
#[cfg(all(test, unix))]
#[path = "sqlite_permission_test.rs"]
mod permission_tests;
#[cfg(test)]
#[path = "sqlite_test.rs"]
mod tests;
