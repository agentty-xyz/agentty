//! The live evaluation of the idea planner: the cases of
//! [`crate::planner::evaluation::case`] planned by the real [`ModelPlanner`]
//! on a named model, repeated, with one `ag-evaluation` record per
//! repetition.
//!
//! [`live_sync_planner_evaluation`] is ignored, so no plain test run calls a
//! model. Run it from the repository root with the variables
//! [`crate::live::Settings`] documents, such as:
//!
//! ```text
//! AGENTTY_EVAL_PROVIDER=muse AGENTTY_EVAL_MODEL=muse-spark-1.3-contributor \
//! AGENTTY_EVAL_EFFORT=medium AGENTTY_EVAL_REPETITIONS=3 MODEL_API_KEY=... \
//! cargo test --locked -p ag-sync --lib -- --ignored --exact --nocapture \
//!   planner::evaluation::live::live_sync_planner_evaluation
//! ```
//!
//! The provider must serve the Chat Completions protocol, or every repetition
//! fails, and the key is the
//! one the provider's own variable names; the provider's base-URL variable
//! replaces its endpoint. [`ModelPlanner`] sends no reasoning effort, so
//! `AGENTTY_EVAL_EFFORT` only labels the records.
//!
//! Every repetition seeds a project of its own in an in-memory store and runs
//! [`ModelPlanner`] over it, as the planning worker does, under limits like a
//! host's. A recording proxy sits between the planner and the model's
//! endpoint, so the graders read the conversation, the arguments of each call
//! and what each tool answered, as they do in the scripted tests; it forwards
//! each request body and every header but the hop-by-hop ones, and keeps only
//! the bodies, never a header. The records go to standard output as they
//! finish and to the results file; a passed repetition drops its response from
//! the file while a failed one keeps it. A run that cannot start or a
//! repetition that fails fails the test; none counts as a pass. A run that
//! stops at its time limit, which a model request that hangs causes, is run
//! again, up to three attempts in all; the record is the last attempt's, with
//! the tokens and cost of that attempt, and `attempts` in its grade counts
//! them.

use std::collections::BTreeMap;
use std::env::{self, VarError};
use std::error::Error;
use std::io::{self, Write};
use std::num::{NonZeroU32, NonZeroU64};
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use ag_evaluation::{Record, fingerprint};
use ag_harness::catalog::Pricing;
use ag_router::{EmbeddingProvider, LocalOnnxFiles, LocalOnnxProvider};
use axum::extract::State;
use axum::http::header::CONTENT_TYPE;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use futures_util::future::join_all;
use serde_json::{Value, json};
use tokio::net::TcpListener;

use crate::BoxError;
use crate::clock::{Clock, SystemClock, rfc3339};
use crate::embedding::engine::Engine;
use crate::embedding::routed::Routed;
use crate::live::{Settings, finish};
use crate::planner::answer::proposal_schema_value;
use crate::planner::choice::ModelChoice;
use crate::planner::evaluation::case::{Case, case_names, cases};
use crate::planner::evaluation::session::{Session, scene_embedding};
use crate::planner::model::{Limits, ModelPlanner};
use crate::planner::{Planner, prompt, repository, tool};

/// How many times a repetition whose run stopped at its time limit is run in
/// all; a model request that hangs costs the run its time.
const ATTEMPTS: u64 = 3;
/// The reason of a run that stopped at its time limit.
const STALLED: &str = "The planner reached its time limit";
/// The embedding setup of a run, which `run_evaluation` sets once from the
/// environment: the local model that embeds the projects' tasks and the
/// searches' queries, and whether the planner also reads the tasks nearest
/// its idea. Unset, a run is the planner as the cases ran it before.
static EMBEDDING: OnceLock<(Option<Arc<Engine>>, bool)> = OnceLock::new();
/// The checksums of the local model's files, as the self-host server pins them.
const MODEL_CHECKSUMS: &str = include_str!("../../../../../apps/ag-sync-server/model.sha256");
/// How long one request to the model's endpoint may take.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(250);

