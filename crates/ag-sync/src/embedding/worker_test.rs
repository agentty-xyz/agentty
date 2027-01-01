//! The background embedder over the in-memory store.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use ag_sync_types::decision_record::RuleDraft;
use ag_sync_types::model::TaskKind;
use async_trait::async_trait;
use tokio::sync::{Notify, oneshot};

use super::{Round, Worker};
use crate::body::CreateTask;
use crate::domain::earlier_decision::EarlierQuery;
use crate::domain::refusal::SyncError;
use crate::embedding::engine::Engine;
use crate::embedding::query::Queries;
use crate::embedding::{EmbedError, Embedder, FakeEmbedder};
use crate::logging::capture_logs;
use crate::service::test_support::{Harness, actor, octocat};
use crate::store::Store;
use crate::store::test_support::FailingStore;

/// Result type of the suite.
type TestResult = Result<(), SyncError>;

/// A model that fails on every text.
struct FailingModel;

#[async_trait]
impl Embedder for FailingModel {
    fn model(&self) -> &'static str {
        "failing@1"
    }

    async fn embed(&self, _text: &str) -> Result<Vec<f32>, EmbedError> {
        Err(EmbedError)
    }
}

/// A model that crashes on every text.
struct CrashingModel;

#[async_trait]
impl Embedder for CrashingModel {
    fn model(&self) -> &'static str {
        "crashing@1"
    }

    async fn embed(&self, _text: &str) -> Result<Vec<f32>, EmbedError> {
        std::panic::resume_unwind(Box::new("the model crashed"))
    }
}

/// A model that answers the same vector for every text.
struct FixedModel(Vec<f32>);

#[async_trait]
impl Embedder for FixedModel {
    fn model(&self) -> &'static str {
        "fixed@1"
    }

    async fn embed(&self, _text: &str) -> Result<Vec<f32>, EmbedError> {
        Ok(self.0.clone())
    }
}

/// The fake, except that it fails on the first text it gets.
#[derive(Default)]
struct FlakyModel {
    failed: AtomicBool,
}

#[async_trait]
impl Embedder for FlakyModel {
    fn model(&self) -> &'static str {
        FakeEmbedder::MODEL
    }

    async fn embed(&self, text: &str) -> Result<Vec<f32>, EmbedError> {
        if self.failed.swap(true, Ordering::SeqCst) {
            FakeEmbedder.embed(text).await
        } else {
            Err(EmbedError)
        }
    }
}

/// The fake, except that on the first text it embeds it tells the test
/// through `started` and waits for it to answer on `resume`, so the test
/// changes the task while it is being embedded.
struct ChangingModel {
    resume: Mutex<Option<oneshot::Receiver<()>>>,
    started: Mutex<Option<oneshot::Sender<()>>>,
}

#[async_trait]
impl Embedder for ChangingModel {
    fn model(&self) -> &'static str {
        FakeEmbedder::MODEL
    }

    async fn embed(&self, text: &str) -> Result<Vec<f32>, EmbedError> {
        let started = self
            .started
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(started) = started {
            started.send(()).map_err(|()| EmbedError)?;
            let resume = self
                .resume
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            resume.ok_or(EmbedError)?.await.map_err(|_| EmbedError)?;
        }

        FakeEmbedder.embed(text).await
    }
}

/// The fake, except that it holds every text until the test sets
/// `released`, and counts the texts it returned.
#[derive(Default)]
struct HeldModel {
    released: AtomicBool,
    returned: AtomicUsize,
}

#[async_trait]
impl Embedder for HeldModel {
    fn model(&self) -> &'static str {
        FakeEmbedder::MODEL
    }

    async fn embed(&self, text: &str) -> Result<Vec<f32>, EmbedError> {
        while !self.released.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        self.returned.fetch_add(1, Ordering::SeqCst);

        FakeEmbedder.embed(text).await
    }
}

/// Creates the tasks `Task 1` to `Task {count}` in `harness`'s project.
async fn create(harness: &Harness, count: u64) -> TestResult {
    for number in 1..=count {
        harness
            .service
            .create_task_as_administrator(
                &harness.project,
                &CreateTask {
                    research: None,
                    human_input: None,
                    acceptance_criteria: Vec::new(),
                    actor: actor(),
                    brief: format!("Brief {number}"),
                    depends_on: Vec::new(),
                    follows_up: None,
                    found_in: None,
                    kind: TaskKind::Task,
                    links: Vec::new(),
                    milestone: 1,
                    repository: None,
                    session: None,
                    title: format!("Task {number}"),
                },
            )
            .await?;
    }

    Ok(())
}

