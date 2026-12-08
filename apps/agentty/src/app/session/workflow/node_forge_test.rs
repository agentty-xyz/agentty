//! Opening, adopting, and reading node pull requests after real Git pushed
//! a node branch to a bare `origin` on disk, against a scripted forge: what
//! each answer records, which notice it writes, and that a run resumes
//! without opening a second draft.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use ag_forge::{
    CreateReviewRequestInput, MockReviewRequestClient, ReviewRequestError, ReviewRequestHead,
    ReviewRequestState,
};
use ag_session::{
    ForgeKind, GraphNodeStatus, NodePublishProblem, NodePublishWait, NodePullRequest,
    NodePullRequestState, NodePullRequestText, TaskWorktreeBase, TaskWorktreeId, TranscriptNotice,
    clean_forge_title,
};

use super::super::node_publish::tests::{
    REPOSITORY, commit, committed_worktree, created, find, github_forge, graph_of, publishing,
    ready_at, standalone, use_graph,
};
use super::super::node_push::ReadyWorktree;
use super::super::task_worktree::tests::{Fixture, git_in};
use crate::app::SessionManager;
use crate::app::node_pull_request::{NodePublishStatus, SessionNodePublishStatus};

/// The address of the GitLab project the GitLab cases publish to.
const GITLAB: &str = "https://gitlab.com/group/project";

#[tokio::test]
async fn a_pushed_branch_without_a_pull_request_opens_a_draft_with_host_text_and_address() {
    // Arrange
    let calls = Calls::default();
    let (fixture, api) = one_worktree(scripted(
        Script {
            lookups: vec![Ok(Vec::new())],
            creates: vec![Ok("#1")],
            ..Script::default()
        },
        &calls,
    ))
    .await;

    // Act
    let found = api_status(&fixture, &api).await;

    // Assert
    let url = format!("{REPOSITORY}/pull/1");
    assert_eq!(found, ready_at(&fixture, &api).await);
    assert_eq!(
        found_of(&latest(&fixture, &api).await),
        (
            NodePullRequestState::Open,
            Some("#1"),
            Some(url.as_str()),
            Some("Add api"),
            true
        ),
        "the address is the host's, not the one the forge answered"
    );
    assert_eq!(calls.names(), ["find", "create"]);
    let input = calls
        .taken()
        .into_iter()
        .find_map(|call| match call {
            Call::Create(input) => Some(input),
            Call::Find | Call::Read(_) => None,
        })
        .expect("a create");
    assert!(input.for_graph_node, "a node's draft is marked as a node's");
    assert_eq!(
        (
            input.title.as_str(),
            input.target_branch.as_str(),
            input.source_branch.as_str()
        ),
        ("Add api", "main", api.branch().as_str())
    );
    let body = input.body.as_deref().expect("a body");
    assert!(
        body.starts_with("Draft opened by Agentty for a graph node (worktree "),
        "{body}"
    );
    assert!(body.contains("Base: `main`."), "{body}");
    assert_eq!(
        fixture.written_notices(),
        [notice(&format!(
            "Opened draft #1 for node \"api\" into main: {url}"
        ))]
    );
}

#[tokio::test]
async fn a_draft_opened_before_a_crash_is_adopted_and_not_opened_again() {
    // Arrange: a run opened #4 and stopped before recording it.
    let calls = Calls::default();
    let (fixture, api) = one_worktree(scripted(
        Script {
            lookups: vec![Ok(vec![head("#4", ReviewRequestState::Open)])],
            ..Script::default()
        },
        &calls,
    ))
    .await;

    // Act
    let found = api_status(&fixture, &api).await;

    // Assert
    let url = format!("{REPOSITORY}/pull/4");
    assert_eq!(found, ready_at(&fixture, &api).await);
    assert_eq!(
        found_of(&latest(&fixture, &api).await),
        (
            NodePullRequestState::Open,
            Some("#4"),
            Some(url.as_str()),
            Some("Add api"),
            true
        )
    );
    assert_eq!(calls.taken(), [Call::Find]);
    assert_eq!(
        fixture.written_notices(),
        [notice(&format!(
            "Found pull request #4 for node \"api\": {url}"
        ))]
    );
}

