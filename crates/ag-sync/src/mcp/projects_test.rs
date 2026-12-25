//! One registration across the account's projects: every tool on another
//! project through `project`, the refusal of a key the account is not a
//! member of, claims bound to their project, and what the session is told
//! it can reach.

use ag_sync_types::review::ScheduleEdit;
use serde_json::{Value, json};

use super::super::render::{INTERNAL_FAILURE, NO_SUCH_PROJECT};
use super::super::{INSTRUCTIONS, McpCaller, SyncMcp};
use super::{CLIENT_SHOWS, TestResult, answer, claim_id_of, idea_id_of};
use crate::body::{CreateProject, InviteMember, SetReviewSchedule};
use crate::clock::Clock;
use crate::domain::project::Project;
use crate::domain::refusal::SyncError;
use crate::service::test_support::{
    Harness, OWNER, STRANGER, access, actor, failing_service, hubot, octocat, own,
};
use crate::store::{Seed, Store};

/// Keys of no project `octocat` is a member of: another account's, one no
/// project has, malformed ones, and spellings of `other` that are not its
/// key.
const KEYS_OF_NO_PROJECT: [&str; 7] = [
    "secret",
    "nowhere",
    "Not a key!",
    "",
    "OTHER",
    " other",
    "other ",
];

/// The heading of every answer on the project `other`.
const ON_OTHER: &str = "In project other:\n";

/// A server whose account, `octocat`, is a member of `acme`, its
/// default, and of `other`, while `hubot` alone holds `secret`.
struct Fixture {
    harness: Harness,
    hubot: McpCaller,
    octocat: McpCaller,
    server: SyncMcp,
}

impl Fixture {
    async fn new() -> TestResult<Self> {
        let harness = Harness::new().await.map_err(debug)?;
        project(&harness, OWNER, "other").await.map_err(debug)?;
        project(&harness, STRANGER, "secret").await.map_err(debug)?;

        Ok(Self {
            hubot: McpCaller {
                account: hubot(),
                project: Some(access(STRANGER, STRANGER, "secret").map_err(debug)?),
                project_scope: None,
            },
            octocat: McpCaller {
                account: octocat(),
                project: Some(harness.project.clone()),
                project_scope: None,
            },
            server: SyncMcp::new(harness.service.clone(), true),
            harness,
        })
    }

    /// Calls `tool` as `caller` with `arguments`, and returns whether the
    /// answer is a tool error, and its text.
    async fn call(
        &self,
        caller: &McpCaller,
        tool: &str,
        arguments: &Value,
    ) -> TestResult<(bool, String)> {
        let arguments = arguments.as_object().cloned();
        let result = self.server.call(caller, tool, arguments).await?;

        Ok(answer(&result))
    }

    /// Calls `tool` as `octocat` on the project `other` and returns its
    /// success's text without the heading, which it requires.
    async fn on_other(&self, tool: &str, mut arguments: Value) -> TestResult<String> {
        arguments["project"] = json!("other");
        match self.call(&self.octocat, tool, &arguments).await? {
            (false, text) => text
                .strip_prefix(ON_OTHER)
                .map(str::to_owned)
                .ok_or_else(|| format!("{tool} did not name the project: {text}").into()),
            (true, text) => Err(format!("{tool} refused: {text}").into()),
        }
    }

    /// Returns every change of the project `caller` names, as its
    /// `list_changes` reads them.
    async fn latest(&self, caller: &McpCaller) -> TestResult<String> {
        let (_, text) = self.call(caller, "list_changes", &json!({})).await?;

        Ok(text)
    }
}

/// Returns `error` as the suite's error.
fn debug(error: impl std::fmt::Debug) -> Box<dyn std::error::Error> {
    format!("{error:?}").into()
}

/// Creates the project `key` of `owner` with an open milestone 1.
async fn project(harness: &Harness, owner: u64, key: &str) -> Result<(), SyncError> {
    let seeded = Project::new(
        owner,
        &CreateProject {
            actor: actor(),
            key: key.to_owned(),
            name: key.to_owned(),
            repositories: Vec::new(),
        },
        harness.clock.now_ms(),
    )?;
    harness
        .store
        .create_project(seeded, Seed::default())
        .await?;
    let account = if owner == OWNER { octocat() } else { hubot() };
    harness
        .service
        .create_milestone(
            &access(owner, owner, key)?,
            &account,
            ("Start", "Get going.", &[]),
            &[],
            (None, None),
        )
        .await?;

    Ok(())
}