/// Returns how many tasks wait for a vector of `model`.
async fn waiting(harness: &Harness, model: &str) -> Result<usize, SyncError> {
    Ok(harness
        .store
        .pending_embeddings(model, None, 1_000)
        .await?
        .len())
}

/// Returns a worker over `harness`'s store with `embedder` that retries a
/// failed round after `retry_after` and gives each task `time_limit`.
fn limited(
    harness: &Harness,
    embedder: Arc<dyn Embedder>,
    retry_after: Duration,
    time_limit: Duration,
) -> Worker {
    Worker::new(
        Arc::clone(&harness.store) as Arc<dyn Store>,
        Arc::new(Engine::new(embedder)),
        Arc::clone(&harness.wake),
        retry_after,
        time_limit,
    )
}

/// Returns a worker over `harness`'s store with `embedder` that retries a
/// failed round after `retry_after`, with an hour for each task.
fn retrying(harness: &Harness, embedder: Arc<dyn Embedder>, retry_after: Duration) -> Worker {
    limited(harness, embedder, retry_after, Duration::from_secs(3_600))
}

/// Returns a worker over `harness`'s store with `embedder` that retries a
/// failed round only after an hour.
fn worker(harness: &Harness, embedder: Arc<dyn Embedder>) -> Worker {
    retrying(harness, embedder, Duration::from_secs(3_600))
}

#[tokio::test]
async fn a_round_embeds_every_pending_task_across_pages_and_the_next_finds_none() -> TestResult {
    // Arrange
    capture_logs();
    let harness = Harness::new().await?;
    create(&harness, 33).await?;
    let worker = worker(&harness, Arc::new(FakeEmbedder));

    // Act
    let first = worker.round().await;
    let second = worker.round().await;

    // Assert
    assert_eq!(
        first,
        Round {
            embedded: 33,
            ..Round::default()
        }
    );
    assert_eq!(second, Round::default());
    assert_eq!(waiting(&harness, FakeEmbedder::MODEL).await?, 0);
    assert_eq!(waiting(&harness, "another@1").await?, 33);

    Ok(())
}

#[tokio::test]
async fn a_task_the_model_fails_or_crashes_on_waits_for_the_next_round() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    create(&harness, 2).await?;

    // Act
    let failed = worker(&harness, Arc::new(FailingModel)).round().await;
    let crashed = worker(&harness, Arc::new(CrashingModel)).round().await;

    // Assert
    assert_eq!(
        failed,
        Round {
            failed: 2,
            ..Round::default()
        }
    );
    assert_eq!(failed, crashed);
    assert_eq!(waiting(&harness, "failing@1").await?, 2);

    Ok(())
}

#[tokio::test]
async fn a_task_changed_while_it_is_embedded_waits_for_the_next_round() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    create(&harness, 1).await?;
    let (started_tx, started_rx) = oneshot::channel();
    let (resume_tx, resume_rx) = oneshot::channel();
    let model = ChangingModel {
        resume: Mutex::new(Some(resume_rx)),
        started: Mutex::new(Some(started_tx)),
    };
    let worker = Arc::new(worker(&harness, Arc::new(model)));
    let in_flight = Arc::clone(&worker);
    let round = tokio::spawn(async move { in_flight.round().await });

    // Act
    started_rx
        .await
        .map_err(|_| SyncError::Internal("the model never started".into()))?;
    harness
        .service
        .edit_task(
            &harness.project,
            &octocat(),
            1,
            (Some("Renamed meanwhile"), None, None),
            (None, None),
            None,
        )
        .await?;
    resume_tx
        .send(())
        .map_err(|()| SyncError::Internal("the model stopped".into()))?;
    let first = round
        .await
        .map_err(|_| SyncError::Internal("the round panicked".into()))?;
    let second = worker.round().await;

    // Assert
    assert_eq!(
        first,
        Round {
            changed: 1,
            ..Round::default()
        }
    );
    assert_eq!(
        second,
        Round {
            embedded: 1,
            ..Round::default()
        }
    );

    Ok(())
}

