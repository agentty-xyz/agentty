//! `create_project`: a tool of the caller's account, which only a server
//! that lets agents create projects offers, on every address and for every
//! token that is not limited to one project.

use std::sync::Arc;

use serde_json::{Value, json};

use super::super::render::{INTERNAL_FAILURE, PROJECT_NEEDS_ACCOUNT_TOKEN};
use super::super::{McpCaller, SyncMcp};
use super::{CLIENT_SHOWS, TestResult, answer};
use crate::domain::account::Account;
use crate::domain::project::ProjectKey;
use crate::service::SyncService;
use crate::service::test_support::{
    Harness, OWNER, PROJECT_KEY, failing_service, hubot, octocat, own,
};

/// Returns `error` as the suite's error.
fn debug(error: impl std::fmt::Debug) -> Box<dyn std::error::Error> {
    format!("{error:?}").into()
}

/// Servers over one store that let agents create projects and that do not,
/// and `octocat` on each address and with a token limited to one project.
struct Fixture {
    harness: Harness,
    keyed: McpCaller,
    keyless: McpCaller,
    scoped: McpCaller,
    server: SyncMcp,
    without: SyncMcp,
}

impl Fixture {
    async fn new() -> TestResult<Self> {
        let harness = Harness::new().await.map_err(debug)?;
        let creating: SyncService = harness.unplanned_service().with_agent_projects(true);
        let keyless = McpCaller {
            account: octocat(),
            project: None,
            project_scope: None,
        };
        let keyed = McpCaller {
            project: Some(harness.project.clone()),
            ..keyless.clone()
        };

        Ok(Self {
            scoped: McpCaller {
                project_scope: Some(ProjectKey::parse(PROJECT_KEY).map_err(debug)?),
                ..keyed.clone()
            },
            keyed,
            keyless,
            server: SyncMcp::new(Arc::new(creating), true),
            without: SyncMcp::new(Arc::clone(&harness.service), true),
            harness,
        })
    }

    /// Calls `tool` as `caller` on the server that creates projects, and
    /// returns whether the answer is a tool error, and its text.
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

    /// Creates the project `key` as `caller`.
    async fn create(&self, caller: &McpCaller, key: &str) -> TestResult<(bool, String)> {
        self.call(
            caller,
            "create_project",
            json!({ "key": key, "name": "Oven", "repositories": ["acme/oven"] }),
        )
        .await
    }
}

/// Returns whether `server` lists `create_project` for `caller`.
fn offers(server: &SyncMcp, caller: &McpCaller) -> bool {
    server
        .listed_tools(caller)
        .iter()
        .any(|tool| tool.name == "create_project")
}

#[tokio::test]
async fn only_a_server_that_lets_agents_create_projects_offers_the_tool_to_an_account() -> TestResult
{
    // Arrange
    let fixture = Fixture::new().await?;
    let callers = [&fixture.keyless, &fixture.keyed, &fixture.scoped];

    // Act
    let enabled = callers.map(|caller| offers(&fixture.server, caller));
    let disabled = callers.map(|caller| offers(&fixture.without, caller));

    // Assert
    assert_eq!(enabled, [true, true, false]);
    assert_eq!(disabled, [false, false, false]);

    Ok(())
}

#[tokio::test]
async fn a_server_that_does_not_offer_the_tool_knows_none_of_that_name() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;
    let arguments = json!({ "key": "oven", "name": "Oven" });

    for caller in [&fixture.keyless, &fixture.keyed, &fixture.scoped] {
        // Act
        let refused = fixture
            .without
            .call(caller, "create_project", arguments.as_object().cloned())
            .await;

        // Assert
        assert_eq!(
            refused.err().map(|error| error.message.to_string()),
            Some("There is no tool named create_project.".to_owned())
        );
    }
    assert_eq!(
        fixture
            .harness
            .service
            .project_keys(OWNER)
            .await
            .map_err(debug)?,
        [PROJECT_KEY]
    );

    Ok(())
}

