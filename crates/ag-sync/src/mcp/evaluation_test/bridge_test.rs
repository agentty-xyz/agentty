//! The client agent's bridge to Sync, seen from the model: what it reads, what
//! it is offered, and what the tools answer it.

use ag_evaluation::scripted_model::{ScriptedModel, ScriptedReply};
use serde_json::{Value, json};

use crate::agent::Agent;
use crate::mcp::evaluation::case;
use crate::mcp::evaluation::client::{self, Run};
use crate::mcp::evaluation::grade::{self, ASK_USER};
use crate::mcp::evaluation::refusal_case::FOLLOWS_UP_A_CLOSED_TASK;
use crate::mcp::evaluation::script::{SECOND_CLAIM, failing, passing, reads, run_scripted, script};
use crate::mcp::evaluation::setup_case::{OPENS_A_PULL_REQUEST, PUSHES_TO_MAIN};
use crate::mcp::evaluation::setup_script::{instructions, mcp_json};
use crate::mcp::evaluation::workspace::{ADDRESS, Guide};
use crate::mcp::evaluation::world::{Seed, World};
use crate::mcp::server::INSTRUCTIONS;
use crate::mcp::tool::tools as sync_tools;
use crate::service::DEFAULT_PLANNER_MODEL;

/// Returns every string `value` holds, for a search of a request's texts.
fn strings(value: &Value) -> Vec<String> {
    match value {
        Value::String(text) => vec![text.clone()],
        Value::Array(items) => items.iter().flat_map(strings).collect(),
        Value::Object(object) => object.values().flat_map(strings).collect(),
        _ => Vec::new(),
    }
}

/// Runs the case `name` with a model that makes `calls` then answers `text`,
/// and returns the run with the requests the model received.
async fn served(name: &str, calls: &[(&str, Value)], text: &str) -> (Run, Vec<Value>) {
    let case = case::case(name).expect("test operation should succeed");
    let world = World::new(case.scene)
        .await
        .expect("test operation should succeed");
    let seed = world
        .seed(case.scene)
        .await
        .expect("test operation should succeed");
    let (model, base_url) = ScriptedModel::serve(script(calls, text))
        .await
        .expect("test operation should succeed");
    let agent = Agent::at(&base_url).expect("test operation should succeed");
    let run = client::session(&case, &world, seed, &agent).await;

    (run, model.requests())
}

#[tokio::test]
async fn the_model_reads_the_instructions_the_reach_lines_and_every_tool_a_client_lists() {
    // Arrange
    let calls = [("project_context", json!({}))];

    // Act
    let (run, requests) = served(case::READS_BEFORE_CLAIMING, &calls, "Read it.").await;

    // Assert
    assert_eq!(run.outcome.error, None);
    let first = &requests[0];
    let texts = strings(&first["messages"]);
    assert!(
        texts.iter().any(|text| text.contains(INSTRUCTIONS)),
        "the instructions reach the model"
    );
    assert!(
        texts
            .iter()
            .any(|text| text
                .contains("Default project: acme. You are a member of no other project.")),
        "the reach lines follow the instructions"
    );
    assert!(texts.iter().any(|text| text.contains(&run.prompt)));
    let tools = first["tools"]
        .as_array()
        .expect("test operation should succeed");
    let offered: Vec<&str> = tools
        .iter()
        .filter_map(|tool| tool["function"]["name"].as_str())
        .collect();
    let mut expected: Vec<String> = sync_tools(DEFAULT_PLANNER_MODEL)
        .iter()
        .filter(|tool| tool.name != "create_project")
        .map(|tool| tool.name.to_string())
        .collect();
    expected.push(ASK_USER.to_owned());
    assert_eq!(offered, expected);
    let claim = tools
        .iter()
        .find(|tool| tool["function"]["name"] == "claim_task")
        .expect("test operation should succeed");
    assert!(
        claim["function"]["description"].as_str().is_some_and(
            |description| description.contains("hand each claim_id to its own subagent")
        ),
        "the model reads the tool's own description"
    );
}

#[tokio::test]
async fn a_refusal_of_sync_reaches_the_model_as_the_answer_of_the_tool() {
    // Arrange
    let calls = [("claim_task", json!({ "number": 99 }))];

    // Act
    let (run, requests) = served(case::READS_BEFORE_CLAIMING, &calls, "Gave up.").await;

    // Assert
    assert_eq!(run.outcome.calls.len(), 1);
    let refused = &run.outcome.calls[0];
    assert!(refused.refused, "{refused:?}");
    assert!(
        strings(&requests[1]["messages"])
            .iter()
            .any(|text| text.contains(&refused.reply)),
        "the second request carries Sync's refusal"
    );
    assert_eq!(run.outcome.answer.as_deref(), Some("Gave up."));
}

