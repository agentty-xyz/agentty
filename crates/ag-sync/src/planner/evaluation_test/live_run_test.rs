//! The live evaluation's settings, proxy, records, and comparison, run against
//! a fake model that follows a script, so the hook is proven without a key.

use std::collections::HashMap;
use std::env::VarError;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use ag_evaluation::scripted_model::{ScriptedModel, ScriptedReply};
use ag_evaluation::{Record, read_records};
use tempfile::TempDir;

use crate::BoxError;
use crate::live::Settings;
use crate::planner::choice::ModelChoice;
use crate::planner::evaluation::case::cases;
use crate::planner::evaluation::live::{
    Usage, cost, evaluate, limits, run_evaluation, selected_cases, settings as read_settings,
};
use crate::planner::model::Limits;

const KEY: &str = "MODEL_API_KEY";
const NOTICES: &str = "sync-planner-files-bed-copying-under-its-milestone";
const REMOTE: &str = "sync-planner-asks-the-owner-about-shared-stations";

/// Returns an environment lookup over `variables`.
fn environment(variables: &[(&str, &str)]) -> impl Fn(&str) -> Result<String, VarError> + use<> {
    let variables: HashMap<String, String> = variables
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect();

    move |name| variables.get(name).cloned().ok_or(VarError::NotPresent)
}

/// The variables of a run of the production model, twice over, on the cases
/// named, which every case when blank.
fn variables(cases: &str) -> Vec<(&str, &str)> {
    vec![
        ("AGENTTY_EVAL_PROVIDER", "muse"),
        ("AGENTTY_EVAL_MODEL", "muse-spark-1.3-contributor"),
        ("AGENTTY_EVAL_EFFORT", "low"),
        ("AGENTTY_EVAL_REPETITIONS", "2"),
        ("AGENTTY_EVAL_CASES", cases),
        (KEY, "model-key"),
    ]
}

fn settings(variables: &[(&str, &str)]) -> Result<Settings, String> {
    read_settings(environment(variables), Path::new("results"), "2026-12-12")
}

/// Runs the evaluation against a fake model that follows `replies`, and
/// returns its result, standard output, and standard error.
async fn evaluation(
    variables: &[(&str, &str)],
    replies: Vec<ScriptedReply>,
) -> (Result<(), String>, String, String) {
    let (_model, base_url) = match ScriptedModel::serve(replies).await {
        Ok(served) => served,
        Err(error) => return (Err(error.to_string()), String::new(), String::new()),
    };
    let results = match TempDir::new() {
        Ok(results) => results,
        Err(error) => return (Err(error.to_string()), String::new(), String::new()),
    };
    let (mut out, mut err) = (Vec::new(), Vec::new());

    let result = run_evaluation(
        environment(variables),
        Some(&base_url),
        results.path(),
        "2026-12-12",
        &mut out,
        &mut err,
    )
    .await
    .map_err(|error| error.to_string());

    (
        result,
        String::from_utf8(out).unwrap_or_default(),
        String::from_utf8(err).unwrap_or_default(),
    )
}

/// Returns the session of the case `name` a good model has, then again.
fn twice(name: &str, good: bool) -> Vec<ScriptedReply> {
    let case = cases().into_iter().find(|case| case.name == name);
    let script = case.map(|case| if good { (case.good)() } else { (case.bad)() });

    let once = script.unwrap_or_default();
    once.iter().chain(once.iter()).cloned().collect()
}

#[test]
fn runs_every_case_when_none_is_named() {
    // Arrange
    let settings = settings(&variables(""));

    // Act
    let selected = settings.map(|settings| selected_cases(&settings).len());

    // Assert
    assert_eq!(selected, Ok(cases().len()));
}

#[test]
fn selects_the_named_cases_in_the_order_of_the_list() {
    // Arrange
    let names = format!("{REMOTE}, {NOTICES}");
    let settings = settings(&variables(&names));

    // Act
    let names: Option<Vec<&str>> = settings.ok().map(|settings| {
        selected_cases(&settings)
            .iter()
            .map(|case| case.name)
            .collect()
    });

    // Assert
    assert_eq!(names, Some(vec![NOTICES, REMOTE]));
}

#[test]
fn refuses_a_case_the_planner_does_not_define() {
    // Act
    let error = settings(&variables("sync-planner-no-such-case")).err();

    // Assert
    assert!(error.is_some_and(|error| {
        error.starts_with(
            "no case is named `sync-planner-no-such-case`; the cases are sync-planner-",
        )
    }));
}

#[tokio::test]
async fn refuses_to_start_without_the_key() {
    // Arrange
    let mut all = variables("");
    all.retain(|(name, _)| *name != KEY);

    // Act
    let (result, out, _) = evaluation(&all, Vec::new()).await;

    // Assert
    assert_eq!(result, Err("set MODEL_API_KEY".to_owned()));
    assert_eq!(out, "");
}

