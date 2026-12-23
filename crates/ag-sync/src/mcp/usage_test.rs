//! `report_usage`: a report, its correction, and its removal, what each
//! answers, who may ask, and what `get_task` shows of them.

use ag_sync_types::model::TaskLink;
use ag_sync_types::usage::{Figures, UsageReport};
use serde_json::{Value, json};

use super::super::SyncMcp;
use super::super::render::INTERNAL_FAILURE;
use super::{Fixture, TestResult, tool};
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::link::LinkChange;
use crate::service::USAGE_SOURCES_SHOWN;
use crate::service::test_support::{OWNER, PROJECT_KEY, STRANGER, access, failing_service};

/// The figures a report leaves out when it states the input tokens alone.
const ALL_BUT_INPUT: &str = "not reported: cached_input_tokens, output_tokens, active_seconds, \
                             cpu_seconds, memory_gb_seconds";

/// Returns a report of `source` on #1 with the input tokens `input`.
fn input(source: &str, input: u64) -> Value {
    json!({ "number": 1, "source": source, "input_tokens": input })
}

/// Returns a fixture whose project has the member `hubot`, who asks for it as
/// itself.
async fn with_member() -> TestResult<Fixture> {
    let mut fixture = Fixture::new().await?;
    fixture.admit_hubot().await?;
    let project = access(STRANGER, OWNER, PROJECT_KEY).map_err(|refusal| format!("{refusal:?}"))?;
    fixture.hubot.project = Some(project);

    Ok(fixture)
}

/// Returns a fixture whose project has the unclaimed #1 and the member `hubot`.
async fn shared() -> TestResult<Fixture> {
    let fixture = with_member().await?;
    fixture
        .ok(
            "create_task",
            json!({
                "acceptance_criteria": ["It works"],
                "brief": "Goal",
                "claim": false,
                "human_input": { "level": "none" },
                "milestone": 1,
                "title": "Add search",
            }),
        )
        .await?;

    Ok(fixture)
}

/// Returns the lines of `text` from the task's usage to the next group.
fn usage_of(text: &str) -> &str {
    let from = text.find("Task usage").unwrap_or(text.len());
    let usage = &text[from..];

    usage.split("\nHuman input").next().unwrap_or_default()
}

#[tokio::test]
async fn a_report_and_its_correction_answer_the_figures_before_and_now_with_the_totals()
-> TestResult {
    // Arrange
    let fixture = shared().await?;
    let full = json!({
        "active_seconds": 60,
        "as_of_ms": TEST_NOW_MS,
        "basis": "measured",
        "cached_input_tokens": 0,
        "cpu_seconds": 30,
        "input_tokens": 10,
        "label": "build",
        "measured_by": "counter-1.2",
        "memory_gb_seconds": 5,
        "model": "vendor/large:4@x[1m]",
        "number": 1,
        "output_tokens": 4,
        "source": "run-1",
    });

    // Act
    let first = fixture.ok("report_usage", full).await?;
    let second = fixture.ok("report_usage", input("run-1", 12)).await?;

    // Assert: a reported 0 is a figure, and one the correction leaves out is
    // unknown again.
    let full = "input_tokens 10, cached_input_tokens 0, output_tokens 4, active_seconds 60, \
                cpu_seconds 30, memory_gb_seconds 5; label build; model vendor/large:4@x[1m]; \
                measured by counter-1.2; basis measured; as of 2026-11-24T10:00:00Z";
    assert_eq!(
        first,
        format!(
            "Usage of #1, source run-1 by octocat: new source.\nBefore: not reported\nNow: \
             {full}\nTask usage, added up over the sources that reported it, so at least:\n- \
             input_tokens: 10 from 1 source (1 measured)\n- cached_input_tokens: 0 from 1 source \
             (1 measured)\n- output_tokens: 4 from 1 source (1 measured)\n- active_seconds: 60 \
             from 1 source (1 measured)\n- cpu_seconds: 30 from 1 source (1 measured)\n- \
             memory_gb_seconds: 5 from 1 source (1 measured)"
        )
    );
    assert_eq!(
        second,
        format!(
            "Usage of #1, source run-1 by octocat: replaced an earlier report.\nBefore: \
             {full}\nNow: input_tokens 12; {ALL_BUT_INPUT}\nTask usage, added up over the sources \
             that reported it, so at least:\n- input_tokens: 12 from 1 source (1 basis not \
             stated)\n- {ALL_BUT_INPUT}"
        )
    );

    Ok(())
}

