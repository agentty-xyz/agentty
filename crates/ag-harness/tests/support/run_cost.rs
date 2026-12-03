//! Run cost in micro-USD and per-turn usage: request costs that sum to the
//! run's cost, catalog list prices and host overrides, unpriced and switched
//! models, requests that fail with provider-reported usage, session totals
//! that survive a SQLite resume, older turns read from their stored outcome.

use std::error::Error;
#[cfg(feature = "providers-anthropic")]
use std::fmt::Write as _;
use std::future::poll_fn;
#[cfg(feature = "sqlite")]
use std::num::NonZeroU32;
use std::pin::Pin;
use std::sync::Arc;

#[cfg(feature = "providers-anthropic")]
use ag_harness::RunOutput;
use ag_harness::catalog::{ModelSpec, Pricing, PricingSource};
#[cfg(feature = "providers-anthropic")]
use ag_harness::model::ModelClient;
use ag_harness::model::{
    CompletionMetadata, CompletionUsage, ModelCapabilities, ModelCompletion, ModelMessage,
    ModelRegistry, ModelRequest, ModelResponse,
};
#[cfg(feature = "providers-openai")]
use ag_harness::provider::{GPT_6_LUNA, ModelProvider};
#[cfg(feature = "providers-anthropic")]
use ag_harness::provider::{ProviderSpec, WireProtocol};
use ag_harness::recovery::ExecutionIdentity;
use ag_harness::store::MemoryStore;
use ag_harness::tool::ToolCall;
#[cfg(feature = "sqlite")]
use ag_harness::transcript::TurnStatus;
use ag_harness::{
    Cost, EventStream, Harness, Model, ModelCatalog, ModelError, OutputSchema, Role, Run, RunEvent,
    RunEventKind, RunOutcome, RunRequest, TurnRange,
};
#[cfg(feature = "sqlite")]
use ag_harness::{ErrorKind, LimitKind, RunLimits};
use async_trait::async_trait;
use futures_core::Stream;
use serde_json::json;
#[cfg(feature = "sqlite")]
use tempfile::tempdir;
#[cfg(feature = "providers-anthropic")]
use wiremock::matchers::method;
#[cfg(feature = "providers-anthropic")]
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::context_budget_fixture::unbounded_context_budget;
use crate::model_profile_fixture::unbounded_model_profile;

/// Cost of one [`PricedModel`] request under [`host_pricing`]: 800 uncached
/// input tokens at $3, the 400 cache writes among them included, 200 cached
/// at $0.30, and 100 output tokens at $15 per million tokens.
const REQUEST_MICRO_USD: u64 = 2_400 + 60 + 1_500;

/// Catalog key of [`PricedModel`] in [`priced_harness`].
const PRICED: &str = "host/priced";

/// Answers `{"answer": <prompt>}`, first calling `read` for the prompt
/// `tool`. Every response reports 1,000 input tokens, 200 of them read from
/// and 400 written to the cache, and 100 output tokens, 40 of them
/// reasoning.
struct PricedModel;

#[async_trait]
impl Model for PricedModel {
    async fn complete(&self, request: ModelRequest) -> Result<ModelCompletion, ModelError> {
        let answered = matches!(
            request.messages().last(),
            Some(ModelMessage::ToolResult { .. })
        );
        let response = if request.prompt() == "tool" && !answered {
            ModelResponse::ToolCall(ToolCall::from_json(
                "read-1".into(),
                "read",
                r#"{"path":"a.txt"}"#,
                None,
            )?)
        } else {
            ModelResponse::Output(json!({"answer": request.prompt()}))
        };
        let usage = CompletionUsage::default()
            .with_cache_hit_tokens(Some(200))
            .with_cache_write_tokens(Some(400))
            .with_input_tokens(Some(1_000))
            .with_output_tokens(Some(100))
            .with_reasoning_tokens(Some(40));

        Ok(ModelCompletion::new(
            CompletionMetadata::new("stop").with_usage(Some(usage)),
            response,
        ))
    }
}

fn answer_schema() -> Result<OutputSchema, Box<dyn Error>> {
    Ok(OutputSchema::new(json!({
        "type": "object",
        "properties": {"answer": {"type": "string"}},
        "required": ["answer"]
    }))?)
}

/// Returns negotiated host prices with a cache discount.
fn host_pricing() -> Pricing {
    Pricing::new(3_000_000, 15_000_000).with_cache_read(300_000)
}

