//! The Postgres store: everything Sync keeps, in one database that only it
//! connects to. The schema is the numbered files of the crate's `migrations`
//! directory, embedded in the binary and applied when the store connects.
//!
//! Every method that changes a project is one transaction that first locks
//! the project's row (see [`ledger`]), decides with the domain's rules, and
//! appends its events before it commits. A read of several statements runs
//! in one read-only, repeatable-read transaction, so it sees one state.
//! Queries are checked at run time, so a build needs no database.

mod decided;
pub mod failure;
mod invitation;
mod ledger;
mod notice;
mod record;
mod roster;
mod store;
mod usage;
mod worker;

pub use store::PostgresStore;

#[cfg(test)]
#[path = "postgres_test.rs"]
mod tests;
