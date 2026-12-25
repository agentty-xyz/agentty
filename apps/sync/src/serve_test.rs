use std::num::NonZeroU32;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use ag_router::{EmbeddingModel, FakeEmbeddingProvider};
use ag_sync::clock::SystemClock;
use ag_sync::domain::account::Account;
use ag_sync::domain::claim::ClaimRequest;
use ag_sync::domain::milestone::MilestoneDraft;
use ag_sync::domain::project::{Project, ProjectAccess, ProjectId, ProjectKey};
use ag_sync::domain::refusal::SyncError;
use ag_sync::domain::search::Semantic;
use ag_sync::domain::secret::SecretHash;
use ag_sync::domain::task::{Draft, KindChange, Staleness};
use ag_sync::embedding::query::{Queries, Unavailable};
use ag_sync::store::memory::MemoryStore;
use ag_sync::store::test_support::FailingStore;
use ag_sync::store::{NewMilestone, NewTask, Seed, Store};
use ag_sync::wait_notices::{Round, Worker as WaitWorker};
use ag_sync_types::block::Request;
use ag_sync_types::model::Wait;
use axum::Router;
use axum::routing::get;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, oneshot};

use crate::serve::{
    EmbeddingChoice, StoreChoice, load_then_embed, open, serve, start_embedding, start_waits,
    stop_task, sweep,
};

/// The model the fake provider serves.
fn model() -> EmbeddingModel {
    let width = NonZeroU32::new(2).expect("two is not zero");

    EmbeddingModel::new("test/embedding", "r1", width, width).expect("a valid model")
}

/// Returns the store, the wake, and the source of query vectors that a
/// started embedder shares.
fn parts() -> (Arc<dyn Store>, Arc<Notify>, Arc<Queries>) {
    (
        Arc::new(MemoryStore::default()),
        Arc::new(Notify::new()),
        Arc::new(Queries::loading(Duration::from_secs(5))),
    )
}

/// Waits until `queries` stops loading, and returns the vector of `text`.
async fn embedded(queries: &Queries, text: &str) -> Result<Semantic, Unavailable> {
    for _ in 0..200 {
        match queries.embed(text).await {
            Err(Unavailable::Loading) => tokio::time::sleep(Duration::from_millis(25)).await,
            answer => return answer,
        }
    }

    Err(Unavailable::Loading)
}

#[tokio::test]
async fn each_store_opens_without_a_server() {
    // Arrange
    let directory = TempDir::new().expect("temporary directory");
    let file = directory.path().join("nested/sync.db");

    // Act
    let memory = open(StoreChoice::InMemory).await;
    let sqlite = open(StoreChoice::Sqlite(file.clone())).await;
    let blocked = open(StoreChoice::Sqlite(directory.path().to_owned())).await;

    // Assert
    assert!(memory.is_ok_and(|opened| opened.postgres.is_none()));
    assert!(sqlite.is_ok_and(|opened| opened.postgres.is_none()));
    assert!(file.is_file());
    assert!(blocked.is_err());
}

#[tokio::test]
async fn no_embedding_leaves_searches_ranking_by_words() {
    // Arrange
    let (store, wake, queries) = parts();

    // Act
    let task = start_embedding(EmbeddingChoice::Off, store, wake, Arc::clone(&queries));
    let answer = queries.embed("plan").await;

    // Assert
    assert!(task.is_none());
    assert_eq!(answer.err(), Some(Unavailable::Off));
}

#[tokio::test]
async fn the_fake_model_embeds_search_queries() {
    // Arrange
    let (store, wake, queries) = parts();

    // Act
    let task = start_embedding(EmbeddingChoice::Fake, store, wake, Arc::clone(&queries));
    let answer = embedded(&queries, "plan the work").await;
    stop_task(task).await;

    // Assert
    assert_eq!(
        answer.map(|semantic| semantic.model),
        Ok(ag_sync::embedding::FakeEmbedder::MODEL.to_owned())
    );
}

