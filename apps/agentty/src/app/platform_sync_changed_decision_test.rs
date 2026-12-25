//! Tests of how an ended session finishes its task after a person changed what
//! an agent decided on it: it shows the new answers, and only the user's key
//! sends the confirmation, for the answers shown and no others.

use super::*;
use crate::app::platform_sync::{TaskSettlement, changed_decision_notice};
use crate::infra::platform::ChangedAnswer;

/// A finish without the confirmation, as the scripted platform records it.
const PLAIN: &str = "finish 12 clm_secret Finished in Agentty. ";
/// A finish with the confirmation, as the scripted platform records it.
const CONFIRMED: &str = "finish 12 clm_secret Finished in Agentty.  work_follows_change";

/// Returns the refusal of a finish after a person answered `answers`.
fn changed(answers: &[&str]) -> Result<(), SyncError> {
    Err(SyncError::DecisionChanged {
        answers: answers
            .iter()
            .map(|answer| ChangedAnswer {
                answer: (*answer).to_string(),
                question: "Keep the alias?".to_string(),
            })
            .collect(),
        task: Box::new(task()),
    })
}

/// Returns an app with a done session whose finish of task 12 was refused
/// with the first of `answers`; the platform gives the others afterwards.
async fn refused_session(
    answers: Vec<Result<(), SyncError>>,
) -> (App, tempfile::TempDir, Arc<ScriptedSync>, String) {
    let platform = Arc::new(ScriptedSync {
        settle_answers: Mutex::new(answers.into()),
        ..ScriptedSync::with_starts(Vec::new())
    });
    let (mut app, base_dir, runs) = sync_app(Arc::clone(&platform), Some(ORIGIN)).await;
    let session_id = create_session(&mut app, &runs).await;
    record_held(&app, &session_id, PLATFORM_URL, 12).await;
    end_session(&mut app, &session_id, "Done").await;
    drive_until(&mut app, |app| notice(app, &session_id).is_some()).await;

    (app, base_dir, platform, session_id)
}

/// Applies events until the finish of `session_id` is no longer on its way.
async fn wait_for_answer(app: &mut App, session_id: &str) {
    drive_until(app, |app| {
        !matches!(
            app.platform.task_settlement(session_id),
            Some(TaskSettlement::Sent { .. })
        )
    })
    .await;
}

#[tokio::test]
async fn the_session_shows_the_new_answers_and_finishes_once_the_user_confirms() {
    // Arrange
    let answers = ["Remove it at once.", "Say so in the changelog."];
    let (mut app, _base_dir, platform, session_id) = Box::pin(refused_session(vec![
        changed(&answers),
        changed(&answers),
        Ok(()),
    ]))
    .await;
    let shown = notice(&app, &session_id);
    let choice = app.platform.task_choice(&session_id);

    // Act
    app.confirm_changed_decision(&session_id).await;
    let choice_while_finishing = app.platform.task_choice(&session_id);
    // A second press while the finish runs sends nothing.
    app.confirm_changed_decision(&session_id).await;
    wait_for_answer(&mut app, &session_id).await;

    // Assert
    assert_eq!(
        shown.as_deref(),
        Some(
            "Task #12 is not finished on the platform's Sync yet: a person changed what an agent \
             decided on it.\n- Keep the alias?\n  New answer: Remove it at once.\n- Keep the \
             alias?\n  New answer: Say so in the changelog.\nRead it on Sync: \
             https://platform.example/sync/projects/agentty/tasks/12\nIf this session's work \
             follows every answer, press y to confirm that and finish the task. If it does not, \
             delete the session, which gives the task back."
        )
    );
    assert_eq!(choice, Some(PlatformTaskChoice::ChangedDecision));
    assert_eq!(choice_while_finishing, None);
    assert_eq!(platform.calls(), [PLAIN, PLAIN, CONFIRMED]);
    assert_eq!(
        notice(&app, &session_id).as_deref(),
        Some("Task #12 is now finished on the platform's Sync.")
    );
    assert_eq!(app.platform.task_choice(&session_id), None);
    assert_eq!(platform_task(&app, &session_id).await.claim_id, None);
}

