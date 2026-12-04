//! Retry and paging tests of the GitHub adapter over a scripted host.

use mockall::Sequence;
use serde_json::{Value, json};

use crate::forge_text::github::{Failure, Github, excerpt};
use crate::forge_text::host::MockHost;
use crate::forge_text::scripted_test::{failed, ok};

#[test]
fn failures_are_read_from_the_message() {
    // Assert
    assert_eq!(Failure::of("Base branch was Modified"), Failure::Conflict);
    assert_eq!(
        Failure::of("Pull Request is not mergeable"),
        Failure::Conflict
    );
    assert_eq!(
        Failure::of("You have exceeded a secondary rate"),
        Failure::Throttled
    );
    assert_eq!(Failure::of("HTTP 502 bad gateway"), Failure::Throttled);
    assert_eq!(Failure::of("HTTP 404 not found"), Failure::Fatal);
}

#[test]
fn api_passes_the_path_and_payload_as_separate_arguments() -> Result<(), String> {
    // Arrange
    let mut host = MockHost::new();
    host.expect_run()
        .withf(|program, arguments, input| {
            program == "gh"
                && arguments
                    == [
                        "api",
                        "-X",
                        "POST",
                        "repos/o/r/pulls; rm -rf",
                        "--input",
                        "-",
                    ]
                && input == "{\"title\":\"a\"}"
        })
        .returning(|_, _, _| Ok(ok("{\"number\":7}")));

    // Act
    let body = Github::new(&host).api(
        "POST",
        "repos/o/r/pulls; rm -rf",
        Some(&json!({"title": "a"})),
    )?;

    // Assert
    assert_eq!(body["number"], 7);

    Ok(())
}

#[test]
fn api_sends_no_input_without_a_payload_and_reads_an_empty_body_as_null() -> Result<(), String> {
    // Arrange
    let mut host = MockHost::new();
    host.expect_run()
        .withf(|_, arguments, input| arguments == ["api", "-X", "GET", "x"] && input.is_empty())
        .returning(|_, _, _| Ok(ok("  \n")));

    // Act
    let body = Github::new(&host).api("GET", "x", None)?;

    // Assert
    assert!(body.is_null());

    Ok(())
}

#[test]
fn api_waits_and_retries_a_conflict_and_a_throttle() -> Result<(), String> {
    // Arrange
    let mut host = MockHost::new();
    let mut sequence = Sequence::new();
    host.expect_run()
        .times(1)
        .in_sequence(&mut sequence)
        .returning(|_, _, _| Ok(failed("Pull Request is not mergeable")));
    host.expect_sleep()
        .withf(|seconds| *seconds == 4)
        .times(1)
        .in_sequence(&mut sequence)
        .return_const(());
    host.expect_run()
        .times(1)
        .in_sequence(&mut sequence)
        .returning(|_, _, _| Ok(failed("rate limit")));
    host.expect_sleep()
        .withf(|seconds| *seconds == 60)
        .times(1)
        .in_sequence(&mut sequence)
        .return_const(());
    host.expect_run()
        .times(1)
        .in_sequence(&mut sequence)
        .returning(|_, _, _| Ok(ok("[1]")));

    // Act
    let body = Github::new(&host).api("GET", "x", None)?;

    // Assert
    assert_eq!(body, json!([1]));

    Ok(())
}

#[test]
fn api_stops_on_a_failure_a_repeat_cannot_fix() {
    // Arrange
    let mut host = MockHost::new();
    host.expect_run()
        .times(1)
        .returning(|_, _, _| Ok(failed("HTTP 404 not found")));

    // Act
    let result = Github::new(&host).api("GET", "repos/o/r/pulls", None);

    // Assert
    assert_eq!(
        result,
        Err("GET pulls failed: HTTP 404 not found".to_string())
    );
}

#[test]
fn api_gives_up_after_its_attempts() {
    // Arrange
    let mut host = MockHost::new();
    host.expect_run()
        .times(10)
        .returning(|_, _, _| Ok(failed("modified")));
    host.expect_sleep().times(10).return_const(());

    // Act
    let result = Github::new(&host).api("GET", "x", None);

    // Assert
    assert_eq!(result, Err("GET x kept failing".to_string()));
}

#[test]
fn api_fails_on_an_unreadable_body_and_on_a_host_error() {
    // Arrange
    let mut host = MockHost::new();
    let mut sequence = Sequence::new();
    host.expect_run()
        .times(1)
        .in_sequence(&mut sequence)
        .returning(|_, _, _| Ok(ok("not json")));
    host.expect_run()
        .times(1)
        .in_sequence(&mut sequence)
        .returning(|_, _, _| Err("no gh".to_string()));
    let github = Github::new(&host);

    // Assert
    assert!(github.api("GET", "x", None).is_err());
    assert_eq!(github.api("GET", "x", None), Err("no gh".to_string()));
}