#[tokio::test]
async fn the_caller_owns_the_created_project_which_starts_with_its_onboarding() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;

    // Act
    let created = fixture.create(&fixture.keyless, "oven").await?;
    let board = fixture
        .harness
        .service
        .board(&own("oven").map_err(debug)?)
        .await
        .map_err(debug)?;
    let context = fixture
        .call(
            &fixture.keyless,
            "project_context",
            json!({ "working_repository": "acme/oven" }),
        )
        .await?;
    let owned = fixture
        .call(
            &fixture.keyless,
            "edit_project_repositories",
            json!({ "project": "oven", "add": ["acme/grill"] }),
        )
        .await?;

    // Assert
    assert_eq!(
        created,
        (
            false,
            "Created project oven: Oven. Your account owns it.\nProject oven lists its \
             repositories: acme/oven. Name one of them as each task's repository.\nWork on it \
             with project=oven on any tool, or on the address /mcp/oven. Start with \
             project_context: it lists the milestone and the tasks that set the project up."
                .to_owned()
        )
    );
    assert_eq!(board.milestones[0].milestone.title, "Sync onboarding");
    assert_eq!(board.unclaimed.len(), 1);
    assert!(
        !context.0 && context.1.starts_with("In project oven:\n"),
        "{}",
        context.1
    );
    assert!(!owned.0, "{}", owned.1);

    Ok(())
}

#[tokio::test]
async fn the_tool_ignores_the_project_of_the_address_and_needs_no_repository() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;

    // Act
    let created = fixture
        .call(
            &fixture.keyed,
            "create_project",
            json!({
                "key": "oven",
                "name": "Oven",
                "project": "missing",
                "working_repository": "acme/oven",
            }),
        )
        .await?;

    // Assert
    assert!(
        !created.0
            && created.1.starts_with(
                "Created project oven: Oven. Your account owns it.\nProject oven lists no \
                 repository: new tasks name none.\n"
            ),
        "{}",
        created.1
    );

    Ok(())
}

#[tokio::test]
async fn a_token_limited_to_one_project_is_refused_and_creates_nothing() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;

    // Act
    let refused = fixture.create(&fixture.scoped, "oven").await?;
    let keys = fixture
        .harness
        .service
        .project_keys(OWNER)
        .await
        .map_err(debug)?;

    // Assert
    assert_eq!(refused, (true, PROJECT_NEEDS_ACCOUNT_TOKEN.to_owned()));
    assert_eq!(keys, [PROJECT_KEY]);

    Ok(())
}

#[tokio::test]
async fn a_taken_key_and_values_outside_their_limits_are_refused_with_what_to_do() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;
    let another = McpCaller {
        account: hubot(),
        ..fixture.keyless.clone()
    };
    let cases = [
        (
            &another,
            json!({ "key": PROJECT_KEY, "name": "Mine" }),
            "A project with this key exists, so nothing was created: no two projects share a key. \
             When it is one of yours, work on it with project=<key>; otherwise ask your user \
             which other key to use, and do not choose one for them.",
        ),
        (
            &fixture.keyless,
            json!({ "key": "Oven", "name": "Oven" }),
            "key must be 1 to 63 characters",
        ),
        (
            &fixture.keyless,
            json!({ "key": "oven", "name": " " }),
            "name must",
        ),
        (
            &fixture.keyless,
            json!({ "key": "oven", "name": "Oven", "repositories": ["oven"] }),
            "repositories must",
        ),
        (
            &fixture.keyless,
            json!({ "key": "oven" }),
            "The arguments of create_project are not valid: ",
        ),
        (
            &fixture.keyless,
            Value::Null,
            "The arguments of create_project are not valid: ",
        ),
    ];

    for (caller, arguments, expected) in cases {
        // Act
        let refused = fixture.call(caller, "create_project", arguments).await?;

        // Assert
        assert!(refused.0, "{expected}: {}", refused.1);
        assert!(refused.1.starts_with(expected), "{expected}: {}", refused.1);
    }

    Ok(())
}

