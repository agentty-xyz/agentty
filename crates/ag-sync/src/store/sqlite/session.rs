//! One operation's transaction: how it begins, and how a write ends.

use sqlx::{Sqlite, Transaction};

use super::row::Snapshot;
use super::{SqliteError, ledger};
use crate::domain::refusal::SyncError;
use crate::store::memory::{MemoryStore, State};

/// Whether an operation changes what the file holds.
#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum Mode {
    /// It only reads, from one consistent snapshot.
    Read,
    /// It may write, so it takes the write lock first.
    Write,
}

/// One operation's transaction, and the rows it began with.
pub(super) struct Session {
    /// The rows the operation read, which a write compares its result to.
    pub(super) before: Snapshot,
    /// Whether the operation may write.
    pub(super) mode: Mode,
    /// The transaction every read and write of the operation runs in.
    pub(super) transaction: Transaction<'static, Sqlite>,
}

impl Session {
    /// Ends the operation that answered `answer` over `memory`: a write
    /// that succeeded writes back what changed and commits; a refusal, or a
    /// read, ends the transaction as it began, changing nothing.
    pub(super) async fn end<Answer>(
        self,
        memory: MemoryStore,
        answer: Result<Answer, SyncError>,
    ) -> Result<Answer, SyncError> {
        let answer = answer?;
        if self.mode == Mode::Write {
            self.save(&memory.into_state()).await?;
        }

        Ok(answer)
    }

    /// Writes the rows of `state` that differ from the rows the operation
    /// began with, and commits.
    async fn save(self, state: &State) -> Result<(), SqliteError> {
        let mut transaction = self.transaction;
        self.before
            .apply(&snapshot(state)?, &mut transaction)
            .await?;
        transaction.commit().await?;

        Ok(())
    }
}

/// Returns every row of `state`.
pub(super) fn snapshot(state: &State) -> Result<Snapshot, SqliteError> {
    let mut snapshot = Snapshot::default();
    for ledger in state.projects.values() {
        ledger::dump(ledger, &mut snapshot)?;
    }
    for (hash, token) in &state.tokens {
        ledger::dump_token(hash, token, &mut snapshot);
    }
    ledger::dump_roster(&state.roster, state.roster_issued, &mut snapshot);
    ledger::dump_workers(&state.workers, &mut snapshot)?;

    Ok(snapshot)
}
