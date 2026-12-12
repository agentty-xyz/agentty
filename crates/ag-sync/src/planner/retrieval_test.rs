//! The tasks nearest an idea: found through the project's search once it has
//! an embedding model, and none without one.

use std::sync::Arc;
use std::time::Duration;

use ag_sync_types::model::TaskKind;

use super::{NEIGHBORS, nearest, rows};
use crate::body::CreateTask;
use crate::domain::refusal::SyncError;
use crate::embedding::FakeEmbedder;
use crate::embedding::engine::Engine;
use crate::embedding::query::Queries;
use crate::embedding::worker::Worker;
use crate::service::test_support::{Harness, actor, octocat};
use crate::store::Store;

fn request(title: &str, brief: &str) -> CreateTask {
    CreateTask {
        human_input: None,
        acceptance_criteria: vec!["It works".to_owned()],
        actor: actor(),
        brief: brief.to_owned(),
        depends_on: Vec::new(),
        follows_up: None,
        found_in: None,
        kind: TaskKind::Task,
        links: Vec::new(),
        milestone: 1,
        repository: None,
        session: None,
        title: title.to_owned(),
    }
}

#[tokio::test]
async fn a_project_without_an_embedding_model_has_no_neighbors() -> Result<(), SyncError> {
    // Arrange
    let harness = Harness::new().await?;
    harness
        .service
        .create_task_as_administrator(
            &harness.project,
            &request("Resume probe readings", "Replay the last reading"),
        )
        .await?;
    let idea = harness
        .service
        .submit_idea(&harness.project, "Resume the probe readings", &octocat())
        .await?;

    // Act
    let found = nearest(&harness.service, &harness.project, &idea).await;

    // Assert
    assert_eq!(found.len(), 0);

    Ok(())
}

#[tokio::test]
async fn the_nearest_tasks_come_first_and_never_more_than_the_limit() -> Result<(), SyncError> {
    // Arrange
    let engine = Arc::new(Engine::new(Arc::new(FakeEmbedder)));
    let queries = Arc::new(Queries::loading(Duration::from_secs(10)));
    queries.ready(Arc::clone(&engine));
    let harness = Harness::embedding(queries).await?;
    harness
        .service
        .create_task_as_administrator(
            &harness.project,
            &request("Resume probe readings", "Replay the last probe reading"),
        )
        .await?;
    for index in 0..=NEIGHBORS {
        harness
            .service
            .create_task_as_administrator(
                &harness.project,
                &request(
                    &format!("Unrelated matter {index}"),
                    "Something else entirely",
                ),
            )
            .await?;
    }
    let store: Arc<dyn Store> = Arc::clone(&harness.store) as Arc<dyn Store>;
    Worker::new(
        store,
        engine,
        Arc::clone(&harness.wake),
        Duration::from_secs(1),
        Duration::from_secs(10),
    )
    .round()
    .await;
    let idea = harness
        .service
        .submit_idea(
            &harness.project,
            "Resume the probe readings after a reconnect",
            &octocat(),
        )
        .await?;

    // Act
    let found = nearest(&harness.service, &harness.project, &idea).await;

    // Assert
    assert_eq!(found.first().map(|task| task.number), Some(1));
    assert_eq!(found.first().map(|task| task.state), Some("unclaimed"));
    assert!(found.len() as u64 <= NEIGHBORS);
    assert!(rows(&found).starts_with("[{"));

    Ok(())
}
