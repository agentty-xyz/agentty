//! The service's runtime: [`run`] joins the store, the clock, the random
//! source, the embedding model, the worker that fills embeddings, the
//! worker that files due reviews, the worker that ends blocks and claims by
//! their dates, the router, and the stop signals. A signal that arrives while
//! the model loads stops the process at once, which loses nothing.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ag_router::EmbeddingProvider;
use ag_sync::clock::SystemClock;
use ag_sync::domain::claim::ClaimRelease;
use ag_sync::embedding::engine::Engine;
use ag_sync::embedding::query::{Queries, TIME_LIMIT as QUERY_TIME_LIMIT};
use ag_sync::embedding::routed::Routed;
use ag_sync::embedding::worker::Worker;
use ag_sync::embedding::{Embedder, FakeEmbedder, on_own_thread};
use ag_sync::entropy::OsEntropy;
use ag_sync::review_schedule::Worker as ReviewWorker;
use ag_sync::service::SyncService;
use ag_sync::store::Store;
use ag_sync::store::memory::MemoryStore;
use ag_sync::store::postgres::PostgresStore;
use ag_sync::store::sqlite::SqliteStore;
use ag_sync::wait_notices::Worker as WaitWorker;
use ag_sync::{BoxError, http};
use axum::Router;
use tokio::net::TcpListener;
use tokio::sync::{Notify, oneshot};
use tokio::task::JoinHandle;

use crate::model;
use crate::signal::StopSignals;

/// How long the embedder waits for a write before it retries a round that
/// failed on a task or was interrupted.
const EMBEDDING_RETRY_AFTER: Duration = Duration::from_secs(60);

/// How often the embedder looks for tasks without a vector even when nothing
/// woke it: another process, such as an operator's command, files tasks into
/// the same store and cannot wake this one.
const EMBEDDING_SWEEP_EVERY: Duration = Duration::from_secs(60);

/// How long the embedder waits for the model to embed one task before it
/// counts the task as timed out and goes on.
const EMBEDDING_TIME_LIMIT: Duration = Duration::from_secs(120);

/// How long the review scheduler waits after a round the store interrupted.
const REVIEW_RETRY_AFTER: Duration = Duration::from_secs(60);

/// How long the wait worker waits after a round the store interrupted.
const WAIT_RETRY_AFTER: Duration = Duration::from_secs(60);

/// How long a stopping service waits for the requests in flight before it
/// cuts them off.
const DRAIN_TIME: Duration = Duration::from_secs(10);

/// The store the service starts with.
pub(crate) enum StoreChoice {
    /// The Postgres database at the URL.
    Postgres(DatabaseUrl),
    /// The `SQLite` file.
    Sqlite(PathBuf),
    /// This process's memory.
    InMemory,
}

/// A Postgres URL, which holds the database's password, so it has no
/// `Debug` or `Display`.
pub(crate) struct DatabaseUrl(String);

impl DatabaseUrl {
    /// Returns the URL `url` holds.
    pub(crate) fn new(url: String) -> Self {
        Self(url)
    }
}

/// The model the service embeds tasks with.
pub(crate) enum EmbeddingChoice {
    /// None: nothing is embedded.
    Off,
    /// The deterministic fake.
    Fake,
    /// The local model, whose files are in the directory.
    Local(PathBuf),
    /// A model an `ag-router` provider serves, whose vectors are stored under
    /// its stable identifier.
    Provider(Arc<dyn EmbeddingProvider>),
}

/// What [`run`] serves with.
pub(crate) struct Settings {
    /// Whether agents create projects over MCP.
    pub(crate) agents_create_projects: bool,
    /// The model tasks are embedded with.
    pub(crate) embedding: EmbeddingChoice,
    /// The address to listen on.
    pub(crate) listen: SocketAddr,
    /// The stale threshold, in milliseconds.
    pub(crate) stale_after_ms: u64,
    /// The store.
    pub(crate) store: StoreChoice,
}

/// An open store, and the Postgres pool to close when the service stops.
pub(crate) struct Opened {
    /// The Postgres pool, when the store is Postgres.
    pub(crate) postgres: Option<Arc<PostgresStore>>,
    /// The store.
    pub(crate) store: Arc<dyn Store>,
    /// What a service logs about the store it opened.
    description: &'static str,
}

