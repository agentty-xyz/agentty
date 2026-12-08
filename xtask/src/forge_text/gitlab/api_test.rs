//! Retry and paging tests of the GitLab adapter over a scripted host.

use mockall::Sequence;
use serde_json::{Value, json};

use crate::forge_text::confine::Repository;
use crate::forge_text::github::Failure;
use crate::forge_text::gitlab::api::{Gitlab, failure};
use crate::forge_text::host::MockHost;
use crate::forge_text::scripted_test::{failed, ok};

fn repository() -> Result<Repository, String> {
    Repository::parse_gitlab("my_group/check")
}

#[test]
fn failures_are_read_from_the_message() {
    // Assert
    for message in [
        "HTTP 405 method not allowed",
        "HTTP 406 branch cannot be merged",
        "HTTP 409 conflict",
        "HTTP 422 unprocessable",
    ] {
        assert_eq!(failure(message), Failure::Conflict, "{message}");
    }
    for message in [
        "HTTP 429 slow down",
        "HTTP 500 oops",
        "HTTP 502 bad gateway",
        "HTTP 503 unavailable",
        "HTTP 504 gateway timeout",
        "Rate limit exceeded",
        "request Timeout",
    ] {
        assert_eq!(failure(message), Failure::Throttled, "{message}");
    }
    assert_eq!(failure("HTTP 404 not found"), Failure::Fatal);
}

#[test]
fn the_project_is_addressed_by_its_encoded_path() -> Result<(), String> {
    // Arrange
    let mut host = MockHost::new();
    host.expect_run()
        .withf(|program, arguments, input| {
            program == "glab"
                && arguments
                    == [
                        "api",
                        "-X",
                        "GET",
                        "projects/my_group%2Fcheck/merge_requests/3",
                    ]
                && input.is_empty()
        })
        .returning(|_, _, _| Ok(ok("{\"iid\":3}")));
    let repository = repository()?;
    let gitlab = Gitlab::new(&host, &repository);

    // Act
    let body = gitlab.rest("GET", "merge_requests/3", None)?;

    // Assert
    assert_eq!(body["iid"], 3);
    assert_eq!(gitlab.slug(), "my_group/check");

    Ok(())
}

#[test]
fn a_payload_goes_in_as_json_on_standard_input() -> Result<(), String> {
    // Arrange
    let mut host = MockHost::new();
    host.expect_run()
        .withf(|_, arguments, input| {
            arguments
                == [
                    "api",
                    "-X",
                    "POST",
                    "version; rm -rf",
                    "--input",
                    "-",
                    "-H",
                    "Content-Type: application/json",
                ]
                && input == "{\"title\":\"a\"}"
        })
        .returning(|_, _, _| Ok(ok("  \n")));
    let repository = repository()?;

    // Act
    let body = Gitlab::new(&host, &repository).global(
        "POST",
        "version; rm -rf",
        Some(&json!({"title": "a"})),
    )?;

    // Assert
    assert!(body.is_null());

    Ok(())
}

#[test]
fn a_conflict_waits_briefly_and_a_throttle_waits_longer_before_the_repeat() -> Result<(), String> {
    // Arrange
    let mut host = MockHost::new();
    let mut sequence = Sequence::new();
    host.expect_run()
        .times(1)
        .in_sequence(&mut sequence)
        .returning(|_, _, _| Ok(failed("HTTP 405 not mergeable")));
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
    let repository = repository()?;

    // Act
    let body = Gitlab::new(&host, &repository).global("GET", "x", None)?;

    // Assert
    assert_eq!(body, json!([1]));

    Ok(())
}

#[test]
fn a_failure_a_repeat_cannot_fix_stops_the_call() -> Result<(), String> {
    // Arrange
    let mut host = MockHost::new();
    host.expect_run()
        .times(1)
        .returning(|_, _, _| Ok(failed("HTTP 404 not found")));
    let repository = repository()?;

    // Act
    let result = Gitlab::new(&host, &repository).rest("GET", "merge_requests/9", None);

    // Assert
    assert_eq!(result, Err("GET 9 failed: HTTP 404 not found".to_string()));

    Ok(())
}

#[test]
fn a_call_gives_up_after_its_attempts() -> Result<(), String> {
    // Arrange
    let mut host = MockHost::new();
    host.expect_run()
        .times(10)
        .returning(|_, _, _| Ok(failed("HTTP 409")));
    host.expect_sleep().times(10).return_const(());
    let repository = repository()?;

    // Act
    let result = Gitlab::new(&host, &repository).global("GET", "x", None);

    // Assert
    assert_eq!(result, Err("GET x kept failing".to_string()));

    Ok(())
}

#[test]
fn an_unreadable_body_and_a_host_error_are_errors() -> Result<(), String> {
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
        .returning(|_, _, _| Err("no glab".to_string()));
    let repository = repository()?;
    let gitlab = Gitlab::new(&host, &repository);

    // Assert
    assert!(gitlab.global("GET", "x", None).is_err());
    assert_eq!(gitlab.global("GET", "x", None), Err("no glab".to_string()));

    Ok(())
}