#[tokio::test]
async fn asking_again_by_itself_never_sends_the_confirmation() {
    // Arrange: the confirmed finish fails, so the next account answer asks
    // again.
    let unreachable = Err(SyncError::Failed(PlatformError::Unreachable));
    let (mut app, _base_dir, platform, session_id) = Box::pin(refused_session(vec![
        changed(&["Remove it."]),
        changed(&["Remove it."]),
        unreachable,
        changed(&["Remove it."]),
    ]))
    .await;
    app.confirm_changed_decision(&session_id).await;
    wait_for_answer(&mut app, &session_id).await;
    let choice_after_failure = app.platform.task_choice(&session_id);

    // Act
    app.activate_platform().await;
    drive_until_calls(&mut app, &platform, "", 4).await;
    wait_for_answer(&mut app, &session_id).await;

    // Assert: the user is asked anew.
    assert_eq!(choice_after_failure, None);
    assert_eq!(platform.calls(), [PLAIN, PLAIN, CONFIRMED, PLAIN]);
    assert_eq!(
        app.platform.task_choice(&session_id),
        Some(PlatformTaskChoice::ChangedDecision)
    );
    assert_eq!(
        platform_task(&app, &session_id).await.claim_id.as_deref(),
        Some(CLAIM)
    );
}

#[tokio::test]
async fn an_answer_that_changed_again_waits_for_another_confirmation() {
    // Arrange
    let (mut app, _base_dir, platform, session_id) = Box::pin(refused_session(vec![
        changed(&["Remove it."]),
        changed(&["Keep it."]),
    ]))
    .await;

    // Act
    app.confirm_changed_decision(&session_id).await;
    wait_for_answer(&mut app, &session_id).await;

    // Assert
    assert_eq!(platform.calls(), [PLAIN, PLAIN]);
    let shown = notice(&app, &session_id).unwrap_or_default();
    assert!(shown.contains("New answer: Keep it."), "{shown}");
    assert!(!shown.contains("Remove it."), "{shown}");
    assert_eq!(
        app.platform.task_choice(&session_id),
        Some(PlatformTaskChoice::ChangedDecision)
    );
}

#[tokio::test]
async fn a_confirmation_sends_nothing_without_a_changed_decision_or_a_claim() {
    // Arrange: a refusal for another reason, and a claim that is gone.
    let other_reason = Err(SyncError::HumanInputRequired {
        message: None,
        task: Box::new(task()),
    });

    for (refusal, is_claim_gone) in [(other_reason, false), (changed(&["Remove it."]), true)] {
        let (mut app, _base_dir, platform, session_id) =
            Box::pin(refused_session(vec![refusal])).await;
        if is_claim_gone {
            app.services
                .db()
                .platform_tasks()
                .take_platform_task_claim(&session_id, PLATFORM_URL)
                .await
                .expect("claim should be taken");
        }
        let shown = notice(&app, &session_id);

        // Act
        app.confirm_changed_decision(&session_id).await;

        // Assert
        assert_eq!(platform.calls(), [PLAIN]);
        assert_eq!(notice(&app, &session_id), shown);
    }
}

#[tokio::test]
async fn a_confirmation_while_sync_is_off_says_that_it_was_not_sent() {
    // Arrange
    let (mut app, _base_dir, platform, session_id) =
        Box::pin(refused_session(vec![changed(&["Remove it."])])).await;
    let ticket = ticket(&app);
    app.platform.disable_sync(ticket);
    let refusal = notice(&app, &session_id).expect("refusal should show");

    // Act: a second press says the same once.
    app.confirm_changed_decision(&session_id).await;
    app.confirm_changed_decision(&session_id).await;

    // Assert
    assert_eq!(platform.calls(), [PLAIN]);
    assert_eq!(
        notice(&app, &session_id),
        Some(format!(
            "{refusal}\nThe platform's Sync is off for this account now, so your confirmation was \
             not sent. Agentty asks again the next time it checks the account."
        ))
    );
    assert_eq!(
        app.platform.task_choice(&session_id),
        Some(PlatformTaskChoice::ChangedDecision)
    );
}

#[test]
fn a_changed_decision_of_a_task_without_a_page_names_no_page() {
    // Arrange
    let answers = [ChangedAnswer {
        answer: "Remove it.".to_string(),
        question: "Keep the alias?".to_string(),
    }];

    // Act
    let notice = changed_decision_notice(12, &answers, None);

    // Assert
    assert!(
        notice.contains("New answer: Remove it.\nIf this session's work"),
        "{notice}"
    );
}
