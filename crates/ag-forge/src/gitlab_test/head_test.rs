//! `GitLab` merge requests of a branch in any state, and one merge request
//! by iid: exact commands, states, drafts, head commits, forks, the page
//! bound, and every answer that must not be trusted.

use std::sync::Arc;

use super::support_test::gitlab_remote;
use crate::client::ReviewRequestAdapter;
use crate::command::{ForgeCommand, ForgeCommandOutput, MockForgeCommandRunner};
use crate::gitlab::GitLabReviewRequestAdapter;
use crate::model::{ForgeRemote, ReviewRequestError, ReviewRequestHead, ReviewRequestState};

const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";
const BRANCH: &str = "wt/a1b2c3d4";

/// One REST merge request of the remote's own project, shaped like the
/// documented answer, with a global `id` different from its `iid`.
fn merge_request(iid: u64, state: &str, merged: bool, draft: bool) -> serde_json::Value {
    serde_json::json!({
        "draft": draft,
        "id": 1000 + iid,
        "iid": iid,
        "merged_at": merged.then_some("2026-11-29T10:00:00Z"),
        "project_id": 7,
        "sha": HEAD,
        "source_branch": BRANCH,
        "source_project_id": 7,
        "state": state,
        "target_branch": "main",
        "target_project_id": 7,
        "title": "Add the parser",
        "web_url": "https://example.com/elsewhere",
        "work_in_progress": draft,
    })
}

/// A fork's merge request of the same branch name into the project.
fn forks(iid: u64) -> serde_json::Value {
    let mut entry = merge_request(iid, "opened", false, false);
    entry["source_project_id"] = serde_json::json!(8);

    entry
}

/// What the adapter reads from merge request `iid` of `remote`.
fn head(
    remote: &ForgeRemote,
    iid: u64,
    state: ReviewRequestState,
    is_draft: bool,
) -> ReviewRequestHead {
    ReviewRequestHead {
        display_id: format!("!{iid}"),
        head_commit: HEAD.to_string(),
        is_draft,
        state,
        target_branch: "main".to_string(),
        title: "Add the parser".to_string(),
        web_url: format!("{}/-/merge_requests/{iid}", remote.web_url),
    }
}

/// An adapter whose one command must be `expected` and answers `stdout`
/// with `exit_code`, `stdout` going to stderr on failure.
fn answering(expected: ForgeCommand, exit_code: i32, stdout: String) -> GitLabReviewRequestAdapter {
    let mut command_runner = MockForgeCommandRunner::new();
    command_runner
        .expect_run()
        .once()
        .withf(move |command| *command == expected)
        .return_once(move |_| {
            Box::pin(async move {
                Ok(if exit_code == 0 {
                    ForgeCommandOutput {
                        exit_code: Some(0),
                        stderr: String::new(),
                        stdout,
                    }
                } else {
                    ForgeCommandOutput {
                        exit_code: Some(exit_code),
                        stderr: stdout,
                        stdout: String::new(),
                    }
                })
            })
        });

    GitLabReviewRequestAdapter::new(Arc::new(command_runner))
}

async fn list_answering(
    exit_code: i32,
    stdout: String,
) -> Result<Vec<ReviewRequestHead>, ReviewRequestError> {
    let command = GitLabReviewRequestAdapter::lookup_all_command(&gitlab_remote(), BRANCH);
    answering(command, exit_code, stdout)
        .find_all_authenticated_by_source_branch(gitlab_remote(), BRANCH.to_string())
        .await
}

async fn list(answer: serde_json::Value) -> Result<Vec<ReviewRequestHead>, ReviewRequestError> {
    list_answering(0, answer.to_string()).await
}

async fn read_answering(
    exit_code: i32,
    stdout: String,
) -> Result<ReviewRequestHead, ReviewRequestError> {
    let command = GitLabReviewRequestAdapter::head_command(&gitlab_remote(), "12");
    answering(command, exit_code, stdout)
        .authenticated_review_request_head(gitlab_remote(), "!12".to_string())
        .await
}

async fn read(answer: serde_json::Value) -> Result<ReviewRequestHead, ReviewRequestError> {
    read_answering(0, answer.to_string()).await
}

fn failed_with(result: &Result<impl std::fmt::Debug, ReviewRequestError>, part: &str) -> bool {
    matches!(result, Err(ReviewRequestError::OperationFailed { message, .. }) if message.contains(part))
}

#[test]
fn the_commands_encode_the_project_and_the_branch_and_ask_for_a_full_page() {
    // Arrange: a subgroup, a branch holding `/` and `:`, and a project
    // holding `:`.
    let mut remote = gitlab_remote();
    remote.namespace = "group/sub".to_string();
    remote.project = "pro:ject".to_string();

    // Act
    let listed = GitLabReviewRequestAdapter::lookup_all_command(&remote, "wt/a:b");
    let read = GitLabReviewRequestAdapter::head_command(&remote, "12");

    // Assert
    assert_eq!(listed.executable, "glab");
    assert_eq!(
        listed.arguments,
        [
            "api",
            "--hostname",
            "gitlab.com",
            "/projects/group%2Fsub%2Fpro%3Aject/merge_requests?source_branch=wt%2Fa%3Ab&state=all&\
             order_by=created_at&sort=desc&per_page=100",
        ]
    );
    assert_eq!(
        read.arguments,
        [
            "api",
            "--hostname",
            "gitlab.com",
            "/projects/group%2Fsub%2Fpro%3Aject/merge_requests/12",
        ]
    );
}