/// Every tool with arguments it accepts on a project with an open
/// milestone 1 and no task, for the refusal of a project before any tool
/// runs.
fn every_tool() -> Vec<(&'static str, Value)> {
    vec![
        ("project_context", json!({})),
        ("get_milestone", json!({ "number": 1 })),
        ("search_tasks", json!({ "query": "oven" })),
        ("get_task", json!({ "number": 1 })),
        (
            "create_task",
            json!({ "acceptance_criteria": ["It works"], "human_input": { "level": "none" }, "title": "Fix the oven", "brief": "Goal", "milestone": 1, "claim": true }),
        ),
        (
            "create_tasks",
            json!({ "milestone": 1, "tasks": [{ "acceptance_criteria": ["It works"], "human_input": { "level": "none" }, "title": "Plan the oven", "brief": "Goal" }] }),
        ),
        ("claim_task", json!({ "number": 1 })),
        (
            "add_note",
            json!({ "number": 1, "claim_id": "clm_x", "note": "Step" }),
        ),
        (
            "record_decision",
            json!({ "number": 1, "claim_id": "clm_x", "question": "Which delay?", "options": ["1s", "5s"], "choice": "5s", "reason": "Fewer retries", "undo": "Change the constant" }),
        ),
        (
            "finish_task",
            json!({ "number": 1, "claim_id": "clm_x", "summary": "Done" }),
        ),
        ("release_task", json!({ "number": 1, "claim_id": "clm_x" })),
        (
            "report_usage",
            json!({ "number": 1, "source": "run-1", "input_tokens": 5 }),
        ),
        (
            "request_review",
            json!({ "lens": "security", "reason": "A new crate" }),
        ),
        ("list_changes", json!({})),
        ("plan_goal", json!({ "goal": "Add search" })),
        ("create_milestone", json!({ "title": "Next" })),
        ("edit_milestone", json!({ "number": 1, "title": "Renamed" })),
        ("move_milestone", json!({ "number": 1, "before": 2 })),
        (
            "edit_milestone_dependencies",
            json!({ "number": 1, "remove": [2] }),
        ),
        ("close_milestone", json!({ "number": 1, "status": "done" })),
        ("reopen_milestone", json!({ "number": 1 })),
        ("submit_idea", json!({ "text": "Add search" })),
        ("get_idea", json!({ "id": "idea_000000000000000000000000" })),
        ("set_task_milestone", json!({ "number": 1, "milestone": 1 })),
        (
            "set_task_repository",
            json!({ "number": 1, "repository": "a/b" }),
        ),
        ("edit_project_repositories", json!({ "add": ["a/b"] })),
        (
            "edit_task_links",
            json!({ "number": 1, "add": [{ "target": "https://example.com", "label": "plan" }] }),
        ),
        (
            "edit_task_dependencies",
            json!({ "number": 1, "remove": [2] }),
        ),
        ("edit_task", json!({ "number": 1, "title": "Renamed" })),
        ("edit_task_kind", json!({ "number": 1, "kind": "bug" })),
        ("block_task", json!({ "number": 1, "reason": "Waiting" })),
        ("unblock_task", json!({ "number": 1 })),
        ("record_input", json!({ "number": 1, "text": "Use A." })),
        ("cancel_task", json!({ "number": 1, "reason": "Abandoned" })),
    ]
}

/// Every tool in an order that works on a project with an open milestone
/// 1 and no task, each with what its answer holds. `CLAIM_1` and `CLAIM_2`
/// stand for the claims the steps take on #1 and #2.
fn steps() -> Vec<(&'static str, Value, &'static str)> {
    let mut steps = milestone_steps();
    steps.extend(task_steps());

    steps
}