#[tokio::test]
async fn a_pull_request_found_merged_or_closed_is_recorded_final_and_never_opened_again() {
    for (state, recorded, said) in [
        (
            ReviewRequestState::Closed,
            NodePullRequestState::Closed,
            "Draft #4 for node \"api\" was closed and will not be reopened",
        ),
        (
            ReviewRequestState::Merged,
            NodePullRequestState::Merged,
            "Draft #4 for node \"api\" was merged",
        ),
    ] {
        // Arrange
        let calls = Calls::default();
        let (fixture, api) = one_worktree(scripted(
            Script {
                lookups: vec![Ok(vec![head("#4", state)])],
                ..Script::default()
            },
            &calls,
        ))
        .await;

        // Act
        let first = api_status(&fixture, &api).await;
        let again = api_status(&fixture, &api).await;

        // Assert
        assert_eq!(first, ready_at(&fixture, &api).await);
        assert_eq!(again, first);
        assert_eq!(latest(&fixture, &api).await.state, recorded);
        assert_eq!(calls.taken(), [Call::Find], "the second run asks nothing");
        assert_eq!(fixture.written_notices(), [notice(said)]);
    }
}

#[tokio::test]
async fn an_earlier_generations_merged_pull_request_is_not_the_next_ones() {
    // Arrange: generation 1 opened #3, which merged; the node went on.
    let calls = Calls::default();
    let (fixture, api) = one_worktree(scripted(
        Script {
            lookups: vec![
                Ok(Vec::new()),
                Ok(vec![head("#3", ReviewRequestState::Merged)]),
            ],
            creates: vec![Ok("#3"), Ok("#5")],
            ..Script::default()
        },
        &calls,
    ))
    .await;
    api_status(&fixture, &api).await;
    fixture
        .services
        .db()
        .node_pull_requests()
        .record_node_pull_request_finished(&api, 1, NodePullRequestState::Merged)
        .await
        .expect("merged");
    commit(&fixture, &api, "Go on with the api");

    // Act
    let found = api_status(&fixture, &api).await;

    // Assert
    let record = latest(&fixture, &api).await;
    assert_eq!(found, ready_at(&fixture, &api).await);
    assert_eq!(
        (
            record.generation,
            record.state,
            record.display_id.as_deref()
        ),
        (2, NodePullRequestState::Open, Some("#5"))
    );
    assert_eq!(
        calls.taken().len(),
        4,
        "a lookup and a create per generation"
    );
}

#[tokio::test]
async fn a_create_refused_because_the_draft_exists_adopts_it_on_one_more_lookup() {
    // Arrange
    let calls = Calls::default();
    let (fixture, api) = one_worktree(scripted(
        Script {
            lookups: vec![
                Ok(Vec::new()),
                Ok(vec![head("#7", ReviewRequestState::Open)]),
            ],
            creates: vec![Err(failed("a pull request for this branch already exists"))],
            ..Script::default()
        },
        &calls,
    ))
    .await;

    // Act
    let found = api_status(&fixture, &api).await;

    // Assert
    assert_eq!(found, ready_at(&fixture, &api).await);
    assert_eq!(
        latest(&fixture, &api).await.display_id.as_deref(),
        Some("#7")
    );
    assert_eq!(calls.names(), ["find", "create", "find"]);
}