/// Returns a harness whose catalog prices [`PricedModel`] with
/// [`host_pricing`].
fn priced_harness() -> Result<Harness, Box<dyn Error>> {
    let catalog = ModelCatalog::builder()
        .model(
            ModelSpec::new(PRICED)
                .with_profile(unbounded_model_profile())
                .with_pricing(host_pricing()),
            Arc::new(PricedModel),
        )
        .assign(Role::SMART, [PRICED])
        .build()?;

    Ok(Harness::builder().catalog(Arc::new(catalog)).build()?)
}

/// Returns the micro-USD and source of `cost`.
fn priced(cost: Option<Cost>) -> Option<(u64, PricingSource)> {
    cost.map(|cost| (cost.micro_usd, cost.pricing))
}

/// Runs `run` to its outcome while reading every event of its stream.
async fn streamed(run: Run) -> (Vec<RunEvent>, RunOutcome) {
    let (stream, handle) = run.into_parts();

    tokio::join!(drain(stream), handle.outcome())
}

async fn drain(mut stream: EventStream) -> Vec<RunEvent> {
    let mut events = Vec::new();
    while let Some(event) = poll_fn(|context| Pin::new(&mut stream).poll_next(context)).await {
        events.push(event);
    }

    events
}

#[tokio::test]
async fn priced_run_streams_request_costs_that_sum_to_its_recorded_cost()
-> Result<(), Box<dyn Error>> {
    // Arrange
    let harness = priced_harness()?.store(Arc::new(MemoryStore::new()));
    let session = harness.session("priced", answer_schema()?).create().await?;

    // Act
    let (events, outcome) = streamed(session.run(RunRequest::new("tool"))).await;
    let transcript = session.transcript(TurnRange::All).await?;
    let totals = session.usage().await?;

    // Assert
    assert!(outcome.result.is_ok());
    let requests: Vec<_> = events
        .iter()
        .filter_map(|event| match &event.kind {
            RunEventKind::ModelRequestCompleted { cost, usage, .. } => {
                Some((priced(*cost), *usage))
            }
            _ => None,
        })
        .collect();
    let host = PricingSource::Host;
    assert_eq!(
        requests.iter().map(|(cost, _)| *cost).collect::<Vec<_>>(),
        [
            Some((REQUEST_MICRO_USD, host)),
            Some((REQUEST_MICRO_USD, host))
        ]
    );
    assert_eq!(
        requests
            .iter()
            .map(|(_, usage)| usage.reasoning)
            .sum::<u64>(),
        80
    );
    let run_cost = Some((2 * REQUEST_MICRO_USD, host));
    assert_eq!(priced(outcome.cost), run_cost);
    let Some(RunEventKind::Completed(summary)) = events.last().map(|event| &event.kind) else {
        return Err("the last event must be `Completed`".into());
    };
    assert_eq!(priced(summary.cost), run_cost);
    assert_eq!(priced(transcript[0].cost), run_cost);
    assert_eq!(transcript[0].usage, Some(outcome.usage));
    assert_eq!(
        (totals.turns, totals.unknown_turns, totals.unpriced_turns),
        (1, 0, 0)
    );
    assert_eq!(priced(totals.cost), run_cost);
    assert_eq!(totals.usage, outcome.usage);

    Ok(())
}

/// Starts an Anthropic Messages server that streams a response cut off at
/// its output-token limit after 1,000 input and 4,096 output tokens.
#[cfg(feature = "providers-anthropic")]
async fn max_tokens_server() -> MockServer {
    let server = MockServer::start().await;
    let events = [
        json!({"type": "message_start", "message": {"id": "msg_1", "model": "claude",
            "content": [], "usage": {"input_tokens": 1_000, "output_tokens": 1}}}),
        json!({"type": "content_block_start", "index": 0,
            "content_block": {"type": "text", "text": ""}}),
        json!({"type": "content_block_delta", "index": 0,
            "delta": {"type": "text_delta", "text": "{\"answer\": \"unfinish"}}),
        json!({"type": "content_block_stop", "index": 0}),
        json!({"type": "message_delta", "delta": {"stop_reason": "max_tokens"},
            "usage": {"output_tokens": 4_096}}),
        json!({"type": "message_stop"}),
    ];
    let mut body = String::new();
    for event in events {
        let kind = event["type"].as_str().unwrap_or_default();
        let _ = write!(body, "event: {kind}\ndata: {event}\n\n");
    }
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(body, "text/event-stream"))
        .mount(&server)
        .await;

    server
}

