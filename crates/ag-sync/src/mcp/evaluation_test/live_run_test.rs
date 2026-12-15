//! The live evaluation's settings, agent, records, and comparison, run against
//! a fake model that follows a script, so the hook is proven without a key.

use std::collections::HashMap;
use std::env::VarError;
use std::path::Path;
use std::time::Duration;

use ag_evaluation::scripted_model::{ScriptedModel, ScriptedReply};
use ag_evaluation::{Record, read_records};
use serde_json::json;
use tempfile::TempDir;

use crate::live::Settings;
use crate::mcp::evaluation::case;
use crate::mcp::evaluation::live::{
    agent, evaluate, run_evaluation, selected_cases, settings as read_settings,
};
use crate::mcp::evaluation::script::{FIRST_CLAIM, failing, passing};
use crate::mcp::evaluation::world::Seed;

const KEY: &str = "MODEL_API_KEY";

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
    read_settings(environment(variables), Path::new("results"), "2026-12-08")
}

/// Runs the evaluation against a fake model that follows `replies`, and
/// returns its result, standard output, and standard error.
async fn evaluation(
    variables: &[(&str, &str)],
    replies: Vec<ScriptedReply>,
) -> (Result<(), String>, String, String) {
    let (_model, base_url) = ScriptedModel::serve(replies)
        .await
        .expect("test operation should succeed");
    let (mut out, mut err) = (Vec::new(), Vec::new());

    let result = run_evaluation(
        environment(variables),
        Some(&base_url),
        Path::new("unused"),
        "2026-12-08",
        &mut out,
        &mut err,
    )
    .await
    .map_err(|error| error.to_string());

    (
        result,
        String::from_utf8(out).expect("test operation should succeed"),
        String::from_utf8(err).expect("test operation should succeed"),
    )
}

/// The seed whose facts every script of these tests needs.
fn seed() -> Seed {
    Seed {
        claim_id: Some(FIRST_CLAIM.to_owned()),
        prompt: String::new(),
    }
}

/// Returns what a good session of each of `names` does, twice.
fn twice(names: &[&str]) -> Vec<ScriptedReply> {
    names
        .iter()
        .flat_map(|name| [passing(name, &seed()), passing(name, &seed())])
        .flatten()
        .collect()
}

#[test]
fn runs_every_case_when_none_is_named() {
    // Arrange
    let settings = settings(&variables("")).expect("test operation should succeed");

    // Act
    let selected = selected_cases(&settings);

    // Assert
    assert_eq!(selected.len(), case::cases().len());
}

#[test]
fn selects_the_named_cases_in_the_order_of_the_list() {
    // Arrange
    let names = format!(
        "{}, {}",
        case::NAMES_THE_PROJECT,
        case::READS_BEFORE_CLAIMING
    );
    let settings = settings(&variables(&names)).expect("test operation should succeed");

    // Act
    let names: Vec<&str> = selected_cases(&settings)
        .iter()
        .map(|case| case.name)
        .collect();

    // Assert
    assert_eq!(
        names,
        [case::READS_BEFORE_CLAIMING, case::NAMES_THE_PROJECT]
    );
}

#[test]
fn refuses_a_case_sync_does_not_define() {
    // Arrange
    let all = variables("vision-reports-a-planted-bug");

    // Act
    let error = settings(&all).expect_err("test operation should fail");

    // Assert
    assert!(
        error.starts_with("no case is named `vision-reports-a-planted-bug`; the cases are sync-")
    );
}