#[tokio::test]
async fn a_create_that_fails_with_nothing_found_after_it_stores_its_problem_and_says_so_once() {
    // Arrange
    let calls = Calls::default();
    let (fixture, api) = one_worktree(scripted(
        Script {
            lookups: vec![
                Ok(Vec::new()),
                Ok(Vec::new()),
                Ok(Vec::new()),
                Ok(Vec::new()),
            ],
            creates: vec![Err(failed("HTTP 502")), Err(failed("HTTP 502"))],
            ..Script::default()
        },
        &calls,
    ))
    .await;

    // Act
    let first = api_status(&fixture, &api).await;
    let again = api_status(&fixture, &api).await;

    // Assert
    let problem = NodePublishProblem::ForgeCallFailed;
    let record = latest(&fixture, &api).await;
    assert_eq!(first, NodePublishStatus::Problem(problem));
    assert_eq!(again, first);
    assert_eq!(
        (record.state, record.problem),
        (
            NodePullRequestState::Pushed,
            Some(problem.wording("origin"))
        )
    );
    assert_eq!(
        calls.names(),
        ["find", "create", "find", "find", "create", "find"],
        "each run makes one create and one lookup after it"
    );
    assert_eq!(
        fixture.written_notices(),
        [notice(&format!(
            "Node \"api\" was not published: {}",
            problem.wording("origin")
        ))]
    );
}

#[tokio::test]
async fn a_forge_that_asks_for_sign_in_stores_that_and_opens_nothing() {
    // Arrange
    let calls = Calls::default();
    let (fixture, api) = one_worktree(scripted(
        Script {
            lookups: vec![Err(ReviewRequestError::AuthenticationRequired {
                detail: None,
                forge_kind: ForgeKind::GitHub,
                host: "github.com".into(),
            })],
            ..Script::default()
        },
        &calls,
    ))
    .await;

    // Act
    let found = api_status(&fixture, &api).await;

    // Assert
    assert_eq!(
        found,
        NodePublishStatus::Problem(NodePublishProblem::SignInNeeded)
    );
    assert_eq!(
        latest(&fixture, &api).await.problem,
        Some(NodePublishProblem::SignInNeeded.wording("origin"))
    );
    assert_eq!(calls.taken(), [Call::Find]);
}

#[tokio::test]
async fn a_forge_older_than_node_calls_were_checked_against_is_the_problem_and_opens_nothing() {
    // Arrange
    let calls = Calls::default();
    let (fixture, api) = one_worktree(scripted(
        Script {
            lookups: vec![Err(ReviewRequestError::UnsupportedVersion {
                forge_kind: ForgeKind::GitLab,
                component: ag_forge::ForgeComponent::Cli,
                found: Some("1.100.0".into()),
                needed: "1.133.0".into(),
            })],
            ..Script::default()
        },
        &calls,
    ))
    .await;

    // Act
    let found = api_status(&fixture, &api).await;

    // Assert
    assert_eq!(
        found,
        NodePublishStatus::Problem(NodePublishProblem::ForgeVersion)
    );
    assert_eq!(
        latest(&fixture, &api).await.problem,
        Some(NodePublishProblem::ForgeVersion.wording("origin"))
    );
    assert_eq!(calls.taken(), [Call::Find]);
}

#[tokio::test]
async fn an_adopted_title_is_stored_cleaned_or_as_the_hosts_own_when_nothing_is_left() {
    for raw in [
        format!("Fix @someone's {}", "long ".repeat(400)),
        "  ".into(),
    ] {
        // Arrange
        let (fixture, api) = one_worktree(scripted(
            Script {
                lookups: vec![Ok(vec![ReviewRequestHead {
                    title: raw.clone(),
                    ..head("#4", ReviewRequestState::Open)
                }])],
                ..Script::default()
            },
            &Calls::default(),
        ))
        .await;

        // Act
        api_status(&fixture, &api).await;

        // Assert
        let title = latest(&fixture, &api).await.title.expect("a title");
        let expected =
            clean_forge_title(&raw).unwrap_or_else(|| NodePullRequestText::host_title(&api));
        assert_eq!(title, expected);
        assert!(!title.is_empty() && !title.contains("@someone"), "{title}");
    }
}