#[tokio::test]
async fn a_store_failure_interrupts_the_round() {
    // Arrange
    let worker = Worker::new(
        Arc::new(FailingStore::default()),
        Arc::new(Engine::new(Arc::new(FakeEmbedder))),
        Arc::new(Notify::new()),
        Duration::from_secs(3_600),
        Duration::from_secs(3_600),
    );

    // Act
    let round = worker.round().await;

    // Assert
    assert_eq!(
        round,
        Round {
            interrupted: true,
            ..Round::default()
        }
    );
}

/// Waits up to five seconds for no task of `harness` to wait for a vector
/// of the fake.
async fn until_embedded(harness: &Harness) -> TestResult {
    for _ in 0..500 {
        if waiting(harness, FakeEmbedder::MODEL).await? == 0 {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    Err(SyncError::Internal("the tasks were not embedded".into()))
}

#[tokio::test]
async fn the_worker_runs_at_start_and_after_each_write_that_wakes_it() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    create(&harness, 2).await?;
    let running = tokio::spawn(worker(&harness, Arc::new(FakeEmbedder)).run());

    // Act
    let at_start = until_embedded(&harness).await;
    create(&harness, 1).await?;
    let after_a_write = until_embedded(&harness).await;
    running.abort();

    // Assert
    at_start?;
    after_a_write
}

#[tokio::test]
async fn a_vector_pgvector_refuses_counts_as_a_failure_and_the_round_goes_on() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    create(&harness, 2).await?;
    let vectors = [
        Vec::new(),
        vec![f32::NAN, 1.0],
        vec![f32::INFINITY],
        vec![0.1; 16_001],
    ];

    // Act
    let mut rounds = Vec::new();
    for vector in vectors {
        rounds.push(worker(&harness, Arc::new(FixedModel(vector))).round().await);
    }
    let longest = worker(&harness, Arc::new(FixedModel(vec![0.1; 16_000])))
        .round()
        .await;

    // Assert
    for round in rounds {
        assert_eq!(
            round,
            Round {
                failed: 2,
                ..Round::default()
            }
        );
    }
    assert_eq!(longest.embedded, 2);

    Ok(())
}

#[tokio::test]
async fn a_failed_round_runs_again_after_its_pause_without_a_write() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    create(&harness, 1).await?;
    let running = tokio::spawn(
        retrying(
            &harness,
            Arc::new(FlakyModel::default()),
            Duration::from_millis(20),
        )
        .run(),
    );

    // Act
    let embedded = until_embedded(&harness).await;
    running.abort();

    // Assert
    embedded
}

#[tokio::test]
async fn a_failed_round_runs_again_at_the_next_write_before_its_pause() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    create(&harness, 1).await?;
    let running = tokio::spawn(worker(&harness, Arc::new(FlakyModel::default())).run());

    // Act
    create(&harness, 1).await?;
    let embedded = until_embedded(&harness).await;
    running.abort();

    // Assert
    embedded
}

#[tokio::test]
async fn a_task_past_the_time_limit_times_out_and_the_next_waits_for_the_model() -> TestResult {
    // Arrange
    capture_logs();
    let harness = Harness::new().await?;
    create(&harness, 2).await?;
    let model = Arc::new(HeldModel::default());
    let worker = limited(
        &harness,
        Arc::clone(&model) as Arc<dyn Embedder>,
        Duration::from_secs(3_600),
        Duration::from_millis(200),
    );

    // Act
    let held = worker.round().await;
    let returned_while_held = model.returned.load(Ordering::SeqCst);
    model.released.store(true, Ordering::SeqCst);
    let released = until_returned(&model, 1).await;
    let next = worker.round().await;

    // Assert
    assert_eq!(
        held,
        Round {
            timed_out: 2,
            ..Round::default()
        }
    );
    assert_eq!(returned_while_held, 0);
    released?;
    assert_eq!(
        next,
        Round {
            embedded: 2,
            ..Round::default()
        }
    );
    assert_eq!(waiting(&harness, FakeEmbedder::MODEL).await?, 0);

    Ok(())
}

