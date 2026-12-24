//! The storage port: everything Sync keeps, behind one interface.
//!
//! Every method names a project by a [`crate::domain::project::ProjectAccess`]:
//! its owner and key with the account that asks. An adapter finds the project
//! only when that account is one of its members, in the same step that reads or
//! locks it, so a project the caller is not a member of does not exist for it
//! and answers `ProjectNotFound`. Every method that changes state is one atomic
//! operation: a database adapter runs it as one transaction that first locks
//! the project's row, and the in-memory adapter as one critical section. Inside
//! it, the adapter decides with the pure rules of [`crate::domain`] (claims,
//! the duplicate guard, staleness, last-use recording), so every adapter gives
//! the same answer, and it appends the change's events in the same step. A
//! change of a task's title, brief, or summary also drops the task's vector
//! in that step.
//! Refusals come back as [`crate::domain::refusal::SyncError::Refused`] and
//! every other failure as [`crate::domain::refusal::SyncError::Internal`],
//! which must never carry task text, tokens, or claim ids, because it is
//! logged.

mod decided;
pub mod memory;
mod port;
pub mod postgres;
pub mod sqlite;

pub use port::{
    Acceptance, Accepted, AnswerRecorded, Changes, Claimed, ClosedTask, Costed, Counts, DoneLife,
    Edited, EmptiedMilestone, Filing, FinishedSpike, Found, Listed, MilestoneEntry,
    MilestoneLimits, MilestoneView, NewMilestone, NewTask, Noted, Overview, PlannedTask, Recovered,
    Releaser, ReviewFound, Searched, Seed, Started, Status, StatusLimits, StatusRead, Store,
    TIMING_EVENT_KINDS, TakenIdea, TaskView,
};

#[cfg(test)]
#[path = "store/contract_test.rs"]
pub(crate) mod contract;

#[cfg(any(test, feature = "test-utils"))]
#[path = "store_test_support_test.rs"]
pub mod test_support;
