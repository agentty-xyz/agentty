//! A script that reports usage over plain HTTP, with a bearer token and no MCP
//! library: the request the documentation shows, sent as it stands there.

use std::path::Path;
use std::sync::Arc;

use axum::http::{HeaderValue, StatusCode, header};
use serde_json::{Value, json};

use super::{mcp_request, with_token};
use crate::http::test_support::{TestResult, send, test_router};
use crate::service::SyncService;
use crate::service::test_support::{Harness, octocat};

/// The page that shows the request, relative to the crate. The test reads it
/// when it runs, so it is no input the crate's consumers depend on.
const PAGE: &str = "../../docs/site/content/docs/sync/mcp.md";

/// Returns the shell example of the page and the body it sends.
fn example() -> TestResult<(String, Value)> {
    let page = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(PAGE))?;
    let script = page
        .split("```bash\n")
        .filter_map(|rest| rest.split("```").next())
        .find(|script| script.contains("report_usage"))
        .ok_or("the page has no example of report_usage")?;
    let body = script
        .split_once("--data '")
        .and_then(|(_, rest)| rest.split_once('\''))
        .map(|(body, _)| body)
        .ok_or("the example sends no body")?;

    Ok((script.to_owned(), serde_json::from_str(body)?))
}

/// Creates a task in the harness's project that nobody claims.
async fn task(service: &SyncService, harness_project: &Harness) -> TestResult<u64> {
    let request = serde_json::from_value(json!({
        "acceptance_criteria": ["It works"],
        "actor": { "github_id": octocat().github_id, "github_login": "octocat" },
        "brief": "Goal",
        "human_input": { "level": "none" },
        "milestone": 1,
        "title": "Add search",
    }))?;
    let created = service
        .create_task_as_administrator(&harness_project.project, &request)
        .await
        .map_err(|error| format!("{error:?}"))?;

    Ok(created.task.number)
}

#[tokio::test]
async fn the_documented_request_reports_corrects_and_removes_usage_without_an_agent() -> TestResult
{
    // Arrange
    let (harness, token) = with_token().await?;
    let number = task(&harness.service, &harness).await?;
    let router = test_router(Arc::clone(&harness.service));
    let (script, documented) = example()?;
    let call = async |change: Value| -> TestResult<(bool, String)> {
        let mut body = documented.clone();
        let arguments = &mut body["params"]["arguments"];
        arguments["number"] = json!(number);
        if let (Some(arguments), Some(change)) = (arguments.as_object_mut(), change.as_object()) {
            arguments.extend(change.clone());
            arguments.retain(|_, value| !value.is_null());
        }
        let request = mcp_request("/mcp/acme", Some(&token), serde_json::to_vec(&body)?)?;
        let answer = send(&router, request).await?;
        assert_eq!(answer.status, StatusCode::OK, "a refusal is no HTTP error");
        let result = &answer.json()?["result"];

        Ok((
            result["isError"].as_bool().ok_or("no isError")?,
            result["content"][0]["text"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
        ))
    };

    // Act
    let reported = call(json!({})).await?;
    let corrected = call(json!({ "output_tokens": 900 })).await?;
    let missing_task = call(json!({ "number": 99 })).await?;
    let removed = call(json!({
        "remove": true, "input_tokens": null, "cached_input_tokens": null, "output_tokens": null,
        "label": null, "basis": null,
    }))
    .await?;

    // Assert
    for part in [
        "--header \"Authorization: Bearer $AGENTTY_SYNC_TOKEN\"",
        "--header \"Accept: application/json, text/event-stream\"",
        ".result.isError",
    ] {
        assert!(script.contains(part), "{part}: {script}");
    }
    assert!(!reported.0, "{}", reported.1);
    assert!(reported.1.contains(": new source.\n"), "{}", reported.1);
    assert!(!corrected.0, "{}", corrected.1);
    assert!(
        corrected.1.contains(": replaced an earlier report.\n")
            && corrected.1.contains("- output_tokens: 900 from 1 source"),
        "{}",
        corrected.1
    );
    assert!(missing_task.0, "{}", missing_task.1);
    assert!(!removed.0, "{}", removed.1);
    assert!(
        removed.1.ends_with("Task usage: not reported"),
        "{}",
        removed.1
    );

    Ok(())
}

#[tokio::test]
async fn a_request_that_accepts_json_alone_is_refused_by_the_transport() -> TestResult {
    // Arrange
    let (harness, token) = with_token().await?;
    let router = test_router(harness.service);
    let (_, body) = example()?;
    let mut request = mcp_request("/mcp/acme", Some(&token), serde_json::to_vec(&body)?)?;
    request
        .headers_mut()
        .insert(header::ACCEPT, HeaderValue::from_static("application/json"));

    // Act
    let answer = send(&router, request).await?;

    // Assert
    assert_eq!(answer.status, StatusCode::NOT_ACCEPTABLE);

    Ok(())
}
