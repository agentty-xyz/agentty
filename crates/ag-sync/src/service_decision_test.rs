use ag_sync_types::model::Actor;

use crate::body::{ChangeDecision, FiledFollowUp, SetAgentsDecide};
use crate::domain::refusal::{Refusal, SyncError};
use crate::domain::task::test_support::open_task;
use crate::service::TaskDecisions;
use crate::service::test_support::{Harness, actor, failing_service};
use crate::store::contract::change_decision_test::finish_decided;

#[tokio::test]
async fn the_owner_says_whether_agents_decide_and_reads_the_project_back() -> Result<(), SyncError>
{
    // Arrange
    let harness = Harness::new().await?;
    let asking = |agents_decide: bool, actor: Actor| SetAgentsDecide {
        actor,
        agents_decide,
    };
    let nameless = Actor {
        github_login: String::new(),
        ..actor()
    };

    // Act
    let off = harness
        .service
        .set_agents_decide(&harness.project, &asking(false, actor()))
        .await?;
    let on = harness
        .service
        .set_agents_decide(&harness.project, &asking(true, actor()))
        .await?;
    let refused = harness
        .service
        .set_agents_decide(&harness.project, &asking(false, nameless))
        .await;

    // Assert
    assert!(!off.agents_decide);
    assert!(on.agents_decide);
    assert!(
        matches!(refused, Err(SyncError::Refused(Refusal::Invalid(_)))),
        "{refused:?}"
    );

    Ok(())
}

#[tokio::test]
async fn a_claim_whose_decisions_cannot_be_read_goes_without_them() -> Result<(), SyncError> {
    // Arrange
    let harness = Harness::new().await?;
    let service = failing_service(None);

    // Act
    let decisions = service
        .claimed_decisions(&harness.project, &open_task(1, "Cache results"))
        .await;

    // Assert
    assert_eq!(decisions, TaskDecisions::default());

    Ok(())
}

#[tokio::test]
async fn a_page_changes_what_an_agent_decided_and_reads_the_follow_up() -> Result<(), SyncError> {
    // Arrange: `octocat` held #1, whose question its agent settled, and
    // finished it.
    let harness = Harness::new().await?;
    let decided = finish_decided(&*harness.store).await?;
    let changing = |actor: Actor, text: &str| ChangeDecision {
        actor,
        decision: decided.seq,
        text: text.to_owned(),
    };
    let nameless = Actor {
        github_login: String::new(),
        ..actor()
    };

    // Act
    let refused = harness
        .service
        .change_decision_for(&harness.project, 1, &changing(nameless, "Postgres"))
        .await;
    let changed = harness
        .service
        .change_decision_for(&harness.project, 1, &changing(actor(), "Postgres"))
        .await?;
    let read = harness.service.task(&harness.project, 1).await?.value;

    // Assert
    assert!(
        matches!(refused, Err(SyncError::Refused(Refusal::Invalid(_)))),
        "{refused:?}"
    );
    assert_eq!(changed.answer.choice, "Postgres");
    assert_eq!(changed.answer.session, None, "a page is no session");
    assert_eq!(
        changed.follow_up,
        Some(FiledFollowUp {
            milestone: 1,
            number: 2,
            reopened: true,
        })
    );
    assert_eq!(
        changed
            .task
            .task
            .human_input_recorded
            .map(|recorded| recorded.text),
        Some("Postgres".to_owned())
    );
    assert_eq!(read.decisions.answer, Some(changed.answer.clone()));
    assert_eq!(read.decisions.settling, None);
    assert_eq!(read.decisions.changes.len(), 1);
    assert_eq!(read.decisions.changes[0].answer, changed.answer);
    assert_eq!(read.decisions.changes[0].decided.seq, decided.seq);

    Ok(())
}