/// The steps of [`steps`] that read the project and change its milestones.
fn milestone_steps() -> Vec<(&'static str, Value, &'static str)> {
    vec![
        ("project_context", json!({}), "Project other: other\n"),
        ("get_milestone", json!({ "number": 1 }), "M1 Start"),
        (
            "plan_goal",
            json!({ "goal": "Add search" }),
            "Goal: Add search",
        ),
        ("create_milestone", json!({ "title": "Next" }), "M2"),
        (
            "edit_milestone",
            json!({ "number": 2, "title": "Later" }),
            "Later",
        ),
        (
            "move_milestone",
            json!({ "number": 2, "before": 1 }),
            "Moved M2 Later",
        ),
        (
            "edit_milestone_dependencies",
            json!({ "number": 2, "add": [1] }),
            "M2 can land only after M1",
        ),
        (
            "close_milestone",
            json!({ "number": 2, "status": "done" }),
            "M2",
        ),
        ("reopen_milestone", json!({ "number": 2 }), "M2"),
        (
            "submit_idea",
            json!({ "text": "Add search" }),
            "Took idea idea_",
        ),
        ("get_idea", json!({ "id": "IDEA_1" }), "Add search"),
    ]
}

/// The step of [`steps`] that records a choice of the agent on the held task.
fn decision_step() -> (&'static str, Value, &'static str) {
    (
        "record_decision",
        json!({ "number": 1, "claim_id": "CLAIM_1", "question": "Which delay?", "options": ["1s", "5s"], "choice": "5s", "reason": "Fewer retries", "undo": "Change the constant" }),
        "you decided \"Which delay?\" on #1: 5s",
    )
}

/// The steps of [`steps`] that create and change tasks.
fn task_steps() -> Vec<(&'static str, Value, &'static str)> {
    vec![
        (
            "create_task",
            json!({ "acceptance_criteria": ["It works"], "human_input": { "level": "none" }, "title": "Fix the oven reconnect", "brief": "Goal", "milestone": 1, "claim": true }),
            "claim_id: ",
        ),
        (
            "create_tasks",
            json!({ "milestone": 1, "tasks": [{ "acceptance_criteria": ["It works"], "human_input": { "level": "likely", "kind": "decision", "when": "mid_work", "what": "Pick the name" }, "title": "Write the release notes", "brief": "Goal" }] }),
            "@1 is #2",
        ),
        ("search_tasks", json!({ "query": "reconnect" }), "#1"),
        ("get_task", json!({ "number": 1 }), "Fix the oven reconnect"),
        ("claim_task", json!({ "number": 2 }), "claim_id: "),
        (
            "add_note",
            json!({ "number": 1, "claim_id": "CLAIM_1", "note": "Step" }),
            "#1",
        ),
        decision_step(),
        (
            "release_task",
            json!({ "number": 2, "claim_id": "CLAIM_2" }),
            "#2",
        ),
        (
            "report_usage",
            json!({ "number": 1, "source": "run-1", "input_tokens": 5 }),
            "Usage of #1, source run-1 by octocat: new source.",
        ),
        (
            "request_review",
            json!({ "lens": "security", "reason": "A new crate" }),
            "Filed #3 Security review in M1",
        ),
        ("list_changes", json!({}), "task_created"),
        (
            "set_task_milestone",
            json!({ "number": 2, "milestone": 2 }),
            "M2",
        ),
        (
            "edit_project_repositories",
            json!({ "add": ["acme/app"] }),
            "acme/app",
        ),
        (
            "set_task_repository",
            json!({ "number": 1, "repository": "acme/app" }),
            "#1 is done in acme/app.",
        ),
        (
            "edit_task_links",
            json!({ "number": 1, "add": [{ "target": "https://example.com/plan", "label": "plan" }] }),
            "https://example.com/plan",
        ),
        (
            "edit_task_dependencies",
            json!({ "number": 2, "add": [1] }),
            "#2 can land only after #1",
        ),
        (
            "edit_task",
            json!({ "number": 1, "title": "Fix the oven" }),
            "#1 is titled: Fix the oven.",
        ),
        (
            "edit_task_kind",
            json!({ "number": 2, "kind": "bug" }),
            "bug",
        ),
        (
            "record_input",
            json!({ "number": 2, "text": "Use A." }),
            "answer to #2's forecast",
        ),
        (
            "block_task",
            json!({ "number": 2, "reason": "Waiting" }),
            "#2 is blocked: Waiting.",
        ),
        (
            "unblock_task",
            json!({ "number": 2 }),
            "#2 is no longer blocked.",
        ),
        (
            "cancel_task",
            json!({ "number": 2, "reason": "Abandoned" }),
            "#2 is canceled: Abandoned",
        ),
        (
            "finish_task",
            json!({ "number": 1, "claim_id": "CLAIM_1", "criteria_met": [1], "summary": "Done" }),
            "#1",
        ),
    ]
}