/// Waits up to five seconds for `model` to have returned `count` texts.
async fn until_returned(model: &HeldModel, count: usize) -> TestResult {
    for _ in 0..500 {
        if model.returned.load(Ordering::SeqCst) >= count {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    Err(SyncError::Internal("the model never returned".into()))
}

#[tokio::test]
async fn a_timed_out_round_runs_again_after_its_pause_without_a_write() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    create(&harness, 1).await?;
    let model = Arc::new(HeldModel::default());
    let running = tokio::spawn(
        limited(
            &harness,
            Arc::clone(&model) as Arc<dyn Embedder>,
            Duration::from_millis(20),
            Duration::from_millis(20),
        )
        .run(),
    );

    // Act
    tokio::time::sleep(Duration::from_millis(100)).await;
    let returned_meanwhile = model.returned.load(Ordering::SeqCst);
    model.released.store(true, Ordering::SeqCst);
    let embedded = until_embedded(&harness).await;
    running.abort();

    // Assert
    assert_eq!(returned_meanwhile, 0);
    embedded
}

/// The fake, except that it logs each text it starts and holds it until the
/// test has `allowed` as many texts to finish, so the test sets how long
/// each takes and sees the order in which the model gets them.
#[derive(Default)]
struct SteppedModel {
    allowed: AtomicUsize,
    started: Mutex<Vec<String>>,
}

impl SteppedModel {
    /// Lets the model finish `count` more texts.
    fn allow(&self, count: usize) {
        self.allowed.fetch_add(count, Ordering::SeqCst);
    }

    /// Returns the texts the model started, in order.
    fn started(&self) -> Vec<String> {
        self.started
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

#[async_trait]
impl Embedder for SteppedModel {
    fn model(&self) -> &'static str {
        FakeEmbedder::MODEL
    }

    async fn embed(&self, text: &str) -> Result<Vec<f32>, EmbedError> {
        let position = {
            let mut started = self.started.lock().unwrap_or_else(PoisonError::into_inner);
            started.push(text.lines().next().unwrap_or_default().to_owned());
            started.len() - 1
        };
        while self.allowed.load(Ordering::SeqCst) <= position {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }

        FakeEmbedder.embed(text).await
    }
}

/// Waits up to five seconds for `model` to have started `count` texts, and
/// returns the first `count`.
async fn until_started(model: &SteppedModel, count: usize) -> Result<Vec<String>, SyncError> {
    for _ in 0..500 {
        let started = model.started();
        if started.len() >= count {
            return Ok(started.into_iter().take(count).collect());
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    Err(SyncError::Internal("the model never started".into()))
}

/// Waits up to five seconds for `future`, so a regression fails the test
/// instead of hanging it.
async fn bounded<T>(future: impl Future<Output = T>) -> Result<T, SyncError> {
    tokio::time::timeout(Duration::from_secs(5), future)
        .await
        .map_err(|_| SyncError::Internal("a task never ended".into()))
}

/// Waits up to five seconds for at most `count` tasks to wait for a vector.
async fn until_waiting_at_most(harness: &Harness, count: usize) -> TestResult {
    for _ in 0..500 {
        if waiting(harness, FakeEmbedder::MODEL).await? <= count {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    Err(SyncError::Internal("the task was never stored".into()))
}

/// Lets the tasks the test spawned run until each waits for something.
async fn settle() {
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
}

/// Returns the engine of `model`, a worker over `harness`'s store that
/// embeds with it, and a source of queries that embeds with it too.
fn shared(harness: &Harness, model: Arc<SteppedModel>) -> (Arc<Worker>, Arc<Queries>) {
    let engine = Arc::new(Engine::new(model));
    let queries = Queries::loading(Duration::from_secs(3_600));
    queries.ready(Arc::clone(&engine));
    let worker = Worker::new(
        Arc::clone(&harness.store) as Arc<dyn Store>,
        engine,
        Arc::clone(&harness.wake),
        Duration::from_secs(3_600),
        Duration::from_secs(3_600),
    );

    (Arc::new(worker), Arc::new(queries))
}

#[tokio::test]
async fn a_query_waiting_behind_a_backfill_gets_the_model_after_one_task_not_the_page() -> TestResult
{
    // Arrange
    let harness = Harness::new().await?;
    create(&harness, 4).await?;
    let model = Arc::new(SteppedModel::default());
    let (worker, queries) = shared(&harness, Arc::clone(&model));
    let backfill = tokio::spawn({
        let worker = Arc::clone(&worker);
        async move { worker.round().await }
    });
    let first = until_started(&model, 1).await?;

    // Act
    let search = tokio::spawn({
        let queries = Arc::clone(&queries);
        async move { queries.embed("query").await.ok() }
    });
    settle().await;
    model.allow(1);
    let next = until_started(&model, 2).await?;
    model.allow(usize::MAX / 2);
    let answered = bounded(search).await?.ok().flatten();
    let round = bounded(backfill).await?.unwrap_or_default();

    // Assert
    assert_eq!(first, ["Task 1"]);
    assert_eq!(next, ["Task 1", "query"]);
    assert_eq!(
        answered.map(|semantic| semantic.vector),
        FakeEmbedder.embed("query").await.ok()
    );
    assert_eq!(
        round,
        Round {
            embedded: 4,
            ..Round::default()
        }
    );
    assert_eq!(waiting(&harness, FakeEmbedder::MODEL).await?, 0);
    assert_eq!(
        model.started(),
        ["Task 1", "query", "Task 2", "Task 3", "Task 4"]
    );

    Ok(())
}

#[tokio::test]
async fn a_query_that_arrives_while_the_worker_waits_for_the_model_goes_after_it() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    create(&harness, 3).await?;
    let model = Arc::new(SteppedModel::default());
    let (worker, queries) = shared(&harness, Arc::clone(&model));
    let backfill = tokio::spawn({
        let worker = Arc::clone(&worker);
        async move { worker.round().await }
    });
    until_started(&model, 1).await?;
    let ask = |text: &'static str| {
        let queries = Arc::clone(&queries);
        tokio::spawn(async move { queries.embed(text).await.ok() })
    };

    // Act
    let first = ask("first query");
    settle().await;
    model.allow(1);
    until_started(&model, 2).await?;
    until_waiting_at_most(&harness, 2).await?;
    settle().await;
    let second = ask("second query");
    settle().await;
    model.allow(1);
    let after_first = until_started(&model, 3).await?;
    model.allow(usize::MAX / 2);
    let round = bounded(backfill).await?.unwrap_or_default();
    let first = bounded(first).await?;
    let second = bounded(second).await?;

    // Assert
    assert_eq!(
        after_first,
        ["Task 1", "first query", "Task 2"],
        "a query that arrives while the backfill waits for the model goes after it"
    );
    assert!(first.ok().flatten().is_some());
    assert!(second.ok().flatten().is_some());
    assert_eq!(
        model.started(),
        ["Task 1", "first query", "Task 2", "second query", "Task 3"]
    );
    assert_eq!(
        round,
        Round {
            embedded: 3,
            ..Round::default()
        }
    );

    Ok(())
}

/// Approves a rule on `question` in `harness`'s project and returns its `seq`.
async fn approve(harness: &Harness, question: &str) -> Result<u64, SyncError> {
    let draft = RuleDraft {
        question: question.to_owned(),
        replaces: None,
        source: None,
        text: "Prefer the smaller one".to_owned(),
    };

    Ok(harness
        .store
        .set_rule(&harness.project, draft, &octocat(), 1)
        .await?
        .seq)
}

#[tokio::test]
async fn a_round_embeds_a_decision_by_its_question_alone() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    create(&harness, 1).await?;
    approve(&harness, "Which cache size?").await?;
    let query = EarlierQuery::new(1, Some(FakeEmbedder::MODEL), 1);
    let of_the_question = FakeEmbedder
        .embed("Which cache size?")
        .await
        .map_err(|_| SyncError::Internal("the fake never fails".into()))?;

    // Act
    let round = worker(&harness, Arc::new(FakeEmbedder)).round().await;
    let compared = harness
        .store
        .earlier_decisions(&harness.project, query)
        .await?;

    // Assert
    assert_eq!(
        round,
        Round {
            embedded: 2,
            ..Round::default()
        }
    );
    assert_eq!(compared[0].vector, Some(of_the_question));

    Ok(())
}

#[tokio::test]
async fn a_decision_that_ends_while_it_is_embedded_counts_as_changed() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let seq = approve(&harness, "Which cache size?").await?;
    let (started_tx, started_rx) = oneshot::channel();
    let (resume_tx, resume_rx) = oneshot::channel();
    let model = ChangingModel {
        resume: Mutex::new(Some(resume_rx)),
        started: Mutex::new(Some(started_tx)),
    };
    let worker = worker(&harness, Arc::new(model));
    let round = tokio::spawn(async move { worker.round().await });

    // Act
    started_rx
        .await
        .map_err(|_| SyncError::Internal("the model never started".into()))?;
    harness
        .store
        .revoke_rule(&harness.project, seq, &octocat(), 2)
        .await?;
    resume_tx
        .send(())
        .map_err(|()| SyncError::Internal("the model stopped".into()))?;
    let round = round
        .await
        .map_err(|_| SyncError::Internal("the round panicked".into()))?;

    // Assert
    assert_eq!(
        round,
        Round {
            changed: 1,
            ..Round::default()
        }
    );

    Ok(())
}