#[test]
fn a_host_with_a_port_is_passed_as_the_hostname() {
    // Arrange
    let mut remote = gitlab_remote();
    remote.host = "gitlab.example.com:8443".to_string();

    // Act
    let command = GitLabReviewRequestAdapter::head_command(&remote, "12");

    // Assert
    assert_eq!(
        command.arguments[..3],
        ["api", "--hostname", "gitlab.example.com:8443"]
    );
}

#[tokio::test]
async fn a_list_reads_each_state_and_keeps_locked_open() {
    // Arrange: `locked` holds only while a merge runs.
    let remote = gitlab_remote();
    let answer = serde_json::json!([
        merge_request(15, "opened", false, true),
        merge_request(14, "closed", false, false),
        merge_request(13, "merged", true, false),
        merge_request(12, "locked", false, false),
        merge_request(11, "closed", true, false),
    ]);

    // Act
    let heads = list(answer).await;

    // Assert
    assert_eq!(
        heads,
        Ok(vec![
            head(&remote, 15, ReviewRequestState::Open, true),
            head(&remote, 14, ReviewRequestState::Closed, false),
            head(&remote, 13, ReviewRequestState::Merged, false),
            head(&remote, 12, ReviewRequestState::Open, false),
            head(&remote, 11, ReviewRequestState::Merged, false),
        ])
    );
}

#[tokio::test]
async fn a_forks_entry_is_dropped_before_it_is_read() {
    // Arrange: a fork, and a deleted fork with a null source and head.
    let null_fork = serde_json::json!({
        "iid": 14, "sha": null, "source_project_id": null, "target_project_id": 7,
    });
    let answer = serde_json::json!([
        forks(15),
        null_fork,
        merge_request(12, "opened", false, false)
    ]);

    // Act
    let heads = list(answer).await;

    // Assert
    assert_eq!(
        heads,
        Ok(vec![head(
            &gitlab_remote(),
            12,
            ReviewRequestState::Open,
            false
        )])
    );
}

#[tokio::test]
async fn an_empty_list_is_no_merge_request() {
    // Arrange, Act, Assert
    assert_eq!(list(serde_json::json!([])).await, Ok(Vec::new()));
}

#[tokio::test]
async fn a_list_keeps_the_newest_thirty_of_the_projects_own() {
    // Arrange
    let answer = (1..=40)
        .rev()
        .map(|iid| merge_request(iid, "closed", false, false))
        .collect::<Vec<_>>();

    // Act
    let heads = list(serde_json::json!(answer)).await.expect("list");

    // Assert
    assert_eq!(heads.len(), 30);
    assert_eq!(heads[0].display_id, "!40");
    assert_eq!(heads[29].display_id, "!11");
}

#[tokio::test]
async fn a_full_page_shared_with_forks_is_an_error_not_a_short_list() {
    // Arrange: a hundred fork entries of the same branch name.
    let answer = (1..=100).map(forks).collect::<Vec<_>>();

    // Act
    let heads = list(serde_json::json!(answer)).await;

    // Assert
    assert!(failed_with(&heads, "forks"), "{heads:?}");
}

#[tokio::test]
async fn an_entry_without_readable_project_ids_is_an_error() {
    // Arrange
    let answers = [
        serde_json::json!([{}]),
        serde_json::json!([null]),
        serde_json::json!(["x"]),
        serde_json::json!([{ "iid": 13, "target_project_id": 7 }]),
        serde_json::json!([{ "iid": 13, "source_project_id": 7, "target_project_id": "7" }]),
        serde_json::json!([{ "iid": 13, "source_project_id": "7", "target_project_id": 7 }]),
    ];

    for answer in answers {
        // Act
        let heads = list(answer.clone()).await;

        // Assert
        assert!(failed_with(&heads, "no project ids"), "{answer}: {heads:?}");
    }
}

#[tokio::test]
async fn malformed_json_is_an_error() {
    // Arrange, Act
    let heads = list_answering(0, "not json".to_string()).await;

    // Assert
    assert!(
        failed_with(&heads, "invalid GitLab merge-request list response"),
        "{heads:?}"
    );
}

#[tokio::test]
async fn a_missing_draft_flag_is_an_error_naming_the_merge_request() {
    // Arrange
    let mut entry = merge_request(12, "opened", false, false);
    entry.as_object_mut().expect("object").remove("draft");

    // Act
    let heads = list(serde_json::json!([entry])).await;

    // Assert
    assert!(failed_with(&heads, "!12"), "{heads:?}");
}

