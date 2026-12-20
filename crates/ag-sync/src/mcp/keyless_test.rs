//! The address that names no project: a call finds its project from
//! `project` or from the repository the agent works in, and is refused with
//! the account's own projects when it finds none.

use serde_json::{Value, json};

use super::super::render::{INTERNAL_FAILURE, NO_SUCH_PROJECT};
use super::super::{McpCaller, SyncMcp};
use super::{CLIENT_SHOWS, TestResult, answer};
use crate::body::CreateProject;
use crate::clock::Clock;
use crate::domain::project::{Project, ProjectKey};
use crate::service::test_support::{
    Harness, OWNER, STRANGER, actor, failing_service, hubot, octocat, own,
};
use crate::store::{Seed, Store};

/// What a call that names no project and no repository is refused with, up to
/// the list.
const UNNAMED: &str =
    "The call named neither project nor working_repository, and this address names no project.\n";

/// The projects of `octocat` as a refusal lists them: `acme` and `bare`
/// list nothing, `docs` and `web` share `acme/shared`. The project
/// `hidden`, which only `hubot` is a member of, is in no list.
const OCTOCATS_PROJECTS: &str = "Your projects: acme (none), bare (none), docs (acme/docs, \
                                 acme/shared), web (acme/shared, acme/web).\nCall project_context \
                                 again with project=<key>, or with working_repository set to a \
                                 repository one of them lists.";

/// A server whose account, `octocat`, is a member of `acme`, `bare`, `docs`,
/// and `web`, while `hubot` alone holds `hidden`.
struct Fixture {
    /// `octocat` on the address that names no project.
    keyless: McpCaller,
    server: SyncMcp,
}

impl Fixture {
    async fn new() -> TestResult<Self> {
        let harness = Harness::new().await.map_err(debug)?;
        for (owner, key, repositories) in [
            (OWNER, "bare", &[][..]),
            (OWNER, "docs", &["acme/docs", "acme/shared"][..]),
            (OWNER, "web", &["acme/shared", "acme/web"][..]),
            (STRANGER, "hidden", &["acme/hidden"][..]),
        ] {
            project(&harness, owner, key, repositories)
                .await
                .map_err(debug)?;
        }

        Ok(Self {
            keyless: McpCaller {
                account: octocat(),
                project: None,
                project_scope: None,
            },
            server: SyncMcp::new(harness.service, true),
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
        let result = self
            .server
            .call(caller, tool, arguments.as_object().cloned())
            .await?;

        Ok(answer(&result))
    }

    /// Calls `project_context` as `octocat` on the address that names no
    /// project, with `arguments`.
    async fn context(&self, arguments: &Value) -> TestResult<(bool, String)> {
        self.call(&self.keyless, "project_context", arguments).await
    }
}

/// Returns `error` as the suite's error.
fn debug(error: impl std::fmt::Debug) -> Box<dyn std::error::Error> {
    format!("{error:?}").into()
}

/// Creates the project `key` of `owner`, listing `repositories`.
async fn project(
    harness: &Harness,
    owner: u64,
    key: &str,
    repositories: &[&str],
) -> Result<(), crate::domain::refusal::SyncError> {
    let created = Project::new(
        owner,
        &CreateProject {
            actor: actor(),
            key: key.to_owned(),
            name: key.to_owned(),
            repositories: repositories.iter().map(|name| (*name).to_owned()).collect(),
        },
        harness.clock.now_ms(),
    )?;
    harness
        .store
        .create_project(created, Seed::default())
        .await?;

    Ok(())
}

#[tokio::test]
async fn a_call_finds_the_one_project_that_lists_its_repository() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;

    // Act
    let web = fixture
        .context(&json!({ "working_repository": "acme/web" }))
        .await?;
    let docs = fixture
        .context(&json!({ "working_repository": "acme/docs" }))
        .await?;
    let spelled = fixture
        .context(&json!({ "working_repository": " ACME/Web " }))
        .await?;

    // Assert
    assert!(!web.0, "{}", web.1);
    assert!(web.1.starts_with("In project web:\nRead at "), "{}", web.1);
    assert!(web.1.contains("Project web: web"), "{}", web.1);
    assert!(
        web.1.contains("Repositories: acme/shared, acme/web"),
        "{}",
        web.1
    );
    assert!(docs.1.starts_with("In project docs:\n"), "{}", docs.1);
    assert_eq!(spelled, web);

    Ok(())
}

#[tokio::test]
async fn every_answer_on_the_address_that_names_no_project_names_its_project() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;

    // Act
    let search = fixture
        .call(
            &fixture.keyless,
            "search_tasks",
            &json!({ "query": "nothing", "working_repository": "acme/web" }),
        )
        .await?;
    let missing = fixture
        .call(
            &fixture.keyless,
            "get_task",
            &json!({ "number": 9, "working_repository": "acme/web" }),
        )
        .await?;

