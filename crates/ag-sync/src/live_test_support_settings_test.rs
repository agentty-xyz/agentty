use std::collections::HashMap;
use std::env::VarError;
use std::path::Path;

use ag_evaluation::{Record, read_records};
use ag_harness::model::ReasoningEffort;
use ag_harness::provider::ModelProvider;
use serde_json::json;
use tempfile::TempDir;

use super::{Settings, finish};

const KEY: &str = "MODEL_API_KEY";
const CASES: [&str; 3] = ["first", "second", "third"];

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

/// Returns `variables` without `name`.
fn without<'a>(variables: Vec<(&'a str, &'a str)>, name: &str) -> Vec<(&'a str, &'a str)> {
    variables
        .into_iter()
        .filter(|(key, _)| *key != name)
        .collect()
}

fn settings(variables: &[(&str, &str)]) -> Result<Settings, String> {
    Settings::from_environment(
        environment(variables),
        Path::new("results"),
        ("2026-12-08", "sync-test"),
        &CASES,
    )
}

/// Returns a passing and a failing record of the case `case`.
fn records(case: &str) -> (Record, Record) {
    let mut passed = Record::new(case, 0);
    passed.grade = Some(json!({ "success": true }));
    let mut failed = Record::new(case, 1);
    failed.grade = Some(json!({ "success": false }));

    (passed, failed)
}

#[test]
fn reads_every_setting_and_names_the_results_file_after_the_run() {
    // Arrange
    let all = variables("first, ,");

    // Act
    let settings = settings(&all).expect("test operation should succeed");

    // Assert
    assert_eq!(settings.provider, ModelProvider::Muse);
    assert_eq!(settings.model, "muse-spark-1.3-contributor");
    assert_eq!(settings.effort, ReasoningEffort::Low);
    assert_eq!(settings.repetitions, 2);
    assert_eq!(settings.cases, ["first"]);
    assert!(settings.baseline.is_none());
    assert_eq!(
        settings.output,
        Path::new("results/2026-12-08-muse-muse-spark-1.3-contributor-low-sync-test.jsonl")
    );
}

#[test]
fn selects_every_case_when_none_is_named_and_honors_an_output_path() {
    // Arrange
    let mut all = variables("");
    all.push(("AGENTTY_EVAL_OUTPUT", "/tmp/records.jsonl"));
    let named = settings(&variables("second")).expect("test operation should succeed");

    // Act
    let settings = settings(&all).expect("test operation should succeed");

    // Assert
    assert_eq!(settings.output, Path::new("/tmp/records.jsonl"));
    assert!(CASES.iter().all(|case| settings.selects(case)));
    assert!(named.selects("second"));
    assert!(!named.selects("first"));
}

#[test]
fn refuses_a_setting_that_is_missing_or_invalid_before_calling_a_model() {
    // Arrange
    let with = |name: &'static str, value: &'static str| {
        let mut all = without(variables(""), name);
        all.push((name, value));

        settings(&all)
    };

    // Act
    let errors = [
        settings(&without(variables(""), "AGENTTY_EVAL_PROVIDER")),
        with("AGENTTY_EVAL_PROVIDER", "nowhere"),
        settings(&without(variables(""), "AGENTTY_EVAL_MODEL")),
        with("AGENTTY_EVAL_MODEL", "gpt-0"),
        with("AGENTTY_EVAL_EFFORT", "extreme"),
        with("AGENTTY_EVAL_REPETITIONS", "many"),
        with("AGENTTY_EVAL_REPETITIONS", "1"),
        with("AGENTTY_EVAL_REPETITIONS", "21"),
        with("AGENTTY_EVAL_CASES", "no-such-case"),
        with("AGENTTY_EVAL_BASELINE", "/nonexistent/baseline.jsonl"),
    ]
    .map(|result| result.expect_err("test operation should fail"));

    // Assert
    assert_eq!(errors[0], "set AGENTTY_EVAL_PROVIDER");
    assert_eq!(errors[1], "unsupported model provider `nowhere`");
    assert_eq!(errors[2], "set AGENTTY_EVAL_MODEL");
    assert!(errors[3].starts_with("muse lists no model `gpt-0`; its models are "));
    assert_eq!(
        errors[4],
        "AGENTTY_EVAL_EFFORT must be low, medium, high, xhigh, or max"
    );
    assert_eq!(errors[5], "AGENTTY_EVAL_REPETITIONS must be an integer");
    assert_eq!(errors[6], "use 2 to 20 repetitions");
    assert_eq!(errors[7], "use 2 to 20 repetitions");
    assert_eq!(
        errors[8],
        "no case is named `no-such-case`; the cases are first, second, third"
    );
    assert!(errors[9].contains("baseline.jsonl"), "{}", errors[9]);
}