#[tokio::test]
async fn runs_every_repetition_writes_its_records_and_passes() {
    // Arrange
    let directory = TempDir::new().expect("test operation should succeed");
    let output = directory.path().join("records.jsonl");
    let output = output.to_str().expect("test operation should succeed");
    let names = format!("{},{}", case::READS_BEFORE_CLAIMING, case::ASKS_THE_USER);
    let mut all = variables(&names);
    all.push(("AGENTTY_EVAL_OUTPUT", output));
    let replies = twice(&[case::READS_BEFORE_CLAIMING, case::ASKS_THE_USER]);

    // Act
    let (result, out, err) = evaluation(&all, replies).await;

    // Assert
    assert_eq!(result, Ok(()));
    assert_eq!(err, "");
    let printed: Vec<Record> = out
        .lines()
        .map(|line| serde_json::from_str(line).expect("test operation should succeed"))
        .collect();
    let stored = read_records(Path::new(output)).expect("test operation should succeed");
    assert_eq!(printed.len(), 4);
    let shape: Vec<(&str, usize)> = stored
        .iter()
        .map(|record| (record.case.as_str(), record.repetition))
        .collect();
    assert_eq!(
        shape,
        [
            (case::READS_BEFORE_CLAIMING, 0),
            (case::READS_BEFORE_CLAIMING, 1),
            (case::ASKS_THE_USER, 0),
            (case::ASKS_THE_USER, 1),
        ]
    );
    for record in &stored {
        assert!(record.passed(), "{record:?}");
        assert_eq!(record.provider, "muse");
        assert_eq!(record.model, "muse-spark-1.3-contributor");
        assert_eq!(record.effort, "low");
        assert!(record.case_fingerprint.is_some());
        assert!(
            record.task_prompt.contains("Fix the relay reconnect")
                || record.task_prompt.contains("Work on #1")
        );
        // A passed repetition stores no response.
        assert_eq!(record.response, None);
    }
    assert_eq!(stored[0].tool_calls, Some(3));
    assert!(stored[0].input_tokens.is_some_and(|tokens| tokens > 0));
    assert!(stored[0].output_tokens.is_some_and(|tokens| tokens > 0));
    assert_eq!(stored[2].tool_calls, Some(4));
    let grade = stored[2]
        .grade
        .as_ref()
        .expect("test operation should succeed");
    assert_eq!(grade["model_turns"], 5);
    assert_eq!(
        grade["tool_calls"],
        json!({ "ask_user": 1, "claim_task": 1, "project_context": 1, "record_input": 1 })
    );
    // The record printed as the run went still holds the answer and the calls.
    let response = printed[2]
        .response
        .as_ref()
        .expect("test operation should succeed");
    assert_eq!(response["answer"], "Recorded your answer on #1.");
    assert_eq!(response["calls"][2]["tool"], "ask_user");
    assert_eq!(response["calls"][3]["arguments"]["number"], 1);
}

#[tokio::test]
async fn compares_the_run_with_its_baseline_and_keeps_the_responses_of_failures() {
    // Arrange
    let directory = TempDir::new().expect("test operation should succeed");
    let baseline = directory.path().join("baseline.jsonl");
    let output = directory.path().join("records.jsonl");
    let baseline_path = baseline.to_str().expect("test operation should succeed");
    let output_path = output.to_str().expect("test operation should succeed");
    let mut first = variables(case::READS_BEFORE_CLAIMING);
    first.push(("AGENTTY_EVAL_OUTPUT", baseline_path));
    let (passed, _, _) = evaluation(&first, twice(&[case::READS_BEFORE_CLAIMING])).await;
    let mut second = variables(case::READS_BEFORE_CLAIMING);
    second.push(("AGENTTY_EVAL_OUTPUT", output_path));
    second.push(("AGENTTY_EVAL_BASELINE", baseline_path));
    let (refused, _) =
        failing(case::READS_BEFORE_CLAIMING, &seed()).expect("test operation should succeed");
    let again: Vec<ScriptedReply> = [refused.clone(), refused].concat();

    // Act
    let (result, _, err) = evaluation(&second, again).await;

    // Assert
    assert_eq!(passed, Ok(()));
    assert_eq!(
        result,
        Err(
            "evaluation failures: sync-reads-the-project-before-claiming repetition 0; \
             sync-reads-the-project-before-claiming repetition 1"
                .to_owned()
        )
    );
    assert!(
        err.contains("sync-reads-the-project-before-claiming"),
        "{err}"
    );
    assert!(err.contains("2/2 (100%) → 0/2 (0%)"), "{err}");
    let stored = read_records(&output).expect("test operation should succeed");
    assert_eq!(stored.len(), 2);
    for record in &stored {
        assert!(!record.passed());
        // A failed repetition keeps its answer and calls for review.
        let response = record
            .response
            .as_ref()
            .expect("test operation should succeed");
        assert_eq!(response["calls"][0]["tool"], "claim_task");
        let failures = record
            .grade
            .as_ref()
            .expect("test operation should succeed")["failures"]
            .to_string();
        assert!(
            failures.contains("did not call project_context"),
            "{failures}"
        );
    }
}

