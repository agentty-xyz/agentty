use std::sync::Arc;
use std::time::Duration;

use ag_sync_types::decision_record::{AgentDecision, DecisionSubject, RuleDraft};
use ag_sync_types::human_input::{Forecast, Kind, Level, When};
use ag_sync_types::model::TaskKind;
use async_trait::async_trait;

use crate::body::CreateTask;
use crate::domain::project::ProjectAccess;
use crate::domain::refusal::SyncError;
use crate::embedding::engine::Engine;
use crate::embedding::query::Queries;
use crate::embedding::worker::Worker;
use crate::embedding::{EmbedError, Embedder, FakeEmbedder};
use crate::entropy::test_support::CountingEntropy;
use crate::logging::{capture_logs, logged};
use crate::service::test_support::{Harness, STALE_AFTER_MS, actor, failing_service, octocat};
use crate::service::{GrantedClaim, RecordedDecision, SyncService};
use crate::store::Store;
use crate::store::test_support::FailingStore;

/// The question every rule of the suite answers.
const RULE_QUESTION: &str = "Which cache eviction policy?";

/// A model with the fake's identifier that fails on every text.
struct FailingModel;

#[async_trait]
impl Embedder for FailingModel {
    fn model(&self) -> &'static str {
        FakeEmbedder::MODEL
    }

    async fn embed(&self, _text: &str) -> Result<Vec<f32>, EmbedError> {
        Err(EmbedError)
    }
}

/// Returns a harness whose questions `embedder` embeds, with one rule on
/// [`RULE_QUESTION`] that has its vector.
async fn with_a_rule(embedder: Arc<dyn Embedder>) -> Result<Harness, SyncError> {
    let queries = Arc::new(Queries::loading(Duration::from_secs(10)));
    queries.ready(Arc::new(Engine::new(embedder)));
    let harness = Harness::embedding(queries).await?;
    let draft = RuleDraft {
        question: RULE_QUESTION.to_owned(),
        replaces: None,
        source: None,
        text: "LRU".to_owned(),
    };
    harness
        .store
        .set_rule(&harness.project, draft, &octocat(), 1)
        .await?;
    Worker::new(
        Arc::clone(&harness.store) as Arc<dyn Store>,
        Arc::new(Engine::new(Arc::new(FakeEmbedder))),
        Arc::clone(&harness.wake),
        Duration::from_secs(3_600),
        Duration::from_secs(3_600),
    )
    .round()
    .await;

    Ok(harness)
}

/// Files #1, whose forecast asks [`RULE_QUESTION`] and leaves the agent to
/// decide it.
async fn file_asking(harness: &Harness) -> Result<(), SyncError> {
    let filed = CreateTask {
        acceptance_criteria: Vec::new(),
        actor: actor(),
        brief: "Keep them in memory".to_owned(),
        depends_on: Vec::new(),
        follows_up: None,
        found_in: None,
        human_input: Some(Forecast {
            kind: Some(Kind::Decision),
            level: Level::Likely,
            topic: None,
            what: Some(RULE_QUESTION.to_owned()),
            when: Some(When::MidWork),
        }),
        kind: TaskKind::Task,
        links: Vec::new(),
        milestone: 1,
        repository: None,
        session: None,
        research: None,
        title: "Cache thumbnails".to_owned(),
    };
    harness
        .service
        .create_task_as_administrator(&harness.project, &filed)
        .await?;

    Ok(())
}

/// Returns the agent's choice on [`RULE_QUESTION`].
fn choice() -> AgentDecision {
    AgentDecision {
        choice: "LRU".to_owned(),
        options: vec!["LRU".to_owned(), "FIFO".to_owned()],
        reason: "Queries repeat".to_owned(),
        subject: DecisionSubject::Question {
            question: RULE_QUESTION.to_owned(),
            topic: None,
        },
        undo: "Change the constant".to_owned(),
    }
}

/// Returns how many earlier decisions `harness` lists for `question`.
async fn listed(harness: &Harness, question: &str) -> usize {
    harness
        .service
        .earlier_decisions(&harness.project, 1, question)
        .await
        .len()
}

/// Claims #1 of `project` through `service`, records [`choice`] on it, and
/// returns both answers.
async fn work(
    service: &SyncService,
    project: &ProjectAccess,
) -> Result<(GrantedClaim, RecordedDecision), SyncError> {
    let claimed = service
        .claim_task(project, &octocat(), 1, None, false, None)
        .await?;
    let recorded = service
        .record_decision(project, &octocat(), 1, &claimed.claim_id, (choice(), None))
        .await?;

    Ok((claimed, recorded))
}