    // Assert
    assert!(!search.0, "{}", search.1);
    assert!(
        search.1.starts_with("In project web:\nRead at "),
        "{}",
        search.1
    );
    assert!(missing.0, "{}", missing.1);
    assert!(
        missing
            .1
            .starts_with("In project web:\nThere is no task #9"),
        "{}",
        missing.1
    );

    Ok(())
}

#[tokio::test]
async fn project_wins_over_the_repository_and_a_key_of_no_project_is_refused_alike() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;

    // Act
    let both = fixture
        .context(&json!({ "project": "docs", "working_repository": "acme/web" }))
        .await?;
    let default_less = fixture.context(&json!({ "project": "acme" })).await?;
    let hidden = fixture
        .context(&json!({ "project": "hidden", "working_repository": "acme/hidden" }))
        .await?;
    let nowhere = fixture.context(&json!({ "project": "nowhere" })).await?;

    // Assert
    assert!(both.1.starts_with("In project docs:\n"), "{}", both.1);
    assert!(
        default_less.1.starts_with("In project acme:\n"),
        "{}",
        default_less.1
    );
    assert_eq!(hidden, (true, NO_SUCH_PROJECT.to_owned()));
    assert_eq!(nowhere, hidden);

    Ok(())
}

#[tokio::test]
async fn a_call_that_names_neither_is_refused_with_the_accounts_projects() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;

    // Act
    let bare = fixture.context(&json!({})).await?;
    let null = fixture
        .context(&json!({ "working_repository": null }))
        .await?;

    // Assert
    assert_eq!(bare, (true, format!("{UNNAMED}{OCTOCATS_PROJECTS}")));
    assert_eq!(null, bare);
    assert!(!bare.1.contains("hidden"), "{}", bare.1);
    assert!(!bare.1.starts_with("In project"), "{}", bare.1);

    Ok(())
}

#[tokio::test]
async fn a_repository_no_project_lists_is_refused_with_the_accounts_projects() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;

    // Act
    let unlisted = fixture
        .context(&json!({ "working_repository": "acme/nothing" }))
        .await?;
    let another_accounts = fixture
        .context(&json!({ "working_repository": "acme/hidden" }))
        .await?;

    // Assert
    assert_eq!(
        unlisted,
        (
            true,
            format!(
                "No project you are a member of lists the repository \
                 acme/nothing.\n{OCTOCATS_PROJECTS}"
            )
        )
    );
    assert!(
        another_accounts
            .1
            .starts_with("No project you are a member of lists the repository acme/hidden."),
        "a project of another account is not found by its repository"
    );
    assert!(
        !another_accounts.1.contains("hidden ("),
        "the refusal lists a project of another account"
    );

    Ok(())
}

#[tokio::test]
async fn a_repository_two_projects_list_is_refused_naming_both() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;

    // Act
    let shared = fixture
        .context(&json!({ "working_repository": "acme/shared" }))
        .await?;
    let then_named = fixture
        .context(&json!({ "working_repository": "acme/shared", "project": "docs" }))
        .await?;

    // Assert
    assert_eq!(
        shared,
        (
            true,
            format!(
                "Several projects you are a member of list the repository acme/shared: docs, \
                 web.\n{OCTOCATS_PROJECTS}"
            )
        )
    );
    assert!(
        then_named.1.starts_with("In project docs:\n"),
        "{}",
        then_named.1
    );

    Ok(())
}

#[tokio::test]
async fn an_argument_that_names_no_repository_is_refused_as_an_invalid_argument() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;

    // Act
    let invalid = fixture
        .context(&json!({ "working_repository": "not a repository" }))
        .await?;
    let number = fixture.context(&json!({ "working_repository": 7 })).await?;

    // Assert
    assert!(invalid.0);
    assert!(
        invalid.1.starts_with(
            "The arguments of project_context are not valid: working_repository must name"
        ),
        "{}",
        invalid.1
    );
    assert!(
        invalid
            .1
            .ends_with("Fix them and call project_context again.")
    );
    assert_eq!(
        number,
        (
            true,
            "The arguments of project_context are not valid: working_repository must be text that \
             names a GitHub repository as owner/name. Fix them and call project_context again."
                .to_owned()
        )
    );

    Ok(())
}

#[tokio::test]
async fn an_account_that_is_a_member_of_no_project_is_told_so() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;
    let outsider = McpCaller {
        account: crate::domain::account::Account {
            github_id: 9_999,
            github_login: "ghost".to_owned(),
        },
        project: None,
        project_scope: None,
    };

    // Act
    let refused = fixture
        .call(
            &outsider,
            "project_context",
            &json!({ "working_repository": "acme/web" }),
        )
        .await?;
    let instructions = fixture.server.instructions_for(&outsider).await;

    // Assert
    assert_eq!(
        refused,
        (
            true,
            "You are not a member of any project, so project_context has none to work on. No tool \
             creates a project: ask your user to create one where their Sync offers it, or to add \
             your account to one. Once you are a member of one, call project_context again."
                .to_owned()
        )
    );
    assert!(
        instructions.ends_with(
            "This address names no project, and you are a member of none. No tool creates a \
             project: ask your user to create one where their Sync offers it, or to add your \
             account to one."
        ),
        "{instructions}"
    );

    Ok(())
}

