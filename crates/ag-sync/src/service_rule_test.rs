//! The use cases of the owner's rules, which a page or an operator's command
//! calls and no tool does.

use ag_sync_types::decision_record::{AgentDecision, DecisionBasis, DecisionSubject};
use ag_sync_types::human_input::Topic;
use ag_sync_types::model::Actor;
use serde_json::json;

use crate::body::{SetRule, TaskAction};
use crate::domain::project::ProjectAccess;
use crate::domain::refusal::{Refusal, SyncError};
use crate::service::RECORDED_DECISIONS;
use crate::service::test_support::{Harness, STRANGER, actor, octocat};

/// Returns the request for a rule on which store to use, with the text `text`.
fn rule(text: &str) -> SetRule {
    SetRule {
        actor: actor(),
        question: "Which store?".to_owned(),
        replaces: None,
        source: None,
        text: text.to_owned(),
    }
}

/// Files #1, takes it, and records a decision on it about each of `topics`.
/// Returns the `seq` of the last.
async fn decided(harness: &Harness, topics: &[Option<Topic>]) -> Result<u64, SyncError> {
    let filed = serde_json::from_value(json!({
        "actor": actor(), "brief": "Goal", "milestone": 1, "title": "Pick a store",
    }))
    .map_err(|error| SyncError::Internal(error.into()))?;
    harness
        .service
        .create_task_as_administrator(&harness.project, &filed)
        .await?;
    let claim = harness
        .service
        .claim_task(&harness.project, &octocat(), 1, None, false, None)
        .await?;
    let mut last = 0;
    for topic in topics {
        let decision = AgentDecision {
            choice: "SQLite".to_owned(),
            options: vec!["SQLite".to_owned(), "Postgres".to_owned()],
            reason: "One machine".to_owned(),
            subject: DecisionSubject::Question {
                question: "Which store?".to_owned(),
                topic: *topic,
            },
            undo: "Change the flag".to_owned(),
        };
        let recorded = harness
            .service
            .record_decision(
                &harness.project,
                &octocat(),
                1,
                &claim.claim_id,
                (decision, None),
            )
            .await?;
        last = recorded.decision.seq;
    }

    Ok(last)
}

#[tokio::test]
async fn the_owner_approves_edits_and_revokes_a_rule_and_the_rest_is_history()
-> Result<(), SyncError> {
    // Arrange
    let harness = Harness::new().await?;
    let source = decided(&harness, &[None]).await?;
    harness.wake.notified().await;

    // Act
    let first = harness
        .service
        .set_rule(
            &harness.project,
            &SetRule {
                source: Some(source),
                ..rule("SQLite, unless two machines write")
            },
        )
        .await?;
    harness.wake.notified().await;
    let second = harness
        .service
        .set_rule(
            &harness.project,
            &SetRule {
                replaces: Some(first.rule.seq),
                ..rule("Postgres")
            },
        )
        .await?
        .rule;
    let kept = harness.service.rules(&harness.project).await?.rules;
    let revoked = harness
        .service
        .revoke_rule(&harness.project, second.seq, &TaskAction { actor: actor() })
        .await?;
    let none = harness.service.rules(&harness.project).await?.rules;
    let decisions = harness
        .service
        .recorded_decisions(&harness.project)
        .await?
        .decisions;

    // Assert
    assert_eq!(first.standing_topic, None);
    assert_eq!(first.rule.choice, "SQLite, unless two machines write");
    assert_eq!(first.rule.source_seq, Some(source));
    assert_eq!(first.rule.by_login, "admin");
    assert_eq!(kept, [second]);
    assert!(revoked.ended_seq.is_some());
    assert_eq!(none, []);
    let sources: Vec<_> = decisions
        .iter()
        .map(|kept| (kept.seq, kept.basis))
        .collect();
    assert_eq!(sources, [(source, DecisionBasis::Agent)]);

    Ok(())
}

#[tokio::test]
async fn an_approval_names_the_topic_that_a_standing_decision_can_answer() -> Result<(), SyncError>
{
    // Arrange
    let harness = Harness::new().await?;
    let source = decided(&harness, &[Some(Topic::Merge)]).await?;

    // Act
    let approved = harness
        .service
        .set_rule(
            &harness.project,
            &SetRule {
                source: Some(source),
                ..rule("Land what is green")
            },
        )
        .await?;

    // Assert
    assert_eq!(approved.standing_topic, Some(Topic::Merge));

    Ok(())
}

#[tokio::test]
async fn the_recorded_decisions_are_the_latest_and_no_rule() -> Result<(), SyncError> {
    // Arrange
    let harness = Harness::new().await?;
    let last = decided(&harness, &[None; RECORDED_DECISIONS + 1]).await?;
    harness
        .service
        .set_rule(&harness.project, &rule("SQLite"))
        .await?;

    // Act
    let decisions = harness
        .service
        .recorded_decisions(&harness.project)
        .await?
        .decisions;

    // Assert
    assert_eq!(decisions.len(), RECORDED_DECISIONS);
    assert_eq!(decisions[0].seq, last);

    Ok(())
}

#[tokio::test]
async fn an_account_that_does_not_own_the_project_changes_no_rule() -> Result<(), SyncError> {
    // Arrange
    let harness = Harness::new().await?;
    let kept = harness
        .service
        .set_rule(&harness.project, &rule("SQLite"))
        .await?
        .rule;
    let stranger = ProjectAccess {
        member: STRANGER,
        ..harness.project.clone()
    };
    let nameless = SetRule {
        actor: Actor {
            github_login: String::new(),
            ..actor()
        },
        ..rule("Files")
    };

    // Act
    let by_a_stranger = harness.service.set_rule(&stranger, &rule("Files")).await;
    let revoked = harness
        .service
        .revoke_rule(&stranger, kept.seq, &TaskAction { actor: actor() })
        .await;
    let by_nobody = harness.service.set_rule(&harness.project, &nameless).await;
    let unrevoked = harness
        .service
        .revoke_rule(
            &harness.project,
            kept.seq,
            &TaskAction {
                actor: nameless.actor,
            },
        )
        .await;
    let read = harness.service.rules(&stranger).await;
    let still = harness.service.rules(&harness.project).await?.rules;

    // Assert
    assert!(
        matches!(
            by_a_stranger,
            Err(SyncError::Refused(Refusal::ProjectNotFound))
        ),
        "{by_a_stranger:?}"
    );
    assert!(
        matches!(revoked, Err(SyncError::Refused(Refusal::ProjectNotFound))),
        "{revoked:?}"
    );
    assert!(
        matches!(by_nobody, Err(SyncError::Refused(Refusal::Invalid(_)))),
        "{by_nobody:?}"
    );
    assert!(
        matches!(unrevoked, Err(SyncError::Refused(Refusal::Invalid(_)))),
        "{unrevoked:?}"
    );
    assert!(
        matches!(read, Err(SyncError::Refused(Refusal::ProjectNotFound))),
        "{read:?}"
    );
    assert_eq!(still, [kept]);

    Ok(())
}