#[tokio::test]
async fn every_tool_works_on_another_project_the_account_is_a_member_of() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;
    let default_before = fixture.latest(&fixture.octocat).await?;
    let mut claims: Vec<String> = Vec::new();
    fixture
        .harness
        .service
        .set_review_schedule(
            &access(OWNER, OWNER, "other").map_err(debug)?,
            "security",
            &SetReviewSchedule {
                actor: actor(),
                edit: ScheduleEdit {
                    milestone: Some(1),
                    ..ScheduleEdit::default()
                },
            },
        )
        .await
        .map_err(debug)?;

    // Act
    let mut answers = Vec::new();
    let mut idea = String::new();
    for (tool, mut arguments, expected) in steps() {
        if arguments["id"] == json!("IDEA_1") {
            arguments["id"] = json!(idea);
        }
        for (placeholder, claim) in ["CLAIM_1", "CLAIM_2"].iter().zip(&claims) {
            if arguments["claim_id"] == json!(placeholder) {
                arguments["claim_id"] = json!(claim);
            }
        }
        let text = fixture.on_other(tool, arguments).await?;
        if expected == "claim_id: " {
            claims.push(claim_id_of(&text)?);
        }
        if tool == "submit_idea" {
            idea = idea_id_of(&text)?;
        }
        answers.push((tool, text, expected));
    }
    let (default_refused, default_task) = fixture
        .call(&fixture.octocat, "get_task", &json!({ "number": 1 }))
        .await?;

    // Assert
    let tools: Vec<String> = super::super::tool::tools(crate::service::DEFAULT_PLANNER_MODEL)
        .iter()
        .filter(|tool| !["create_project", "report_worker"].contains(&tool.name.as_ref()))
        .map(|tool| tool.name.to_string())
        .collect();
    let mut tried: Vec<String> = answers
        .iter()
        .map(|(tool, ..)| (*tool).to_owned())
        .collect();
    tried.sort();
    let mut sorted = tools.clone();
    sorted.sort();
    assert_eq!(tried, sorted);
    for (tool, text, expected) in &answers {
        assert!(text.contains(expected), "{tool}: {expected} not in {text}");
    }
    assert_eq!(claims.len(), 2);
    assert!(default_refused, "{default_task}");
    assert!(!default_task.starts_with("In project"), "{default_task}");
    assert_eq!(fixture.latest(&fixture.octocat).await?, default_before);

    Ok(())
}

#[tokio::test]
async fn without_project_or_with_the_default_key_a_tool_works_on_the_default_unnamed() -> TestResult
{
    // Arrange
    let fixture = Fixture::new().await?;

    // Act
    let (_, without) = fixture
        .call(&fixture.octocat, "get_milestone", &json!({ "number": 1 }))
        .await?;
    let (_, named) = fixture
        .call(
            &fixture.octocat,
            "get_milestone",
            &json!({ "number": 1, "project": "acme" }),
        )
        .await?;
    let (_, null) = fixture
        .call(
            &fixture.octocat,
            "get_milestone",
            &json!({ "number": 1, "project": null }),
        )
        .await?;

    // Assert
    assert!(without.contains("Oven and diffs"), "{without}");
    assert_eq!(named, without);
    assert_eq!(null, without);

    Ok(())
}

#[tokio::test]
async fn every_tool_refuses_a_key_of_no_project_of_the_account_alike_and_changes_nothing()
-> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;
    let secret_before = fixture.latest(&fixture.hubot).await?;
    let default_before = fixture.latest(&fixture.octocat).await?;
    let other_before = fixture.on_other("list_changes", json!({})).await?;

    // Act
    let mut answers = Vec::new();
    for (tool, arguments) in every_tool() {
        for key in KEYS_OF_NO_PROJECT {
            let mut arguments = arguments.clone();
            arguments["project"] = json!(key);
            answers.push((
                tool,
                key,
                fixture.call(&fixture.octocat, tool, &arguments).await?,
            ));
        }
    }

    // Assert
    let tools: Vec<String> = super::super::tool::tools(crate::service::DEFAULT_PLANNER_MODEL)
        .iter()
        .filter(|tool| !["create_project", "report_worker"].contains(&tool.name.as_ref()))
        .map(|tool| tool.name.to_string())
        .collect();
    let tried: Vec<String> = every_tool()
        .iter()
        .map(|(tool, _)| (*tool).to_owned())
        .collect();
    assert_eq!(tried, tools);
    assert_eq!(answers.len(), tools.len() * KEYS_OF_NO_PROJECT.len());
    for (tool, key, (refused, text)) in &answers {
        assert!(refused, "{tool} with {key}: {text}");
        assert_eq!(text, NO_SUCH_PROJECT, "{tool} with {key}");
    }
    assert_eq!(fixture.latest(&fixture.hubot).await?, secret_before);
    assert_eq!(fixture.latest(&fixture.octocat).await?, default_before);
    assert_eq!(
        fixture.on_other("list_changes", json!({})).await?,
        other_before
    );

    Ok(())
}