#[tokio::test]
async fn a_run_stopped_between_push_and_create_opens_the_draft_without_pushing_again() {
    // Arrange: the first run pushed, and its lookup failed.
    let calls = Calls::default();
    let (fixture, api) = one_worktree(scripted(
        Script {
            lookups: vec![Err(failed("timed out")), Ok(Vec::new())],
            creates: vec![Ok("#1")],
            ..Script::default()
        },
        &calls,
    ))
    .await;
    api_status(&fixture, &api).await;
    let pushed = latest(&fixture, &api).await;
    git_in(
        &origin(&fixture),
        &["update-ref", "-d", &format!("refs/heads/{}", api.branch())],
    );

    // Act
    let found = api_status(&fixture, &api).await;

    // Assert
    let record = latest(&fixture, &api).await;
    assert_eq!(pushed.state, NodePullRequestState::Pushed);
    assert_eq!(found, ready_at(&fixture, &api).await);
    assert_eq!(
        (record.state, record.display_id.as_deref(), record.problem),
        (NodePullRequestState::Open, Some("#1"), None)
    );
    assert_eq!(
        remote_head(&fixture, &api),
        None,
        "a recorded push is not pushed again"
    );
}

#[tokio::test]
async fn a_new_head_of_an_open_draft_is_pushed_to_it_in_place() {
    // Arrange
    let calls = Calls::default();
    let (fixture, api) = one_worktree(scripted(
        Script {
            lookups: vec![Ok(Vec::new())],
            creates: vec![Ok("#1")],
            reads: vec![Ok(head("#1", ReviewRequestState::Open))],
        },
        &calls,
    ))
    .await;
    api_status(&fixture, &api).await;
    commit(&fixture, &api, "Extend the api");
    let next = git_in(&fixture.folder(&api), &["rev-parse", "HEAD"]);

    // Act
    let found = api_status(&fixture, &api).await;

    // Assert
    let record = latest(&fixture, &api).await;
    assert_eq!(found, ready_at(&fixture, &api).await);
    assert_eq!(
        (
            record.generation,
            record.state,
            record.pushed_commit.as_deref(),
            record.display_id.as_deref()
        ),
        (
            1,
            NodePullRequestState::Open,
            Some(next.as_str()),
            Some("#1")
        )
    );
    assert_eq!(remote_head(&fixture, &api), Some(next));
    assert_eq!(calls.names(), ["find", "create", "read #1"]);
    assert_eq!(
        fixture.written_notices()[1..],
        [notice("Pushed node \"api\" again to draft #1")]
    );
}

#[tokio::test]
async fn a_draft_merged_or_closed_since_the_last_read_leaves_the_new_head_to_the_next_one() {
    for (state, recorded, said) in [
        (
            ReviewRequestState::Merged,
            NodePullRequestState::Merged,
            "Draft #1 for node \"api\" was merged",
        ),
        (
            ReviewRequestState::Closed,
            NodePullRequestState::Closed,
            "Draft #1 for node \"api\" was closed and will not be reopened",
        ),
    ] {
        // Arrange
        let calls = Calls::default();
        let (fixture, api) = one_worktree(scripted(
            Script {
                lookups: vec![Ok(Vec::new()), Ok(Vec::new())],
                creates: vec![Ok("#1"), Ok("#2")],
                reads: vec![Ok(head("#1", state))],
            },
            &calls,
        ))
        .await;
        api_status(&fixture, &api).await;
        commit(&fixture, &api, "Go on with the api");

        // Act
        let found = api_status(&fixture, &api).await;

        // Assert
        let first = fixture
            .services
            .db()
            .node_pull_requests()
            .load_node_pull_request_generation(&api, 1)
            .await
            .expect("read")
            .expect("generation 1");
        let record = latest(&fixture, &api).await;
        assert_eq!(found, ready_at(&fixture, &api).await);
        assert_eq!(first.state, recorded);
        assert_eq!(
            (
                record.generation,
                record.state,
                record.display_id.as_deref()
            ),
            (2, NodePullRequestState::Open, Some("#2"))
        );
        assert_eq!(
            fixture.written_notices()[1..],
            [
                notice(said),
                notice(&format!(
                    "Opened draft #2 for node \"api\" into main: {REPOSITORY}/pull/2"
                )),
            ]
        );
    }
}

