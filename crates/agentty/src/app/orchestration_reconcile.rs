//! Settlement reconciles in flight per orchestrated session: a wave of
//! settlements is recorded by several reconciles, and the session is
//! reported updated once, when the last reconcile in flight ends after one
//! recorded events or something found the session reconciling. Reconciles
//! that do not overlap each end their own wave, so whatever acts on the
//! report checks for itself that the session is quiet.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use tokio::sync::mpsc;

use crate::app::AppEvent;
use crate::app::service::SessionUpdateVersionMap;
use crate::app::session::SessionTaskService;
use crate::domain::session::SessionId;

/// The settlement reconciles in flight per session, and whether the last
/// to end reports the session updated: one of them recorded events, or
/// something found the session reconciling, since none ran.
#[derive(Clone, Default)]
pub(crate) struct OrchestrationReconciles {
    sessions: Arc<Mutex<HashMap<String, (usize, bool)>>>,
}

impl OrchestrationReconciles {
    /// Counts a reconcile of `session_id` in flight until the returned
    /// guard drops, which reports the session updated through
    /// `event_sender` once the last reconcile in flight ends after one
    /// recorded events or [`Self::is_reconciling`] found it.
    pub(crate) fn begin(
        &self,
        session_id: &SessionId,
        event_sender: mpsc::UnboundedSender<AppEvent>,
        session_update_versions: SessionUpdateVersionMap,
    ) -> ReconcileGuard {
        self.sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(session_id.to_string())
            .or_default()
            .0 += 1;

        ReconcileGuard {
            event_sender,
            reconciles: self.clone(),
            session_id: session_id.clone(),
            session_update_versions,
        }
    }

    /// Whether a reconcile of `session_id` is in flight. When one is, the
    /// last to end reports the session updated even if none recorded
    /// events, so whatever found the session reconciling looks again.
    pub(crate) fn is_reconciling(&self, session_id: &str) -> bool {
        self.sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_mut(session_id)
            .map(|(_, report)| *report = true)
            .is_some()
    }
}

/// One reconcile in flight, counted until it drops, even when its task is
/// aborted.
pub(crate) struct ReconcileGuard {
    event_sender: mpsc::UnboundedSender<AppEvent>,
    reconciles: OrchestrationReconciles,
    session_id: SessionId,
    session_update_versions: SessionUpdateVersionMap,
}

impl ReconcileGuard {
    /// Notes that this reconcile recorded new events.
    pub(crate) fn recorded(&self) {
        // Its own `begin` counted it, so its session has an entry.
        self.reconciles
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(self.session_id.to_string())
            .or_default()
            .1 = true;
    }
}

impl Drop for ReconcileGuard {
    fn drop(&mut self) {
        let mut sessions = self
            .reconciles
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Its own `begin` counted it, so its session has an entry.
        let entry = sessions.entry(self.session_id.to_string()).or_default();
        entry.0 = entry.0.saturating_sub(1);
        if entry.0 > 0 {
            return;
        }
        let recorded = entry.1;
        sessions.remove(self.session_id.as_str());
        drop(sessions);
        if recorded {
            SessionTaskService::emit_session_updated(
                &self.event_sender,
                &self.session_update_versions,
                &self.session_id,
            );
        }
    }
}

#[cfg(test)]
#[path = "orchestration_reconcile_test.rs"]
mod tests;
