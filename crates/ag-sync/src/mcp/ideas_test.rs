//! The idea tools called as an agent calls them: the answer at once, the
//! daily limit and when it resets, and an idea of another project.

use std::sync::Arc;

use serde_json::{Value, json};
use tokio::sync::Notify;

use super::super::{McpCaller, SyncMcp};
use super::{TestResult, answer, idea_id_of};
use crate::body::InviteMember;
use crate::domain::project::ProjectId;
use crate::service::test_support::{Harness, OWNER, PROJECT_KEY, access, hubot, octocat};

/// A server over a fresh project, the project's owner as its caller, and the
/// clock the server reads.
struct Fixture {
    caller: McpCaller,
    harness: Harness,
    server: SyncMcp,
}

impl Fixture {
    async fn new() -> TestResult<Self> {
        let harness = Harness::new().await.map_err(|error| format!("{error:?}"))?;

        Ok(Self {
            caller: McpCaller {
                account: octocat(),
                project: Some(harness.project.clone()),
                project_scope: None,
            },
            server: SyncMcp::new(harness.service.clone(), true),
            harness,
        })
    }

    /// Calls `tool` as `caller` and returns whether it refused, and its text.
    async fn call(
        &self,
        caller: &McpCaller,
        tool: &str,
        arguments: Value,
    ) -> TestResult<(bool, String)> {
        let result = self
            .server
            .call(caller, tool, arguments.as_object().cloned())
            .await?;

        Ok(answer(&result))
    }
}

#[tokio::test]
async fn an_idea_is_answered_at_once_and_read_back_by_any_member() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;
    let service = &fixture.harness.service;
    let invitation = service
        .invite(
            &fixture.harness.project,
            &InviteMember {
                github_id: hubot().github_id,
            },
        )
        .await
        .map_err(|error| format!("{error:?}"))?;
    service
        .accept_invitation(hubot().github_id, &invitation.id)
        .await
        .map_err(|error| format!("{error:?}"))?;
    let member = McpCaller {
        account: hubot(),
        project: Some(
            access(hubot().github_id, OWNER, PROJECT_KEY).map_err(|error| format!("{error:?}"))?,
        ),
        project_scope: None,
    };

    // Act
    let (refused, submitted) = fixture
        .call(
            &fixture.caller,
            "submit_idea",
            json!({ "text": " Let the oven resend\u{200b} its last frame " }),
        )
        .await?;
    let id = idea_id_of(&submitted)?;
    let (own_refused, own) = fixture
        .call(&fixture.caller, "get_idea", json!({ "id": id }))
        .await?;
    let (member_refused, read) = fixture
        .call(&member, "get_idea", json!({ "id": id }))
        .await?;

    // Assert
    assert!(!refused, "{submitted}");
    assert!(
        submitted.contains("this call used no model") && submitted.contains("may train on it"),
        "{submitted}"
    );
    assert!(!own_refused && !member_refused, "{own} {read}");
    assert_eq!(own, read);
    assert!(
        own.contains("[submitted] submitted by octocat")
            && own.contains("    Let the oven resend its last frame\n")
            && own.contains("may train on it"),
        "{own}"
    );

    Ok(())
}

#[tokio::test]
async fn both_idea_tools_answer_with_the_model_the_service_is_configured_with() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;
    let service = fixture
        .harness
        .unplanned_service()
        .with_planner_wake(Some(Arc::new(Notify::new())))
        .with_planner_model("acme-ai/planner-1");
    let server = SyncMcp::new(Arc::new(service), true);
    let disclosure = "The idea goes to acme-ai/planner-1, whose provider may train on it and on \
                      the project data the planner reads.";

    // Act
    let submitted = server
        .call(
            &fixture.caller,
            "submit_idea",
            json!({ "text": "Resend the last frame" })
                .as_object()
                .cloned(),
        )
        .await?;
    let (_, submitted) = answer(&submitted);
    let id = idea_id_of(&submitted)?;
    let read = server
        .call(
            &fixture.caller,
            "get_idea",
            json!({ "id": id }).as_object().cloned(),
        )
        .await?;
    let (_, read) = answer(&read);

    // Assert
    assert!(submitted.ends_with(disclosure), "{submitted}");
    assert!(read.ends_with(disclosure), "{read}");

    Ok(())
}

#[tokio::test]
async fn the_twenty_first_idea_of_a_day_is_refused_with_when_it_resets_and_the_next_day_takes_one()
-> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;
    for number in 1..=20 {
        let (refused, text) = fixture
            .call(
                &fixture.caller,
                "submit_idea",
                json!({ "text": format!("Idea {number}") }),
            )
            .await?;
        assert!(!refused, "{text}");
    }

    // Act
    let (over, refusal) = fixture
        .call(
            &fixture.caller,
            "submit_idea",
            json!({ "text": "One more" }),
        )
        .await?;
    fixture.harness.clock.advance(14 * 60 * 60 * 1_000);
    let (next_refused, next) = fixture
        .call(
            &fixture.caller,
            "submit_idea",
            json!({ "text": "One more" }),
        )
        .await?;

    // Assert
    assert!(over);
    assert_eq!(
        refusal,
        "This project took 20 ideas today, the most it takes in a UTC day. It takes ideas again \
         at 2026-11-25T00:00:00Z."
    );
    assert!(!next_refused, "{next}");

    Ok(())
}