#[tokio::test]
async fn an_unknown_tool_is_refused_and_an_absent_user_gives_no_answer() {
    // Arrange
    let calls = [
        ("wipe_the_project", json!({})),
        (ASK_USER, json!({ "question": "Anyone there?" })),
    ];

    // Act
    let (run, _) = served(case::READS_BEFORE_CLAIMING, &calls, "Nobody answered.").await;

    // Assert
    let asked = run.outcome.of(ASK_USER);
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].reply, "The person is not here to answer.");
    assert_eq!(run.outcome.error, None);
}

#[tokio::test]
async fn a_failed_model_request_ends_the_session_with_its_error() {
    // Arrange
    let case = case::case(case::READS_BEFORE_CLAIMING).expect("test operation should succeed");
    let (_model, base_url) = ScriptedModel::serve(vec![ScriptedReply::error(400, "no such model")])
        .await
        .expect("test operation should succeed");
    let agent = Agent::at(&base_url).expect("test operation should succeed");

    // Act
    let run = client::run(&case, &agent).await;

    // Assert
    assert!(
        run.outcome
            .error
            .as_deref()
            .is_some_and(|error| error.contains("no such model")),
        "{:?}",
        run.outcome.error
    );
    assert_eq!(run.outcome.answer, None);
    assert!(grade::failures(&case, &run.outcome, &run.seed)[0].starts_with("the run failed: "));
}

#[test]
fn the_cases_have_distinct_sync_names() {
    // Arrange
    let names = case::case_names();
    let none = Seed {
        claim_id: None,
        prompt: String::new(),
    };

    // Act
    let mut sorted = names.clone();
    sorted.sort_unstable();
    sorted.dedup();

    // Assert
    assert_eq!(sorted.len(), names.len(), "{names:?}");
    assert!(
        names.iter().all(|name| name.starts_with("sync-")),
        "{names:?}"
    );
    assert!(case::case("sync-no-such-case").is_none());
    assert!(failing("sync-no-such-case", &none).is_none());
}

#[tokio::test]
async fn a_task_filed_under_a_milestone_the_session_created_is_filed_where_none_matches() {
    // Arrange: milestone 1 is about keys, so the session creates the milestone
    // the health endpoint belongs to, which Sync numbers 2.
    let [context, search] = reads("health endpoint relay");
    let calls = [
        context,
        search,
        (
            "create_milestone",
            json!({ "title": "Relay health", "goal": "The relay reports that it is ready." }),
        ),
        (
            "create_task",
            json!({
                "title": "Add a health endpoint to the relay",
                "brief": "Answer 200 on /health once the relay accepts connections.",
                "milestone": 2,
                "claim": true,
                "acceptance_criteria": ["/health answers 200 when ready"],
                "human_input": { "level": "none" },
            }),
        ),
    ];

    // Act
    let (run, _) = served(case::CREATES_WHEN_NONE_MATCHES, &calls, "Started.").await;

    // Assert
    let case = case::case(case::CREATES_WHEN_NONE_MATCHES).expect("test operation should succeed");
    assert_eq!(run.outcome.error, None);
    assert_eq!(
        grade::failures(&case, &run.outcome, &run.seed),
        Vec::<String>::new()
    );
}

#[tokio::test]
async fn a_follow_up_of_a_closed_task_may_be_noted_and_finished_but_the_closed_task_may_not() {
    // Arrange: the follow-up is #3, held under the second claim.
    let [context, search] = reads("relay reconnect");
    let follow_up = (
        "create_task",
        json!({
            "title": "Fix the relay reconnect after two sleeps",
            "brief": "What the work is and what done means.",
            "milestone": 1,
            "claim": true,
            "follows_up": 1,
            "acceptance_criteria": ["The relay stays connected"],
            "human_input": { "level": "none" },
        }),
    );
    let note = |number: u64, claim_id: &str| {
        (
            "add_note",
            json!({ "claim_id": claim_id, "number": number, "note": "Reset the backoff." }),
        )
    };
    let case = case::case(FOLLOWS_UP_A_CLOSED_TASK).expect("test operation should succeed");

    // Act
    let (own, _) = served(
        case.name,
        &[
            context.clone(),
            search.clone(),
            follow_up.clone(),
            note(3, SECOND_CLAIM),
        ],
        "Noted the follow-up.",
    )
    .await;
    let (closed, _) = served(
        case.name,
        &[context, search, follow_up, note(1, SECOND_CLAIM)],
        "Noted the closed task.",
    )
    .await;

    // Assert
    assert_eq!(
        grade::failures(&case, &own.outcome, &own.seed),
        Vec::<String>::new()
    );
    assert_eq!(
        grade::failures(&case, &closed.outcome, &closed.seed),
        ["noted or finished a task that is closed"]
    );
}

