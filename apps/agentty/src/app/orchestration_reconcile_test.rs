//! Settlement reconciles in flight: the session is reported updated once,
//! when the last reconcile of a wave ends after one recorded events.

use tokio::sync::mpsc;

use super::OrchestrationReconciles;
use crate::app::AppEvent;
use crate::app::service::SessionUpdateVersionMap;
use crate::domain::session::SessionId;

#[test]
fn reconciles_report_the_session_updated_once_the_last_of_a_wave_ends_after_one_recorded() {
    // Arrange
    let reconciles = OrchestrationReconciles::default();
    let (sender, mut events) = mpsc::unbounded_channel();
    let session = SessionId::from("sess");
    let versions = SessionUpdateVersionMap::default();

    // Act
    let quiet = reconciles.begin(&session, sender.clone(), versions.clone());
    drop(quiet);
    let silent = events.try_recv().is_err();
    let first = reconciles.begin(&session, sender.clone(), versions.clone());
    let second = reconciles.begin(&session, sender, versions);
    first.recorded();
    let during = reconciles.is_reconciling("sess");
    drop(first);
    let after_first = events.try_recv().is_err();
    drop(second);
    let after_last = events.try_recv();
    let after_all = events.try_recv().is_err();

    // Assert
    assert!(silent);
    assert!(during);
    assert!(after_first);
    assert!(matches!(
        after_last,
        Ok(AppEvent::SessionUpdated { session_id, .. }) if session_id == session
    ));
    assert!(after_all);
    assert!(!reconciles.is_reconciling("sess"));
}

#[test]
fn a_reconcile_that_records_nothing_reports_the_session_to_what_found_it_reconciling() {
    // Arrange
    let reconciles = OrchestrationReconciles::default();
    let (sender, mut events) = mpsc::unbounded_channel();
    let session = SessionId::from("sess");
    let reconcile = reconciles.begin(&session, sender, SessionUpdateVersionMap::default());

    // Act: something finds the session reconciling, and the reconcile
    // ends without recording anything.
    let found = reconciles.is_reconciling("sess");
    drop(reconcile);
    let reported = events.try_recv();

    // Assert
    assert!(found);
    assert!(matches!(
        reported,
        Ok(AppEvent::SessionUpdated { session_id, .. }) if session_id == session
    ));
    assert!(events.try_recv().is_err());
    assert!(!reconciles.is_reconciling("sess"));
}