#[tokio::test]
async fn a_null_head_commit_is_an_error() {
    // Arrange
    let mut entry = merge_request(12, "opened", false, false);
    entry["sha"] = serde_json::Value::Null;

    // Act, Assert
    assert!(failed_with(&list(serde_json::json!([entry])).await, "!12"));
}

#[tokio::test]
async fn a_short_head_commit_is_an_error() {
    // Arrange
    let mut entry = merge_request(12, "opened", false, false);
    entry["sha"] = serde_json::json!("0123abc");

    // Act, Assert
    assert!(failed_with(
        &list(serde_json::json!([entry])).await,
        "names no full head commit"
    ));
}

#[tokio::test]
async fn an_unknown_state_is_an_error() {
    // Arrange, Act
    let heads = list(serde_json::json!([merge_request(
        12, "reopened", false, false
    )]))
    .await;

    // Assert
    assert!(failed_with(&heads, "unknown state"), "{heads:?}");
}

#[tokio::test]
async fn a_target_branch_git_could_misread_is_an_error() {
    // Arrange
    let mut entry = merge_request(12, "opened", false, false);
    entry["target_branch"] = serde_json::json!("a..b");

    // Act, Assert
    assert!(failed_with(
        &list(serde_json::json!([entry])).await,
        "target branch"
    ));
}

#[tokio::test]
async fn a_draft_is_read_by_its_iid() {
    // Arrange, Act
    let read = read(merge_request(12, "opened", false, true)).await;

    // Assert
    assert_eq!(
        read,
        Ok(head(&gitlab_remote(), 12, ReviewRequestState::Open, true))
    );
}

#[tokio::test]
async fn a_merged_one_is_read_by_its_iid() {
    // Arrange, Act
    let read = read(merge_request(12, "merged", true, false)).await;

    // Assert
    assert_eq!(
        read,
        Ok(head(
            &gitlab_remote(),
            12,
            ReviewRequestState::Merged,
            false
        ))
    );
}

#[tokio::test]
async fn an_answer_about_another_merge_request_is_an_error() {
    // Arrange, Act
    let read = read(merge_request(13, "opened", false, false)).await;

    // Assert
    assert!(failed_with(&read, "instead of !12"), "{read:?}");
}

#[tokio::test]
async fn a_forks_merge_request_read_by_its_iid_is_an_error() {
    // Arrange
    let mut fork = forks(12);
    fork["iid"] = serde_json::json!(12);

    // Act
    let read = read(fork).await;

    // Assert
    assert!(failed_with(&read, "another project"), "{read:?}");
}

#[tokio::test]
async fn a_malformed_display_id_runs_no_command() {
    // Arrange
    let adapter = GitLabReviewRequestAdapter::new(Arc::new(MockForgeCommandRunner::new()));

    // Act
    let read = adapter
        .authenticated_review_request_head(gitlab_remote(), "!x".to_string())
        .await;

    // Assert
    assert!(matches!(
        read,
        Err(ReviewRequestError::OperationFailed { .. })
    ));
}

#[tokio::test]
async fn an_unreadable_single_answer_is_an_error() {
    // Arrange, Act
    let read = read_answering(0, "not json".to_string()).await;

    // Assert
    assert!(
        failed_with(&read, "invalid GitLab merge-request response"),
        "{read:?}"
    );
}

#[tokio::test]
async fn a_failed_list_carries_glabs_message() {
    // Arrange, Act
    let heads = list_answering(1, "HTTP 502 bad gateway".to_string()).await;

    // Assert
    assert!(failed_with(&heads, "bad gateway"), "{heads:?}");
}

#[tokio::test]
async fn a_failed_read_carries_glabs_message() {
    // Arrange, Act
    let read = read_answering(1, "404 Not Found".to_string()).await;

    // Assert
    assert!(failed_with(&read, "Not Found"), "{read:?}");
}

#[tokio::test]
async fn the_address_is_composed_for_a_subgroup_on_a_host_with_a_port() {
    // Arrange
    let mut remote = gitlab_remote();
    remote.host = "gitlab.example.com:8443".to_string();
    remote.web_url = "https://gitlab.example.com:8443/group/sub/project".to_string();
    remote.namespace = "group/sub".to_string();
    remote.project = "project".to_string();
    let command = GitLabReviewRequestAdapter::head_command(&remote, "12");
    let adapter = answering(
        command,
        0,
        merge_request(12, "opened", false, false).to_string(),
    );

    // Act
    let read = adapter
        .authenticated_review_request_head(remote, "!12".to_string())
        .await
        .expect("read");

    // Assert
    assert_eq!(
        read.web_url,
        "https://gitlab.example.com:8443/group/sub/project/-/merge_requests/12"
    );
}

#[tokio::test]
async fn an_own_entry_without_an_iid_is_an_error() {
    // Arrange
    let entry = serde_json::json!({ "source_project_id": 7, "target_project_id": 7 });

    // Act
    let heads = list(serde_json::json!([entry])).await;

    // Assert
    assert!(
        failed_with(&heads, "invalid GitLab merge-request response"),
        "{heads:?}"
    );
}