#[test]
fn graphql_returns_data_and_retries_with_growing_waits() -> Result<(), String> {
    // Arrange
    let mut host = MockHost::new();
    let mut sequence = Sequence::new();
    host.expect_run()
        .times(1)
        .in_sequence(&mut sequence)
        .returning(|_, _, _| Ok(failed("boom")));
    host.expect_sleep()
        .withf(|seconds| *seconds == 10)
        .times(1)
        .in_sequence(&mut sequence)
        .return_const(());
    host.expect_run()
        .withf(|_, arguments, input| {
            arguments == ["api", "graphql", "--input", "-"] && input.contains("\"query\":\"q\"")
        })
        .times(1)
        .in_sequence(&mut sequence)
        .returning(|_, _, _| Ok(ok("{\"data\":{\"a\":1}}")));

    // Act
    let data = Github::new(&host).graphql("q", &json!({"n": 1}))?;

    // Assert
    assert_eq!(data, json!({"a": 1}));

    Ok(())
}

#[test]
fn graphql_without_data_is_null_and_a_failure_that_lasts_is_reported() {
    // Arrange
    let mut host = MockHost::new();
    let mut sequence = Sequence::new();
    host.expect_run()
        .times(1)
        .in_sequence(&mut sequence)
        .returning(|_, _, _| Ok(ok("{}")));
    host.expect_run()
        .times(6)
        .in_sequence(&mut sequence)
        .returning(|_, _, _| Ok(failed("still down")));
    host.expect_sleep().times(6).return_const(());
    let github = Github::new(&host);

    // Act
    let empty = github.graphql("q", &Value::Null);
    let lasting = github.graphql("q", &Value::Null);

    // Assert
    assert_eq!(empty, Ok(Value::Null));
    assert_eq!(lasting, Err("graphql kept failing: still down".to_string()));
}

#[test]
fn graphql_fails_on_a_body_that_is_not_json() {
    // Arrange
    let mut host = MockHost::new();
    host.expect_run().returning(|_, _, _| Ok(ok("<html>")));

    // Act
    let result = Github::new(&host).graphql("q", &Value::Null);

    // Assert
    assert!(result.is_err());
}

#[test]
fn paginated_reads_pages_until_a_short_one() -> Result<(), String> {
    // Arrange
    let mut host = MockHost::new();
    let mut sequence = Sequence::new();
    let full = Value::Array(vec![json!(1); 100]).to_string();
    host.expect_run()
        .withf(|_, arguments, _| arguments[3] == "repos/o/r/issues/1/timeline?per_page=100&page=1")
        .times(1)
        .in_sequence(&mut sequence)
        .returning(move |_, _, _| Ok(ok(&full)));
    host.expect_run()
        .withf(|_, arguments, _| arguments[3] == "repos/o/r/issues/1/timeline?per_page=100&page=2")
        .times(1)
        .in_sequence(&mut sequence)
        .returning(|_, _, _| Ok(ok("[2,3]")));

    // Act
    let items = Github::new(&host).paginated("o/r", "issues/1/timeline", None)?;

    // Assert
    assert_eq!(items.len(), 102);

    Ok(())
}

#[test]
fn paginated_reads_a_wrapped_list_and_extends_an_existing_query() -> Result<(), String> {
    // Arrange
    let mut host = MockHost::new();
    host.expect_run()
        .withf(|_, arguments, _| arguments[3] == "repos/o/r/runs?state=x&per_page=100&page=1")
        .times(1)
        .returning(|_, _, _| Ok(ok("{\"workflow_runs\":[{\"id\":1}]}")));

    // Act
    let items = Github::new(&host).paginated("o/r", "runs?state=x", Some("workflow_runs"))?;

    // Assert
    assert_eq!(items, vec![json!({"id": 1})]);

    Ok(())
}

#[test]
fn paginated_rejects_a_body_that_is_not_a_list() {
    // Arrange
    let mut host = MockHost::new();
    host.expect_run()
        .returning(|_, _, _| Ok(ok("{\"message\":\"x\"}")));

    // Act
    let result = Github::new(&host).paginated("o/r", "pulls", None);

    // Assert
    assert!(result.is_err());
}

#[test]
fn excerpt_trims_and_limits() {
    // Assert
    assert_eq!(excerpt("  abcdef \n", 3), "abc");
}