#[tokio::test]
async fn a_failed_read_of_an_open_draft_stores_its_problem_and_pushes_nothing() {
    // Arrange
    let calls = Calls::default();
    let (fixture, api) = one_worktree(scripted(
        Script {
            lookups: vec![Ok(Vec::new())],
            creates: vec![Ok("#1")],
            reads: vec![Err(failed("HTTP 500"))],
        },
        &calls,
    ))
    .await;
    api_status(&fixture, &api).await;
    let first = git_in(&fixture.folder(&api), &["rev-parse", "HEAD"]);
    commit(&fixture, &api, "Extend the api");

    // Act
    let found = api_status(&fixture, &api).await;

    // Assert
    let record = latest(&fixture, &api).await;
    assert_eq!(
        found,
        NodePublishStatus::Problem(NodePublishProblem::ForgeCallFailed)
    );
    assert_eq!(
        (record.state, record.pushed_commit.as_deref()),
        (NodePullRequestState::Open, Some(first.as_str()))
    );
    assert_eq!(remote_head(&fixture, &api), Some(first));
}

#[tokio::test]
async fn a_draft_the_forge_answers_with_another_forges_identity_is_not_recorded() {
    // Arrange
    let calls = Calls::default();
    let (fixture, api) = one_worktree(scripted(
        Script {
            lookups: vec![Ok(Vec::new()), Ok(Vec::new())],
            creates: vec![Ok("!3")],
            ..Script::default()
        },
        &calls,
    ))
    .await;

    // Act
    let found = api_status(&fixture, &api).await;

    // Assert
    assert_eq!(
        found,
        NodePublishStatus::Problem(NodePublishProblem::ForgeCallFailed)
    );
    assert_eq!(
        latest(&fixture, &api).await.state,
        NodePullRequestState::Pushed
    );
}

#[tokio::test]
async fn a_record_another_run_moved_on_or_a_worktree_going_away_is_never_created_for() {
    for (change, expected) in [
        (
            "UPDATE node_pull_request SET state = 'publishing'",
            NodePublishStatus::Problem(NodePublishProblem::LostStoreRace),
        ),
        (
            "UPDATE node_pull_request SET pushed_commit = NULL",
            NodePublishStatus::Problem(NodePublishProblem::LostStoreRace),
        ),
        (
            "UPDATE task_worktree SET state = 'removing'",
            NodePublishStatus::Wait(NodePublishWait::WorktreeNotReady),
        ),
    ] {
        // Arrange: the change lands while the lookup runs.
        let mut fixture = publishing(Some(true)).await;
        let pool = fixture.pool.clone();
        let mut forge = github_forge();
        forge
            .expect_find_all_by_source_branch()
            .returning(move |_, _| {
                let pool = pool.clone();

                Box::pin(async move {
                    sqlx::query(change).execute(&pool).await.expect("change");

                    Ok(Vec::new())
                })
            });
        forge.expect_create_review_request().never();
        fixture.services.set_review_request_client(Arc::new(forge));
        let api = settled(&mut fixture).await;

        // Act
        let found = api_status(&fixture, &api).await;

        // Assert
        assert_eq!(found, expected, "{change}");
    }
}

#[tokio::test]
async fn a_record_another_write_moved_while_the_forge_answered_is_not_recorded_over() {
    for race in [Race::Lookup, Race::Create, Race::Read] {
        // Arrange: another write moves the record while the call runs.
        let mut fixture = publishing(Some(true)).await;
        let forge = racing_forge(race, &fixture.pool);
        fixture.services.set_review_request_client(Arc::new(forge));
        let api = settled(&mut fixture).await;
        if race == Race::Read {
            api_status(&fixture, &api).await;
            commit(&fixture, &api, "Extend the api");
            fixture.written_notices();
        }

        // Act
        let found = api_status(&fixture, &api).await;

        // Assert
        assert_eq!(
            found,
            NodePublishStatus::Problem(NodePublishProblem::LostStoreRace),
            "{race:?}"
        );
        assert_eq!(fixture.written_notices(), Vec::<String>::new(), "{race:?}");
    }
}

