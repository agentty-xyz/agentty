//! Tests of how an ended session's task is finished or released when Sync
//! refuses or answers late.

use super::*;
use crate::app::platform_sync::{SettlementKind, TaskSettlement};

/// Returns a platform that answers finishes and releases with `answers`.
fn settling_with(answers: Vec<Result<(), SyncError>>) -> Arc<ScriptedSync> {
    Arc::new(ScriptedSync {
        settle_answers: Mutex::new(answers.into()),
        ..ScriptedSync::with_starts(Vec::new())
    })
}

/// Returns the refusal of a finish whose task still waits for a person.
fn answer_missing(message: Option<&str>) -> SyncError {
    SyncError::HumanInputRequired {
        message: message.map(str::to_string),
        task: Box::new(task()),
    }
}

/// Creates a session that holds task `number`.
async fn holding(app: &mut App, runs: &TestSessionRunFactory, number: u64) -> String {
    let session_id = create_session(app, runs).await;
    record_held(app, &session_id, PLATFORM_URL, number).await;

    session_id
}

/// Returns the claim the session keeps.
async fn claim(app: &App, session_id: &str) -> Option<String> {
    platform_task(app, session_id).await.claim_id
}

/// Forgets the session's notice, as loading its page again does.
fn forget_notice(app: &mut App, session_id: &str) {
    app.sessions
        .state_mut()
        .session_mut_for_id(session_id)
        .expect("session should be loaded")
        .transient_messages
        .retract(TransientMessageSlot::PlatformSync);
}

#[tokio::test]
async fn a_finish_refused_for_a_missing_answer_is_shown_and_keeps_the_claim_until_accepted() {
    // Arrange
    let platform = settling_with(vec![
        Err(answer_missing(Some("Which name should the flag have?"))),
        Ok(()),
    ]);
    let (mut app, _base_dir, runs) = sync_app(Arc::clone(&platform), Some(ORIGIN)).await;
    let session_id = holding(&mut app, &runs, 12).await;

    // Act: the refusal arrives, and the session reloads and reports.
    end_session(&mut app, &session_id, "Done").await;
    drive_until(&mut app, |app| notice(app, &session_id).is_some()).await;
    let shown = notice(&app, &session_id);
    let kept = claim(&app, &session_id).await;
    forget_notice(&mut app, &session_id);
    app.settle_platform_tasks().await;
    let shown_again = notice(&app, &session_id);
    app.settle_platform_tasks().await;
    app.report_platform_task_activity(&session_id).await;
    // The next account answer asks again.
    app.activate_platform().await;
    let calls = drive_until_calls(&mut app, &platform, "", 2).await;
    let shown_while_asked_again = notice(&app, &session_id);
    drive_until(&mut app, |app| {
        app.platform.task_settlement(&session_id).is_none()
    })
    .await;

    // Assert: the acceptance replaces the refusal.
    assert_eq!(
        shown.as_deref(),
        Some(
            "Task #12 could not be finished on the platform's Sync: Which name should the flag \
             have?\nAnswer it on Sync: https://platform.example/sync/projects/agentty/tasks/12\n\
             This session still holds the task. Agentty asks again when it next checks your \
             account, as each launch does. To give the task back instead, delete the session."
        )
    );
    assert_eq!(kept.as_deref(), Some(CLAIM));
    assert_eq!(shown_again, shown);
    assert!(shown_while_asked_again.is_some());
    assert_eq!(
        notice(&app, &session_id).as_deref(),
        Some("Task #12 is now finished on the platform's Sync.")
    );
    assert_eq!(calls, ["finish 12 clm_secret Finished in Agentty. "; 2]);
    assert_eq!(claim(&app, &session_id).await, None);
}

