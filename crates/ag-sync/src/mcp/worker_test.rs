//! `report_worker`: a tool of the caller's account, which works on every
//! address and for every token that is not limited to one project.

use serde_json::{Value, json};

use super::super::render::WORKER_NEEDS_ACCOUNT_TOKEN;
use super::super::{McpCaller, SyncMcp};
use super::{TestResult, answer};
use crate::domain::project::ProjectKey;
use crate::service::test_support::{Harness, OWNER, PROJECT_KEY, access, failing_service, octocat};

/// Returns `error` as the suite's error.
fn debug(error: impl std::fmt::Debug) -> Box<dyn std::error::Error> {
    format!("{error:?}").into()
}

/// What a report of the worker `name` of `pool` says, with `extra`
/// arguments.
pub(super) fn report(name: &str, pool: &str, extra: &Value) -> Value {
    let mut report = json!({
        "cores": 8,
        "disk_free_gb": 120,
        "disk_total_gb": 500,
        "load_1m": 2.5,
        "load_5m": 2.0,
        "load_15m": 1.5,
        "max_slots": 4,
        "memory_pressure": "normal",
        "name": name,
        "pool": pool,
        "repositories": ["octo/widgets"],
    });
    if let (Some(report), Some(extra)) = (report.as_object_mut(), extra.as_object()) {
        report.extend(extra.clone());
    }

    report
}

/// A server and `octocat` on the address that names no project and on one
/// that names a project.
struct Fixture {
    keyed: McpCaller,
    keyless: McpCaller,
    server: SyncMcp,
}

impl Fixture {
    async fn new() -> TestResult<Self> {
        let harness = Harness::new().await.map_err(debug)?;
        let project = access(OWNER, OWNER, PROJECT_KEY).map_err(debug)?;

        Ok(Self {
            keyed: McpCaller {
                account: octocat(),
                project: Some(project),
                project_scope: None,
            },
            keyless: McpCaller {
                account: octocat(),
                project: None,
                project_scope: None,
            },
            server: SyncMcp::new(harness.service, true),
        })
    }

    /// Calls `report_worker` as `caller` and returns whether it is a tool
    /// error, and its text.
    async fn report(&self, caller: &McpCaller, arguments: &Value) -> TestResult<(bool, String)> {
        let result = self
            .server
            .call(caller, "report_worker", arguments.as_object().cloned())
            .await?;

        Ok(answer(&result))
    }

    /// Calls `tool` with `arguments` as `octocat` on the project's address
    /// and returns whether it is a tool error, and its text.
    async fn call(&self, tool: &'static str, arguments: Value) -> TestResult<(bool, String)> {
        let result = self
            .server
            .call(&self.keyed, tool, arguments.as_object().cloned())
            .await?;

        Ok(answer(&result))
    }
}

#[tokio::test]
async fn a_report_works_on_the_keyless_address_without_project_arguments() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;

    // Act
    let keyless = fixture
        .report(&fixture.keyless, &report("studio", "home", &json!({})))
        .await?;
    let keyed = fixture
        .report(&fixture.keyed, &report("laptop", "Home", &json!({})))
        .await?;

    // Assert
    assert!(!keyless.0, "{}", keyless.1);
    assert!(
        keyless.1.starts_with(
            "Worker \"studio\" reported to pool \"home\". Free slots: 4 of 4.\nNext task: none is \
             ready for it."
        ),
        "{}",
        keyless.1
    );
    assert!(
        keyless.1.ends_with(
            "\nReport again when a task starts or ends on the machine, and otherwise within 60 \
             minutes: a worker that stays silent for 90 minutes reads offline and takes no \
             work.\n\nPool \"home\":\n- \"studio\": Free slots: 4 of 4."
        ),
        "{}",
        keyless.1
    );
    assert!(!keyed.0, "{}", keyed.1);
    assert!(
        keyed
            .1
            .ends_with("- \"laptop\": Free slots: 4 of 4.\n- \"studio\": Free slots: 4 of 4."),
        "{}",
        keyed.1
    );
    assert!(!keyed.1.contains("In project"), "{}", keyed.1);

    Ok(())
}