#[test]
fn builds_no_client_without_the_providers_own_key_variable() {
    // Arrange
    let anthropic = [
        ("AGENTTY_EVAL_PROVIDER", "anthropic"),
        ("AGENTTY_EVAL_MODEL", "claude-sonnet-5-5"),
        ("AGENTTY_EVAL_EFFORT", "low"),
        ("AGENTTY_EVAL_REPETITIONS", "2"),
    ];
    let anthropic_keyed = [anthropic.as_slice(), &[("ANTHROPIC_API_KEY", "claude-key")]].concat();
    let keyless = without(variables(""), KEY);

    // Act
    let unkeyed = settings(&anthropic)
        .expect("test operation should succeed")
        .client(None, environment(&anthropic));
    let keyed = settings(&anthropic_keyed)
        .expect("test operation should succeed")
        .client(None, environment(&anthropic_keyed));
    let missing = settings(&keyless)
        .expect("test operation should succeed")
        .client(None, environment(&keyless));
    let built = settings(&variables(""))
        .expect("test operation should succeed")
        .client(Some("http://127.0.0.1:9"), environment(&variables("")));

    // Assert
    assert!(
        unkeyed.is_err_and(|error| error.contains("ANTHROPIC_API_KEY")),
        "a provider reads its own key variable, not the Muse one"
    );
    let (spec, _client) = keyed.expect("test operation should succeed");
    assert_eq!(spec.id().as_str(), "anthropic/claude-sonnet-5-5");
    assert_eq!(
        missing.err().expect("test operation should succeed"),
        "MODEL_API_KEY is unavailable"
    );
    let (spec, _client) = built.expect("test operation should succeed");
    assert_eq!(spec.id().as_str(), "muse/muse-spark-1.3-contributor");
}

#[test]
fn builds_a_client_for_a_local_server_with_no_key_and_any_model_name() {
    // Arrange
    let local = [
        ("AGENTTY_EVAL_PROVIDER", "openai-compatible"),
        ("AGENTTY_EVAL_MODEL", "qwen3:latest"),
        ("AGENTTY_EVAL_EFFORT", "low"),
        ("AGENTTY_EVAL_REPETITIONS", "2"),
    ];
    let settings = settings(&local).expect("test operation should succeed");

    // Act
    let default_endpoint = settings.client(None, environment(&local));
    let named_endpoint = settings.client(
        None,
        environment(
            &[
                local.as_slice(),
                &[("OPENAI_COMPATIBLE_BASE_URL", "http://127.0.0.1:9/v1")],
            ]
            .concat(),
        ),
    );

    // Assert
    let (spec, _client) = default_endpoint.expect("test operation should succeed");
    assert_eq!(spec.id().as_str(), "openai-compatible/qwen3:latest");
    assert!(named_endpoint.is_ok());
    assert_eq!(settings.record("first", 0).provider, "openai-compatible");
}