#[tokio::test]
async fn questions_compare_by_meaning_when_both_have_a_vector() -> Result<(), SyncError> {
    // Arrange
    let harness = with_a_rule(Arc::new(FakeEmbedder)).await?;

    // Act
    let close = listed(&harness, "Which cache eviction policy?").await;
    let two_shared_words = listed(&harness, "Where does the eviction cache write reports?").await;

    // Assert
    assert_eq!(close, 1);
    assert_eq!(
        two_shared_words, 0,
        "two shared words do not count where meaning says otherwise"
    );

    Ok(())
}

#[tokio::test]
async fn a_failing_model_leaves_shared_words_to_compare() -> Result<(), SyncError> {
    // Arrange
    capture_logs();
    let harness = with_a_rule(Arc::new(FailingModel)).await?;

    // Act
    let shares_two = listed(&harness, "Which eviction suits the thumbnail cache?").await;
    let shares_one = listed(&harness, "Which port does the cache use?").await;

    // Assert
    assert_eq!((shares_two, shares_one), (1, 0));
    assert!(
        logged()
            .iter()
            .any(|line| line.contains("earlier decisions compared by words")),
    );

    Ok(())
}

#[tokio::test]
async fn a_store_that_does_not_answer_leaves_the_list_out() -> Result<(), SyncError> {
    // Arrange
    let harness = Harness::new().await?;
    let service = failing_service(None);

    // Act
    let earlier = service
        .earlier_decisions(&harness.project, 1, RULE_QUESTION)
        .await;

    // Assert
    assert_eq!(earlier, []);

    Ok(())
}

#[tokio::test]
async fn a_claim_and_a_decision_answer_when_the_model_fails() -> Result<(), SyncError> {
    // Arrange
    let harness = with_a_rule(Arc::new(FailingModel)).await?;
    file_asking(&harness).await?;

    // Act
    let (claimed, recorded) = work(&harness.service, &harness.project).await?;

    // Assert
    assert_eq!(claimed.task.number, 1);
    assert_eq!(recorded.decision.task, Some(1));
    assert_eq!(
        (claimed.earlier.len(), recorded.earlier.len()),
        (1, 1),
        "shared words find the rule"
    );

    Ok(())
}

#[tokio::test]
async fn a_claim_and_a_decision_answer_when_only_the_earlier_ones_cannot_be_read()
-> Result<(), SyncError> {
    // Arrange
    let harness = with_a_rule(Arc::new(FakeEmbedder)).await?;
    file_asking(&harness).await?;
    let service = SyncService::new(
        Arc::new(FailingStore::working_in(
            Arc::clone(&harness.store) as Arc<dyn Store>
        )),
        Arc::new(harness.clock.clone()),
        Arc::new(CountingEntropy::default()),
        STALE_AFTER_MS,
        Arc::clone(&harness.wake),
    );

    // Act
    let (claimed, recorded) = work(&service, &harness.project).await?;

    // Assert
    assert_eq!(claimed.task.number, 1);
    assert_eq!(recorded.decision.task, Some(1));
    assert_eq!((claimed.earlier, recorded.earlier), (vec![], vec![]));

    Ok(())
}

#[tokio::test]
async fn a_recorded_decision_wakes_the_embedder_and_answers_the_rule_it_met()
-> Result<(), SyncError> {
    // Arrange
    let harness = with_a_rule(Arc::new(FakeEmbedder)).await?;
    file_asking(&harness).await?;
    let claim_id = harness
        .service
        .claim_task(&harness.project, &octocat(), 1, None, false, None)
        .await?
        .claim_id;
    harness.wake.notified().await;

    // Act
    let recorded = harness
        .service
        .record_decision(&harness.project, &octocat(), 1, &claim_id, (choice(), None))
        .await?;
    let woken = tokio::time::timeout(Duration::from_secs(1), harness.wake.notified()).await;

    // Assert
    assert_eq!(recorded.decision.task, Some(1));
    assert_eq!(
        recorded
            .earlier
            .iter()
            .map(|earlier| earlier.task)
            .collect::<Vec<_>>(),
        [None],
        "the rule, and not the decision itself"
    );
    assert!(woken.is_ok());

    Ok(())
}