#[cfg(feature = "providers-anthropic")]
#[tokio::test]
async fn responses_still_cut_off_after_two_continuations_end_incomplete_with_their_usage()
-> Result<(), Box<dyn Error>> {
    // Arrange
    let server = max_tokens_server().await;
    let spec = ProviderSpec::new(
        "claude-gateway",
        WireProtocol::AnthropicMessages,
        format!("{}/v1", server.uri()),
    )
    .for_model("claude");
    let catalog = ModelCatalog::builder()
        .model(
            ModelSpec::new(PRICED)
                .with_profile(unbounded_model_profile())
                .with_pricing(host_pricing()),
            Arc::new(ModelClient::from_spec(spec)?),
        )
        .assign(Role::SMART, [PRICED])
        .build()?;
    let harness = Harness::builder()
        .catalog(Arc::new(catalog))
        .build()?
        .store(Arc::new(MemoryStore::new()));
    let session = harness
        .session("cut-off", answer_schema()?)
        .create()
        .await?;

    // Act
    let (events, outcome) = streamed(session.run(RunRequest::new("plain"))).await;
    let transcript = session.transcript(TurnRange::All).await?;
    let totals = session.usage().await?;

    // Assert
    assert_eq!(
        outcome.result.as_ref().ok(),
        Some(&RunOutput::Incomplete(
            "{\"answer\": \"unfinish".to_string()
        ))
    );
    assert_eq!(outcome.report.output_continuations(), 2);
    assert!(outcome.report.output_incomplete());
    assert_eq!((outcome.usage.input, outcome.usage.output), (3_000, 12_288));
    assert_eq!(outcome.usage.unreported_requests, 0);
    // 1,000 input tokens at $3 and 4,096 output tokens at $15 per million,
    // for each of the three requests.
    let request_cost = 3_000 + 61_440;
    let cost = Some((3 * request_cost, PricingSource::Host));
    assert_eq!(priced(outcome.cost), cost);
    let finish_reasons: Vec<_> = outcome
        .report
        .model_requests()
        .iter()
        .map(|request| request.completion().map(CompletionMetadata::finish_reason))
        .collect();
    assert_eq!(finish_reasons, [Some("max_tokens"); 3]);
    let streamed_costs: Vec<_> = events
        .iter()
        .filter_map(|event| match &event.kind {
            RunEventKind::ModelRequestCompleted { cost, .. } => Some(priced(*cost)),
            _ => None,
        })
        .collect();
    assert_eq!(
        streamed_costs,
        [Some((request_cost, PricingSource::Host)); 3]
    );
    let continued = server
        .received_requests()
        .await
        .and_then(|requests| requests.get(1).map(|request| request.body.clone()))
        .ok_or("the turn must continue")?;
    let continued = String::from_utf8(continued)?;
    assert!(continued.contains("unfinish"), "{continued}");
    assert!(continued.contains("hit the output limit"), "{continued}");
    assert_eq!(transcript[0].usage, Some(outcome.usage));
    assert_eq!(priced(transcript[0].cost), cost);
    assert_eq!(totals.usage, outcome.usage);
    assert_eq!(priced(totals.cost), cost);

    Ok(())
}

#[cfg(feature = "providers-openai")]
#[tokio::test]
async fn catalog_models_bill_at_list_prices_unless_the_host_overrides_them()
-> Result<(), Box<dyn Error>> {
    // Arrange
    let spec = ModelProvider::OpenAi
        .model_spec(GPT_6_LUNA)
        .ok_or("a built-in model")?
        .with_profile(unbounded_model_profile());
    let id = spec.id().clone();
    let catalog = |negotiated: Option<Pricing>| {
        let mut builder = ModelCatalog::builder()
            .model(spec.clone(), Arc::new(PricedModel))
            .assign(Role::SMART, [id.clone()]);
        if let Some(pricing) = negotiated {
            builder = builder.pricing(id.clone(), pricing);
        }

        builder.build().map(Arc::new)
    };
    let listed = Harness::builder().catalog(catalog(None)?).build()?;
    let negotiated = Harness::builder()
        .catalog(catalog(Some(Pricing::new(1_000_000, 0)))?)
        .build()?;

    // Act
    let at_list = listed
        .run(RunRequest::new("plain").output(answer_schema()?))
        .await;
    let overridden = negotiated
        .run(RunRequest::new("plain").output(answer_schema()?))
        .await;

    // Assert
    // GPT-6 Luna lists $0.10 input, $0.01 cached input, $0.125 for a
    // 30-minute cache write, and $0.50 output per million tokens: 400
    // ordinary input tokens bill 40 micro-USD, the 200 cached ones 2, the
    // 400 written ones 50, and 100 output tokens 50.
    assert_eq!(
        priced(at_list.cost),
        Some((40 + 2 + 50 + 50, PricingSource::BuiltIn))
    );
    assert_eq!(
        priced(overridden.cost),
        Some((1_000, PricingSource::Host)),
        "cached input falls back to the input price"
    );

    Ok(())
}

