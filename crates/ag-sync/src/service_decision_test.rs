use ag_sync_types::model::Actor;

use crate::body::SetAgentsDecide;
use crate::domain::refusal::{Refusal, SyncError};
use crate::service::test_support::{Harness, actor};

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