#[tokio::test]
async fn a_member_removes_only_its_own_report_and_the_owner_anyones() -> TestResult {
    // Arrange
    let fixture = shared().await?;
    let remove = |reporter: Option<&str>| json!({ "number": 1, "source": "run-1", "remove": true, "reporter": reporter });
    let as_hubot = async |arguments| {
        fixture
            .call(&fixture.hubot, "report_usage", arguments)
            .await
    };
    fixture.ok("report_usage", input("run-1", 10)).await?;
    as_hubot(input("run-1", 7)).await?;

    // Act
    let refused = as_hubot(remove(Some("octocat"))).await?;
    let unknown = as_hubot(remove(Some("ghost"))).await?;
    let own = as_hubot(remove(Some("@Hubot"))).await?;
    as_hubot(input("run-1", 7)).await?;
    let by_owner = fixture.ok("report_usage", remove(Some("@hubot"))).await?;
    let again = fixture.ok("report_usage", remove(Some("hubot"))).await?;
    let last = fixture.ok("report_usage", remove(None)).await?;
    let read = fixture.ok("get_task", json!({ "number": 1 })).await?;

    // Assert
    let not_owner = "Only the project's owner manages its invitations, its members, and its \
                     repositories, and removes another account's usage report.";
    assert_eq!(refused, (true, not_owner.to_owned()));
    assert_eq!(unknown, (true, not_owner.to_owned()));
    let removed = format!(
        "Usage of #1, source run-1 by hubot: removed the report.\nBefore: input_tokens 7; \
         {ALL_BUT_INPUT}\nNow: not reported\nTask usage, added up over the sources that reported \
         it, so at least:\n- input_tokens: 10 from 1 source (1 basis not stated)\n- \
         {ALL_BUT_INPUT}"
    );
    assert_eq!(own, (false, removed.clone()));
    assert_eq!(by_owner, removed);
    assert!(
        again.starts_with(
            "#1 has no report of that source by that reporter, so nothing was removed.\nTask \
             usage, added up"
        ),
        "{again}"
    );
    assert!(
        last.contains("\nNow: not reported\nTask usage: not reported"),
        "{last}"
    );
    assert_eq!(usage_of(&read), "Task usage: not reported");

    Ok(())
}

#[tokio::test]
async fn get_task_shows_each_total_with_its_basis_and_the_latest_ten_sources() -> TestResult {
    // Arrange
    let fixture = shared().await?;
    let unread = fixture.ok("get_task", json!({ "number": 1 })).await?;
    let mut report = input("run-0", 100);
    report["basis"] = json!("measured");
    fixture.ok("report_usage", report).await?;
    let alone = fixture.ok("get_task", json!({ "number": 1 })).await?;
    for source in 1..=USAGE_SOURCES_SHOWN + 1 {
        fixture.clock.advance(1_000);
        let mut report = json!({ "number": 1, "source": format!("run-{source}") });
        report["output_tokens"] = json!(source);
        if source == 1 {
            report["input_tokens"] = json!(20);
            report["basis"] = json!("estimated");
        }
        fixture.ok("report_usage", report).await?;
    }

    // Act
    let read = fixture.ok("get_task", json!({ "number": 1 })).await?;

    // Assert
    assert_eq!(usage_of(&unread), "Task usage: not reported");
    assert!(
        usage_of(&alone).ends_with(&format!(
            "\nUsage sources, latest report first (1):\n- run-0 by octocat, reported \
             2026-11-24T10:00:00Z: input_tokens 100; {ALL_BUT_INPUT}; basis measured"
        )),
        "{alone}"
    );
    let usage = usage_of(&read);
    assert!(
        usage.contains(
            "\n- input_tokens: 120 from 2 sources (1 measured, 1 estimated)\n- output_tokens: 66 \
             from 11 sources (1 estimated, 10 basis not stated)\n- not reported: \
             cached_input_tokens, active_seconds, cpu_seconds, memory_gb_seconds\nUsage sources, \
             latest report first (12):\n- run-11 by octocat, reported 2026-11-24T10:00:11Z: \
             output_tokens 11; not reported: input_tokens, cached_input_tokens, active_seconds, \
             cpu_seconds, memory_gb_seconds\n- run-10 by octocat"
        ),
        "{usage}"
    );
    assert!(usage.ends_with("\nand 2 more"), "{usage}");
    assert_eq!(usage.matches(" by octocat, reported ").count(), 10);
    assert!(
        !usage.contains("run-1 by") && !usage.contains("run-0 by"),
        "{usage}"
    );

    Ok(())
}

#[tokio::test]
async fn a_report_needs_no_claim_and_is_taken_after_the_task_is_done() -> TestResult {
    // Arrange
    let fixture = with_member().await?;
    let claim_id = fixture.claimed("Add search").await?;
    fixture
        .ok(
            "finish_task",
            json!({ "number": 1, "claim_id": claim_id, "summary": "Added", "criteria_met": [1] }),
        )
        .await?;

    // Act
    let (refused, text) = fixture
        .call(&fixture.hubot, "report_usage", input("run-1", 10))
        .await?;
    let read = fixture.ok("get_task", json!({ "number": 1 })).await?;

    // Assert
    assert!(!refused && text.contains("by hubot: new source."), "{text}");
    assert!(read.contains("\nState: done\n"), "{read}");
    assert!(read.contains("- input_tokens: 10 from 1 source"), "{read}");

    Ok(())
}

