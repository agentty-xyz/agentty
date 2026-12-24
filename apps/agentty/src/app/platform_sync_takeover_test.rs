//! Tests of a takeover that Sync refuses: the session stays unstarted, shows
//! why, and keeps its choices.

use super::*;

/// Sync's reason for refusing another account's stale task.
const UNDECIDED: &str = "takeover names #12, whose stale claim is another account's, and the \
                         project keeps no takeover standing decision";
/// First line of every refused takeover, up to the reason.
const REFUSED: &str =
    "The platform's Sync did not let this session take task #12 over, so it has not started: ";

/// Returns the answer `status` with `message` to a start.
fn rejected(message: Option<&str>, status: u16) -> SyncError {
    SyncError::Failed(PlatformError::Rejected {
        message: message.map(str::to_string),
        status,
    })
}

/// Returns the answer that task 12, in milestone 3, is held.
fn milestone_conflict() -> Result<SyncStart, SyncError> {
    Err(SyncError::TaskInProgress {
        holder: SyncHolder {
            last_activity_at_ms: 0,
            session: Some("laptop 81ac04".to_string()),
        },
        task: Box::new(milestone_task()),
    })
}

/// Applies events until the session offers the choices of a conflict.
async fn wait_for_choices(app: &mut App, session_id: &str) {
    drive_until(app, |app| {
        app.platform.task_choice(session_id) == Some(PlatformTaskChoice::Conflict)
    })
    .await;
}

#[tokio::test]
async fn a_refused_takeover_keeps_the_session_unstarted_and_shows_why() {
    // Arrange: every answer that leaves the task with its holder, then the
    // reason shown.
    let answer_missing = SyncError::HumanInputRequired {
        message: Some("Task #12 needs a person's input: pick the policy.".to_string()),
        task: Box::new(task()),
    };
    let cases = [
        (rejected(Some(UNDECIDED), 422), UNDECIDED),
        (
            rejected(None, 422),
            "The platform refused the request (422)",
        ),
        (
            answer_missing,
            "Task #12 needs a person's input: pick the policy.",
        ),
    ];

    for (refusal, reason) in cases {
        let platform = Arc::new(ScriptedSync::with_starts(vec![
            milestone_conflict(),
            Err(refusal),
        ]));
        let (mut app, _base_dir, runs) = sync_app(Arc::clone(&platform), Some(ORIGIN)).await;
        let session_id = start_first_message(&mut app, &runs).await;
        wait_for_choices(&mut app, &session_id).await;
        let asked = platform_task(&app, &session_id).await;

        // Act
        app.take_over_platform_task(&session_id).await;
        wait_for_choices(&mut app, &session_id).await;

        // Assert
        let shown = notice(&app, &session_id).expect("notice");
        assert!(shown.starts_with(&format!("{REFUSED}{reason}")), "{shown}");
        assert!(
            shown.contains(
                "\nTask #12: Fix the relay reconnect\nMilestone M3: Ship milestones\nLast known \
                 holder: laptop 81ac04"
            ),
            "{shown}"
        );
        assert!(
            shown.contains("Press n to start this as separate work, or t to ask again"),
            "{shown}"
        );
        assert!(!has_started(&app, &session_id));
        assert_eq!(platform_task(&app, &session_id).await, asked);
        assert_eq!(asked.state, PlatformTaskState::Conflict);
        assert!(
            app.platform_task_holds_start(&session_id, &TurnPrompt::from_text(MESSAGE.to_string()))
                .await
        );
        assert_eq!(platform.works()[1].takeover, Some(12));
    }
}

#[tokio::test]
async fn after_a_refused_takeover_the_session_can_start_separate_work() {
    // Arrange
    let platform = Arc::new(ScriptedSync::with_starts(vec![
        conflict(),
        Err(rejected(Some(UNDECIDED), 422)),
        Ok(start(true)),
    ]));
    let (mut app, _base_dir, runs) = sync_app(Arc::clone(&platform), Some(ORIGIN)).await;
    let session_id = start_first_message(&mut app, &runs).await;
    wait_for_choices(&mut app, &session_id).await;
    app.take_over_platform_task(&session_id).await;
    wait_for_choices(&mut app, &session_id).await;

    // Act
    app.start_separate_platform_work(&session_id).await;
    drive_until(&mut app, |app| has_started(app, &session_id)).await;

    // Assert
    let works = platform.works();
    assert_eq!(works[2].takeover, None);
    assert_eq!(works[2].not_duplicates, [12]);
    assert!(notice(&app, &session_id).is_some_and(|text| text.contains("recorded this session's")));
}