#[tokio::test]
async fn a_provider_embeds_under_its_stable_identifier() {
    // Arrange
    let (store, wake, queries) = parts();
    let provider = FakeEmbeddingProvider::new(model()).with_vector("plan", vec![3.0, 4.0]);

    // Act
    let task = start_embedding(
        EmbeddingChoice::Provider(Arc::new(provider)),
        store,
        wake,
        Arc::clone(&queries),
    );
    let answer = embedded(&queries, "plan").await;
    stop_task(task).await;

    // Assert
    let semantic = answer.expect("the provider embeds");
    assert_eq!(semantic.model, "test/embedding@r1");
    assert_eq!(semantic.vector, vec![0.6, 0.8]);
}

#[tokio::test]
async fn the_local_model_loads_from_matching_files_and_embeds() {
    // Arrange
    let directory = TempDir::new().expect("temporary directory");
    let checksums = crate::fixture::write(directory.path()).expect("fixture is written");
    let (store, wake, queries) = parts();

    // Act
    let task = tokio::spawn(load_then_embed(
        directory.path().to_owned(),
        checksums,
        store,
        wake,
        Arc::clone(&queries),
    ));
    let answer = embedded(&queries, "plan").await;
    stop_task(Some(task)).await;

    // Assert
    let semantic = answer.expect("the local model embeds");
    assert_eq!(semantic.model, "local/mxbai-embed-xsmall-v1-int8@e6ac24e5");
    assert_eq!(semantic.vector.len(), 384);
}

#[tokio::test]
async fn a_local_model_that_does_not_load_ends_embedding_and_the_task() {
    // Arrange
    let (store, wake, queries) = parts();
    let nowhere = PathBuf::from("a/directory/that/does/not/exist");

    // Act
    let task = tokio::spawn(load_then_embed(
        nowhere,
        String::new(),
        store,
        wake,
        Arc::clone(&queries),
    ));
    let finished = task.await;
    let answer = queries.embed("plan").await;

    // Assert
    assert!(finished.is_ok());
    assert_eq!(answer.err(), Some(Unavailable::Off));
}

#[tokio::test]
async fn the_released_local_model_is_chosen_with_its_directory() {
    // Arrange
    let (store, wake, queries) = parts();

    // Act
    let task = start_embedding(
        EmbeddingChoice::Local(PathBuf::from("a/directory/that/does/not/exist")),
        store,
        wake,
        Arc::clone(&queries),
    );
    let answer = embedded(&queries, "plan").await;
    stop_task(task).await;

    // Assert
    assert_eq!(answer.err(), Some(Unavailable::Off));
}