#[tokio::test]
async fn a_token_limited_to_one_project_is_refused_and_stores_nothing() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;
    let scoped = McpCaller {
        project_scope: Some(ProjectKey::parse(PROJECT_KEY).map_err(debug)?),
        ..fixture.keyed.clone()
    };

    // Act
    let refused = fixture
        .report(&scoped, &report("studio", "home", &json!({})))
        .await?;
    let unscoped = fixture
        .report(&fixture.keyless, &report("laptop", "home", &json!({})))
        .await?;

    // Assert
    assert_eq!(refused, (true, WORKER_NEEDS_ACCOUNT_TOKEN.to_owned()));
    assert!(!unscoped.1.contains("studio"), "{}", unscoped.1);

    Ok(())
}

#[tokio::test]
async fn only_a_caller_that_acts_for_its_account_is_offered_the_tool() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;
    let scoped = McpCaller {
        project_scope: Some(ProjectKey::parse(PROJECT_KEY).map_err(debug)?),
        ..fixture.keyed.clone()
    };
    let offers = |caller: &McpCaller| {
        fixture
            .server
            .listed_tools(caller)
            .iter()
            .any(|tool| tool.name == "report_worker")
    };

    // Act
    let offered = [
        offers(&fixture.keyless),
        offers(&fixture.keyed),
        offers(&scoped),
    ];

    // Assert
    assert_eq!(offered, [true, true, false]);

    Ok(())
}

#[tokio::test]
async fn a_malformed_report_is_refused_naming_its_field() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;
    let cases = [
        (json!({ "name": "two words" }), "name must be 1 to 64"),
        (json!({ "pool": "" }), "pool must be 1 to 64"),
        (json!({ "max_slots": 33 }), "max_slots must be 1 to 32"),
        (
            json!({ "repositories": ["widgets"] }),
            "repositories must name",
        ),
        (json!({ "cores": 0 }), "cores must be 1 to 4096"),
        (json!({ "load_5m": 100_001 }), "load_5m must be 0 to 100000"),
        (
            json!({ "disk_total_gb": 2_000_000 }),
            "disk_total_gb must be at most",
        ),
        (
            json!({ "disk_free_gb": 501 }),
            "disk_free_gb must be at most disk_total_gb",
        ),
        (
            json!({ "disk_floor_gb": 2_000_000 }),
            "disk_floor_gb must be at most",
        ),
    ];

    for (extra, field) in cases {
        // Act
        let refused = fixture
            .report(&fixture.keyless, &report("studio", "home", &extra))
            .await?;

        // Assert
        assert!(refused.0, "{field}: {}", refused.1);
        assert!(refused.1.starts_with(field), "{field}: {}", refused.1);
        assert!(
            refused.1.ends_with("Fix it and call the tool again."),
            "{}",
            refused.1
        );
    }

    Ok(())
}

#[tokio::test]
async fn arguments_that_do_not_fit_the_schema_are_refused_with_the_reason() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;

    // Act
    let missing = fixture
        .report(&fixture.keyless, &json!({ "name": "studio" }))
        .await?;
    let wrong = fixture
        .report(
            &fixture.keyless,
            &report("studio", "home", &json!({ "memory_pressure": "high" })),
        )
        .await?;
    let none = fixture
        .server
        .call(&fixture.keyless, "report_worker", None)
        .await?;

    // Assert
    for (refused, text) in [&missing, &wrong, &answer(&none)] {
        assert!(*refused, "{text}");
        assert!(
            text.starts_with("The arguments of report_worker are not valid: "),
            "{text}"
        );
        assert!(
            text.ends_with("Fix them and call report_worker again."),
            "{text}"
        );
    }

    Ok(())
}