#[tokio::test]
async fn a_gitlab_merge_request_is_opened_with_its_own_identity_and_address() {
    // Arrange
    let calls = Calls::default();
    let (mut fixture, api) = pushed_worktree().await;
    let record = latest(&fixture, &api).await;
    set_forge(
        &mut fixture,
        scripted(
            Script {
                lookups: vec![Ok(Vec::new())],
                creates: vec![Ok("!3")],
                ..Script::default()
            },
            &calls,
        ),
    );

    // Act
    let opened = open_on_gitlab(&fixture, &api, &record).await;

    // Assert
    let url = format!("{GITLAB}/-/merge_requests/3");
    let record = latest(&fixture, &api).await;
    assert!(opened);
    assert_eq!(
        (
            record.display_id.as_deref(),
            record.forge_kind,
            record.web_url.as_deref()
        ),
        (Some("!3"), Some(ForgeKind::GitLab), Some(url.as_str()))
    );
    assert_eq!(
        fixture.written_notices().last(),
        Some(&notice(&format!(
            "Opened draft !3 for node \"api\" into main: {url}"
        )))
    );
}

#[tokio::test]
async fn a_gitlab_merge_request_found_for_the_branch_is_adopted() {
    // Arrange
    let calls = Calls::default();
    let (mut fixture, api) = pushed_worktree().await;
    let record = latest(&fixture, &api).await;
    set_forge(
        &mut fixture,
        scripted(
            Script {
                lookups: vec![Ok(vec![ReviewRequestHead {
                    web_url: format!("{GITLAB}/-/merge_requests/8"),
                    ..head("!8", ReviewRequestState::Open)
                }])],
                ..Script::default()
            },
            &calls,
        ),
    );

    // Act
    let opened = open_on_gitlab(&fixture, &api, &record).await;

    // Assert
    let record = latest(&fixture, &api).await;
    assert!(opened);
    assert_eq!(
        (record.display_id.as_deref(), record.forge_kind),
        (Some("!8"), Some(ForgeKind::GitLab))
    );
    assert_eq!(
        fixture.written_notices().last(),
        Some(&notice(&format!(
            "Found merge request !8 for node \"api\": {GITLAB}/-/merge_requests/8"
        )))
    );
}

/// One call the forge answered.
#[derive(Clone, Debug, Eq, PartialEq)]
enum Call {
    Create(CreateReviewRequestInput),
    Find,
    Read(String),
}

/// The forge call during which another write moves the record.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Race {
    Create,
    Lookup,
    Read,
}

/// The calls the forge answered, in order.
#[derive(Clone, Default)]
struct Calls(Arc<Mutex<Vec<Call>>>);

impl Calls {
    fn push(&self, call: Call) {
        self.0.lock().expect("calls").push(call);
    }

    fn taken(&self) -> Vec<Call> {
        self.0.lock().expect("calls").clone()
    }

    fn names(&self) -> Vec<String> {
        self.taken()
            .into_iter()
            .map(|call| match call {
                Call::Create(_) => "create".to_string(),
                Call::Find => "find".to_string(),
                Call::Read(display_id) => format!("read {display_id}"),
            })
            .collect()
    }
}

/// What the forge answers, each list in order; a call past its list fails
/// the test.
#[derive(Default)]
struct Script {
    creates: Vec<Result<&'static str, ReviewRequestError>>,
    lookups: Vec<Result<Vec<ReviewRequestHead>, ReviewRequestError>>,
    reads: Vec<Result<ReviewRequestHead, ReviewRequestError>>,
}