#[tokio::test]
async fn a_claim_id_is_refused_on_the_task_of_the_same_number_in_another_project() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;
    let created = json!({ "acceptance_criteria": ["It works"], "human_input": { "level": "none" }, "title": "Fix the oven", "brief": "Goal", "milestone": 1, "claim": true });
    let (_, default_task) = fixture
        .call(&fixture.octocat, "create_task", &created)
        .await?;
    let default_claim = claim_id_of(&default_task)?;
    let other_claim = claim_id_of(&fixture.on_other("create_task", created).await?)?;

    // Act
    let mut refusals = Vec::new();
    for (tool, extra) in [
        ("add_note", json!({ "note": "Step" })),
        (
            "record_decision",
            json!({ "question": "Which delay?", "options": ["1s", "5s"], "choice": "5s", "reason": "Fewer retries", "undo": "Change the constant" }),
        ),
        ("release_task", json!({})),
        ("finish_task", json!({ "summary": "Done" })),
    ] {
        let mut on_other = json!({ "number": 1, "claim_id": default_claim, "project": "other" });
        let mut on_default = json!({ "number": 1, "claim_id": other_claim });
        for (key, value) in extra.as_object().into_iter().flatten() {
            on_other[key] = value.clone();
            on_default[key] = value.clone();
        }
        refusals.push(fixture.call(&fixture.octocat, tool, &on_other).await?);
        refusals.push(fixture.call(&fixture.octocat, tool, &on_default).await?);
    }
    let still_held = fixture
        .call(
            &fixture.octocat,
            "add_note",
            &json!({ "number": 1, "claim_id": other_claim, "note": "Step", "project": "other" }),
        )
        .await?;

    // Assert
    for (index, (refused, text)) in refusals.iter().enumerate() {
        assert!(refused, "{text}");
        assert!(text.contains("That claim_id does not hold #1"), "{text}");
        assert_eq!(text.starts_with(ON_OTHER), index % 2 == 0, "{text}");
    }
    assert!(!still_held.0, "{}", still_held.1);

    Ok(())
}

#[tokio::test]
async fn project_context_and_the_instructions_name_the_default_and_the_other_keys() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;
    let reach = "Default project: acme. Other projects you can reach: other.\nGive any tool \
                 project=<key> to work on one of them.";

    // Act
    let (_, on_default) = fixture
        .call(&fixture.octocat, "project_context", &json!({}))
        .await?;
    let on_other = fixture.on_other("project_context", json!({})).await?;
    let instructions = fixture.server.instructions_for(&fixture.octocat).await;
    let alone = fixture.server.instructions_for(&fixture.hubot).await;

    // Assert
    assert!(on_default.contains("Project acme: Acme\n"), "{on_default}");
    assert!(on_default.contains(reach), "{on_default}");
    assert!(on_other.contains("Project other: other\n"), "{on_other}");
    assert!(on_other.contains(reach), "{on_other}");
    assert!(!on_default.contains("secret") && !on_other.contains("secret"));
    assert!(instructions.starts_with(INSTRUCTIONS), "{instructions}");
    assert!(instructions.ends_with(&format!(
        "\n\n{reach} Its answers then start with \"In project <key>:\", and a claim_id works only \
         in the project it was taken in."
    )));
    assert!(
        alone.ends_with("\n\nDefault project: secret. You are a member of no other project."),
        "{alone}"
    );

    Ok(())
}