/// Returns the limits of a run: what a host gives its planner, 24 model
/// turns, 240 seconds, and half a dollar.
pub(crate) fn limits() -> Limits {
    Limits {
        context_tokens: NonZeroU64::new(128_000).unwrap_or(NonZeroU64::MIN),
        cost_micro_usd: 500_000,
        max_model_turns: NonZeroU32::new(24).unwrap_or(NonZeroU32::MIN),
        wall_time: Duration::from_secs(240),
    }
}

/// Returns the settings the environment describes, for the planner's cases.
///
/// # Errors
/// Returns what is missing or invalid before any model is called.
pub(crate) fn settings(
    environment: impl Fn(&str) -> Result<String, VarError>,
    results: &Path,
    date: &str,
) -> Result<Settings, String> {
    Settings::from_environment(environment, results, (date, "sync-planner"), &case_names())
}

/// Returns the cases `settings` selects, in the order of the full list.
pub(crate) fn selected_cases(settings: &Settings) -> Vec<Case> {
    cases()
        .into_iter()
        .filter(|case| settings.selects(case.name))
        .collect()
}

/// A recording proxy of the model's chat endpoint: it forwards each request
/// to `upstream`, answers with what comes back, and keeps the request bodies.
struct Proxy {
    client: reqwest::Client,
    requests: Mutex<Vec<Value>>,
    upstream: String,
    /// What each request's answer reported using, in order; `None` for an
    /// answer that reported nothing or never came.
    usage: Mutex<Vec<Option<Usage>>>,
}

/// The tokens one model answer reports.
#[derive(Clone, Copy)]
pub(crate) struct Usage {
    pub(crate) cached: u64,
    pub(crate) input: u64,
    pub(crate) output: u64,
}

impl Usage {
    /// Returns the usage a Chat Completions answer reports, as one JSON body
    /// or as the events of a stream, or `None` when it reports none.
    pub(crate) fn of(body: &[u8]) -> Option<Self> {
        let text = std::str::from_utf8(body).ok()?;
        let usage = serde_json::from_str::<Value>(text)
            .ok()
            .map(|answer| answer["usage"].clone())
            .or_else(|| {
                text.lines()
                    .filter_map(|line| line.strip_prefix("data:"))
                    .filter_map(|data| serde_json::from_str::<Value>(data.trim()).ok())
                    .map(|event| event["usage"].clone())
                    .rfind(|usage| !usage.is_null())
            })?;
        let count = |value: &Value| value.as_u64().unwrap_or(0);

        Some(Self {
            cached: usage["prompt_cache_hit_tokens"]
                .as_u64()
                .unwrap_or_else(|| count(&usage["prompt_tokens_details"]["cached_tokens"])),
            input: usage["prompt_tokens"].as_u64()?,
            output: count(&usage["completion_tokens"]),
        })
    }
}

impl Proxy {
    /// Serves the proxy on a local port and returns it with its base URL.
    async fn serve(upstream: &str) -> std::io::Result<(Arc<Self>, String)> {
        let proxy = Arc::new(Self {
            client: reqwest::Client::builder()
                .timeout(REQUEST_TIMEOUT)
                .build()
                .unwrap_or_default(),
            requests: Mutex::new(Vec::new()),
            upstream: upstream.trim_end_matches('/').to_owned(),
            usage: Mutex::new(Vec::new()),
        });
        let app = Router::new()
            .route("/chat/completions", post(forward))
            .with_state(Arc::clone(&proxy));
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        tokio::spawn(async move {
            // The proxy runs until the run ends; its error has no reader.
            let _ = axum::serve(listener, app).await;
        });

        Ok((proxy, format!("http://{address}")))
    }

    /// Keeps what the answer of one request used.
    fn record_usage(&self, usage: Option<Usage>) {
        self.usage
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(usage);
    }

    /// Returns what each answer used, or `None` unless every request's
    /// answer reported its own.
    fn tokens(&self) -> Option<Vec<Usage>> {
        let usage = self.usage.lock().unwrap_or_else(PoisonError::into_inner);

        usage
            .iter()
            .copied()
            .collect::<Option<Vec<_>>>()
            .filter(|usage| !usage.is_empty())
    }