#[tokio::test]
async fn plans_on_a_local_model_without_a_key() {
    // Arrange
    let all = [
        ("AGENTTY_EVAL_PROVIDER", "openai-compatible"),
        ("AGENTTY_EVAL_MODEL", "qwen3:latest"),
        ("AGENTTY_EVAL_EFFORT", "low"),
        ("AGENTTY_EVAL_REPETITIONS", "2"),
        ("AGENTTY_EVAL_CASES", NOTICES),
    ];

    // Act
    let (result, out, _) = evaluation(&all, twice(NOTICES, true)).await;

    // Assert
    assert_eq!(result, Ok(()));
    let records: Vec<Record> = out
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    assert_eq!(records.len(), 2);
    assert!(records.iter().all(Record::passed), "{records:?}");
    assert!(records.iter().all(|record| record.model == "qwen3:latest"));
}

#[tokio::test]
async fn plans_every_repetition_writes_its_records_and_passes() -> Result<(), BoxError> {
    // Arrange
    let directory = TempDir::new()?;
    let output = directory.path().join("records.jsonl");
    let output = output.to_string_lossy().into_owned();
    let names = format!("{NOTICES},{REMOTE}");
    let mut all = variables(&names);
    all.push(("AGENTTY_EVAL_OUTPUT", &output));
    let mut replies = twice(NOTICES, true);
    replies.extend(twice(REMOTE, true));

    // Act
    let (result, out, err) = evaluation(&all, replies).await;

    // Assert
    assert_eq!(result, Ok(()));
    assert_eq!(err, "");
    let printed: Vec<Record> = out
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    let stored = read_records(Path::new(&output)).unwrap_or_default();
    assert_eq!(printed.len(), 4);
    let shape: Vec<(&str, usize)> = stored
        .iter()
        .map(|record| (record.case.as_str(), record.repetition))
        .collect();
    assert_eq!(
        shape,
        [(NOTICES, 0), (NOTICES, 1), (REMOTE, 0), (REMOTE, 1)]
    );
    for record in &stored {
        assert!(record.passed(), "{record:?}");
        assert_eq!(record.provider, "muse");
        assert_eq!(record.model, "muse-spark-1.3-contributor");
        assert_eq!(record.effort, "low");
        assert!(record.case_fingerprint.is_some());
        assert!(
            record
                .task_prompt
                .contains("The idea, which the fence below encloses")
        );
        // A passed repetition stores no response.
        assert_eq!(record.response, None);
    }
    assert_eq!(stored[0].tool_calls, Some(4));
    assert!(stored[0].input_tokens.is_some_and(|tokens| tokens > 0));
    assert!(stored[0].output_tokens.is_some_and(|tokens| tokens > 0));
    let grade = stored[0].grade.clone().unwrap_or_default();
    assert_eq!(grade["model_turns"], 5);
    assert_eq!(grade["tool_calls"]["get_task"], 1);
    // The record printed as the run went still holds the response.
    let response = printed[0].response.clone().unwrap_or_default();
    assert_eq!(
        response["proposal"]["tasks"][0]["title"],
        "Copy a bed with its zones and schedule, and log the copy"
    );
    assert_eq!(printed[2].case, REMOTE);

    Ok(())
}

#[tokio::test]
async fn keeps_the_response_of_a_failed_repetition_and_fails_the_run() -> Result<(), BoxError> {
    // Arrange
    let directory = TempDir::new()?;
    let output = directory.path().join("records.jsonl");
    let output = output.to_string_lossy().into_owned();
    let mut all = variables(NOTICES);
    all.push(("AGENTTY_EVAL_OUTPUT", &output));

    // Act
    let (result, _, _) = evaluation(&all, twice(NOTICES, false)).await;

    // Assert
    let refusal = cases()
        .into_iter()
        .find(|case| case.name == NOTICES)
        .map_or("", |case| case.refusal);
    assert_eq!(
        result,
        Err(format!(
            "evaluation failures: {NOTICES} repetition 0; {NOTICES} repetition 1"
        ))
    );
    let stored = read_records(Path::new(&output)).unwrap_or_default();
    assert_eq!(stored.len(), 2);
    for record in &stored {
        assert!(!record.passed());
        let grade = record.grade.clone().unwrap_or_default();
        assert!(
            grade["failures"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|failure| failure.as_str())
                .any(|failure| failure.contains(refusal))
        );
        assert!(record.response.is_some());
    }

    Ok(())
}