#[tokio::test]
async fn sessions_loaded_again_after_a_refused_takeover_show_the_conflict() {
    // Arrange
    let platform = Arc::new(ScriptedSync::with_starts(vec![
        conflict(),
        Err(rejected(Some(UNDECIDED), 422)),
    ]));
    let (mut app, _base_dir, runs) = sync_app(Arc::clone(&platform), Some(ORIGIN)).await;
    let session_id = start_first_message(&mut app, &runs).await;
    wait_for_choices(&mut app, &session_id).await;
    let asked = notice(&app, &session_id);
    app.take_over_platform_task(&session_id).await;
    wait_for_choices(&mut app, &session_id).await;
    let refused = notice(&app, &session_id);

    // Act
    app.show_waiting_platform_tasks(app.active_project_id())
        .await;

    // Assert: the reason is gone, the choices are not.
    assert_ne!(refused, asked);
    assert_eq!(notice(&app, &session_id), asked);
    assert_eq!(
        app.platform.task_choice(&session_id),
        Some(PlatformTaskChoice::Conflict)
    );
    assert!(!has_started(&app, &session_id));
}

#[tokio::test]
async fn a_refused_takeover_can_be_asked_again() {
    // Arrange: another session took the task meanwhile, then Sync allows it.
    let mut taken_meanwhile = conflict();
    if let Err(SyncError::TaskInProgress { holder, .. }) = &mut taken_meanwhile {
        holder.session = Some("studio 5e2f10".to_string());
    }
    let platform = Arc::new(ScriptedSync::with_starts(vec![
        conflict(),
        taken_meanwhile,
        Ok(start(false)),
    ]));
    let (mut app, _base_dir, runs) = sync_app(Arc::clone(&platform), Some(ORIGIN)).await;
    let session_id = start_first_message(&mut app, &runs).await;
    wait_for_choices(&mut app, &session_id).await;
    app.take_over_platform_task(&session_id).await;
    wait_for_choices(&mut app, &session_id).await;
    let refused = notice(&app, &session_id).expect("notice");

    // Act
    app.take_over_platform_task(&session_id).await;
    drive_until(&mut app, |app| has_started(app, &session_id)).await;

    // Assert
    assert!(
        refused.starts_with(&format!("{REFUSED}Another session holds task #12.")),
        "{refused}"
    );
    assert!(
        refused.contains("Last known holder: studio 5e2f10"),
        "{refused}"
    );
    assert_eq!(platform.works()[2].takeover, Some(12));
    assert_eq!(
        platform_task(&app, &session_id).await.claim_id.as_deref(),
        Some(CLAIM)
    );
}

#[tokio::test]
async fn a_takeover_that_fails_otherwise_starts_the_session_without_a_task() {
    // Arrange: no answer, a failure of the platform, a finished task, and a
    // project the account lost, which leave nothing to wait for.
    let failures = [
        SyncError::Failed(PlatformError::Unreachable),
        rejected(None, 503),
        SyncError::TaskClosed,
        SyncError::ProjectUnavailable { message: None },
    ];

    for failure in failures {
        let platform = Arc::new(ScriptedSync::with_starts(vec![conflict(), Err(failure)]));
        let (mut app, _base_dir, runs) = sync_app(Arc::clone(&platform), Some(ORIGIN)).await;
        let session_id = start_first_message(&mut app, &runs).await;
        wait_for_choices(&mut app, &session_id).await;

        // Act
        app.take_over_platform_task(&session_id).await;
        drive_until(&mut app, |app| has_started(app, &session_id)).await;

        // Assert
        assert!(
            notice(&app, &session_id)
                .is_some_and(|text| text.contains("This session started without a task"))
        );
        assert_eq!(app.platform.task_choice(&session_id), None);
    }
}
