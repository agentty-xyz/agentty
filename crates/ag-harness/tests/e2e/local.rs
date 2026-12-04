//! Live loop checks against a local OpenAI-compatible server, such as
//! Ollama, which need no paid provider.
//!
//! They run only when `AG_LIVE_PROVIDERS` names `local`, and print a
//! `result=skipped` line instead of failing when no server answers the probe
//! or it does not serve the model. They check that the loop works on a small
//! open model, not how well that model reasons.

use std::time::Instant;

use ag_harness::provider::{LocalServerKind, ModelProvider};
use ag_harness::turn::ToolActivity;
use ag_harness::{Harness, ToolSet};

use crate::context_budget_fixture::unbounded_context_budget;
use crate::features::{Provider, Report, answer, answer_schema, notes_repository, rounds};
use crate::{DynError, greeting};

/// Environment variable naming the model the local server serves.
const MODEL_ENV: &str = "OPENAI_COMPATIBLE_MODEL";
/// Model the checks run on unless [`MODEL_ENV`] names another: a small Ollama
/// model that supports tool calls.
const DEFAULT_MODEL: &str = "qwen3:4b";
/// Environment variable naming the server's OpenAI-compatible base URL.
const BASE_URL_ENV: &str = "OPENAI_COMPATIBLE_BASE_URL";
/// The one case that sends no tools, so it also runs on a model without
/// tool support.
const PLAIN_ANSWER_CASE: &str = "local_plain_answer";

/// Feature cases the local entry sits out, each with the printed reason: their
/// assertions need a strong model, a large or enforced context window, or
/// image input, none of which a small local model promises.
const EXCLUDED_CASES: [(&str, &str); 10] = [
    (
        "model_switch",
        "it requires a code recalled across three turns and two model switches",
    ),
    (
        "bash_native",
        "it requires exactly one verbatim command per step, which a small model does not run",
    ),
    (
        "bash_unsandboxed",
        "it requires exactly one verbatim command per step, which a small model does not run",
    ),
    (
        "context_budget",
        "its budget of two turns is sized to hosted token counts and needs exact recall",
    ),
    (
        "compaction",
        "it requires the model's summary to keep every fact",
    ),
    (
        "long_tool_loop",
        "it requires nine ordered reads recalled through elided results",
    ),
    (
        "context_overflow_classification",
        "a local server may truncate oversized input instead of rejecting it",
    ),
    (
        "context_overflow_recovery",
        "a local server may truncate oversized input instead of rejecting it",
    ),
    (
        "estimate_margin_near_window",
        "it measures a fitted estimator against a hosted model's declared window",
    ),
    ("image_recovery", "it requires image input"),
];

/// Returns why the local entry does not run `case`, or `None` when it runs:
/// the case is excluded, no server answers the probe, an Ollama address
/// lacks its `/v1` path, or the server does not serve the model or reports
/// that the model cannot call the tools the case sends.
///
/// # Errors
/// Returns an error for a server address that is not valid Unicode.
pub(crate) async fn skip_reason(case: &str) -> Result<Option<String>, DynError> {
    if let Some((_, reason)) = EXCLUDED_CASES.iter().find(|(name, _)| *name == case) {
        return Ok(Some(format!("excluded for local models: {reason}")));
    }
    let server = ModelProvider::OpenAiCompatible
        .local_server(|name| std::env::var(name))?
        .ok_or("the OpenAI-compatible provider has no local server")?;
    let inventory = match server.inventory().await {
        Ok(inventory) => inventory,
        Err(error) => return Ok(Some(format!("no local server answered the probe: {error}"))),
    };
    // The probe finds Ollama's native API at the server root, where its
    // Chat Completions path is missing.
    let base_url = std::env::var(BASE_URL_ENV).unwrap_or_default();
    let base_url = base_url.trim().trim_end_matches('/');
    if inventory.kind == LocalServerKind::Ollama
        && !base_url.is_empty()
        && !base_url.ends_with("/v1")
    {
        return Ok(Some(format!(
            "{BASE_URL_ENV} must end in /v1 for Ollama, as in {base_url}/v1"
        )));
    }
    let model = model();
    let tagged = format!("{model}:latest");
    let Some(listed) = inventory
        .models
        .iter()
        .find(|listed| listed.id == model || listed.id == tagged)
    else {
        return Ok(Some(format!(
            "{} does not serve {model}: name a served model in {MODEL_ENV}",
            inventory.kind.display_name()
        )));
    };
    if case != PLAIN_ANSWER_CASE && listed.supports_tools == Some(false) {
        return Ok(Some(format!("{model} does not support tool calls")));
    }

    Ok(None)
}