#[tokio::test]
async fn unpriced_model_records_usage_without_cost() -> Result<(), Box<dyn Error>> {
    // Arrange
    let harness =
        Harness::new(PricedModel, unbounded_context_budget()).store(Arc::new(MemoryStore::new()));
    let session = harness
        .session("unpriced", answer_schema()?)
        .create()
        .await?;

    // Act
    let (events, outcome) = streamed(session.run(RunRequest::new("plain"))).await;
    let transcript = session.transcript(TurnRange::All).await?;
    let totals = session.usage().await?;

    // Assert
    assert_eq!(outcome.cost, None);
    assert!(events.iter().all(|event| match &event.kind {
        RunEventKind::ModelRequestCompleted { cost, .. } => cost.is_none(),
        RunEventKind::Completed(summary) => summary.cost.is_none(),
        _ => true,
    }));
    assert_eq!(transcript[0].cost, None);
    assert_eq!(transcript[0].usage, Some(outcome.usage));
    assert_eq!((totals.turns, totals.unpriced_turns), (1, 1));
    assert_eq!(
        totals.cost, None,
        "an unpriced session has no cost, not zero"
    );
    assert_eq!(totals.usage.input, 1_000);

    Ok(())
}

/// Answers `{"answer": <prompt>}` and reports, with its usage, that its
/// endpoint charged 860 micro-USD for the response.
struct ChargingModel;

#[async_trait]
impl Model for ChargingModel {
    async fn complete(&self, request: ModelRequest) -> Result<ModelCompletion, ModelError> {
        let usage = CompletionUsage::default()
            .with_cost_micro_usd(Some(860))
            .with_input_tokens(Some(1_000))
            .with_output_tokens(Some(100));

        Ok(ModelCompletion::new(
            CompletionMetadata::new("stop").with_usage(Some(usage)),
            ModelResponse::Output(json!({"answer": request.prompt()})),
        ))
    }
}

#[tokio::test]
async fn an_endpoint_reported_cost_prices_an_unpriced_model_and_never_replaces_catalog_prices()
-> Result<(), Box<dyn Error>> {
    // Arrange
    let unpriced =
        Harness::new(ChargingModel, unbounded_context_budget()).store(Arc::new(MemoryStore::new()));
    let catalog = ModelCatalog::builder()
        .model(
            ModelSpec::new(PRICED)
                .with_profile(unbounded_model_profile())
                .with_pricing(host_pricing()),
            Arc::new(ChargingModel),
        )
        .assign(Role::SMART, [PRICED])
        .build()?;
    let cataloged = Harness::builder()
        .catalog(Arc::new(catalog))
        .build()?
        .store(Arc::new(MemoryStore::new()));
    // The cataloged model bills 1,000 input tokens at $3 and 100 output
    // tokens at $15 per million, whatever its endpoint reported.
    let cases = [
        (unpriced, (860, PricingSource::Endpoint)),
        (cataloged, (3_000 + 1_500, PricingSource::Host)),
    ];

    for (harness, (micro_usd, source)) in cases {
        let reported = Some((micro_usd, source));
        let session = harness
            .session("charged", answer_schema()?)
            .create()
            .await?;

        // Act
        let (events, outcome) = streamed(session.run(RunRequest::new("one"))).await;
        let second = session.run(RunRequest::new("two")).await;
        let transcript = session.transcript(TurnRange::All).await?;
        let totals = session.usage().await?;

        // Assert
        let request_costs: Vec<_> = events
            .iter()
            .filter_map(|event| match &event.kind {
                RunEventKind::ModelRequestCompleted { cost, .. } => Some(priced(*cost)),
                _ => None,
            })
            .collect();
        assert_eq!(request_costs, [reported]);
        assert_eq!(priced(outcome.cost), reported);
        assert_eq!(priced(second.cost), reported);
        assert_eq!(priced(transcript[0].cost), reported);
        assert_eq!((totals.turns, totals.unpriced_turns), (2, 0));
        assert_eq!(priced(totals.cost), Some((2 * micro_usd, source)));
    }

    Ok(())
}