#[tokio::test]
async fn a_keyed_address_pins_its_project_and_ignores_the_repository() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;
    let keyed = McpCaller {
        project: Some(own("acme").map_err(debug)?),
        ..fixture.keyless.clone()
    };

    // Act
    let ignored = fixture
        .call(
            &keyed,
            "project_context",
            &json!({ "working_repository": "acme/web" }),
        )
        .await?;
    let invalid = fixture
        .call(
            &keyed,
            "project_context",
            &json!({ "working_repository": 7 }),
        )
        .await?;
    let plain = fixture.call(&keyed, "project_context", &json!({})).await?;

    // Assert
    assert!(!ignored.0, "{}", ignored.1);
    assert!(ignored.1.starts_with("Read at "), "{}", ignored.1);
    assert!(ignored.1.contains("Project acme: Acme"), "{}", ignored.1);
    assert_eq!(ignored, plain);
    assert_eq!(invalid, plain);

    Ok(())
}

#[tokio::test]
async fn a_project_scoped_caller_chooses_only_among_its_bound_project() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;
    let scoped = McpCaller {
        project_scope: Some(ProjectKey::parse("web").map_err(debug)?),
        ..fixture.keyless.clone()
    };

    // Act
    let shared = fixture
        .call(
            &scoped,
            "project_context",
            &json!({ "working_repository": "acme/shared" }),
        )
        .await?;
    let outside = fixture
        .call(
            &scoped,
            "project_context",
            &json!({ "working_repository": "acme/docs" }),
        )
        .await?;
    let other_project = fixture
        .call(&scoped, "project_context", &json!({ "project": "docs" }))
        .await?;
    let instructions = fixture.server.instructions_for(&scoped).await;

    // Assert
    assert!(shared.1.starts_with("In project web:\n"), "{}", shared.1);
    assert!(
        outside
            .1
            .contains("Your projects: web (acme/shared, acme/web)."),
        "{}",
        outside.1
    );
    assert!(!outside.1.contains("docs ("), "{}", outside.1);
    assert_eq!(other_project, (true, NO_SUCH_PROJECT.to_owned()));
    assert!(
        instructions.ends_with("Your projects: web."),
        "{instructions}"
    );

    Ok(())
}

#[tokio::test]
async fn the_instructions_say_how_to_name_the_repository_and_fit_what_a_client_shows() -> TestResult
{
    // Arrange
    let fixture = Fixture::new().await?;

    // Act
    let instructions = fixture.server.instructions_for(&fixture.keyless).await;

    // Assert
    assert!(
        instructions.ends_with(
            "\n\nThis address names no project, and each call stands alone: pass \
             working_repository=owner/name, the GitHub repository you work in (`git remote \
             get-url origin`), or project=<key>, on every call. Your projects: acme, bare, docs, \
             web."
        ),
        "{instructions}"
    );
    assert!(!instructions.contains("hidden"), "{instructions}");
    assert!(
        instructions.chars().count() <= CLIENT_SHOWS,
        "{} characters",
        instructions.chars().count()
    );

    Ok(())
}

#[tokio::test]
async fn a_failing_store_answers_internal_and_unread_projects_in_instructions() -> TestResult {
    // Arrange
    let server = SyncMcp::new(failing_service(None), true);
    let caller = McpCaller {
        account: octocat(),
        project: None,
        project_scope: None,
    };

    // Act
    let result = server
        .call(
            &caller,
            "project_context",
            json!({ "working_repository": "acme/web" })
                .as_object()
                .cloned(),
        )
        .await?;
    let named = server
        .call(
            &caller,
            "project_context",
            json!({ "project": "web" }).as_object().cloned(),
        )
        .await?;
    let instructions = server.instructions_for(&caller).await;

    // Assert
    assert_eq!(answer(&result), (true, INTERNAL_FAILURE.to_owned()));
    assert_eq!(answer(&named), (true, INTERNAL_FAILURE.to_owned()));
    assert!(
        instructions.ends_with("on every call. A refused call lists your projects."),
        "{instructions}"
    );

    Ok(())
}

#[tokio::test]
async fn an_account_is_listed_only_the_projects_it_is_a_member_of() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;
    let hubot_keyless = McpCaller {
        account: hubot(),
        ..fixture.keyless.clone()
    };

    // Act
    let refused = fixture
        .call(&hubot_keyless, "project_context", &json!({}))
        .await?;

    // Assert
    assert!(
        refused.1.contains("Your projects: hidden (acme/hidden)."),
        "{}",
        refused.1
    );
    assert!(!refused.1.contains("acme ("), "{}", refused.1);

    Ok(())
}