/// Returns the model the checks run on: [`MODEL_ENV`], or [`DEFAULT_MODEL`]
/// when it is unset or blank.
pub(crate) fn model() -> String {
    std::env::var(MODEL_ENV)
        .ok()
        .map(|model| model.trim().to_string())
        .filter(|model| !model.is_empty())
        .unwrap_or_else(|| DEFAULT_MODEL.to_string())
}

/// Runs `case` once per round on the local model when `AG_LIVE_PROVIDERS`
/// names `local` and the probe finds the model.
async fn run_case<F, Fut>(name: &'static str, case: F) -> Result<(), DynError>
where
    F: Fn() -> Fut,
    Fut: Future<Output = Result<String, DynError>>,
{
    let mut report = Report::new(name);
    if !Provider::selected().contains(&Provider::Local) {
        report.skip(Provider::Local, "AG_LIVE_PROVIDERS does not name it");

        return Ok(());
    }
    if !report.providers().await?.contains(&Provider::Local) {
        return Ok(());
    }
    for round in 1..=rounds() {
        let started = Instant::now();
        report.record(Provider::Local.name(), round, case().await, started);
    }

    report.finish()
}

/// Requests one validated structured answer without tools.
async fn plain_answer() -> Result<String, DynError> {
    greeting::request(Provider::Local.client()?, "Local").await?;

    Ok(format!(
        "model={} greeting validated",
        Provider::Local.model()
    ))
}

/// Lets the model read a file and answer from the result: the call must run
/// and its result must reach the validated answer.
async fn tool_round_trip() -> Result<String, DynError> {
    let (_workspace, repository) = notes_repository().await?;
    let harness = Harness::new(Provider::Local.client()?, unbounded_context_budget())
        .repository(repository)
        .tools(ToolSet::empty().with_read());
    let outcome = harness
        .run_once(
            "Read notes.txt with the read tool and set answer to the code word it names.",
            answer_schema()?,
        )
        .await?;
    let report = outcome.report();
    let summary = format!(
        "model={} requests={} calls={} answer={}",
        Provider::Local.model(),
        report.model_requests().len(),
        report.tool_calls().len(),
        answer(outcome.output())
    );
    if !report
        .tool_calls()
        .iter()
        .any(|activity| matches!(activity, ToolActivity::Read { path, .. } if path == "notes.txt"))
    {
        return Err(format!("the model answered without reading notes.txt: {summary}").into());
    }
    if !answer(outcome.output()).contains("lantern-58") {
        return Err(format!("the read result did not reach the answer: {summary}").into());
    }

    Ok(summary)
}

#[tokio::test]
#[ignore = "requires a local OpenAI-compatible server"]
async fn test_local_plain_answer() -> Result<(), DynError> {
    // Arrange, Act, and Assert
    run_case(PLAIN_ANSWER_CASE, plain_answer).await
}

#[tokio::test]
#[ignore = "requires a local OpenAI-compatible server"]
async fn test_local_tool_round_trip() -> Result<(), DynError> {
    // Arrange, Act, and Assert
    run_case("local_tool_round_trip", tool_round_trip).await
}