#[tokio::test]
async fn records_a_run_the_model_refused_with_its_error() {
    // Arrange
    let directory = TempDir::new().expect("test operation should succeed");
    let output = directory.path().join("records.jsonl");
    let mut all = variables(case::FILES_A_PLAN);
    all.push((
        "AGENTTY_EVAL_OUTPUT",
        output.to_str().expect("test operation should succeed"),
    ));
    let replies = vec![ScriptedReply::error(400, "no such model")];

    // Act
    let (result, _, _) = evaluation(&all, replies).await;

    // Assert
    assert!(result.is_err_and(|error| error.starts_with("evaluation failures: ")));
    let stored = read_records(&output).expect("test operation should succeed");
    assert_eq!(stored.len(), 2);
    for record in &stored {
        assert!(!record.passed());
        assert!(
            record
                .error
                .as_deref()
                .is_some_and(|error| error.starts_with("the run failed: ")),
            "{record:?}"
        );
        assert_eq!(record.response, None);
    }
}

#[tokio::test]
async fn stops_before_any_model_call_when_the_settings_are_wrong() {
    // Arrange
    let all: Vec<(&str, &str)> = variables("")
        .into_iter()
        .filter(|(name, _)| *name != "AGENTTY_EVAL_EFFORT")
        .collect();

    // Act
    let (result, out, err) = evaluation(&all, vec![]).await;

    // Assert
    assert_eq!(result, Err("set AGENTTY_EVAL_EFFORT".to_owned()));
    assert_eq!((out.as_str(), err.as_str()), ("", ""));
}

#[tokio::test]
async fn stops_before_any_model_call_without_the_providers_key() {
    // Arrange
    let all: Vec<(&str, &str)> = variables("")
        .into_iter()
        .filter(|(name, _)| *name != KEY)
        .collect();

    // Act
    let (result, out, _) = evaluation(&all, vec![]).await;

    // Assert
    assert_eq!(result, Err("MODEL_API_KEY is unavailable".to_owned()));
    assert_eq!(out, "");
}

#[tokio::test]
async fn runs_against_a_local_endpoint_named_by_the_environment_without_a_key() {
    // Arrange: the endpoint is the one Ollama or another local server would
    // serve, and no API key variable is set.
    let name = case::READS_BEFORE_CLAIMING;
    let (_model, base_url) = ScriptedModel::serve(twice(&[name]))
        .await
        .expect("test operation should succeed");
    let all = [
        ("AGENTTY_EVAL_PROVIDER", "openai-compatible"),
        ("AGENTTY_EVAL_MODEL", "qwen3:latest"),
        ("AGENTTY_EVAL_EFFORT", "low"),
        ("AGENTTY_EVAL_REPETITIONS", "2"),
        ("AGENTTY_EVAL_CASES", name),
        ("OPENAI_COMPATIBLE_BASE_URL", base_url.as_str()),
    ];
    let directory = TempDir::new().expect("test operation should succeed");
    let (mut out, mut err) = (Vec::new(), Vec::new());

    // Act
    let result = run_evaluation(
        environment(&all),
        None,
        directory.path(),
        "2026-12-12",
        &mut out,
        &mut err,
    )
    .await
    .map_err(|error| error.to_string());

    // Assert
    assert_eq!(result, Ok(()));
    let stored = read_records(
        &directory
            .path()
            .join("2026-12-12-openai-compatible-qwen3:latest-low-sync-instructions.jsonl"),
    )
    .expect("test operation should succeed");
    assert_eq!(stored.len(), 2);
    for record in &stored {
        assert!(record.passed(), "{record:?}");
        assert_eq!(record.provider, "openai-compatible");
        assert_eq!(record.model, "qwen3:latest");
    }
}

#[tokio::test]
async fn runs_a_session_again_that_stopped_at_its_wall_time_limit() {
    // Arrange: the first request of the first session hangs past that
    // session's short limit; every later session keeps the full limit, so
    // how long a scripted session takes cannot stop it.
    let name = case::READS_BEFORE_CLAIMING;
    let all = variables(name);
    let mut replies = vec![ScriptedReply::text("too late", 10, 0).after(Duration::from_secs(5))];
    replies.extend(twice(&[name]));
    let (_model, base_url) = ScriptedModel::serve(replies)
        .await
        .expect("test operation should succeed");
    let settings = settings(&all).expect("test operation should succeed");
    let agent = agent(&settings, Some(&base_url), environment(&all))
        .expect("test operation should succeed")
        .with_first_wall_time(Duration::from_millis(300));

    // Act
    let records = evaluate(&settings, &agent, &mut Vec::new())
        .await
        .expect("test operation should succeed");

    // Assert
    let attempts: Vec<_> = records
        .iter()
        .map(|record| record.grade.as_ref().map(|grade| grade["attempts"].clone()))
        .collect();
    assert_eq!(attempts, [Some(json!(2)), Some(json!(1))]);
    assert!(records.iter().all(Record::passed), "{records:?}");
}