    /// Returns the request bodies, in order.
    fn requests(&self) -> Vec<Value> {
        self.requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

/// Forwards one chat request. The headers go to the upstream and nowhere
/// else; a failure answers a fixed text that holds none of them.
async fn forward(
    State(proxy): State<Arc<Proxy>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    proxy
        .requests
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(body.clone());
    let mut request = proxy
        .client
        .post(format!("{}/chat/completions", proxy.upstream))
        .json(&body);
    for (name, value) in &headers {
        if !matches!(
            name.as_str(),
            "host" | "content-length" | "content-type" | "transfer-encoding" | "connection"
        ) {
            request = request.header(name.clone(), value.clone());
        }
    }
    let Ok(answer) = request.send().await else {
        proxy.record_usage(None);

        return (
            StatusCode::BAD_GATEWAY,
            "the model's endpoint did not answer",
        )
            .into_response();
    };
    let status = answer.status();
    let content_type: Option<HeaderValue> = answer.headers().get(CONTENT_TYPE).cloned();
    let Ok(bytes) = answer.bytes().await else {
        proxy.record_usage(None);

        return (
            StatusCode::BAD_GATEWAY,
            "the model's endpoint did not answer",
        )
            .into_response();
    };
    proxy.record_usage(Usage::of(&bytes));
    let mut response = (status, bytes).into_response();
    if let Some(content_type) = content_type {
        response.headers_mut().insert(CONTENT_TYPE, content_type);
    }

    response
}

/// What one planning run left: the session to grade, and the text and
/// fingerprint of what the model read.
struct Run {
    fingerprint: String,
    model_turns: u64,
    prompt: String,
    session: Session,
    /// What each model answer reported using, when every one did.
    tokens: Option<Vec<Usage>>,
}

/// Plans `case`'s idea on `choice` through the model API at `upstream`, in a
/// project seeded for the case.
async fn plan(
    case: &Case,
    (choice, key, upstream, limits): (&ModelChoice, &str, &str, Limits),
) -> Result<Run, BoxError> {
    let (engine, neighbors) = EMBEDDING.get().cloned().unwrap_or_default();
    let scene = scene_embedding(case, engine).await?;
    let (proxy, base_url) = Proxy::serve(upstream).await?;
    let mut planner = ModelPlanner::new(
        key.to_owned(),
        Some(&base_url),
        choice,
        Arc::clone(&scene.harness.service),
        limits,
    )?;
    // A case with trees plans with the repository tools and the prompt that
    // names them, over the adapter that serves the trees.
    let adapter = scene.adapter();
    if let Some(adapter) = &adapter {
        planner = planner.with_snapshots(Arc::clone(adapter));
    }
    if neighbors {
        planner = planner.with_neighbors();
    }
    let result = planner.plan(scene.input()).await;
    let requests = proxy.requests();
    // The first message the model read: the guide, any neighbors, the idea.
    let prompt = requests
        .first()
        .and_then(|request| request["messages"].as_array())
        .and_then(|messages| messages.iter().find(|message| message["role"] == "user"))
        .and_then(|message| message["content"].as_str())
        .map_or_else(
            || {
                if adapter.is_some() {
                    prompt::render_with_repositories(&scene.idea)
                } else {
                    prompt::render(&scene.idea)
                }
            },
            str::to_owned,
        );

    Ok(Run {
        fingerprint: fingerprint(&[&prompt, &instructions(adapter.is_some())]),
        model_turns: u64::try_from(requests.len()).unwrap_or(u64::MAX),
        prompt,
        session: Session {
            requests,
            result,
            world: scene.world,
        },
        tokens: proxy.tokens(),
    })
}

/// Returns the text of the tools and the output schema the model reads, so a
/// change to either changes the fingerprint of every case.
fn instructions(reading: bool) -> String {
    let mut definitions: Vec<_> = tool::Kind::ALL.into_iter().map(tool::definition).collect();
    if reading {
        definitions.extend(
            crate::snapshot::tool::Kind::ALL
                .into_iter()
                .map(repository::definition),
        );
    }
    let mut text = String::new();
    for definition in definitions {
        for part in [
            definition.name.to_owned(),
            definition.description.to_owned(),
            definition.parameters.to_string(),
        ] {
            text.push_str(&part);
            text.push('\n');
        }
    }
    text.push_str(&proposal_schema_value().to_string());

    text
}

/// Returns the grade a record stores: whether the session passed, what failed,
/// and the tools it called.
fn grade(case: &Case, run: &Run, pricing: Option<Pricing>) -> Value {
    let failures = (case.grade)(&run.session);
    let mut calls: BTreeMap<String, u64> = BTreeMap::new();
    for name in run.session.called() {
        *calls.entry(name).or_insert(0) += 1;
    }

    json!({
        "cost_micro_usd": run
            .tokens
            .as_deref()
            .zip(pricing)
            .map(|(usage, pricing)| cost(usage, pricing)),
        "failures": failures,
        "model_turns": run.model_turns,
        "success": failures.is_empty(),
        "tool_calls": calls,
    })
}

/// Plans repetition `repetition` of `case` and returns its record.
async fn repeat(
    settings: &Settings,
    case: &Case,
    repetition: usize,
    model: (&ModelChoice, &str, &str, Limits),
) -> Record {
    let mut attempts = 0;
    let (started, planned) = loop {
        let started = Instant::now();
        let planned = plan(case, model).await;
        attempts += 1;
        let stalled = planned.as_ref().is_ok_and(|run| {
            run.session
                .result
                .as_ref()
                .is_err_and(|failure| failure.reason == STALLED)
        });
        if attempts == ATTEMPTS || !stalled {
            break (started, planned);
        }
    };
    let mut record = settings.record(case.name, repetition);
    match planned {
        Ok(run) => {
            record.case_fingerprint = Some(run.fingerprint.clone());
            let mut grade = grade(case, &run, settings.provider.pricing(&settings.model));
            grade["attempts"] = json!(attempts);
            record.grade = Some(grade);
            record.input_tokens = run
                .tokens
                .as_ref()
                .map(|usage| usage.iter().map(|answer| answer.input).sum());
            record.output_tokens = run
                .tokens
                .as_ref()
                .map(|usage| usage.iter().map(|answer| answer.output).sum());
            record.response = Some(match &run.session.result {
                Ok(proposal) => json!({ "proposal": proposal }),
                Err(failure) => json!({ "failure": failure.reason }),
            });
            record.error = run
                .session
                .result
                .as_ref()
                .err()
                .map(|failure| failure.reason.clone());
            record.tool_calls = Some(u64::try_from(run.session.called().len()).unwrap_or(u64::MAX));
            record.task_prompt = run.prompt;
        }
        Err(error) => record.error = Some(format!("the run could not start: {error}")),
    }
    record.latency_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);

    record
}

/// Returns what the requests of `usage` cost at the list prices `pricing`, in
/// micro-USD. Each request is priced as the harness prices it: its prompt
/// picks the price tier, its cached tokens cost the cache-read price, and its
/// total rounds to the nearest micro-USD.
pub(crate) fn cost(usage: &[Usage], pricing: Pricing) -> u64 {
    usage
        .iter()
        .map(|answer| {
            let pricing = pricing.for_prompt(answer.input);
            let uncached = answer.input.saturating_sub(answer.cached);
            let scaled = u128::from(uncached) * u128::from(pricing.input_per_mtok_micro_usd())
                + u128::from(answer.cached) * u128::from(pricing.cache_read_per_mtok_micro_usd())
                + u128::from(answer.output) * u128::from(pricing.output_per_mtok_micro_usd());

            u64::try_from((scaled + 500_000) / 1_000_000).unwrap_or(u64::MAX)
        })
        .fold(0, u64::saturating_add)
}

/// Runs every selected case `settings.repetitions` times on `choice` with
/// `key` against the model API at `upstream`, `settings.parallel` repetitions
/// of a case side by side, writing their records to `out` as they finish, and
/// returns them in the order of the cases and repetitions. Every repetition
/// has a project of its own.
///
/// # Errors
/// Returns the error that stops the writing of a record.
pub(crate) async fn evaluate(
    settings: &Settings,
    model: (&ModelChoice, &str, &str, Limits),
    out: &mut impl Write,
) -> Result<Vec<Record>, Box<dyn Error>> {
    let mut records = Vec::new();
    for case in selected_cases(settings) {
        for group in settings.groups() {
            let repeated = group
                .into_iter()
                .map(|repetition| repeat(settings, &case, repetition, model));
            for record in join_all(repeated).await {
                writeln!(out, "{}", record.to_line()?)?;
                records.push(record);
            }
        }
    }

    Ok(records)
}

/// Runs the live evaluation the variables of `environment` describe: every
/// selected case repeated on the named model, the records on `out` and in the
/// results file, and the comparison with the baseline on `err`.
///
/// `base_url` replaces the model's endpoint, which only a test does.
///
/// # Errors
/// Returns why the run could not start, or the repetitions that failed after
/// every record was written.
pub(crate) async fn run_evaluation(
    environment: impl Fn(&str) -> Result<String, VarError>,
    base_url: Option<&str>,
    results: &Path,
    date: &str,
    out: &mut impl Write,
    err: &mut impl Write,
) -> Result<(), Box<dyn Error>> {
    let settings = settings(&environment, results, date)?;
    let choice: ModelChoice = format!("{}/{}", settings.provider, settings.model).parse()?;
    let key_variable = settings.provider.api_key_environment();
    let key = environment(key_variable)
        .ok()
        .filter(|key| !key.trim().is_empty())
        .ok_or_else(|| format!("set {key_variable}"))?;
    let upstream = base_url
        .map(str::to_owned)
        .or_else(|| {
            environment(settings.provider.base_url_environment())
                .ok()
                .filter(|url| !url.trim().is_empty())
        })
        .or_else(|| settings.provider.default_base_url().map(str::to_owned))
        .ok_or("the provider has no endpoint of its own: set its base-URL variable")?;

    let engine = match environment("AGENTTY_EVAL_EMBEDDING_DIR")
        .ok()
        .filter(|directory| !directory.trim().is_empty())
    {
        Some(directory) => Some(load_engine(Path::new(&directory))?),
        None => None,
    };
    let neighbors = engine.is_some()
        && environment("AGENTTY_EVAL_RETRIEVAL").is_ok_and(|setting| setting == "on");
    // A second run in the process keeps the first's setup.
    let _ = EMBEDDING.set((engine, neighbors));

    let records = evaluate(&settings, (&choice, &key, &upstream, limits()), out).await?;

    finish(&settings, &records, err)
}

/// Loads the local embedding model in `directory`, checked against the
/// checksums the self-host server pins.
///
/// # Errors
/// Returns why the model's files do not load.
fn load_engine(directory: &Path) -> Result<Arc<Engine>, Box<dyn Error>> {
    let checksum = |file: &str| {
        MODEL_CHECKSUMS
            .lines()
            .filter_map(|line| line.split_once(char::is_whitespace))
            .find(|(_, name)| name.trim() == file)
            .map_or_default(|(digest, _)| digest.to_owned())
    };
    let files = LocalOnnxFiles::new(
        directory,
        checksum("onnx/model_int8.onnx"),
        checksum("tokenizer.json"),
    );
    let provider = LocalOnnxProvider::mxbai_embed_xsmall_v1_int8(&files)
        .map_err(|error| format!("the embedding model did not load: {error}"))?;
    let stored = provider.model().stable_id();

    Ok(Arc::new(Engine::new(Arc::new(Routed::new(
        Arc::new(provider),
        stored,
    )))))
}

/// Plans the cases on the model the environment names. It calls a live model,
/// so it runs only when ignored tests are selected.
#[tokio::test]
#[ignore = "calls a live model; run it with the AGENTTY_EVAL_* variables its module documentation \
            lists"]
async fn live_sync_planner_evaluation() -> Result<(), Box<dyn Error>> {
    // Arrange
    let results = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../evaluations/results");
    let stamp = rfc3339(SystemClock.now_ms());
    let date = stamp.split('T').next().unwrap_or_default();

    // Act
    let outcome = run_evaluation(
        |name| env::var(name),
        None,
        &results,
        date,
        &mut io::stdout().lock(),
        &mut io::stderr().lock(),
    )
    .await;

    // Assert
    outcome
}