/// Serves with `settings` until a stop signal arrives. The store opens and
/// migrates before the service listens, and the embedder starts beside it,
/// loading the local model first.
///
/// # Errors
///
/// Returns an error when the store cannot be opened or migrated, the stop
/// signals cannot be listened for, or the address cannot be bound.
pub(crate) async fn run(settings: Settings) -> Result<(), BoxError> {
    let Settings {
        agents_create_projects,
        embedding,
        listen,
        stale_after_ms,
        store,
    } = settings;
    let opened = open(store).await?;
    tracing::info!("{}", opened.description);
    let stop = StopSignals::listen()?;
    let listener = TcpListener::bind(listen).await?;
    tracing::info!(address = %listener.local_addr()?, "sync-server listening");
    let wake = Arc::new(Notify::new());
    let queries = Arc::new(Queries::loading(QUERY_TIME_LIMIT));
    let wait_wake = Arc::new(Notify::new());
    let service = Arc::new(
        SyncService::new(
            Arc::clone(&opened.store),
            Arc::new(SystemClock),
            Arc::new(OsEntropy),
            stale_after_ms,
            Arc::clone(&wake),
        )
        .with_agent_projects(agents_create_projects)
        .with_claim_release(ClaimRelease::On)
        .with_queries(Arc::clone(&queries))
        .with_wait_wake(Some(Arc::clone(&wait_wake))),
    );
    let sweeper = tokio::spawn(sweep(Arc::clone(&wake), EMBEDDING_SWEEP_EVERY));
    let reviews = tokio::spawn(
        ReviewWorker::new(
            (
                Arc::clone(&opened.store),
                Arc::new(SystemClock),
                Arc::clone(&service),
            ),
            REVIEW_RETRY_AFTER,
        )
        .run(),
    );
    let waits = start_waits(Arc::clone(&opened.store), wait_wake, stale_after_ms);
    let worker = start_embedding(embedding, Arc::clone(&opened.store), wake, queries);
    serve(
        listener,
        http::router(service, None),
        stop.wait(),
        DRAIN_TIME,
    )
    .await?;
    stop_task(worker).await;
    stop_task(Some(sweeper)).await;
    stop_task(Some(reviews)).await;
    stop_task(Some(waits)).await;
    if let Some(postgres) = opened.postgres {
        postgres.close().await;
    }

    Ok(())
}

/// Opens `choice`, logging nothing.
///
/// # Errors
///
/// Returns the failure of opening or migrating the store, which names no URL.
pub(crate) async fn open(choice: StoreChoice) -> Result<Opened, BoxError> {
    match choice {
        StoreChoice::Postgres(url) => {
            let postgres = Arc::new(PostgresStore::connect(&url.0).await?);

            Ok(Opened {
                description: "store is Postgres, migrated",
                postgres: Some(Arc::clone(&postgres)),
                store: postgres,
            })
        }
        StoreChoice::Sqlite(file) => {
            let store = Arc::new(SqliteStore::open(&file).await?);

            Ok(Opened {
                description: "store is a SQLite file, migrated",
                postgres: None,
                store,
            })
        }
        StoreChoice::InMemory => Ok(Opened {
            description: "store is in memory: everything is lost when the service stops",
            postgres: None,
            store: Arc::new(MemoryStore::default()),
        }),
    }
}

/// Starts the worker that ends the blocks whose date passed and releases the
/// claims that stay stale by the threshold `stale_after_ms`, whenever `wake`
/// is notified or a date comes, and returns its task. The server delivers no
/// notice, so the ones for members end unsent.
pub(crate) fn start_waits(
    store: Arc<dyn Store>,
    wake: Arc<Notify>,
    stale_after_ms: u64,
) -> JoinHandle<()> {
    tokio::spawn(
        WaitWorker::new((store, Arc::new(SystemClock)), None, wake, WAIT_RETRY_AFTER)
            .with_claim_release(ClaimRelease::On, stale_after_ms)
            .run(),
    )
}