#[tokio::test]
async fn each_limit_of_what_an_agent_creates_reaches_it_with_its_message() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;
    let mut answers = Vec::new();

    // Act
    for day in 0..4 {
        for call in 0..4 {
            answers.push(
                fixture
                    .create(&fixture.keyless, &format!("oven-{day}-{call}"))
                    .await?,
            );
        }
        fixture.harness.clock.advance(24 * 60 * 60 * 1_000);
    }

    // Assert
    let refusals: Vec<&str> = answers
        .iter()
        .filter(|(refused, _)| *refused)
        .map(|(_, text)| text.as_str())
        .collect();
    assert_eq!(answers.len() - refusals.len(), 9, "{answers:?}");
    assert_eq!(refusals.len(), 7, "{refusals:?}");
    for text in &refusals[..2] {
        assert!(
            text.starts_with("This account created 3 projects today, and an agent creates one"),
            "{text}"
        );
    }
    assert_eq!(
        refusals[6],
        "This account owns 10 projects, and an agent creates one only for an account that owns \
         fewer than 10."
    );

    Ok(())
}

#[tokio::test]
async fn a_failing_store_answers_the_internal_failure() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;
    let failing = Arc::into_inner(failing_service(None))
        .ok_or("the service is shared")?
        .with_agent_projects(true);
    let server = SyncMcp::new(Arc::new(failing), true);

    // Act
    let result = server
        .call(
            &fixture.keyless,
            "create_project",
            json!({ "key": "oven", "name": "Oven" })
                .as_object()
                .cloned(),
        )
        .await?;

    // Assert
    assert_eq!(answer(&result), (true, INTERNAL_FAILURE.to_owned()));

    Ok(())
}

#[tokio::test]
async fn a_member_of_no_project_is_pointed_to_the_tool_only_where_it_is_offered() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;
    let outsider = McpCaller {
        account: Account {
            github_id: 9_999,
            github_login: "ghost".to_owned(),
        },
        ..fixture.keyless.clone()
    };
    let scoped = McpCaller {
        project_scope: fixture.scoped.project_scope.clone(),
        ..outsider.clone()
    };
    let create = "Create one with create_project when your user asks for one";
    let ask = "No tool creates a project: ask your user";

    for (server, caller, told, untold) in [
        (&fixture.server, &outsider, create, ask),
        (&fixture.without, &outsider, ask, create),
        (&fixture.server, &scoped, ask, create),
    ] {
        // Act
        let refused = answer(&server.call(caller, "project_context", None).await?);

        // Assert
        assert!(refused.0, "{}", refused.1);
        assert!(refused.1.contains(told), "{}", refused.1);
        assert!(!refused.1.contains(untold), "{}", refused.1);
    }
    let offered = fixture.server.instructions_for(&outsider).await;
    let absent = fixture.without.instructions_for(&outsider).await;
    assert!(offered.contains(create), "{offered}");
    assert!(absent.contains(ask), "{absent}");
    assert!(
        offered.chars().count() <= CLIENT_SHOWS,
        "{} characters",
        offered.chars().count()
    );

    Ok(())
}

#[tokio::test]
async fn an_unlisted_repository_points_a_member_to_its_projects_and_not_to_the_tool() -> TestResult
{
    // Arrange
    let fixture = Fixture::new().await?;

    // Act
    let refused = fixture
        .call(
            &fixture.keyless,
            "project_context",
            json!({ "working_repository": "acme/oven" }),
        )
        .await?;

    // Assert
    assert!(refused.0, "{}", refused.1);
    assert!(
        refused.1.ends_with(
            "ask your user. The project's owner lists acme/oven in it with \
             edit_project_repositories."
        ),
        "{}",
        refused.1
    );
    assert!(!refused.1.contains("create_project"), "{}", refused.1);

    Ok(())
}