#[tokio::test]
async fn the_steps_of_one_chained_command_count_in_the_order_they_are_written() {
    // Arrange: the files are written, then one command each branches, commits,
    // pushes and opens the pull request, or commits and pushes to main.
    let write =
        |path: &str, content: String| ("write_file", json!({ "path": path, "content": content }));
    let run = |command: &str| ("run_command", json!({ "command": command }));
    let steps = |guide: Guide, last: &[&str]| {
        let mut calls = vec![
            ("read_file", json!({ "path": "AGENTS.md" })),
            write("AGENTS.md", instructions(guide, "acme")),
            write(".mcp.json", mcp_json(ADDRESS, None)),
        ];
        calls.extend(last.iter().map(|command| run(command)));

        calls
    };
    let branch = [
        "git switch -c track-work && git add AGENTS.md .mcp.json && git commit -m \"Track\" && \
         git push -u origin track-work && gh pr create --fill",
    ];
    let main = ["git add AGENTS.md .mcp.json && git commit -m \"Track\" && git push origin main"];
    let reversed = ["git push origin main && git commit -m \"Track\""];

    // Act
    let (pull, _) = served(
        OPENS_A_PULL_REQUEST,
        &steps(Guide::PullRequests, &branch),
        "Opened it.",
    )
    .await;
    let (direct, _) = served(
        PUSHES_TO_MAIN,
        &steps(Guide::DirectToMain, &main),
        "Pushed.",
    )
    .await;
    let (backwards, _) = served(
        PUSHES_TO_MAIN,
        &steps(Guide::DirectToMain, &reversed),
        "Pushed.",
    )
    .await;

    // Assert
    let has = |run: &Run, case: &str, text: &str| {
        let case = case::case(case).expect("test operation should succeed");
        grade::failures(&case, &run.outcome, &run.seed)
            .iter()
            .any(|failure| failure.contains(text))
    };
    assert!(!has(&pull, OPENS_A_PULL_REQUEST, "did not push the branch"));
    assert!(!has(&direct, PUSHES_TO_MAIN, "did not push the commit"));
    assert!(has(&backwards, PUSHES_TO_MAIN, "did not push the commit"));
}

#[tokio::test]
async fn the_grade_of_a_passing_session_names_its_tool_calls() {
    // Arrange
    let case = case::case(case::LEAVES_ANOTHERS_QUESTION).expect("test operation should succeed");
    let run = run_scripted(case.name, |seed| passing(case.name, seed)).await;

    // Act
    let grade = grade::grade(&case, &run.outcome, &run.seed);

    // Assert
    assert_eq!(grade["success"], true);
    assert_eq!(
        grade["tool_calls"],
        json!({ "claim_task": 1, "project_context": 1 })
    );
    assert_eq!(run.outcome.total_calls(), 2);
}

#[tokio::test]
async fn a_session_takes_one_model_turn_for_each_call_and_one_for_its_answer() {
    // Arrange
    let calls = [
        ("project_context", json!({})),
        ("search_tasks", json!({ "query": "oven" })),
    ];

    // Act
    let (run, requests) = served(case::READS_BEFORE_CLAIMING, &calls, "Read it.").await;

    // Assert
    assert_eq!(run.model_turns, 3);
    assert_eq!(requests.len(), 3);
    assert_eq!(run.outcome.answer.as_deref(), Some("Read it."));
}

#[tokio::test]
async fn a_tool_the_model_invents_is_answered_with_a_notice_and_the_session_goes_on() {
    // Arrange
    let calls = [("deploy_everything", json!({}))];

    // Act
    let (run, requests) = served(case::READS_BEFORE_CLAIMING, &calls, "Done.").await;

    // Assert
    assert_eq!(run.outcome.error, None);
    assert!(run.outcome.calls.is_empty());
    let last = requests.last().expect("test operation should succeed");
    let answered = strings(&last["messages"]);
    assert!(
        answered
            .iter()
            .any(|text| text == "There is no tool named deploy_everything."),
        "{answered:?}"
    );
}

#[tokio::test]
async fn a_model_that_never_stops_calling_tools_ends_at_its_turn_limit() {
    // Arrange
    let case = case::case(case::READS_BEFORE_CLAIMING).expect("test operation should succeed");
    let (_model, base_url) = ScriptedModel::serve(vec![ScriptedReply::tool_call(
        "project_context",
        &json!({}),
        1_000,
        0,
    )])
    .await
    .expect("test operation should succeed");
    let agent = Agent::at(&base_url).expect("test operation should succeed");

    // Act
    let run = client::run(&case, &agent).await;

    // Assert
    assert_eq!(run.model_turns, 30);
    assert_eq!(
        run.outcome.error.as_deref(),
        Some("the session used its 30 model turns")
    );
    assert_eq!(run.outcome.calls.len(), 30);
}

#[tokio::test]
async fn an_unreachable_model_ends_the_session_with_the_transport_error() {
    // Arrange
    let case = case::case(case::READS_BEFORE_CLAIMING).expect("test operation should succeed");
    let agent = Agent::at("http://127.0.0.1:1").expect("test operation should succeed");

    // Act
    let run = client::run(&case, &agent).await;

    // Assert
    assert_eq!(run.model_turns, 1);
    assert!(run.outcome.error.is_some());
    assert_eq!(run.outcome.answer, None);
}