#[tokio::test]
async fn a_refused_report_names_what_to_change() -> TestResult {
    // Arrange
    let fixture = shared().await?;
    let mut dated = input("run-1", 10);
    dated["as_of_ms"] = json!(TEST_NOW_MS);
    fixture.ok("report_usage", dated).await?;
    let with = |field: &str, value: Value| {
        let mut arguments = input("run-1", 10);
        arguments[field] = value;

        arguments
    };
    let older = format!(
        "as_of_ms must not be before {TEST_NOW_MS}, the as_of_ms of the report this source \
         already has; that report stays, so send only newer figures. Fix it and call the tool \
         again."
    );
    let cases = [
        (with("as_of_ms", json!(1)), older.as_str()),
        (
            with("remove", json!(true)),
            "remove=true takes only number, source, and reporter. Fix it and call the tool again.",
        ),
        (
            with("reporter", json!("hubot")),
            "reporter goes only with remove=true, since a report is always your own. Fix it and \
             call the tool again.",
        ),
        (
            json!({ "number": 1, "source": "run-1" }),
            "a usage report needs at least one of input_tokens, cached_input_tokens, \
             output_tokens, active_seconds, cpu_seconds, memory_gb_seconds. Fix it and call the \
             tool again.",
        ),
        (
            with("number", json!(9)),
            "There is no task #9 in this project. Find the task's number with project_context or \
             search_tasks.",
        ),
    ];

    for (arguments, expected) in cases {
        // Act
        let answer = fixture
            .call(&fixture.octocat, "report_usage", arguments)
            .await?;

        // Assert
        assert_eq!(answer, (true, expected.to_owned()));
    }
    let fraction = fixture
        .call(
            &fixture.octocat,
            "report_usage",
            with("cpu_seconds", json!(1.5)),
        )
        .await?;
    assert!(
        fraction.0
            && fraction
                .1
                .starts_with("The arguments of report_usage are not valid:"),
        "{fraction:?}"
    );

    Ok(())
}

#[tokio::test]
async fn a_failing_store_answers_the_internal_failure() -> TestResult {
    // Arrange
    let mut fixture = Fixture::new().await?;
    fixture.server = SyncMcp::new(failing_service(None), true);
    let removal =
        |reporter| json!({ "number": 1, "source": "a", "remove": true, "reporter": reporter });

    for arguments in [input("a", 1), removal("octocat"), removal("hubot")] {
        // Act
        let answer = fixture
            .call(&fixture.octocat, "report_usage", arguments)
            .await?;

        // Assert
        assert_eq!(answer, (true, INTERNAL_FAILURE.to_owned()));
    }

    Ok(())
}

#[tokio::test]
async fn a_page_reads_the_reports_of_a_task_and_the_answer_to_a_change_leaves_them_out()
-> TestResult {
    // Arrange
    let fixture = shared().await?;
    fixture.ok("report_usage", input("run-1", 10)).await?;
    let project = fixture.octocat.keyed();
    let change = LinkChange {
        add: vec![TaskLink {
            label: None,
            target: "https://example.com/notes".to_owned(),
        }],
        remove: Vec::new(),
    };

    // Act
    let read = fixture.service.task_detail(project, 1).await;
    let changed = fixture
        .service
        .change_task_links(project, &fixture.octocat.account, 1, change, None)
        .await;

    // Assert
    let read = read.map_err(|error| format!("{error:?}"))?;
    let reports: Vec<UsageReport> = read
        .usage
        .into_iter()
        .flatten()
        .map(|usage| usage.report)
        .collect();
    assert_eq!(
        reports,
        [UsageReport {
            as_of_ms: None,
            basis: None,
            figures: Figures {
                input_tokens: Some(10),
                ..Figures::default()
            },
            label: None,
            measured_by: None,
            model: None,
            source: "run-1".to_owned(),
        }]
    );
    assert!(changed.is_ok_and(|detail| detail.usage.is_none()));

    Ok(())
}

#[test]
fn the_tool_speaks_to_programs_and_forbids_names_that_identify() {
    // Arrange
    let tools = tool::tools("a model");

    // Act
    let description = tools
        .iter()
        .find(|tool| tool.name == "report_usage")
        .and_then(|tool| tool.description.as_deref())
        .unwrap_or_default();

    // Assert
    assert!(
        description.starts_with("For programs that counted usage"),
        "{description}"
    );
    for rule in [
        "with no claim_id",
        "never send 0 for it",
        "never put a path, a host name, an account, or a session ID in them",
        "remove=true withdraws your report of source",
    ] {
        assert!(description.contains(rule), "{rule}: {description}");
    }
}