#[tokio::test]
async fn serve_answers_the_probe_until_the_stop_resolves() {
    // Arrange
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a free port");
    let address = listener.local_addr().expect("address");
    let (stop, stopped) = oneshot::channel::<()>();
    let router = ag_sync::http::router(
        Arc::new(ag_sync::service::SyncService::new(
            Arc::new(MemoryStore::default()),
            Arc::new(SystemClock),
            Arc::new(ag_sync::entropy::OsEntropy),
            1_000,
            Arc::new(Notify::new()),
        )),
        None,
    );
    let server = tokio::spawn(serve(
        listener,
        router,
        async move {
            let _ = stopped.await;
        },
        Duration::from_secs(5),
    ));

    // Act
    let mut connection = TcpStream::connect(address).await.expect("connects");
    connection
        .write_all(b"GET /healthz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .await
        .expect("request is sent");
    let mut answer = String::new();
    connection
        .read_to_string(&mut answer)
        .await
        .expect("answer is read");
    let _ = stop.send(());
    let ended = server.await.expect("the server task ends");

    // Assert
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    assert!(ended.is_ok());
}

#[tokio::test]
async fn a_request_held_open_cannot_keep_a_stopped_service_running() {
    // Arrange
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a free port");
    let address = listener.local_addr().expect("address");
    let (stop, stopped) = oneshot::channel::<()>();
    let router = Router::new().route("/slow", get(std::future::pending::<()>));
    let server = tokio::spawn(serve(
        listener,
        router,
        async move {
            let _ = stopped.await;
        },
        Duration::from_millis(100),
    ));
    let mut held = TcpStream::connect(address).await.expect("connects");
    held.write_all(b"GET /slow HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .await
        .expect("a request that is never answered is sent");
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Act
    let _ = stop.send(());
    let ended = tokio::time::timeout(Duration::from_secs(5), server).await;

    // Assert
    assert!(ended.is_ok_and(|joined| joined.is_ok_and(|served| served.is_ok())));
    drop(held);
}

#[tokio::test]
async fn stopping_no_task_does_nothing() {
    // Act
    stop_task(None).await;
}

#[tokio::test]
async fn the_embedder_is_woken_on_a_schedule_for_tasks_other_processes_filed() {
    // Arrange
    let wake = Arc::new(Notify::new());
    let sweeper = tokio::spawn(sweep(Arc::clone(&wake), Duration::from_millis(10)));

    // Act
    let woken = tokio::time::timeout(Duration::from_secs(5), wake.notified()).await;
    let again = tokio::time::timeout(Duration::from_secs(5), wake.notified()).await;
    stop_task(Some(sweeper)).await;

    // Assert
    assert!(woken.is_ok());
    assert!(again.is_ok());
}

#[tokio::test]
async fn the_server_ends_a_block_whose_date_passed_and_warns_of_an_abandoned_claim() {
    // Arrange: a task blocked until a date long past, and one held since.
    let store: Arc<dyn Store> = Arc::new(MemoryStore::default());
    let owner = Account {
        github_id: 1,
        github_login: "mona".to_owned(),
    };
    let id = ProjectId {
        key: ProjectKey::parse("acme").expect("a key"),
        owner: owner.github_id,
    };
    let access = ProjectAccess {
        member: owner.github_id,
        project: id.clone(),
    };
    let project = Project {
        agents_decide: true,
        created_at_ms: 1,
        created_by: owner.github_id,
        id,
        name: "Acme".to_owned(),
        repositories: Vec::new(),
    };
    let staleness = Staleness {
        now_ms: 1,
        stale_after_ms: 1,
    };
    let task = |title: &str| NewTask {
        body: None,
        claim: None,
        creator: owner.clone(),
        depends_on: Vec::new(),
        draft: Draft::new(title, "Goal", 1).expect("a draft"),
        follows_up: None,
        guard: None,
        kind: KindChange::default(),
        links: Vec::new(),
        repository: None,
        session: None,
        staleness,
    };
    let seed = Seed {
        milestone: Some(NewMilestone {
            at_ms: 1,
            creator: owner.clone(),
            depends_on: Vec::new(),
            draft: MilestoneDraft::new("Ship", "Goal").expect("a draft"),
            placement: None,
        }),
        tasks: vec![task("Publish"), task("Abandoned")],
    };
    store
        .create_project(project, seed)
        .await
        .expect("a project");
    let request = Request::Block {
        check_at_ms: Some(2),
        reason: "the embargo".to_owned(),
        wait: Wait::Date,
    };
    store
        .set_task_blocked(&access, 1, request, &owner, None, 1)
        .await
        .expect("a block");
    let claim = ClaimRequest::new(
        owner.clone(),
        SecretHash::of("clm_1"),
        None,
        staleness,
        false,
    )
    .expect("a request");
    store.claim_task(&access, 2, claim).await.expect("a claim");

    // Act
    let waits = start_waits(Arc::clone(&store), Arc::new(Notify::new()), 1);
    let mut blocked = true;
    let mut warned = false;
    for _ in 0..200 {
        let view = store.task(&access, 1, None).await.expect("the task");
        blocked = view.entry.task.blocked.is_some();
        let told = store.told_claims(&access).await.expect("what Sync said");
        warned = told.get(&2).is_some_and(|told| told.warned_at_ms.is_some());
        if !blocked && warned {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    stop_task(Some(waits)).await;

    // Assert
    assert!(!blocked);
    assert!(warned);
}

#[tokio::test]
async fn a_failing_store_interrupts_the_round_of_dates_and_claims() {
    // Arrange
    let store = Arc::new(FailingStore::default());
    let worker = WaitWorker::new(
        (Arc::clone(&store) as Arc<dyn Store>, Arc::new(SystemClock)),
        None,
        Arc::new(Notify::new()),
        Duration::from_secs(1),
    );

    // Act
    let refused = store.next_waits(1).await;
    let round = worker.round().await;

    // Assert
    assert!(matches!(refused, Err(SyncError::Internal(_))));
    assert_eq!(
        round,
        Round {
            interrupted: true,
            ..Round::default()
        }
    );
}