#[test]
fn graphql_returns_data_and_retries_a_failure_and_an_error_answer() -> Result<(), String> {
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
        .times(1)
        .in_sequence(&mut sequence)
        .returning(|_, _, _| Ok(ok("{\"errors\":[{\"message\":\"busy\"}]}")));
    host.expect_sleep()
        .withf(|seconds| *seconds == 20)
        .times(1)
        .in_sequence(&mut sequence)
        .return_const(());
    host.expect_run()
        .withf(|program, arguments, input| {
            program == "glab"
                && arguments
                    == [
                        "api",
                        "graphql",
                        "--input",
                        "-",
                        "-H",
                        "Content-Type: application/json",
                    ]
                && input == "{\"query\":\"q\"}"
        })
        .times(1)
        .in_sequence(&mut sequence)
        .returning(|_, _, _| Ok(ok("{\"data\":{\"a\":1}}")));
    let repository = repository()?;

    // Act
    let data = Gitlab::new(&host, &repository).graphql("q")?;

    // Assert
    assert_eq!(data, json!({"a": 1}));

    Ok(())
}

#[test]
fn graphql_without_data_is_null_and_an_answer_with_errors_that_lasts_is_reported()
-> Result<(), String> {
    // Arrange
    let mut empty = MockHost::new();
    empty
        .expect_run()
        .times(1)
        .returning(|_, _, _| Ok(ok("{}")));
    let mut failing = MockHost::new();
    failing
        .expect_run()
        .times(6)
        .returning(|_, _, _| Ok(ok("{\"errors\":[\"nope\"]}")));
    failing.expect_sleep().times(6).return_const(());
    let repository = repository()?;

    // Act
    let data = Gitlab::new(&empty, &repository).graphql("q")?;
    let result = Gitlab::new(&failing, &repository).graphql("q");

    // Assert
    assert!(data.is_null());
    assert!(result.is_err_and(
        |message| message.starts_with("graphql kept failing: ") && message.contains("nope")
    ));

    Ok(())
}

#[test]
fn graphql_fails_at_once_on_an_unreadable_body_and_on_a_host_error() -> Result<(), String> {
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
        .returning(|_, _, _| Err("no glab".to_string()));
    let repository = repository()?;
    let gitlab = Gitlab::new(&host, &repository);

    // Assert
    assert!(gitlab.graphql("q").is_err());
    assert_eq!(gitlab.graphql("q"), Err("no glab".to_string()));

    Ok(())
}

#[test]
fn a_list_is_read_page_after_page_until_a_short_one() -> Result<(), String> {
    // Arrange
    let mut host = MockHost::new();
    host.expect_run()
        .withf(|_, arguments, _| arguments[3].ends_with("notes?sort=asc&per_page=100&page=1"))
        .times(1)
        .returning(|_, _, _| {
            Ok(ok(
                &Value::Array((0..100).map(Value::from).collect()).to_string()
            ))
        });
    host.expect_run()
        .withf(|_, arguments, _| arguments[3].ends_with("notes?sort=asc&per_page=100&page=2"))
        .times(1)
        .returning(|_, _, _| Ok(ok("[100,101]")));
    let repository = repository()?;

    // Act
    let items = Gitlab::new(&host, &repository).paginated("notes?sort=asc")?;

    // Assert
    assert_eq!(items.len(), 102);

    Ok(())
}

#[test]
fn a_list_without_a_query_starts_one_and_an_object_is_no_list() -> Result<(), String> {
    // Arrange
    let mut host = MockHost::new();
    host.expect_run()
        .withf(|_, arguments, _| arguments[3].ends_with("pipelines?per_page=100&page=1"))
        .times(1)
        .returning(|_, _, _| Ok(ok("{}")));
    let repository = repository()?;

    // Act
    let result = Gitlab::new(&host, &repository).paginated("pipelines");

    // Assert
    assert!(result.is_err_and(|message| message.ends_with("did not return a list")));

    Ok(())
}

#[test]
fn markdown_is_rendered_in_the_project_and_returns_its_html() -> Result<(), String> {
    // Arrange
    let mut host = MockHost::new();
    host.expect_run()
        .withf(|_, arguments, input| {
            arguments[3] == "markdown"
                && input.contains("\"gfm\":true")
                && input.contains("\"project\":\"my_group/check\"")
                && input.contains("\"text\":\"*a*\"")
        })
        .times(1)
        .returning(|_, _, _| Ok(ok("{\"html\":\"<p>a</p>\"}")));
    let repository = repository()?;

    // Act
    let html = Gitlab::new(&host, &repository).markdown("*a*")?;

    // Assert
    assert_eq!(html, "<p>a</p>");

    Ok(())
}

#[test]
fn markdown_without_html_is_an_error() -> Result<(), String> {
    // Arrange
    let mut host = MockHost::new();
    host.expect_run().times(1).returning(|_, _, _| Ok(ok("{}")));
    let repository = repository()?;

    // Act
    let result = Gitlab::new(&host, &repository).markdown("a");

    // Assert
    assert_eq!(result, Err("The markdown answer has no html".to_string()));

    Ok(())
}
