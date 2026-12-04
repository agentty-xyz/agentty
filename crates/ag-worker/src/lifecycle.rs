//! Operation lifecycle tracking: execution with heartbeats, terminal state,
//! and recovery.

use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;

use crate::{OperationRepository, SessionOperationRow};

tokio::task_local! {
    /// Operation [`execute`] is running on this task.
    static OPERATION_TURNS: OperationTurns;
}

/// Counts the session turns submitted while one operation executes.
struct OperationTurns {
    operation_id: String,
    submitted: AtomicU64,
}

/// Returns the host request ID of the session turn about to be submitted on
/// this task: the ID of the operation [`execute`] is running here and the
/// turn's position among the turns that execution submitted. Returns `None`
/// outside an operation, and on a task the operation spawned.
///
/// One execution never repeats an ID, so each of its turns runs. An
/// operation executed again, as when a failed or canceled one is claimed
/// anew, submits its turns under the IDs of the earlier execution.
pub(crate) fn next_turn_request_id() -> Option<String> {
    OPERATION_TURNS
        .try_with(|turns| {
            let position = turns.submitted.fetch_add(1, Ordering::Relaxed);

            format!("{}:{position}", turns.operation_id)
        })
        .ok()
}

/// How often [`execute`] reports that a running operation is alive, on
/// [`HeartbeatClock`]. An operation awaiting a model response or a long
/// command keeps reporting. The timer shares the operation's task, so it
/// pauses while the operation blocks that task without yielding, and a
/// report that cannot be stored is only passed to `on_store_error`.
pub const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(30);

/// How long a running operation may go without a heartbeat before it counts
/// as stalled: ten missed reports. It bounds silence, never how long the
/// operation runs. A missing heartbeat alone does not prove the operation
/// died; hosts confirm it against other signs of work before giving up.
pub const HEARTBEAT_STALL_WINDOW: Duration = HEARTBEAT_INTERVAL.saturating_mul(10);

/// Injected monotonic wait boundary for run heartbeats.
#[async_trait]
pub trait Clock: Send + Sync {
    /// Waits until the next heartbeat is due.
    async fn wait(&self);
}

/// Production heartbeat clock, driven by the host Tokio runtime.
pub struct HeartbeatClock;

#[async_trait]
impl Clock for HeartbeatClock {
    async fn wait(&self) {
        tokio::time::sleep(HEARTBEAT_INTERVAL).await;
    }
}

/// Executes an already-started operation and records its terminal state.
///
/// Tracking is best effort: storage failures are reported to `on_store_error`
/// without dropping in-flight work. A heartbeat cannot resurrect terminal rows.
/// The operation includes host post-processing, so its result is distinct from
/// the runtime's model-turn completion event.
/// `is_canceled` identifies host cancellation errors so they are persisted as
/// canceled rather than failed, while preserving the original result.
/// Repository terminal updates also honor persisted cancellation requests,
/// including operations that return success or an ordinary error after a stop.
///
/// Each session turn the operation submits through
/// [`crate::SessionRunClient::submit`] on this task carries a host request
/// ID made of `operation_id` and the turn's position among them, so an agent
/// that records its turns can tell a turn sent again from a new one.
///
/// # Errors
/// Returns the operation's own failure, preserving its original error type.
pub async fn execute<E, F>(
    store: &dyn OperationRepository<E>,
    clock: &dyn Clock,
    operation_id: &str,
    operation: impl Future<Output = Result<(), F>>,
    is_canceled: impl Fn(&F) -> bool,
    on_store_error: impl Fn(E),
) -> Result<(), F>
where
    E: Send + Sync + 'static,
    F: std::fmt::Display,
{
    let operation = OPERATION_TURNS.scope(
        OperationTurns {
            operation_id: operation_id.to_string(),
            submitted: AtomicU64::new(0),
        },
        operation,
    );
    tokio::pin!(operation);
    let result = loop {
        tokio::select! {
            result = &mut operation => break result,
            () = clock.wait() => {
                tokio::select! {
                    result = &mut operation => break result,
                    heartbeat = store.heartbeat(operation_id) => {
                        if let Err(error) = heartbeat { on_store_error(error); }
                    }
                }
            }
        }
    };
    let recorded = match &result {
        Ok(()) => store.mark_session_operation_done(operation_id).await,
        Err(error) if is_canceled(error) => {
            store
                .mark_session_operation_canceled(operation_id, &error.to_string())
                .await
        }
        Err(error) => {
            store
                .mark_session_operation_failed(operation_id, &error.to_string())
                .await
        }
    };
    if let Err(error) = recorded {
        on_store_error(error);
    }
    result
}

/// Reconciles host state before marking abandoned operations failed.
///
/// # Errors
/// Leaves operations recoverable if loading or host reconciliation fails.
/// Hosts must ensure the previous worker process has stopped before calling.
pub async fn recover<E, F, R, Fut>(
    store: &dyn OperationRepository<E>,
    reason: &str,
    reconcile: R,
) -> Result<(), F>
where
    E: Send + Sync + 'static,
    F: From<E>,
    R: FnOnce(Vec<SessionOperationRow>) -> Fut,
    Fut: Future<Output = Result<(), F>>,
{
    let unfinished = store.load_unfinished_session_operations().await?;
    reconcile(unfinished).await?;
    store.fail_unfinished_session_operations(reason).await?;
    Ok(())
}

#[cfg(test)]
#[path = "lifecycle_test.rs"]
mod tests;