#[tokio::test]
async fn switching_to_a_registered_model_stops_pricing_later_runs() -> Result<(), Box<dyn Error>> {
    // Arrange
    let mut registry = ModelRegistry::new();
    registry.register(
        ExecutionIdentity::new("registered", "1")?,
        PricedModel,
        ModelCapabilities::new(unbounded_model_profile()).with_tool_calls(true),
    )?;
    let harness = priced_harness()?.store(Arc::new(MemoryStore::new()));
    let mut session = harness
        .session("switched", answer_schema()?)
        .create()
        .await?;
    let before = session.run(RunRequest::new("plain")).await;

    // Act
    session.switch_model(&registry, "registered").await?;
    let (events, after) = streamed(session.run(RunRequest::new("plain"))).await;
    let transcript = session.transcript(TurnRange::All).await?;
    let totals = session.usage().await?;

    // Assert
    assert!(before.cost.is_some());
    assert!(after.result.is_ok());
    assert_eq!(after.cost, None);
    assert!(events.iter().all(|event| match &event.kind {
        RunEventKind::ModelRequestCompleted { cost, .. } => cost.is_none(),
        _ => true,
    }));
    assert_eq!(
        transcript.iter().map(|turn| turn.cost).collect::<Vec<_>>(),
        [before.cost, None]
    );
    assert_eq!((totals.turns, totals.unpriced_turns), (2, 1));
    assert_eq!(priced(totals.cost), priced(before.cost));

    Ok(())
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn sqlite_usage_totals_cover_limit_stopped_turns_and_survive_resume()
-> Result<(), Box<dyn Error>> {
    // Arrange
    let directory = tempdir()?;
    let database = directory.path().join("sessions.sqlite");
    let session = priced_harness()?
        .database(&database)
        .session("durable", answer_schema()?)
        .create()
        .await?;
    let completed = session.run(RunRequest::new("plain")).await;
    let one_request = RunLimits::default().with_max_model_requests(NonZeroU32::MIN);
    let stopped = session
        .run(RunRequest::new("tool").limits(one_request))
        .await;
    let before = session.usage().await?;
    drop(session);

    // Act
    let resumed = priced_harness()?
        .database(&database)
        .resume("durable")
        .await?;
    let after = resumed.usage().await?;
    let transcript = resumed.transcript(TurnRange::All).await?;

    // Assert
    assert!(completed.result.is_ok());
    assert_eq!(
        stopped.result.map_err(|error| error.kind()).err(),
        Some(ErrorKind::BudgetExhausted(LimitKind::ModelRequests))
    );
    assert_eq!(after, before);
    assert_eq!((after.turns, after.unknown_turns), (2, 0));
    assert_eq!(
        priced(after.cost),
        Some((2 * REQUEST_MICRO_USD, PricingSource::Host))
    );
    assert_eq!(after.usage.input, 2_000);
    assert_eq!(transcript[1].status, TurnStatus::Failed);
    assert_eq!(
        priced(transcript[1].cost),
        Some((REQUEST_MICRO_USD, PricingSource::Host)),
        "a limit-stopped turn keeps the cost of its completed request"
    );

    Ok(())
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn sqlite_turns_without_recorded_usage_read_their_stored_outcome()
-> Result<(), Box<dyn Error>> {
    // Arrange
    let directory = tempdir()?;
    let database = directory.path().join("sessions.sqlite");
    let mut session = priced_harness()?
        .execution_identity(ExecutionIdentity::new("priced", "1")?)
        .database(&database)
        .session("older", answer_schema()?)
        .create()
        .await?;
    let outcome = session.turn("plain").host_id("request").await?;
    session.run(RunRequest::new("plain")).await.result?;
    // Turns stored before migration 016 have no usage record; only the
    // host-request turn kept its outcome.
    let pool = sqlx::SqlitePool::connect_with(
        sqlx::sqlite::SqliteConnectOptions::new().filename(&database),
    )
    .await?;
    sqlx::query("UPDATE session_turn SET usage = NULL")
        .execute(&pool)
        .await?;

    // Act
    let transcript = session.transcript(TurnRange::All).await?;
    let totals = session.usage().await?;

    // Assert
    assert_eq!(
        transcript
            .iter()
            .map(|turn| (turn.usage.map(|usage| usage.input), turn.cost))
            .collect::<Vec<_>>(),
        [(Some(1_000), None), (None, None)]
    );
    assert_eq!(outcome.report().model_requests().len(), 1);
    assert_eq!(
        (totals.turns, totals.unknown_turns, totals.unpriced_turns),
        (2, 1, 1)
    );
    assert_eq!(totals.usage.input, 1_000);
    assert_eq!(totals.cost, None);

    Ok(())
}