#[tokio::test]
async fn every_other_refusal_is_shown_with_its_reason_and_keeps_the_claim() {
    // Arrange
    let mut without_page = task();
    without_page.url = None;
    let cases = [
        (
            "Done",
            SyncError::Failed(PlatformError::Rejected {
                message: Some("outcome must say what the spike found".to_string()),
                status: 422,
            }),
            "Task #31 could not be finished on the platform's Sync: The platform refused the \
             request (422): outcome must say what the spike found",
        ),
        (
            "Merged",
            SyncError::HumanInputRequired {
                message: None,
                task: Box::new(without_page),
            },
            "Task #31 could not be finished on the platform's Sync: Task #12 requires a person's \
             input first.",
        ),
        (
            "Canceled",
            SyncError::Failed(PlatformError::Unreachable),
            "Task #31 could not be released on the platform's Sync: ",
        ),
        (
            "Done",
            SyncError::SyncDisabled,
            "Task #31 could not be finished on the platform's Sync: The platform does not offer \
             Sync to this account.",
        ),
    ];

    for (status, error, expected) in cases {
        let is_disabled = error == SyncError::SyncDisabled;
        let platform = settling_with(vec![Err(error)]);
        let (mut app, _base_dir, runs) = sync_app(Arc::clone(&platform), Some(ORIGIN)).await;
        let session_id = holding(&mut app, &runs, 31).await;

        // Act
        end_session(&mut app, &session_id, status).await;
        drive_until(&mut app, |app| notice(app, &session_id).is_some()).await;

        // Assert
        let shown = notice(&app, &session_id).unwrap_or_default();
        assert!(shown.starts_with(expected), "{shown}");
        assert_eq!(shown.contains("delete the session"), status != "Canceled");
        assert_eq!(claim(&app, &session_id).await.as_deref(), Some(CLAIM));
        assert_eq!(app.platform.sync_access().is_none(), is_disabled);
    }
}

#[tokio::test]
async fn deleting_a_session_releases_a_refused_task() {
    // Arrange
    let platform = settling_with(vec![Err(answer_missing(None))]);
    let (mut app, _base_dir, runs) = sync_app(Arc::clone(&platform), Some(ORIGIN)).await;
    let session_id = holding(&mut app, &runs, 12).await;
    end_session(&mut app, &session_id, "Done").await;
    drive_until(&mut app, |app| notice(app, &session_id).is_some()).await;

    // Act
    app.release_platform_task_before_delete(&session_id).await;
    let released = drive_until_calls(&mut app, &platform, "release", 1).await;

    // Assert
    assert_eq!(released, ["release 12 clm_secret"]);
    assert_eq!(app.platform.task_settlement(&session_id), None);
}

#[tokio::test]
async fn a_session_deleted_while_its_task_is_settled_gives_it_back_only_when_sync_refuses() {
    let cases = [
        (Err(answer_missing(None)), true, true),
        (Err(SyncError::SyncDisabled), false, false),
        (Err(SyncError::ClaimLost), false, true),
        (Err(SyncError::TaskClosed), false, true),
        (Ok(()), false, true),
    ];

    for (answer, is_released, is_sync_on) in cases {
        // Arrange: Sync has not answered the finish when the session goes.
        let platform = settling_with(vec![answer]);
        let (mut app, _base_dir, runs) = sync_app(Arc::clone(&platform), Some(ORIGIN)).await;
        let session_id = holding(&mut app, &runs, 13).await;
        end_session(&mut app, &session_id, "Done").await;

        // Act
        app.release_platform_task_before_delete(&session_id).await;
        let kept = claim(&app, &session_id).await;
        app.settle_platform_tasks().await;
        drive_until(&mut app, |app| {
            app.platform.task_settlement(&session_id).is_none()
        })
        .await;
        let calls = drive_until_calls(&mut app, &platform, "", 1 + usize::from(is_released)).await;

        // Assert
        let mut expected = vec!["finish 13 clm_secret Finished in Agentty. "];
        if is_released {
            expected.push("release 13 clm_secret");
        }
        assert_eq!(calls, expected);
        assert_eq!(kept, None);
        assert_eq!(notice(&app, &session_id), None);
        assert_eq!(app.platform.sync_access().is_some(), is_sync_on);
    }
}

