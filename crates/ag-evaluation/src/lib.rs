//! Records, fingerprints, claim-aware phrase grading, and baseline
//! comparison for live prompt evaluations.
//!
//! A program that runs model cases, such as Agentty's own prompt evaluation
//! or one that embeds `ag-harness` to evaluate its prompts, grades each
//! answer with [`phrase`], stores one [`Record`] per repetition tagged with
//! the [`fingerprint`] of the text the case covers, and prints a
//! [`Comparison`] against the records of an earlier run. The [`inventory`]
//! lists the instructions the cases cover, and [`inventory::check`] reports
//! each one that is missing or changed.

mod comparison;
mod error;
mod fingerprint;
pub mod inventory;
pub mod phrase;
mod record;

pub use comparison::{Comparison, compare};
pub use error::EvaluationError;
pub use fingerprint::fingerprint;
pub use record::{Record, TELEMETRY_NOTE, read_records, write_records};