#[tokio::test]
async fn a_project_that_is_no_string_is_an_argument_error() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;

    // Act
    let (refused, text) = fixture
        .call(
            &fixture.octocat,
            "get_task",
            &json!({ "number": 1, "project": 7 }),
        )
        .await?;
    let (bad_refused, bad) = fixture
        .call(
            &fixture.octocat,
            "get_task",
            &json!({ "number": "one", "project": "secret" }),
        )
        .await?;

    // Assert
    assert!(refused);
    assert_eq!(
        text,
        "The arguments of get_task are not valid: project must be a project key. Fix them and \
         call get_task again."
    );
    assert!(bad_refused);
    assert!(
        bad.starts_with("The arguments of get_task are not valid: "),
        "{bad}"
    );

    Ok(())
}

#[tokio::test]
async fn the_instructions_of_a_caller_with_other_projects_fit_what_a_client_shows() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;
    fixture.on_other("project_context", json!({})).await?;

    // Act
    let instructions = fixture.server.instructions_for(&fixture.octocat).await;

    // Assert
    assert!(instructions.contains("Other projects you can reach: other."));
    assert!(
        instructions.chars().count() <= CLIENT_SHOWS,
        "{} characters",
        instructions.chars().count()
    );

    Ok(())
}

#[tokio::test]
async fn a_failing_store_answers_internal_for_a_project_and_unread_projects_in_instructions()
-> TestResult {
    // Arrange
    let server = SyncMcp::new(failing_service(None), true);
    let caller = McpCaller {
        account: octocat(),
        project: Some(own("acme").map_err(debug)?),
        project_scope: None,
    };

    // Act
    let result = server
        .call(
            &caller,
            "get_task",
            json!({ "number": 1, "project": "other" })
                .as_object()
                .cloned(),
        )
        .await?;
    let instructions = server.instructions_for(&caller).await;

    // Assert
    assert_eq!(answer(&result), (true, INTERNAL_FAILURE.to_owned()));
    assert!(instructions.ends_with(
        "\n\nDefault project: acme. Call project_context to see the other projects you can reach."
    ));

    Ok(())
}

#[tokio::test]
async fn a_project_scoped_caller_cannot_see_or_target_other_projects() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;
    let scoped = McpCaller {
        project_scope: Some(fixture.octocat.keyed().project.key.clone()),
        ..fixture.octocat.clone()
    };

    // Act
    let instructions = fixture.server.instructions_for(&scoped).await;
    let context = fixture.call(&scoped, "project_context", &json!({})).await?;
    let cross_project = fixture
        .call(&scoped, "project_context", &json!({ "project": "other" }))
        .await?;
    let same_project = fixture
        .call(&scoped, "project_context", &json!({ "project": "acme" }))
        .await?;

    // Assert
    assert!(instructions.ends_with("Default project: acme. You are a member of no other project."));
    assert!(!context.0);
    assert!(context.1.contains("You are a member of no other project."));
    assert!(!context.1.contains("Other projects you can reach"));
    assert_eq!(cross_project, (true, NO_SUCH_PROJECT.to_owned()));
    assert!(!same_project.0);

    Ok(())
}

#[tokio::test]
async fn a_joined_project_is_reached_once_the_invitation_is_accepted() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;
    let service = &fixture.harness.service;
    let invitation = service
        .invite(
            &access(STRANGER, STRANGER, "secret").map_err(debug)?,
            &InviteMember { github_id: OWNER },
        )
        .await
        .map_err(debug)?;
    let arguments = json!({ "number": 1, "project": "secret" });
    let before = fixture
        .call(&fixture.octocat, "get_milestone", &arguments)
        .await?;
    let (_, pending) = fixture
        .call(&fixture.octocat, "project_context", &json!({}))
        .await?;

    // Act
    service
        .accept_invitation(OWNER, &invitation.id)
        .await
        .map_err(debug)?;
    let (refused, after) = fixture
        .call(&fixture.octocat, "get_milestone", &arguments)
        .await?;
    let (_, context) = fixture
        .call(&fixture.octocat, "project_context", &json!({}))
        .await?;

    // Assert
    assert_eq!(before, (true, NO_SUCH_PROJECT.to_owned()));
    assert!(!pending.contains("secret"), "{pending}");
    assert!(!refused, "{after}");
    assert!(after.starts_with("In project secret:\n"), "{after}");
    assert!(
        context.contains("Other projects you can reach: other, secret."),
        "{context}"
    );

    Ok(())
}