/// A GitHub forge that answers by `script` and records each call in
/// `calls`.
fn scripted(script: Script, calls: &Calls) -> MockReviewRequestClient {
    let mut forge = github_forge();
    let lookups = Arc::new(Mutex::new(VecDeque::from(script.lookups)));
    let found = calls.clone();
    forge
        .expect_find_all_by_source_branch()
        .returning(move |_, _| {
            found.push(Call::Find);
            let answer = lookups
                .lock()
                .expect("lookups")
                .pop_front()
                .expect("a scripted lookup");

            Box::pin(async move { answer })
        });
    let creates = Arc::new(Mutex::new(VecDeque::from(script.creates)));
    let made = calls.clone();
    forge
        .expect_create_review_request()
        .returning(move |_, input| {
            made.push(Call::Create(input.clone()));
            let answer = creates
                .lock()
                .expect("creates")
                .pop_front()
                .expect("a scripted create")
                .map(|display_id| created(display_id, &input));

            Box::pin(async move { answer })
        });
    let reads = Arc::new(Mutex::new(VecDeque::from(script.reads)));
    let read = calls.clone();
    forge
        .expect_review_request_head()
        .returning(move |_, display_id| {
            read.push(Call::Read(display_id));
            let answer = reads
                .lock()
                .expect("reads")
                .pop_front()
                .expect("a scripted read");

            Box::pin(async move { answer })
        });

    forge
}

/// A GitHub forge that finds no pull request and opens `#1`, except that
/// during the call `race` names another write moves the record first: the
/// lookup then finds `#4` open, and the read finds the draft merged.
fn racing_forge(race: Race, pool: &sqlx::SqlitePool) -> MockReviewRequestClient {
    let mut forge = github_forge();
    let found_pool = pool.clone();
    forge
        .expect_find_all_by_source_branch()
        .returning(move |_, _| {
            let pool = found_pool.clone();

            Box::pin(async move {
                if race != Race::Lookup {
                    return Ok(Vec::new());
                }
                change(&pool, "UPDATE node_pull_request SET state = 'publishing'").await;

                Ok(vec![head("#4", ReviewRequestState::Open)])
            })
        });
    let created_pool = pool.clone();
    forge
        .expect_create_review_request()
        .returning(move |_, input| {
            let pool = created_pool.clone();
            let summary = created("#1", &input);

            Box::pin(async move {
                if race == Race::Create {
                    change(&pool, "UPDATE node_pull_request SET state = 'publishing'").await;
                }

                Ok(summary)
            })
        });
    let read_pool = pool.clone();
    forge
        .expect_review_request_head()
        .returning(move |_, display_id| {
            let pool = read_pool.clone();

            Box::pin(async move {
                change(&pool, "UPDATE node_pull_request SET state = 'closed'").await;

                Ok(head(&display_id, ReviewRequestState::Merged))
            })
        });

    forge
}

/// Runs `sql`, another write the run does not know of.
async fn change(pool: &sqlx::SqlitePool, sql: &'static str) {
    sqlx::query(sql).execute(pool).await.expect("change");
}

/// A pull request `display_id` of the node branch into `main`.
fn head(display_id: &str, state: ReviewRequestState) -> ReviewRequestHead {
    ReviewRequestHead {
        display_id: display_id.into(),
        head_commit: "a".repeat(40),
        is_draft: true,
        state,
        target_branch: "main".into(),
        title: "Add api".into(),
        web_url: format!("{REPOSITORY}/pull/{}", &display_id[1..]),
    }
}

/// A forge command that failed, saying `message`.
fn failed(message: &str) -> ReviewRequestError {
    ReviewRequestError::OperationFailed {
        forge_kind: ForgeKind::GitHub,
        message: message.into(),
    }
}

/// A `[Pull Request]` notice saying `detail`.
fn notice(detail: &str) -> String {
    TranscriptNotice::PullRequest.format(detail)
}