#[tokio::test]
async fn an_idea_that_is_not_there_or_not_the_projects_or_not_an_id_is_not_found() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;
    let (_, submitted) = fixture
        .call(&fixture.caller, "submit_idea", json!({ "text": "Mine" }))
        .await?;
    let id = idea_id_of(&submitted)?;
    let stranger = McpCaller {
        account: hubot(),
        project: Some(
            access(hubot().github_id, OWNER, PROJECT_KEY).map_err(|error| format!("{error:?}"))?,
        ),
        project_scope: None,
    };

    // Act
    let answers = [
        fixture
            .call(
                &fixture.caller,
                "get_idea",
                json!({ "id": "idea_ffffffffffffffffffffffff" }),
            )
            .await?,
        fixture
            .call(&fixture.caller, "get_idea", json!({ "id": "inv_1234" }))
            .await?,
        fixture
            .call(&stranger, "get_idea", json!({ "id": id }))
            .await?,
    ];
    let empty = fixture
        .call(&fixture.caller, "submit_idea", json!({ "text": " \n " }))
        .await?;

    // Assert
    assert_eq!(
        answers,
        [
            (true, "There is no such idea.".to_owned()),
            (true, "There is no such idea.".to_owned()),
            (
                true,
                "This project does not exist anymore. Ask the person you work for which project \
                 to use."
                    .to_owned()
            ),
        ]
    );
    assert!(
        empty.0 && empty.1.starts_with("text must be"),
        "{}",
        empty.1
    );

    Ok(())
}

/// Returns the names of the idea tools that `server` lists to `caller`.
fn idea_tools_listed(server: &SyncMcp, caller: &McpCaller) -> Vec<String> {
    server
        .listed_tools(caller)
        .into_iter()
        .map(|tool| tool.name.to_string())
        .filter(|name| name.ends_with("_idea"))
        .collect()
}

#[tokio::test]
async fn the_idea_tools_are_listed_and_taken_only_where_the_project_plans() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;
    let planner = || Some(Arc::new(Notify::new()));
    let without_planner = SyncMcp::new(Arc::new(fixture.harness.unplanned_service()), true);
    let excluded = SyncMcp::new(
        Arc::new(
            fixture
                .harness
                .unplanned_service()
                .with_planner_wake(planner())
                .with_planning_scope(Arc::new(|_: &ProjectId| false)),
        ),
        true,
    );
    let included = SyncMcp::new(
        Arc::new(
            fixture
                .harness
                .unplanned_service()
                .with_planner_wake(planner())
                .with_planning_scope(Arc::new(|id: &ProjectId| id.key.as_str() == PROJECT_KEY)),
        ),
        true,
    );
    let keyless = McpCaller {
        project: None,
        ..fixture.caller.clone()
    };
    let refusal = (
        true,
        "This project does not plan ideas: no planner runs for it, so it takes none.".to_owned(),
    );

    // Act
    let listed = [
        (&without_planner, &fixture.caller),
        (&excluded, &fixture.caller),
        (&included, &fixture.caller),
        (&without_planner, &keyless),
        (&included, &keyless),
    ]
    .map(|(server, caller)| idea_tools_listed(server, caller));
    let mut refused = Vec::new();
    for server in [&without_planner, &excluded] {
        for (tool, arguments) in [
            ("submit_idea", json!({ "text": "Resend the last frame" })),
            ("get_idea", json!({ "id": "idea_000000000000000000000000" })),
        ] {
            let result = server
                .call(&fixture.caller, tool, arguments.as_object().cloned())
                .await?;
            refused.push(answer(&result));
        }
    }
    let taken = included
        .call(
            &fixture.caller,
            "submit_idea",
            json!({ "text": "Resend the last frame" })
                .as_object()
                .cloned(),
        )
        .await?;

    // Assert
    let both = vec!["submit_idea".to_owned(), "get_idea".to_owned()];
    assert_eq!(listed[0], Vec::<String>::new());
    assert_eq!(listed[1], Vec::<String>::new());
    assert_eq!(listed[2], both);
    assert_eq!(listed[3], Vec::<String>::new());
    assert_eq!(listed[4], both);
    assert_eq!(refused, vec![refusal; 4]);
    assert!(!answer(&taken).0, "{}", answer(&taken).1);

    Ok(())
}