#[tokio::test]
async fn the_answer_says_why_a_worker_has_no_free_slot() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;
    let cases = [
        (
            json!({ "load_1m": 8 }),
            "No free slots: its load over the last minute, 8, is at or above its 8 cores.",
        ),
        (
            json!({ "memory_pressure": "warn" }),
            "No free slots: its memory pressure is warn.",
        ),
        (
            json!({ "disk_free_gb": 3 }),
            "No free slots: its free disk, 3 GB, is under 50 GB.",
        ),
        (
            json!({ "disk_floor_gb": 200 }),
            "No free slots: its free disk, 120 GB, is under 200 GB.",
        ),
    ];

    for (extra, expected) in cases {
        // Act
        let answer = fixture
            .report(&fixture.keyless, &report("studio", "home", &extra))
            .await?;

        // Assert
        assert!(!answer.0, "{}", answer.1);
        assert!(answer.1.contains(expected), "{expected}: {}", answer.1);
    }

    Ok(())
}

#[tokio::test]
async fn a_failing_store_answers_the_internal_failure() -> TestResult {
    // Arrange
    let server = SyncMcp::new(failing_service(Some(octocat())), true);
    let caller = McpCaller {
        account: octocat(),
        project: None,
        project_scope: None,
    };

    // Act
    let result = server
        .call(
            &caller,
            "report_worker",
            report("studio", "home", &json!({})).as_object().cloned(),
        )
        .await?;

    // Assert
    assert_eq!(
        answer(&result),
        (true, super::super::render::INTERNAL_FAILURE.to_owned())
    );

    Ok(())
}

#[tokio::test]
async fn a_claim_for_a_worker_shows_it_to_readers_and_in_the_workers_report() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;
    fixture
        .report(&fixture.keyless, &report("studio", "home", &json!({})))
        .await?;
    let call = |tool, arguments| fixture.call(tool, arguments);
    let created = call(
        "create_task",
        json!({
            "title": "Ship the widget",
            "brief": "Ship it.",
            "milestone": 1,
            "claim": true,
            "worker": "Studio",
            "acceptance_criteria": ["It ships"],
            "human_input": { "level": "none" },
        }),
    )
    .await?;
    call(
        "create_task",
        json!({
            "title": "Fix the gadget",
            "brief": "Fix it.",
            "milestone": 1,
            "claim": false,
            "acceptance_criteria": ["It works"],
            "human_input": { "level": "none" },
        }),
    )
    .await?;

    // Act
    let claimed = call("claim_task", json!({ "number": 2, "worker": "studio" })).await?;
    let unknown = call(
        "claim_task",
        json!({ "number": 2, "worker": "desk", "takeover": true }),
    )
    .await?;
    let read = call("get_task", json!({ "number": 1 })).await?;
    let context = call("project_context", json!({})).await?;
    let reported = fixture
        .report(&fixture.keyless, &report("studio", "home", &json!({})))
        .await?;

    // Assert
    assert!(
        created
            .1
            .starts_with("Created #1 Ship the widget on worker \"studio\"."),
        "{}",
        created.1
    );
    assert!(
        claimed
            .1
            .starts_with("You hold #2 Fix the gadget on worker \"studio\"."),
        "{}",
        claimed.1
    );
    assert!(unknown.0, "{}", unknown.1);
    assert!(unknown.1.contains("worker must be"), "{}", unknown.1);
    assert!(read.1.contains("on worker \"studio\""), "{}", read.1);
    assert!(context.1.contains("on worker \"studio\""), "{}", context.1);
    assert!(
        reported.1.contains(
            "Running tasks:\n- acme #1 Ship the widget\n- acme #2 Fix the gadget\nNext task: "
        ),
        "{}",
        reported.1
    );
    assert!(
        reported
            .1
            .starts_with("Worker \"studio\" reported to pool \"home\". Free slots: 2 of 4."),
        "{}",
        reported.1
    );

    Ok(())
}