/// Starts what embeds tasks with `choice`, and returns its task, or none
/// when nothing is embedded.
fn start_embedding(
    choice: EmbeddingChoice,
    store: Arc<dyn Store>,
    wake: Arc<Notify>,
    queries: Arc<Queries>,
) -> Option<JoinHandle<()>> {
    match choice {
        EmbeddingChoice::Off => {
            tracing::info!("embedding is off: searches rank by words alone");
            queries.give_up();

            None
        }
        EmbeddingChoice::Fake => Some(tokio::spawn(embed(
            store,
            Arc::new(FakeEmbedder),
            wake,
            &queries,
        ))),
        EmbeddingChoice::Local(directory) => Some(tokio::spawn(load_then_embed(
            directory,
            model::RELEASED_CHECKSUMS.to_owned(),
            store,
            wake,
            queries,
        ))),
        EmbeddingChoice::Provider(provider) => {
            let stored = provider.model().stable_id();

            Some(tokio::spawn(embed(
                store,
                Arc::new(Routed::new(provider, stored)),
                wake,
                &queries,
            )))
        }
    }
}

/// Wakes the embedder every `every`, until the task is aborted.
async fn sweep(wake: Arc<Notify>, every: Duration) {
    loop {
        tokio::time::sleep(every).await;
        wake.notify_one();
    }
}

/// Aborts `task`, when there is one, and waits until it ended.
async fn stop_task(task: Option<JoinHandle<()>>) {
    if let Some(task) = task {
        task.abort();
        let _ = task.await;
    }
}

/// Logs the model, lets searches embed their query with `embedder`, and
/// fills vectors with it until the task is aborted.
fn embed(
    store: Arc<dyn Store>,
    embedder: Arc<dyn Embedder>,
    wake: Arc<Notify>,
    queries: &Queries,
) -> impl Future<Output = ()> + use<> {
    tracing::info!(model = embedder.model(), "embedding tasks");
    let engine = Arc::new(Engine::new(embedder));
    queries.ready(Arc::clone(&engine));

    Worker::new(
        store,
        engine,
        wake,
        EMBEDDING_RETRY_AFTER,
        EMBEDDING_TIME_LIMIT,
    )
    .run()
}

/// Loads the local model in `directory`, checked against `checksums`, on a
/// thread of its own while the service already answers, then embeds with it.
/// A model that does not load is logged by its reason alone, and nothing is
/// embedded, not even a search's query, until the next start.
async fn load_then_embed(
    directory: PathBuf,
    checksums: String,
    store: Arc<dyn Store>,
    wake: Arc<Notify>,
    queries: Arc<Queries>,
) {
    let started = Instant::now();
    let loaded = on_own_thread(move || load(&directory, &checksums))
        .await
        .unwrap_or(Err("loading stopped before it finished".to_owned()));
    match loaded {
        Ok(provider) => {
            let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            let stored = provider.model().stable_id();
            tracing::info!(model = stored, elapsed_ms, "embedding model loaded");
            embed(
                store,
                Arc::new(Routed::new(provider, stored)),
                wake,
                &queries,
            )
            .await;
        }
        Err(error) => {
            queries.give_up();
            tracing::error!(%error, "the embedding model did not load: run `sync-server model fetch`");
        }
    }
}

/// Loads the local model in `directory` as a provider.
fn load(directory: &Path, checksums: &str) -> Result<Arc<dyn EmbeddingProvider>, String> {
    Ok(Arc::new(model::load(directory, checksums)?))
}

/// Serves `router` on `listener` until `stop` resolves, then finishes the
/// requests in flight for at most `drain` and releases the listener. A client
/// that holds a request open cannot keep a stopped service running.
///
/// # Errors
///
/// Returns an error when serving fails.
async fn serve(
    listener: TcpListener,
    router: Router,
    stop: impl Future<Output = ()> + Send + 'static,
    drain: Duration,
) -> std::io::Result<()> {
    let (stopping, stopped) = oneshot::channel();
    let server = axum::serve(listener, router).with_graceful_shutdown(async move {
        stop.await;
        let _ = stopping.send(());
    });
    tokio::select! {
        outcome = server => outcome?,
        () = async {
            let _ = stopped.await;
            tokio::time::sleep(drain).await;
        } => tracing::warn!("requests in flight were cut off after the stop signal"),
    }
    tracing::info!("sync-server stopped");

    Ok(())
}

#[cfg(test)]
#[path = "serve_test.rs"]
mod tests;