#[tokio::test]
async fn a_session_deleted_without_a_claim_waits_for_no_answer() {
    // Arrange
    let platform = settling_with(Vec::new());
    let (mut app, _base_dir, runs) = sync_app(Arc::clone(&platform), Some(ORIGIN)).await;
    let session_id = create_session(&mut app, &runs).await;
    app.platform
        .set_task_settlement(&session_id, TaskSettlement::Sent { is_retry: false });

    // Act
    app.release_platform_task_before_delete(&session_id).await;
    let ticket = ticket(&app);
    app.apply_platform_task_update(PlatformTaskUpdate::Settled {
        kind: SettlementKind::Finish,
        number: 13,
        result: Err(answer_missing(None)),
        session_id: session_id.clone(),
        ticket,
    })
    .await;

    // Assert: the late answer changes nothing.
    assert_eq!(app.platform.task_settlement(&session_id), None);
    assert_eq!(notice(&app, &session_id), None);
}

#[tokio::test]
async fn signing_out_forgets_what_was_being_settled_and_the_refusals_shown() {
    // Arrange: one finish was refused, and another has no answer.
    let platform = settling_with(vec![Err(answer_missing(None))]);
    let (mut app, _base_dir, runs) = sync_app(Arc::clone(&platform), Some(ORIGIN)).await;
    let refused = holding(&mut app, &runs, 12).await;
    end_session(&mut app, &refused, "Done").await;
    drive_until(&mut app, |app| notice(app, &refused).is_some()).await;
    let sent = holding(&mut app, &runs, 13).await;
    app.platform
        .set_task_settlement(&sent, TaskSettlement::Sent { is_retry: false });

    // Act
    app.sign_out_platform().await;

    // Assert
    for session_id in [&refused, &sent] {
        assert_eq!(app.platform.task_settlement(session_id), None);
        assert_eq!(claim(&app, session_id).await, None);
        assert_eq!(notice(&app, session_id), None);
    }
}

#[tokio::test]
async fn an_account_answer_does_not_send_a_settlement_again_while_its_answer_is_awaited() {
    // Arrange: the finish was marked sent before the session ended, so its
    // answer never arrives here.
    let platform = settling_with(Vec::new());
    let (mut app, _base_dir, runs) = sync_app(Arc::clone(&platform), Some(ORIGIN)).await;
    let session_id = holding(&mut app, &runs, 12).await;
    let sent = TaskSettlement::Sent { is_retry: false };
    app.platform.set_task_settlement(&session_id, sent.clone());
    end_session(&mut app, &session_id, "Done").await;
    let before = ticket(&app);

    // Act
    app.activate_platform().await;
    drive_until(&mut app, |app| ticket(app) != before).await;

    // Assert
    assert_eq!(app.platform.task_settlement(&session_id), Some(&sent));
    assert_eq!(platform.calls(), Vec::<String>::new());
    assert_eq!(claim(&app, &session_id).await.as_deref(), Some(CLAIM));
}

#[tokio::test]
async fn a_release_of_a_deleted_session_that_finds_sync_off_turns_sync_off_here() {
    // Arrange
    let platform = settling_with(vec![Err(SyncError::SyncDisabled)]);
    let (mut app, _base_dir, runs) = sync_app(Arc::clone(&platform), Some(ORIGIN)).await;
    let session_id = holding(&mut app, &runs, 12).await;

    // Act: the failed release is applied, not only sent.
    app.release_platform_task_before_delete(&session_id).await;
    drive_until(&mut app, |app| app.platform.sync_access().is_none()).await;

    // Assert
    assert_eq!(platform.calls(), ["release 12 clm_secret"]);
    assert_eq!(claim(&app, &session_id).await, None);
}
