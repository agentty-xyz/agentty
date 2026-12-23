//! The blocks that wait on a member in `project_context`: listed for the
//! member who must act and for the account that set them, and for nobody else.

use ag_sync_types::block::Request;
use ag_sync_types::model::Wait;
use serde_json::json;

use super::super::McpCaller;
use super::{Fixture, TestResult};
use crate::clock::Clock;
use crate::domain::account::Account;
use crate::service::CONTEXT_GROUP_ROWS;
use crate::service::test_support::{OWNER, PROJECT_KEY, STRANGER, access, hubot, octocat};
use crate::store::Store;
use crate::store::contract::support_test::Joinable;

/// The GitHub identifier of a member no block waits on.
const BYSTANDER: u64 = 88;

/// Returns `error` as the suite's error.
fn debug(error: impl std::fmt::Debug) -> Box<dyn std::error::Error> {
    format!("{error:?}").into()
}

/// Makes `account` a member of the project and returns it as a caller.
pub(super) async fn member(fixture: &Fixture, account: Account) -> TestResult<McpCaller> {
    let project = access(account.github_id, OWNER, PROJECT_KEY).map_err(debug)?;
    fixture
        .store
        .join(&project.project, account.github_id)
        .await
        .map_err(debug)?;

    Ok(McpCaller {
        account,
        project: Some(project),
        project_scope: None,
    })
}

#[tokio::test]
async fn project_context_lists_a_wait_for_its_member_past_the_cut_of_the_blocked_tasks()
-> TestResult {
    // Arrange: more tasks blocked outside than the group lists, then one that
    // `hubot` blocks on `octocat`.
    let fixture = Fixture::new().await?;
    let hubot_caller = member(&fixture, hubot()).await?;
    let bystander = Account {
        github_id: BYSTANDER,
        github_login: "monalisa".to_owned(),
    };
    let bystander = member(&fixture, bystander).await?;
    assert_eq!(hubot_caller.account.github_id, STRANGER);
    let last = CONTEXT_GROUP_ROWS + 1;
    let now_ms = fixture.clock.now_ms();
    for number in 1..=last {
        fixture
            .ok(
                "create_task",
                json!({
                    "title": format!("Part {number}"),
                    "brief": "Goal\nDone when it works",
                    "milestone": 1,
                    "claim": false,
                    "acceptance_criteria": ["It works"],
                    "human_input": { "level": "none" },
                    "not_duplicates": (1..number).collect::<Vec<_>>(),
                }),
            )
            .await?;
        let is_last = number == last;
        let request = Request::Block {
            check_at_ms: is_last.then_some(now_ms + 24 * 60 * 60 * 1_000),
            reason: "the review of the stack".to_owned(),
            wait: if is_last {
                Wait::Person {
                    github_id: OWNER,
                    github_login: octocat().github_login,
                }
            } else {
                Wait::Outside
            },
        };
        fixture
            .store
            .set_task_blocked(
                fixture.octocat.keyed(),
                u64::try_from(number)?,
                request,
                &hubot(),
                None,
                now_ms,
            )
            .await
            .map_err(debug)?;
    }

    // Act
    let named = fixture.ok("project_context", json!({})).await?;
    let blocker = fixture
        .call(&hubot_caller, "project_context", json!({}))
        .await?
        .1;
    let other = fixture
        .call(&bystander, "project_context", json!({}))
        .await?
        .1;

    // Assert
    let row = format!(
        "earliest check date first (1):\n#{last} [unclaimed, M1] Part {last} (blocked: the review \
         of the stack; check at "
    );
    assert!(
        named.contains("\nWaiting on you to act, ")
            && named.contains(&row)
            && named.contains("; set by hubot)\n"),
        "{named}"
    );
    assert!(
        named.contains(&format!("\nBlocked ({last}):\n"))
            && named.contains("...and 1 more; find them with search_tasks."),
        "the blocked tasks are cut: {named}"
    );
    assert!(
        blocker.contains("\nWaiting on you: none\n")
            && blocker.contains("\nWaiting on others to act, ")
            && blocker.contains(&row)
            && blocker.contains("; waits on octocat)\n"),
        "{blocker}"
    );
    assert!(!other.contains("to act, "), "{other}");
    assert!(
        named.contains("\nHealth: ok\n"),
        "a wait checked today is not late: {named}"
    );

    Ok(())
}