#[test]
fn starts_a_record_with_the_model_provider_and_effort_of_the_run() {
    // Arrange
    let settings = settings(&variables("")).expect("test operation should succeed");

    // Act
    let record = settings.record("first", 1);

    // Assert
    assert_eq!((record.case.as_str(), record.repetition), ("first", 1));
    assert_eq!(record.provider, "muse");
    assert_eq!(record.model, "muse-spark-1.3-contributor");
    assert_eq!(record.effort, "low");
}

#[test]
fn finish_writes_the_records_and_fails_naming_each_repetition_that_failed() {
    // Arrange
    let directory = TempDir::new().expect("test operation should succeed");
    let output = directory.path().join("nested/records.jsonl");
    let mut all = variables("");
    all.push((
        "AGENTTY_EVAL_OUTPUT",
        output.to_str().expect("test operation should succeed"),
    ));
    let settings = settings(&all).expect("test operation should succeed");
    let (passed, failed) = records("first");
    let mut err = Vec::new();

    // Act
    let result = finish(&settings, &[passed, failed], &mut err);

    // Assert
    assert_eq!(
        result.err().map(|error| error.to_string()),
        Some("evaluation failures: first repetition 1".to_owned())
    );
    assert_eq!(err, Vec::<u8>::new());
    assert_eq!(
        read_records(&output)
            .expect("test operation should succeed")
            .len(),
        2
    );
}

#[test]
fn finish_compares_the_run_with_its_baseline_and_passes_when_every_repetition_did() {
    // Arrange
    let directory = TempDir::new().expect("test operation should succeed");
    let baseline = directory.path().join("baseline.jsonl");
    let output = directory.path().join("records.jsonl");
    let (passed, failed) = records("first");
    ag_evaluation::write_records(&baseline, &[passed.clone(), failed])
        .expect("test operation should succeed");
    let mut all = variables("");
    all.push((
        "AGENTTY_EVAL_BASELINE",
        baseline.to_str().expect("test operation should succeed"),
    ));
    all.push((
        "AGENTTY_EVAL_OUTPUT",
        output.to_str().expect("test operation should succeed"),
    ));
    let settings = settings(&all).expect("test operation should succeed");
    let mut second = passed.clone();
    second.repetition = 1;
    let mut err = Vec::new();

    // Act
    let result = finish(&settings, &[passed, second], &mut err);

    // Assert
    assert!(result.is_ok());
    let comparison = String::from_utf8(err).expect("test operation should succeed");
    assert!(comparison.contains("first"), "{comparison}");
    assert!(
        comparison.contains("1/2 (50%) → 2/2 (100%)"),
        "{comparison}"
    );
}

#[test]
fn runs_the_repetitions_one_at_a_time_unless_asked_for_more_side_by_side() {
    // Arrange
    let mut three = variables("");
    three.retain(|(name, _)| *name != "AGENTTY_EVAL_REPETITIONS");
    three.push(("AGENTTY_EVAL_REPETITIONS", "3"));
    let mut two_at_a_time = three.clone();
    two_at_a_time.push(("AGENTTY_EVAL_PARALLEL", "2"));

    // Act
    let default = settings(&three).expect("test operation should succeed");
    let parallel = settings(&two_at_a_time).expect("test operation should succeed");

    // Assert
    assert_eq!(default.groups(), [vec![0], vec![1], vec![2]]);
    assert_eq!(parallel.groups(), [vec![0, 1], vec![2]]);
}

#[test]
fn refuses_a_parallelism_that_is_not_between_one_and_the_repetitions() {
    // Arrange
    let with = |value: &'static str| {
        let mut all = variables("");
        all.push(("AGENTTY_EVAL_PARALLEL", value));

        settings(&all).expect_err("test operation should fail")
    };

    // Act
    let errors = [with("0"), with("3"), with("many")];

    // Assert
    for error in errors {
        assert_eq!(
            error,
            "AGENTTY_EVAL_PARALLEL must be an integer from 1 to 2"
        );
    }
}