/// A session allowed to publish, on `forge`, whose settled node `api` has a
/// committed worktree on `main`.
async fn one_worktree(forge: MockReviewRequestClient) -> (Fixture, TaskWorktreeId) {
    let mut fixture = publishing(Some(true)).await;
    fixture.services.set_review_request_client(Arc::new(forge));
    let api = settled(&mut fixture).await;

    (fixture, api)
}

/// Settles node `api` with a committed worktree on `main`.
async fn settled(fixture: &mut Fixture) -> TaskWorktreeId {
    use_graph(
        fixture,
        &graph_of(vec![standalone("api", &[])]),
        GraphNodeStatus::Succeeded,
    );

    committed_worktree(fixture, "api", "main").await
}

/// [`one_worktree`] after a run pushed `api` and its lookup failed.
async fn pushed_worktree() -> (Fixture, TaskWorktreeId) {
    let (fixture, api) = one_worktree(scripted(
        Script {
            lookups: vec![Err(failed("unavailable"))],
            ..Script::default()
        },
        &Calls::default(),
    ))
    .await;
    api_status(&fixture, &api).await;
    fixture.written_notices();

    (fixture, api)
}

/// Has the services reach the forge through `forge`.
fn set_forge(fixture: &mut Fixture, forge: MockReviewRequestClient) {
    fixture.services.set_review_request_client(Arc::new(forge));
}

/// Opens or adopts the pull request of `record` as though `origin` named
/// the GitLab project, and returns whether that ended with it recorded.
async fn open_on_gitlab(fixture: &Fixture, api: &TaskWorktreeId, record: &NodePullRequest) -> bool {
    let row = fixture.row(api).await;
    let owner = row.owner.clone().expect("an owner");
    let base_commit = row.base_commit.clone().expect("a base commit");
    let folder = fixture.folder(api);
    let ready = ReadyWorktree {
        base: TaskWorktreeBase::BaseBranch,
        base_commit: &base_commit,
        forge: ag_forge::detect_remote(&format!("{GITLAB}.git")).expect("a GitLab remote"),
        head: git_in(&folder, &["rev-parse", "HEAD"]),
        folder,
        owner: &owner,
        row: &row,
        url: origin(fixture).display().to_string(),
        common_dir: PathBuf::new(),
        identity: None,
        stacked_on: None,
    };

    SessionManager::open_node_pull_request(&fixture.services, &ready, record)
        .await
        .is_ok()
}

/// What a first run finds for `api`.
async fn api_status(fixture: &Fixture, api: &TaskWorktreeId) -> NodePublishStatus {
    match find(fixture).await {
        SessionNodePublishStatus::Worktrees(mut statuses) => {
            statuses.remove(api).expect("a status of api")
        }
        SessionNodePublishStatus::Session(status) => status,
    }
}

/// The latest record of `id`.
async fn latest(fixture: &Fixture, id: &TaskWorktreeId) -> NodePullRequest {
    fixture
        .services
        .db()
        .node_pull_requests()
        .load_node_pull_request(id)
        .await
        .expect("record read")
        .expect("a record")
}

/// A record's state, display id, address, title, and draft flag.
fn found_of(
    record: &NodePullRequest,
) -> (
    NodePullRequestState,
    Option<&str>,
    Option<&str>,
    Option<&str>,
    bool,
) {
    (
        record.state,
        record.display_id.as_deref(),
        record.web_url.as_deref(),
        record.title.as_deref(),
        record.is_draft,
    )
}

/// The bare repository `origin` names.
fn origin(fixture: &Fixture) -> PathBuf {
    fixture.base.with_file_name("origin.git")
}

/// What the branch of `id` holds on `origin`, if it exists.
fn remote_head(fixture: &Fixture, id: &TaskWorktreeId) -> Option<String> {
    let listed = git_in(
        &origin(fixture),
        &[
            "for-each-ref",
            "--format=%(objectname)",
            &format!("refs/heads/{}", id.branch()),
        ],
    );

    (!listed.is_empty()).then_some(listed)
}