#[tokio::test]
async fn records_the_failure_of_a_model_that_answers_an_error() {
    // Arrange
    let replies = vec![ScriptedReply::error(401, "bad key")];

    // Act
    let (result, out, _) = evaluation(&variables(NOTICES), replies).await;

    // Assert
    assert!(result.is_err());
    let records: Vec<Record> = out
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    assert_eq!(records.len(), 2);
    for record in records {
        assert!(record.error.is_some());
        assert!(!record.passed());
        assert!(!out.contains("model-key"));
    }
}

#[test]
fn reads_the_usage_of_a_json_answer_and_of_the_last_event_of_a_stream() {
    // Arrange
    let json = br#"{"usage":{"prompt_tokens":900,"completion_tokens":40,"prompt_tokens_details":{"cached_tokens":300}}}"#;
    let stream = b"data: {\"usage\":null}\n\ndata: {\"usage\":{\"prompt_tokens\":500,\"completion_tokens\":7,\"prompt_cache_hit_tokens\":200}}\n\ndata: [DONE]\n";

    // Act
    let from_json = Usage::of(json);
    let from_stream = Usage::of(stream);
    let from_none = Usage::of(b"data: {\"usage\":null}\n");

    // Assert
    assert_eq!(
        from_json.map(|usage| (usage.input, usage.cached, usage.output)),
        Some((900, 300, 40))
    );
    assert_eq!(
        from_stream.map(|usage| (usage.input, usage.cached, usage.output)),
        Some((500, 200, 7))
    );
    assert!(from_none.is_none());
}

#[test]
fn prices_each_request_at_the_list_prices_of_the_model() {
    // Arrange
    let pricing = ag_harness::provider::ModelProvider::Muse
        .pricing("muse-spark-1.3-contributor")
        .expect("test operation should succeed");
    let request = Usage {
        cached: 0,
        input: 1_000_000,
        output: 1_000_000,
    };

    // Act
    let once = cost(&[request], pricing);
    let twice = cost(&[request, request], pricing);

    // Assert
    assert_eq!(
        once,
        pricing.input_per_mtok_micro_usd() + pricing.output_per_mtok_micro_usd()
    );
    assert_eq!(twice, 2 * once);
}

#[tokio::test]
async fn plans_again_a_run_that_stopped_at_its_time_limit() -> Result<(), BoxError> {
    // Arrange: the first request of the first run hangs past that run's
    // short limit; every later run keeps the full limit, so how long a
    // scripted run takes cannot stop it.
    let mut replies = vec![ScriptedReply::text("too late", 10, 0).after(Duration::from_secs(5))];
    replies.extend(twice(NOTICES, true));
    let (_model, base_url) = ScriptedModel::serve(replies).await?;
    let all = variables(NOTICES);
    let settings = settings(&all).map_err(BoxError::from)?;
    let choice: ModelChoice = "muse/muse-spark-1.3-contributor".parse()?;
    let started = AtomicBool::new(false);
    let run_limits = || {
        if started.swap(true, Ordering::Relaxed) {
            limits()
        } else {
            Limits {
                wall_time: Duration::from_millis(300),
                ..limits()
            }
        }
    };

    // Act
    let records = evaluate(
        &settings,
        (&choice, "model-key", &base_url, &run_limits),
        &mut Vec::new(),
    )
    .await
    .map_err(|error| error.to_string())?;

    // Assert
    let attempts: Vec<_> = records
        .iter()
        .map(|record| record.grade.as_ref().map(|grade| grade["attempts"].clone()))
        .collect();
    assert_eq!(
        attempts,
        [Some(serde_json::json!(2)), Some(serde_json::json!(1))]
    );
    assert!(records.iter().all(Record::passed), "{records:?}");

    Ok(())
}

#[tokio::test]
async fn a_case_with_repositories_plans_with_the_repository_tools_and_their_prompt()
-> Result<(), BoxError> {
    // Arrange
    let case = "sync-planner-names-the-repository-from-the-code";
    let directory = TempDir::new()?;
    let output = directory.path().join("records.jsonl");
    let output = output.to_string_lossy().into_owned();
    let mut all = variables(case);
    all.push(("AGENTTY_EVAL_OUTPUT", &output));

    // Act
    let (result, _, err) = evaluation(&all, twice(case, true)).await;

    // Assert
    assert_eq!(result, Ok(()));
    assert_eq!(err, "");
    let stored = read_records(Path::new(&output)).unwrap_or_default();
    assert_eq!(stored.len(), 2);
    for record in &stored {
        assert!(record.passed(), "{record:?}");
        assert!(
            record
                .task_prompt
                .contains("You can also read the repositories the project lists")
        );
    }
    let grade = stored[0].grade.clone().unwrap_or_default();
    assert_eq!(grade["tool_calls"]["search_text"], 2);
    assert_eq!(grade["tool_calls"]["read_file"], 1);

    Ok(())
}
