//! Checking whether a session's node worktrees may be published, against
//! real throwaway Git repositories: what each stage reads, where it stops,
//! and that a failed read is a wait that says so.

use std::num::NonZeroU64;
use std::sync::Arc;

use ag_git::{GitClient, RealGitClient};
use ag_protocol::ProtocolRequestProfile;
use ag_session::{
    EnvId, ExecutionGraph, ExecutionGraphProgress, ExecutionGraphStatus, GraphCompletionGate,
    GraphContext, GraphDependency, GraphNode, GraphNodeProgress, GraphNodeStatus,
    GraphPostProcessing, GraphWorkspaceAccess, NodePublishProblem, NodePublishWait,
    NodePublishWorktree, NodePullRequestState, SessionNodePublish, TaskWorktreeId,
};
use ag_store::{NodePublishIntent, NodePullRequestFound};

use super::super::task_worktree::tests::{Fixture, SESSION, git_in, worktree};
use crate::app::SessionManager;
use crate::app::node_pull_request::{NodePublishStatus, SessionNodePublishStatus};

/// The repository the user allowed publishing to.
pub(in crate::app::session::workflow) const REPOSITORY: &str = "https://github.com/owner/repo";

/// Moves the publishing decisions aside, so reading one fails.
pub(in crate::app::session::workflow) const MOVE_DECISIONS: &str =
    "ALTER TABLE session_node_publish RENAME TO decisions_moved";

/// Moves the task worktree records aside, so listing them fails.
pub(in crate::app::session::workflow) const MOVE_WORKTREES: &str =
    "ALTER TABLE task_worktree RENAME TO worktrees_moved";

/// Moves the node pull request records aside, so reading one fails.
pub(in crate::app::session::workflow) const MOVE_RECORDS: &str =
    "ALTER TABLE node_pull_request RENAME TO records_moved";

/// The trailer Agentty ends a node commit with.
const TRAILER: &str = "Co-Authored-By: [Agentty](https://github.com/agentty-xyz/agentty)";

#[tokio::test]
async fn a_remote_agentty_cannot_publish_to_is_read_and_nothing_else_is() {
    for repo_url in [
        "https://git.example.com/owner/repo.git",
        "https://bitbucket.org/owner/repo.git",
    ] {
        // Arrange: no store table the run could read is left.
        let mut fixture = publishing(None).await;
        record_remote_at(&fixture, repo_url).await;
        fixture.services.set_git_client(Arc::new(refused_as(None)));
        move_tables(&fixture, &[MOVE_DECISIONS, MOVE_WORKTREES]).await;

        // Act
        let found = find(&fixture).await;

        // Assert
        assert_eq!(
            found,
            held(waits(NodePublishWait::ForgeNotSupported)),
            "{repo_url}"
        );
    }
}

#[tokio::test]
async fn without_a_decision_the_remote_and_the_decision_are_all_that_is_read() {
    // Arrange: the decision is the only store table left.
    let mut fixture = publishing(None).await;
    fixture.services.set_git_client(Arc::new(refused_as(None)));
    move_tables(&fixture, &[MOVE_WORKTREES]).await;

    // Act
    let found = find(&fixture).await;

    // Assert
    assert_eq!(found, held(waits(NodePublishWait::AwaitingConsent)));
}

#[tokio::test]
async fn a_declined_decision_a_repointed_remote_or_an_allowed_one_is_found() {
    // Arrange
    let mut declined = publishing(Some(false)).await;
    declined.services.set_git_client(Arc::new(refused_as(None)));
    let mut repointed = publishing(Some(true)).await;
    record_remote_at(&repointed, "https://github.com/other/repo.git").await;
    repointed
        .services
        .set_git_client(Arc::new(refused_as(None)));
    let allowed = publishing(Some(true)).await;

    // Act
    let found = [
        find(&declined).await,
        find(&repointed).await,
        find(&allowed).await,
    ];

    // Assert
    assert_eq!(
        found,
        [
            held(waits(NodePublishWait::Declined)),
            held(waits(NodePublishWait::NotConsented)),
            SessionNodePublishStatus::default(),
        ]
    );
}

#[tokio::test]
async fn a_gitlab_remote_is_published_to_once_its_repository_is_allowed() {
    // Arrange: the decision names the GitHub repository the fixture
    // started with, then the GitLab one the remote now points at.
    let gitlab = "https://gitlab.com/group/project";
    let mut undecided = publishing(Some(true)).await;
    record_remote_at(&undecided, &format!("{gitlab}.git")).await;
    undecided
        .services
        .set_git_client(Arc::new(refused_as(None)));
    let allowed = publishing(None).await;
    record_remote_at(&allowed, &format!("{gitlab}.git")).await;
    allowed
        .services
        .db()
        .node_pull_requests()
        .record_session_node_publish(&SessionNodePublish {
            session_id: SESSION.into(),
            remote_name: "origin".into(),
            repository_url: gitlab.into(),
            is_enabled: true,
            identity: Some(allowed_identity()),
            decided_at: 1,
        })
        .await
        .expect("decision");

    // Act
    let found = [find(&undecided).await, find(&allowed).await];

    // Assert
    assert_eq!(
        found,
        [
            held(waits(NodePublishWait::NotConsented)),
            SessionNodePublishStatus::default(),
        ]
    );
}

#[tokio::test]
async fn a_remote_git_refuses_to_push_to_is_the_problem_before_any_decision_is_read() {
    let cases = [
        (
            ag_git::RemoteRefusal::NotConfigured,
            NodePublishProblem::RemoteNotConfigured,
        ),
        (
            ag_git::RemoteRefusal::PushUrlDiffers,
            NodePublishProblem::PushUrlDiffers,
        ),
        (
            ag_git::RemoteRefusal::SeveralUrls,
            NodePublishProblem::SeveralUrls,
        ),
        (ag_git::RemoteRefusal::Mirror, NodePublishProblem::Mirror),
        (
            ag_git::RemoteRefusal::RemoteHelper,
            NodePublishProblem::RemoteHelper,
        ),
    ];
    for (refusal, problem) in cases {
        // Arrange: no decision could be read.
        let mut fixture = publishing(None).await;
        let mut git_client = ag_git::MockGitClient::new();
        git_client
            .expect_remote_refusal()
            .returning(move |_, _| Box::pin(async move { Ok(Some(refusal)) }));
        fixture.services.set_git_client(Arc::new(git_client));
        move_tables(&fixture, &[MOVE_DECISIONS]).await;

        // Act
        let found = find(&fixture).await;

        // Assert
        assert_eq!(
            found,
            held(NodePublishStatus::Problem(problem)),
            "{refusal:?}"
        );
    }
}

#[tokio::test]
async fn a_recorded_remote_that_pushes_elsewhere_than_it_fetches_from_is_the_problem() {
    for (push_urls, problem) in [
        (
            "https://github.com/owner/fork.git",
            NodePublishProblem::PushUrlDiffers,
        ),
        (
            "https://github.com/owner/repo.git\nhttps://github.com/owner/fork.git",
            NodePublishProblem::SeveralUrls,
        ),
    ] {
        // Arrange: the folder's own configuration is not refused.
        let mut fixture = publishing(Some(true)).await;
        record_remote_at(&fixture, "https://github.com/owner/repo.git").await;
        sqlx::query("UPDATE session SET remote_push_urls = ? WHERE id = ?")
            .bind(push_urls)
            .bind(SESSION)
            .execute(&fixture.pool)
            .await
            .expect("push addresses recorded");
        fixture.services.set_git_client(Arc::new(refused_as(None)));

        // Act
        let found = find(&fixture).await;

        // Assert
        assert_eq!(found, held(NodePublishStatus::Problem(problem)));
    }
}

#[tokio::test]
async fn a_remote_the_user_has_not_confirmed_is_the_problem_before_any_decision_is_read() {
    // Arrange: the host recorded the address, and the user never confirmed it.
    let mut fixture = publishing(None).await;
    sqlx::query("UPDATE session SET remote_confirmed_at = NULL WHERE id = ?")
        .bind(SESSION)
        .execute(&fixture.pool)
        .await
        .expect("remote unconfirmed");
    fixture.services.set_git_client(Arc::new(refused_as(None)));
    move_tables(&fixture, &[MOVE_DECISIONS]).await;

    // Act
    let found = find(&fixture).await;

    // Assert
    assert_eq!(
        found,
        held(NodePublishStatus::Problem(
            NodePublishProblem::RemoteNotConfirmed
        ))
    );
}

#[tokio::test]
async fn a_repository_without_origin_says_so() {
    // Arrange
    let fixture = publishing(Some(true)).await;
    fixture.git(&["remote", "remove", "origin"]);

    // Act
    let found = find(&fixture).await;

    // Assert
    assert_eq!(
        found,
        held(NodePublishStatus::Problem(
            NodePublishProblem::RemoteNotConfigured
        ))
    );
}

#[tokio::test]
async fn a_read_the_session_needs_that_fails_is_a_wait_that_says_so() {
    // Arrange: the refusal check, the address, and the decision each fail
    // once.
    let mut no_refusal_check = publishing(Some(true)).await;
    let mut git_client = ag_git::MockGitClient::new();
    git_client
        .expect_remote_refusal()
        .returning(|_, _| Box::pin(async { Err(git_error()) }));
    no_refusal_check
        .services
        .set_git_client(Arc::new(git_client));
    let mut no_address = publishing(Some(true)).await;
    no_address
        .services
        .set_git_client(Arc::new(refused_as(None)));
    move_tables(
        &no_address,
        &["ALTER TABLE session RENAME COLUMN remote_fetch_url TO fetch_url_moved"],
    )
    .await;
    let no_decision = publishing(None).await;
    move_tables(&no_decision, &[MOVE_DECISIONS]).await;

    for (case, fixture) in [
        ("refusal", &no_refusal_check),
        ("address", &no_address),
        ("decision", &no_decision),
    ] {
        // Act
        let found = find(fixture).await;

        // Assert
        assert_eq!(found, held(waits(NodePublishWait::ReadFailed)), "{case}");
    }
}

/// A fixture whose `origin`, a bare repository holding `main`, reads as
/// on GitHub, and whose user allowed publishing or not, or did not decide.
pub(in crate::app::session::workflow) async fn publishing(is_enabled: Option<bool>) -> Fixture {
    let mut fixture = Fixture::new(None).await;
    let origin = fixture.base.with_file_name("origin.git");
    let origin = origin.to_str().expect("UTF-8 origin");
    fixture.git(&["clone", "--quiet", "--bare", ".", origin]);
    fixture.git(&["remote", "add", "origin", origin]);
    // As the host does when it makes the session's worktree.
    crate::app::node_pull_request::record_session_remote(
        fixture.services.db(),
        &RealGitClient,
        SESSION,
        (fixture.repository.clone(), &fixture.base),
    )
    .await
    .expect("remote record");
    // As the user did when the host asked about the address.
    sqlx::query("UPDATE session SET remote_confirmed_at = 1700000000 WHERE id = ?")
        .bind(SESSION)
        .execute(&fixture.pool)
        .await
        .expect("remote confirmed");
    fixture
        .services
        .set_review_request_client(Arc::new(drafting_forge(Vec::new())));
    if let Some(is_enabled) = is_enabled {
        fixture
            .services
            .db()
            .node_pull_requests()
            .record_session_node_publish(&SessionNodePublish {
                session_id: SESSION.into(),
                remote_name: "origin".into(),
                repository_url: REPOSITORY.into(),
                is_enabled,
                identity: Some(allowed_identity()),
                decided_at: 1,
            })
            .await
            .expect("decision");
    }

    fixture
}

/// A forge on which the bare `origin` on disk stands for the GitHub
/// repository, and which answers nothing else unless a test adds it.
pub(in crate::app::session::workflow) fn github_forge() -> ag_forge::MockReviewRequestClient {
    let mut forge = ag_forge::MockReviewRequestClient::new();
    forge.expect_detect_remote().returning(|repo_url| {
        let repo_url = if repo_url.starts_with("https://") {
            repo_url
        } else {
            format!("{REPOSITORY}.git")
        };

        ag_forge::detect_remote(&repo_url)
    });

    forge
}

/// [`github_forge`] where no branch has a pull request until a draft is
/// opened, each draft numbered from 1, and every pull request reads as
/// open with no conflict; a lookup of one of `unreachable` branches fails.
pub(in crate::app::session::workflow) fn drafting_forge(
    unreachable: Vec<String>,
) -> ag_forge::MockReviewRequestClient {
    drafting_forge_with_checks(unreachable, || {
        Ok(ag_forge::ReviewRequestAttention::default())
    })
}

/// [`drafting_forge`] whose checks of an open pull request answer
/// `checks`.
pub(in crate::app::session::workflow) fn drafting_forge_with_checks(
    unreachable: Vec<String>,
    checks: impl Fn() -> Result<ag_forge::ReviewRequestAttention, ag_forge::ReviewRequestError>
    + Send
    + 'static,
) -> ag_forge::MockReviewRequestClient {
    drafting_forge_with_heads(
        unreachable,
        checks,
        || Ok((ag_forge::ReviewRequestState::Open, "main".into())),
        Arc::default(),
    )
}

/// The stack links a forge was asked for, in order.
pub(in crate::app::session::workflow) type Links =
    Arc<std::sync::Mutex<Vec<ag_forge::LinkStackInput>>>;

/// What a read of one pull request's head answers: its state and the branch
/// it targets.
pub(in crate::app::session::workflow) type HeadAnswer =
    Result<(ag_forge::ReviewRequestState, String), ag_forge::ReviewRequestError>;

/// [`drafting_forge_with_checks`] whose reads of a pull request's head
/// answer `heads`, and which keeps the stack links it is asked for in
/// `links`.
pub(in crate::app::session::workflow) fn drafting_forge_with_heads(
    unreachable: Vec<String>,
    checks: impl Fn() -> Result<ag_forge::ReviewRequestAttention, ag_forge::ReviewRequestError>
    + Send
    + 'static,
    heads: impl Fn() -> HeadAnswer + Send + 'static,
    links: Links,
) -> ag_forge::MockReviewRequestClient {
    let mut forge = github_forge();
    forge
        .expect_fetch_review_request_checks()
        .returning(move |_, _| {
            let answer = checks();

            Box::pin(async move { answer })
        });
    forge
        .expect_find_all_by_source_branch()
        .returning(move |_, branch| {
            let found = if unreachable.contains(&branch) {
                Err(ag_forge::ReviewRequestError::OperationFailed {
                    forge_kind: ag_session::ForgeKind::GitHub,
                    message: "unavailable".into(),
                })
            } else {
                Ok(Vec::new())
            };

            Box::pin(async move { found })
        });
    let opened = Arc::new(std::sync::atomic::AtomicU64::new(0));
    forge
        .expect_create_review_request()
        .returning(move |_, input| {
            let number = opened.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;

            Box::pin(async move { Ok(created(&format!("#{number}"), &input)) })
        });
    forge
        .expect_review_request_head()
        .returning(move |remote, display_id| {
            let head = heads().map(|(state, target_branch)| ag_forge::ReviewRequestHead {
                head_commit: "a".repeat(40),
                is_draft: true,
                state,
                target_branch,
                title: "Add the api".into(),
                web_url: remote.review_request_url(&display_id).expect("an identity"),
                display_id,
            });

            Box::pin(async move { head })
        });
    forge.expect_link_stack().returning(move |_, input| {
        links
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(input);

        Box::pin(async {
            Ok(ag_forge::StackLinkOutcome::Linked {
                stack_number: Some(1),
            })
        })
    });

    forge
}

/// What a forge answers for a draft it opened as `display_id` from `input`.
pub(in crate::app::session::workflow) fn created(
    display_id: &str,
    input: &ag_forge::CreateReviewRequestInput,
) -> ag_forge::ReviewRequestSummary {
    ag_forge::ReviewRequestSummary {
        display_id: display_id.into(),
        forge_kind: ag_session::ForgeKind::GitHub,
        source_branch: input.source_branch.clone(),
        state: ag_forge::ReviewRequestState::Open,
        status_summary: None,
        target_branch: input.target_branch.clone(),
        title: input.title.clone(),
        web_url: "https://forge.invalid/answered-by-the-forge".into(),
    }
}

/// Git whose `origin` is refused as `refusal`, read once, and nothing else
/// unless a test adds it.
pub(in crate::app::session::workflow) fn refused_as(
    refusal: Option<ag_git::RemoteRefusal>,
) -> ag_git::MockGitClient {
    let mut git_client = ag_git::MockGitClient::new();
    git_client
        .expect_remote_refusal()
        .times(1)
        .returning(move |_, _| Box::pin(async move { Ok(refusal) }));

    git_client
}

/// Replaces the address the host recorded for the fixture session's
/// `origin` with `url`, for fetches and pushes alike.
pub(in crate::app::session::workflow) async fn record_remote_at(fixture: &Fixture, url: &str) {
    sqlx::query("UPDATE session SET remote_fetch_url = ?, remote_push_urls = ? WHERE id = ?")
        .bind(url)
        .bind(url)
        .bind(SESSION)
        .execute(&fixture.pool)
        .await
        .expect("remote recorded");
}

/// Runs each of the `moves`, which move a table aside.
pub(in crate::app::session::workflow) async fn move_tables(
    fixture: &Fixture,
    moves: &[&'static str],
) {
    for statement in moves {
        sqlx::query(*statement)
            .execute(&fixture.pool)
            .await
            .expect("table moved");
    }
}

/// Checks the fixture's session as a first run does.
pub(in crate::app::session::workflow) async fn find(fixture: &Fixture) -> SessionNodePublishStatus {
    find_after(fixture, &SessionNodePublishStatus::default())
        .await
        .status
}

/// Checks the fixture's session after a run that found `previous`.
pub(in crate::app::session::workflow) async fn find_after(
    fixture: &Fixture,
    previous: &SessionNodePublishStatus,
) -> crate::app::node_pull_request::NodePublishFound {
    SessionManager::find_node_publish_status(&fixture.services, SESSION, previous).await
}

/// Every worktree of the session held back by `status`.
fn held(status: NodePublishStatus) -> SessionNodePublishStatus {
    SessionNodePublishStatus::Session(status)
}

pub(in crate::app::session::workflow) fn waits(wait: NodePublishWait) -> NodePublishStatus {
    NodePublishStatus::Wait(wait)
}

pub(in crate::app::session::workflow) fn git_error() -> ag_git::GitError {
    ag_git::GitError::OutputParse("unreadable".into())
}

#[tokio::test]
async fn a_settled_worktree_with_clean_commits_on_trunk_is_ready_at_its_head() {
    // Arrange: one commit as the host writes it, and an ignored file named
    // like the range read.
    let mut fixture = publishing(Some(true)).await;
    let api = ready_worktree(&fixture, "api", "main").await;
    commit(
        &fixture,
        &api,
        &format!("Add the api\n\nSee # 12\n\n{TRAILER}"),
    );
    let folder = fixture.folder(&api);
    let base = fixture.row(&api).await.base_commit.expect("base commit");
    let head = git_in(&folder, &["rev-parse", "HEAD"]);
    std::fs::write(folder.join(format!("{base}..{head}")), "named").expect("file");
    std::fs::write(fixture.repository.join(".git/info/exclude"), "*..*\n").expect("exclude");
    let graph = graph_of(vec![standalone("api", &[])]);
    use_graph(&mut fixture, &graph, GraphNodeStatus::Succeeded);
    let after_a_held_session = held(waits(NodePublishWait::AwaitingConsent));
    let ready = find_after(&fixture, &after_a_held_session).await.status;
    use_graph(&mut fixture, &graph, GraphNodeStatus::Running);

    // Act
    let running = find(&fixture).await;

    // Assert
    assert_eq!(statuses(ready)[&api], ready_at(&fixture, &api).await);
    assert_eq!(
        statuses(running)[&api],
        waits(NodePublishWait::NodesStillWork)
    );
}

#[tokio::test]
async fn a_worktree_waits_for_its_record_its_changes_its_branch_and_clean_commits() {
    // Arrange
    let mut fixture = publishing(Some(true)).await;
    use_graph(
        &mut fixture,
        &graph_of(vec![standalone("api", &[])]),
        GraphNodeStatus::Succeeded,
    );
    let api = fixture.reserve("api", "main").await;
    let mut found = vec![api_status(&fixture, &api).await];
    fixture.prepare(&api, "api").await.expect("worktree");
    let folder = fixture.folder(&api);
    found.push(api_status(&fixture, &api).await);
    std::fs::write(folder.join("draft.txt"), "draft").expect("untracked file");
    found.push(api_status(&fixture, &api).await);
    std::fs::remove_file(folder.join("draft.txt")).expect("removed file");
    git_in(&folder, &["switch", "--quiet", "-c", "elsewhere"]);
    commit(&fixture, &api, "Work elsewhere");
    found.push(api_status(&fixture, &api).await);
    git_in(&folder, &["switch", "--quiet", &api.branch()]);
    // Stored as UTF-16, the message reads as nothing through `git log`.
    git_in(
        &folder,
        &[
            "-c",
            "i18n.commitEncoding=UTF-16LE",
            "commit",
            "--quiet",
            "--allow-empty",
            "-m",
            "Fix it for @alice, closes #12",
        ],
    );

    // Act
    found.push(api_status(&fixture, &api).await);

    // Assert
    assert_eq!(
        found,
        [
            NodePublishWait::WorktreeNotReady,
            NodePublishWait::NothingToPublish,
            NodePublishWait::Uncommitted,
            NodePublishWait::OtherBranch,
            NodePublishWait::ForeignUncleanCommit,
        ]
        .map(waits)
    );
}

#[tokio::test]
async fn a_shallow_repository_or_a_worktree_pushing_elsewhere_waits() {
    // Arrange: one repository names a shallow commit; in another, the
    // worktree's own configuration points `origin` elsewhere.
    let mut shallow = publishing(Some(true)).await;
    use_graph(
        &mut shallow,
        &graph_of(vec![standalone("api", &[])]),
        GraphNodeStatus::Succeeded,
    );
    let api = committed_worktree(&shallow, "api", "main").await;
    let base = shallow.git(&["rev-parse", "main"]);
    std::fs::write(shallow.repository.join(".git/shallow"), format!("{base}\n")).expect("shallow");
    let mut elsewhere = publishing(Some(true)).await;
    use_graph(
        &mut elsewhere,
        &graph_of(vec![standalone("api", &[])]),
        GraphNodeStatus::Succeeded,
    );
    committed_worktree(&elsewhere, "api", "main").await;
    let folder = elsewhere.folder(&api);
    git_in(&folder, &["config", "extensions.worktreeConfig", "true"]);
    git_in(
        &folder,
        &[
            "config",
            "--worktree",
            "remote.origin.url",
            "https://github.com/other/repo.git",
        ],
    );

    // Act
    let found = [
        api_status(&shallow, &api).await,
        api_status(&elsewhere, &api).await,
    ];

    // Assert
    assert_eq!(
        found,
        [
            waits(NodePublishWait::ShallowHistory),
            waits(NodePublishWait::NotConsented),
        ]
    );
}

#[tokio::test]
async fn a_worktree_on_the_session_branch_needs_its_base_in_what_the_session_pushed() {
    // Arrange
    let mut fixture = publishing(Some(true)).await;
    use_graph(
        &mut fixture,
        &graph_of(vec![
            writer("plan", EnvId::SessionWorktree(SESSION.into())),
            standalone("api", &["plan"]),
        ]),
        GraphNodeStatus::Succeeded,
    );
    let api = ready_worktree(&fixture, "api", &format!("wt/{}", &SESSION[..8])).await;
    let base_commit = fixture.row(&api).await.base_commit.expect("base commit");
    commit(&fixture, &api, "Add the api");
    let unpublished = api_status(&fixture, &api).await;
    let tree = fixture.git(&["hash-object", "-t", "tree", "/dev/null"]);
    let unrelated = fixture.git(&["commit-tree", "-m", "Unrelated", &tree]);
    publish_session(&fixture, &unrelated).await;
    let other_work = api_status(&fixture, &api).await;
    publish_session(&fixture, &base_commit).await;

    // Act
    let published = api_status(&fixture, &api).await;

    // Assert
    assert_eq!(unpublished, waits(NodePublishWait::SessionNotPublished));
    assert_eq!(other_work, waits(NodePublishWait::SessionBaseNotPushed));
    assert_eq!(published, ready_at(&fixture, &api).await);
}

#[tokio::test]
async fn a_session_base_counts_as_pushed_only_through_commits_the_host_hashed() {
    // Arrange: the session pushed `published`, above `trunk`; the worktree
    // starts from `unpublished`, which no pushed commit holds. Then
    // `trunk`'s object file is swapped for one naming `unpublished` as its
    // parent, which Git's own ancestry answer believes.
    let mut fixture = publishing(Some(true)).await;
    use_graph(
        &mut fixture,
        &graph_of(vec![
            writer("plan", EnvId::SessionWorktree(SESSION.into())),
            standalone("api", &["plan"]),
        ]),
        GraphNodeStatus::Succeeded,
    );
    let start = fixture.git(&["rev-parse", "main"]);
    git_in(
        &fixture.session_folder,
        &["commit", "--quiet", "--allow-empty", "-m", "Trunk one"],
    );
    let trunk = git_in(&fixture.session_folder, &["rev-parse", "HEAD"]);
    git_in(
        &fixture.session_folder,
        &["commit", "--quiet", "--allow-empty", "-m", "Session work"],
    );
    let published = git_in(&fixture.session_folder, &["rev-parse", "HEAD"]);
    publish_session(&fixture, &published).await;
    fixture.git(&["branch", "--quiet", "unpublished", &start]);
    let api = fixture.reserve("api", "unpublished").await;
    fixture.prepare(&api, "api").await.expect("worktree");
    commit(&fixture, &api, "Thanks @alice, closes #12");
    let unpublished = git_in(&fixture.folder(&api), &["rev-parse", "HEAD"]);
    commit(&fixture, &api, "Add the api");
    // The worktree's base is the unclean commit, below its one clean commit.
    sqlx::query("UPDATE task_worktree SET base_commit = ?")
        .bind(&unpublished)
        .execute(&fixture.pool)
        .await
        .expect("base commit");
    let honest = api_status(&fixture, &api).await;
    let tree = fixture.git(&["rev-parse", &format!("{trunk}^{{tree}}")]);
    let object = format!(
        "tree {tree}\nparent {unpublished}\nauthor A <a@example.com> 1 +0000\ncommitter A \
         <a@example.com> 1 +0000\n\nTrunk one\n"
    );
    let path = fixture.repository.join("swapped-trunk");
    std::fs::write(&path, object).expect("object");
    let swapped = fixture.git(&[
        "hash-object",
        "-t",
        "commit",
        "-w",
        path.to_str().expect("UTF-8"),
    ]);
    let objects = fixture.repository.join(".git/objects");
    let loose = |id: &str| objects.join(&id[..2]).join(&id[2..]);
    std::fs::remove_file(loose(&trunk)).expect("trunk object removed");
    std::fs::copy(loose(&swapped), loose(&trunk)).expect("object swapped");

    // Act
    let after_swap = api_status(&fixture, &api).await;

    // Assert
    assert_eq!(honest, waits(NodePublishWait::SessionBaseNotPushed));
    assert_eq!(after_swap, waits(NodePublishWait::ReadFailed));
}

#[tokio::test]
async fn a_stacked_worktree_needs_the_pull_request_below_open_on_its_base() {
    // Arrange
    let mut fixture = publishing(Some(true)).await;
    use_graph(
        &mut fixture,
        &graph_of(vec![standalone("api", &[]), standalone("ui", &["api"])]),
        GraphNodeStatus::Succeeded,
    );
    let api = committed_worktree(&fixture, "api", "main").await;
    let ui = committed_worktree(&fixture, "ui", &api.branch()).await;
    // Only this test records the pull request of `api`.
    fixture
        .services
        .set_review_request_client(Arc::new(drafting_forge(vec![api.branch()])));
    let api_head = git_in(&fixture.folder(&api), &["rev-parse", "HEAD"]);
    let without_record = api_status(&fixture, &ui).await;
    let records = fixture.services.db().node_pull_requests();
    records
        .begin_node_publish(&intent(&api, &api_head), None)
        .await
        .expect("intent");
    records
        .record_node_pushed(&api, 1, &api_head)
        .await
        .expect("push");
    records
        .record_node_pull_request_found(&api, 1, &found_pull_request(), NodePullRequestState::Open)
        .await
        .expect("pull request");
    let open = api_status(&fixture, &ui).await;
    records
        .record_node_pull_request_finished(&api, 1, NodePullRequestState::Closed)
        .await
        .expect("closed");

    // Act
    let closed = api_status(&fixture, &ui).await;

    // Assert
    assert_eq!(without_record, waits(NodePublishWait::BaseNotOpen));
    assert_eq!(open, ready_at(&fixture, &ui).await);
    assert_eq!(closed, waits(NodePublishWait::BaseClosed));
}

#[tokio::test]
async fn a_failed_read_of_a_worktree_or_its_base_is_a_wait_that_says_so() {
    // Arrange: each fixture fails one read of the worktree `api`, which a
    // run found ready before.
    let previous = ready_before();
    let mut no_folder = publishing(Some(true)).await;
    use_graph(
        &mut no_folder,
        &graph_of(vec![standalone("api", &[])]),
        GraphNodeStatus::Succeeded,
    );
    let api = ready_worktree(&no_folder, "api", "main").await;
    std::fs::remove_dir_all(no_folder.folder(&api)).expect("removed folder");
    let mut renamed = publishing(Some(true)).await;
    use_graph(
        &mut renamed,
        &graph_of(vec![standalone("api", &[])]),
        GraphNodeStatus::Succeeded,
    );
    committed_worktree(&renamed, "api", "main").await;
    git_in(
        &renamed.folder(&api),
        &["branch", "--quiet", "-m", "renamed"],
    );
    let mut invalid_graph = publishing(Some(true)).await;
    let mut read_only = standalone("api", &[]);
    read_only.execution.post_processing = GraphPostProcessing::None;
    use_graph(
        &mut invalid_graph,
        &graph_of(vec![read_only]),
        GraphNodeStatus::Succeeded,
    );
    committed_worktree(&invalid_graph, "api", "main").await;
    let mut no_session_commit = publishing(Some(true)).await;
    use_graph(
        &mut no_session_commit,
        &graph_of(vec![
            writer("plan", EnvId::SessionWorktree(SESSION.into())),
            standalone("api", &["plan"]),
        ]),
        GraphNodeStatus::Succeeded,
    );
    committed_worktree(&no_session_commit, "api", &format!("wt/{}", &SESSION[..8])).await;
    publish_session(&no_session_commit, &"0".repeat(40)).await;
    let mut no_records = publishing(Some(true)).await;
    use_graph(
        &mut no_records,
        &graph_of(vec![standalone("base", &[]), standalone("api", &["base"])]),
        GraphNodeStatus::Succeeded,
    );
    committed_worktree(&no_records, "api", "main").await;
    move_tables(&no_records, &[MOVE_RECORDS]).await;

    for (case, fixture) in [
        ("folder", &no_folder),
        ("branch", &renamed),
        ("base", &invalid_graph),
        ("session commit", &no_session_commit),
        ("records", &no_records),
    ] {
        // Act
        let found = statuses(find_after(fixture, &previous).await.status);

        // Assert
        assert_eq!(found[&api], waits(NodePublishWait::ReadFailed), "{case}");
    }
}

#[tokio::test]
async fn a_failed_graph_read_is_a_wait_and_a_gone_graph_drops_the_worktree() {
    // Arrange
    let previous = ready_before();
    let api = worktree("api");
    let on_trunk = graph_of(vec![standalone("api", &[])]);
    let mut no_graph = publishing(Some(true)).await;
    ready_worktree(&no_graph, "api", "main").await;
    use_graph_reads(&mut no_graph, None, Err(unreadable_graph()), true);
    let mut no_revision = publishing(Some(true)).await;
    ready_worktree(&no_revision, "api", "main").await;
    use_graph_reads(
        &mut no_revision,
        Some(&on_trunk),
        Err(unreadable_graph()),
        false,
    );
    let mut gone = publishing(Some(true)).await;
    use_graph_reads(&mut gone, None, Ok(None), false);
    ready_worktree(&gone, "api", "main").await;
    let mut revision_gone = publishing(Some(true)).await;
    use_graph_reads(&mut revision_gone, Some(&on_trunk), Ok(None), false);
    ready_worktree(&revision_gone, "api", "main").await;
    let unlisted = publishing(Some(true)).await;
    move_tables(&unlisted, &[MOVE_WORKTREES]).await;

    // Act
    let failed = [&no_graph, &no_revision].map(|fixture| async {
        statuses(find_after(fixture, &previous).await.status)[&api].clone()
    });
    let mut found = Vec::new();
    for failed in failed {
        found.push(failed.await);
    }

    // Assert
    assert_eq!(
        found,
        [
            waits(NodePublishWait::ReadFailed),
            waits(NodePublishWait::ReadFailed)
        ]
    );
    assert!(statuses(find_after(&gone, &previous).await.status).is_empty());
    assert!(statuses(find_after(&revision_gone, &previous).await.status).is_empty());
    assert_eq!(
        find_after(&unlisted, &previous).await.status,
        held(waits(NodePublishWait::ReadFailed))
    );
}

#[tokio::test]
async fn a_head_found_ready_before_is_not_read_again() {
    // Arrange: a run found the head ready; reading its history again would
    // fail.
    let mut fixture = publishing(Some(true)).await;
    use_graph(
        &mut fixture,
        &graph_of(vec![standalone("api", &[])]),
        GraphNodeStatus::Succeeded,
    );
    let api = committed_worktree(&fixture, "api", "main").await;
    let previous = find(&fixture).await;
    fixture
        .services
        .set_git_client(Arc::new(real_git_without_history_reads()));

    // Act
    let again = find_after(&fixture, &previous).await.status;

    // Assert
    assert_eq!(statuses(again)[&api], ready_at(&fixture, &api).await);
}

#[tokio::test]
async fn a_ready_range_is_read_again_once_the_allowed_identity_differs() {
    // Arrange: a run found `api` ready under another identity than the one
    // the decision allows now; reading its history again finds too many
    // commits.
    let mut fixture = publishing(Some(true)).await;
    use_graph(
        &mut fixture,
        &graph_of(vec![standalone("api", &[])]),
        GraphNodeStatus::Succeeded,
    );
    let api = committed_worktree(&fixture, "api", "main").await;
    let NodePublishStatus::Ready { base, head, .. } = ready_at(&fixture, &api).await else {
        return;
    };
    let previous = SessionNodePublishStatus::Worktrees(
        [(
            api.clone(),
            NodePublishStatus::Ready {
                base,
                head,
                identity: Some(ag_session::CommitIdentity {
                    name: "Someone".into(),
                    email: "someone@example.com".into(),
                }),
            },
        )]
        .into(),
    );
    fixture
        .services
        .set_git_client(Arc::new(real_git_with_range(Some(
            ag_git::CommitRange::TooManyCommits,
        ))));

    // Act
    let again = find_after(&fixture, &previous).await.status;

    // Assert
    assert_eq!(
        statuses(again)[&api],
        waits(NodePublishWait::TooManyCommits)
    );
}

#[tokio::test]
async fn a_commit_another_identity_wrote_or_committed_waits_naming_it() {
    // Arrange: one worktree holds a commit someone else wrote, another one
    // the allowed identity wrote and someone else committed.
    let mut fixture = publishing(Some(true)).await;
    use_graph(
        &mut fixture,
        &graph_of(vec![standalone("api", &[]), standalone("ui", &[])]),
        GraphNodeStatus::Succeeded,
    );
    let api = ready_worktree(&fixture, "api", "main").await;
    let ui = ready_worktree(&fixture, "ui", "main").await;
    let someone = [
        "-c",
        "user.name=Someone",
        "-c",
        "user.email=someone@example.com",
    ];
    git_in(
        &fixture.folder(&api),
        &[
            someone.as_slice(),
            &["commit", "--quiet", "--allow-empty", "-m", "Add api"],
        ]
        .concat(),
    );
    git_in(
        &fixture.folder(&ui),
        &[
            someone.as_slice(),
            &[
                "commit",
                "--quiet",
                "--allow-empty",
                "--author",
                "Test <test@test.com>",
                "-m",
                "Add ui",
            ],
        ]
        .concat(),
    );
    let head = |id: &TaskWorktreeId| git_in(&fixture.folder(id), &["rev-parse", "HEAD"]);

    // Act
    let found = statuses(find(&fixture).await);

    // Assert
    assert_eq!(
        found[&api],
        waits(NodePublishWait::OtherIdentity { commit: head(&api) })
    );
    assert_eq!(
        found[&ui],
        waits(NodePublishWait::OtherIdentity { commit: head(&ui) })
    );
}

#[tokio::test]
async fn a_decision_naming_no_identity_allows_nothing() {
    // Arrange
    let fixture = publishing(None).await;
    fixture
        .services
        .db()
        .node_pull_requests()
        .record_session_node_publish(&SessionNodePublish {
            session_id: SESSION.into(),
            remote_name: "origin".into(),
            repository_url: REPOSITORY.into(),
            is_enabled: true,
            identity: None,
            decided_at: 1,
        })
        .await
        .expect("decision");

    // Act
    let found = find(&fixture).await;

    // Assert
    assert_eq!(found, held(waits(NodePublishWait::AwaitingConsent)));
}

#[tokio::test]
async fn a_ready_range_is_read_again_once_its_head_or_its_base_differs() {
    // Arrange: a run found `api` ready; then an unclean commit lands on it.
    // Another worktree holds an unclean commit below a clean head, and an
    // earlier run found the same head ready from another base.
    let mut fixture = publishing(Some(true)).await;
    use_graph(
        &mut fixture,
        &graph_of(vec![standalone("api", &[]), standalone("ui", &[])]),
        GraphNodeStatus::Succeeded,
    );
    let api = committed_worktree(&fixture, "api", "main").await;
    let ui = ready_worktree(&fixture, "ui", "main").await;
    commit(&fixture, &ui, "Thanks @alice, closes #12");
    let unclean = git_in(&fixture.folder(&ui), &["rev-parse", "HEAD"]);
    commit(&fixture, &ui, "Add the ui");
    let previous = find(&fixture).await;
    commit(&fixture, &api, "Fix #12 for @alice");
    let mut earlier = statuses(previous);
    earlier.insert(
        ui.clone(),
        NodePublishStatus::Ready {
            base: unclean,
            head: git_in(&fixture.folder(&ui), &["rev-parse", "HEAD"]),
            identity: Some(allowed_identity()),
        },
    );

    // Act
    let again = statuses(
        find_after(&fixture, &SessionNodePublishStatus::Worktrees(earlier))
            .await
            .status,
    );

    // Assert
    assert_eq!(again[&api], waits(NodePublishWait::ForeignUncleanCommit));
    assert_eq!(again[&ui], waits(NodePublishWait::ForeignUncleanCommit));
}

#[tokio::test]
async fn a_range_too_long_too_large_or_reaching_below_its_base_waits_with_its_wording() {
    let cases = [
        (
            ag_git::CommitRange::TooManyCommits,
            NodePublishWait::TooManyCommits,
        ),
        (
            ag_git::CommitRange::CommitTooLarge,
            NodePublishWait::CommitTooLarge,
        ),
        (
            ag_git::CommitRange::ReachesBelowBase,
            NodePublishWait::ReachesBelowBase,
        ),
    ];
    for (range, wait) in cases {
        // Arrange
        let mut fixture = publishing(Some(true)).await;
        use_graph(
            &mut fixture,
            &graph_of(vec![standalone("api", &[])]),
            GraphNodeStatus::Succeeded,
        );
        let api = committed_worktree(&fixture, "api", "main").await;
        fixture
            .services
            .set_git_client(Arc::new(real_git_with_range(Some(range))));

        // Act
        let found = api_status(&fixture, &api).await;

        // Assert
        assert_eq!(found, waits(wait));
    }
}

#[tokio::test]
async fn a_worktree_whose_own_push_address_differs_waits() {
    // Arrange: only the worktree's configuration pushes elsewhere.
    let mut fixture = publishing(Some(true)).await;
    use_graph(
        &mut fixture,
        &graph_of(vec![standalone("api", &[])]),
        GraphNodeStatus::Succeeded,
    );
    let api = committed_worktree(&fixture, "api", "main").await;
    let folder = fixture.folder(&api);
    git_in(&folder, &["config", "extensions.worktreeConfig", "true"]);
    git_in(
        &folder,
        &[
            "config",
            "--worktree",
            "remote.origin.pushurl",
            "https://github.com/other/repo.git",
        ],
    );

    // Act
    let found = api_status(&fixture, &api).await;

    // Assert
    assert_eq!(found, waits(NodePublishWait::NotConsented));
}

#[tokio::test]
async fn a_worktree_whose_gate_is_taken_waits_and_is_checked_once_it_is_free() {
    // Arrange: a host step holds `api`'s gate.
    let mut fixture = publishing(Some(true)).await;
    use_graph(
        &mut fixture,
        &graph_of(vec![standalone("api", &[])]),
        GraphNodeStatus::Succeeded,
    );
    let api = committed_worktree(&fixture, "api", "main").await;
    let env = EnvId::TaskWorktree(api.clone());
    let gate = fixture
        .services
        .graph_resources
        .environment(&env)
        .write_owned()
        .await;
    let taken = find_after(&fixture, &SessionNodePublishStatus::default()).await;
    fixture.services.check_node_publishing(SESSION);
    fixture.session_updated().await;
    drop(gate);

    // Act
    fixture.services.wait_for_cleanup_tasks(None).await;

    // Assert
    assert_eq!(taken.busy, [env]);
    assert_eq!(
        statuses(taken.status)[&api],
        waits(NodePublishWait::WorktreeBusy)
    );
    assert_eq!(
        fixture
            .services
            .node_publish_statuses
            .found(SESSION)
            .map(statuses)
            .map(|found| found[&api].clone()),
        Some(ready_at(&fixture, &api).await)
    );
}

/// The status of every worktree, from a status that read them; none when
/// the session held them all back.
fn statuses(
    status: SessionNodePublishStatus,
) -> std::collections::HashMap<TaskWorktreeId, NodePublishStatus> {
    match status {
        SessionNodePublishStatus::Worktrees(statuses) => statuses,
        SessionNodePublishStatus::Session(_) => std::collections::HashMap::new(),
    }
}

/// What a run found for `api` alone.
async fn api_status(fixture: &Fixture, id: &TaskWorktreeId) -> NodePublishStatus {
    statuses(find(fixture).await)[id].clone()
}

/// `api` ready at a head no worktree has.
fn ready_before() -> SessionNodePublishStatus {
    SessionNodePublishStatus::Worktrees(
        [(
            worktree("api"),
            NodePublishStatus::Ready {
                base: "e".repeat(40),
                head: "f".repeat(40),
                identity: Some(allowed_identity()),
            },
        )]
        .into(),
    )
}

/// Ready from the base commit to the head of the worktree `id`.
pub(in crate::app::session::workflow) async fn ready_at(
    fixture: &Fixture,
    id: &TaskWorktreeId,
) -> NodePublishStatus {
    NodePublishStatus::Ready {
        base: fixture.row(id).await.base_commit.expect("base commit"),
        head: git_in(&fixture.folder(id), &["rev-parse", "HEAD"]),
        identity: Some(allowed_identity()),
    }
}

/// The identity the fixture's decision allows: the one its repository's
/// configuration commits under.
pub(in crate::app::session::workflow) fn allowed_identity() -> ag_session::CommitIdentity {
    ag_session::CommitIdentity {
        name: "Test".into(),
        email: "test@test.com".into(),
    }
}

/// Creates the worktree of node `node_id` from `base_ref`.
pub(in crate::app::session::workflow) async fn ready_worktree(
    fixture: &Fixture,
    node_id: &str,
    base_ref: &str,
) -> TaskWorktreeId {
    let id = fixture.reserve(node_id, base_ref).await;
    fixture.prepare(&id, node_id).await.expect("worktree");

    id
}

/// Creates the worktree of node `node_id` from `base_ref` with one commit.
pub(in crate::app::session::workflow) async fn committed_worktree(
    fixture: &Fixture,
    node_id: &str,
    base_ref: &str,
) -> TaskWorktreeId {
    let id = ready_worktree(fixture, node_id, base_ref).await;
    commit(fixture, &id, &format!("Add {node_id}"));

    id
}

/// Commits an empty change with `message` in the worktree `id`.
pub(in crate::app::session::workflow) fn commit(
    fixture: &Fixture,
    id: &TaskWorktreeId,
    message: &str,
) {
    git_in(
        &fixture.folder(id),
        &["commit", "--quiet", "--allow-empty", "-m", message],
    );
}

/// Records that the session pushed `commit`.
async fn publish_session(fixture: &Fixture, commit: &str) {
    fixture
        .services
        .db()
        .sessions()
        .record_session_published_push(SESSION, &format!("origin/wt/{}", &SESSION[..8]), commit)
        .await
        .expect("published push");
}

/// Has the services read `graph` with every node in `node_status`.
pub(in crate::app::session::workflow) fn use_graph(
    fixture: &mut Fixture,
    graph: &ExecutionGraph,
    node_status: GraphNodeStatus,
) {
    let progress = progress_of(graph, node_status);
    let graph = graph.clone();
    let mut graphs = ag_store::MockGraphRepository::new();
    graphs
        .expect_progress()
        .returning(move |_| Ok(Some(progress.clone())));
    let listed = graph.clone();
    graphs
        .expect_list_graphs()
        .returning(move |_| Ok(vec![listed.clone()]));
    graphs
        .expect_load_graph()
        .returning(move |_, _| Ok(Some(graph.clone())));
    fixture.services.set_graph_repository(Arc::new(graphs));
}

/// Has the services read the progress of `graph`, none without it or an
/// error with `progress_fails`, and then answer `revision`.
fn use_graph_reads(
    fixture: &mut Fixture,
    graph: Option<&ExecutionGraph>,
    revision: Result<Option<ExecutionGraph>, ag_store::DbError>,
    progress_fails: bool,
) {
    let progress = graph.map(|graph| progress_of(graph, GraphNodeStatus::Succeeded));
    let revision = std::sync::Mutex::new(Some(revision));
    let mut graphs = ag_store::MockGraphRepository::new();
    graphs.expect_progress().returning(move |_| {
        if progress_fails {
            return Err(unreadable_graph());
        }

        Ok(progress.clone())
    });
    graphs.expect_load_graph().returning(move |_, _| {
        revision
            .lock()
            .expect("revision")
            .take()
            .expect("one read of the revision")
    });
    fixture.services.set_graph_repository(Arc::new(graphs));
}

fn unreadable_graph() -> ag_store::DbError {
    ag_store::DbError::InvalidData {
        entity: "graph",
        reason: "unreadable".into(),
    }
}

/// The progress of `graph` with every node in `node_status`.
fn progress_of(graph: &ExecutionGraph, node_status: GraphNodeStatus) -> ExecutionGraphProgress {
    ExecutionGraphProgress {
        graph_id: graph.id.clone(),
        nodes: graph
            .nodes
            .iter()
            .map(|node| GraphNodeProgress {
                blocked: Vec::new(),
                executions: Vec::new(),
                last_error: None,
                node_id: node.id.clone(),
                questions: Vec::new(),
                results: Vec::new(),
                status: node_status,
            })
            .collect(),
        revision: graph.revision,
        session_id: SESSION.into(),
        status: ExecutionGraphStatus::Running,
    }
}

pub(in crate::app::session::workflow) fn graph_of(nodes: Vec<GraphNode>) -> ExecutionGraph {
    ExecutionGraph {
        id: "graph".into(),
        nodes,
        revision: NonZeroU64::MIN,
        session_id: SESSION.into(),
    }
}

/// A writer in `env_id`.
pub(in crate::app::session::workflow) fn writer(node_id: &str, env_id: EnvId) -> GraphNode {
    let mut node = ag_session::test_support::graph_node(node_id, SESSION);
    node.definition.read_only = false;
    node.env_id = env_id;
    node.execution.context = GraphContext::TaskConversation {
        task_id: format!("task-{node_id}"),
    };
    node.execution.post_processing = GraphPostProcessing::SessionWorkflow;
    node.execution.response_profile = ProtocolRequestProfile::SessionTurn;
    node.execution.workspace_access = GraphWorkspaceAccess::ExclusiveWrite;
    node.outputs[0].schema = ProtocolRequestProfile::SessionTurn;

    node
}

/// A writer in a worktree of its own after `dependencies` succeeded.
pub(in crate::app::session::workflow) fn standalone(
    node_id: &str,
    dependencies: &[&str],
) -> GraphNode {
    let mut node = writer(node_id, EnvId::TaskWorktree(worktree(node_id)));
    node.dependencies = dependencies
        .iter()
        .map(|dependency| GraphDependency {
            gate: GraphCompletionGate::ExecutionSucceeded,
            node_id: (*dependency).into(),
        })
        .collect();

    node
}

fn intent(id: &TaskWorktreeId, commit: &str) -> NodePublishIntent {
    NodePublishIntent {
        worktree: id.clone(),
        generation: 1,
        graph_id: "graph".into(),
        node_id: "api".into(),
        remote_name: "origin".into(),
        head_branch: id.branch(),
        base_branch: "main".into(),
        base_worktree: None,
        intended_commit: commit.into(),
    }
}

fn found_pull_request() -> NodePullRequestFound {
    NodePullRequestFound {
        display_id: "#7".into(),
        forge_kind: ag_session::ForgeKind::GitHub,
        web_url: format!("{REPOSITORY}/pull/7"),
        title: "Add the api".into(),
        is_draft: true,
    }
}

/// Git that runs real Git for every read of a check except the history
/// read, which it never expects.
fn real_git_without_history_reads() -> ag_git::MockGitClient {
    real_git_with_range(None)
}

/// Git that runs real Git for every read of a check except the history
/// read, which answers `range`, or is never expected without one.
fn real_git_with_range(range: Option<ag_git::CommitRange>) -> ag_git::MockGitClient {
    real_git_with_range_and_hook(range, None)
}

/// A step run once a worktree's cleanliness was read.
type AfterCleanRead =
    Arc<dyn Fn() -> std::pin::Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

/// [`real_git_with_range`] that also runs `after_clean_read`, if any, once a
/// worktree's cleanliness was read: between the first reads of a check and
/// the ones beside the push.
fn real_git_with_range_and_hook(
    range: Option<ag_git::CommitRange>,
    after_clean_read: Option<AfterCleanRead>,
) -> ag_git::MockGitClient {
    let mut git = ag_git::MockGitClient::new();
    git.expect_remote_refusal()
        .returning(|folder, remote| RealGitClient.remote_refusal(folder, remote));
    git.expect_remote_url()
        .returning(|folder, remote| RealGitClient.remote_url(folder, remote));
    git.expect_is_worktree_clean().returning(move |folder| {
        let read = RealGitClient.is_worktree_clean(folder);
        let after = after_clean_read.clone();

        Box::pin(async move {
            let clean = read.await;
            if let Some(after) = after {
                after().await;
            }

            clean
        })
    });
    git.expect_head_hash()
        .returning(|folder| RealGitClient.head_hash(folder));
    git.expect_ref_hash()
        .returning(|folder, reference| RealGitClient.ref_hash(folder, reference));
    git.expect_is_shallow_repository()
        .returning(|folder| RealGitClient.is_shallow_repository(folder));
    git.expect_object_store_refusal()
        .returning(|folder, common_dir| RealGitClient.object_store_refusal(folder, common_dir));
    git.expect_repository_common_dir()
        .returning(|folder| RealGitClient.repository_common_dir(folder));
    git.expect_origin_addresses()
        .returning(|folder| RealGitClient.origin_addresses(folder));
    match range {
        Some(range) => {
            git.expect_read_commit_range().returning(move |_, _, _| {
                let range = range.clone();

                Box::pin(async move { Ok(range) })
            });
        }
        None => {
            git.expect_read_commit_range().never();
        }
    }

    git
}

#[test]
fn each_object_store_refusal_holds_the_worktree_at_its_own_stage() {
    // Arrange
    let recorded = std::path::Path::new("/repo/.git");
    let cases = [
        (
            ag_git::ObjectStoreRefusal::OtherRepository {
                found: "/elsewhere/.git".into(),
            },
            NodePublishWorktree::OtherRepository {
                found: "/elsewhere/.git".into(),
                expected: "/repo/.git".into(),
            },
        ),
        (
            ag_git::ObjectStoreRefusal::LinkedObjects,
            NodePublishWorktree::LinkedObjects,
        ),
        (
            ag_git::ObjectStoreRefusal::LinkedObjectsInfo,
            NodePublishWorktree::LinkedObjectsInfo,
        ),
        (
            ag_git::ObjectStoreRefusal::Alternates,
            NodePublishWorktree::ObjectAlternates,
        ),
        (
            ag_git::ObjectStoreRefusal::HttpAlternates,
            NodePublishWorktree::HttpObjectAlternates,
        ),
    ];

    for (refusal, expected) in cases {
        // Act
        let stage = super::store_wait(refusal, recorded);

        // Assert
        assert_eq!(stage, expected);
    }
}

#[tokio::test]
async fn a_decision_whose_identity_changed_during_the_run_holds_the_push() {
    // Arrange: `api` was found ready under the identity the decision allowed
    // at the start of the run; the decision names another by the time the
    // worktree is about to be pushed.
    let mut fixture = publishing(Some(true)).await;
    use_graph(
        &mut fixture,
        &graph_of(vec![standalone("api", &[])]),
        GraphNodeStatus::Succeeded,
    );
    let api = committed_worktree(&fixture, "api", "main").await;
    let previous =
        SessionNodePublishStatus::Worktrees([(api.clone(), ready_at(&fixture, &api).await)].into());
    let db = fixture.services.db().clone();
    let change: AfterCleanRead = Arc::new(move || {
        let db = db.clone();

        Box::pin(async move {
            db.node_pull_requests()
                .record_session_node_publish(&SessionNodePublish {
                    session_id: SESSION.into(),
                    remote_name: "origin".into(),
                    repository_url: REPOSITORY.into(),
                    is_enabled: true,
                    identity: Some(ag_session::CommitIdentity {
                        name: "Someone".into(),
                        email: "someone@example.com".into(),
                    }),
                    decided_at: 2,
                })
                .await
                .expect("a decision");
        })
    });
    fixture
        .services
        .set_git_client(Arc::new(real_git_with_range_and_hook(None, Some(change))));

    // Act
    let found = find_after(&fixture, &previous).await.status;

    // Assert
    assert_eq!(statuses(found)[&api], waits(NodePublishWait::NotConsented));
}

#[tokio::test]
async fn a_remote_that_changed_during_the_run_holds_the_push() {
    // Arrange: `api` was found ready under the address the session recorded
    // at the start of the run; the record names another by the time the
    // worktree is about to be pushed.
    let mut fixture = publishing(Some(true)).await;
    use_graph(
        &mut fixture,
        &graph_of(vec![standalone("api", &[])]),
        GraphNodeStatus::Succeeded,
    );
    let api = committed_worktree(&fixture, "api", "main").await;
    let previous =
        SessionNodePublishStatus::Worktrees([(api.clone(), ready_at(&fixture, &api).await)].into());
    let pool = fixture.pool.clone();
    let change: AfterCleanRead = Arc::new(move || {
        let pool = pool.clone();

        Box::pin(async move {
            sqlx::query("UPDATE session SET remote_fetch_url = ?, remote_push_urls = ?")
                .bind(format!("{REPOSITORY}.git"))
                .bind(format!("{REPOSITORY}.git"))
                .execute(&pool)
                .await
                .expect("remote recorded");
        })
    });
    fixture
        .services
        .set_git_client(Arc::new(real_git_with_range_and_hook(None, Some(change))));

    // Act
    let found = find_after(&fixture, &previous).await.status;

    // Assert
    assert_eq!(statuses(found)[&api], waits(NodePublishWait::NotConsented));
}

#[tokio::test]
async fn a_decision_declined_during_the_run_holds_the_push() {
    // Arrange: `api` was found ready while publishing was allowed; the user
    // declines before the worktree is about to be pushed.
    let mut fixture = publishing(Some(true)).await;
    use_graph(
        &mut fixture,
        &graph_of(vec![standalone("api", &[])]),
        GraphNodeStatus::Succeeded,
    );
    let api = committed_worktree(&fixture, "api", "main").await;
    let previous =
        SessionNodePublishStatus::Worktrees([(api.clone(), ready_at(&fixture, &api).await)].into());
    let db = fixture.services.db().clone();
    let change: AfterCleanRead = Arc::new(move || {
        let db = db.clone();

        Box::pin(async move {
            db.node_pull_requests()
                .record_session_node_publish(&SessionNodePublish {
                    session_id: SESSION.into(),
                    remote_name: "origin".into(),
                    repository_url: REPOSITORY.into(),
                    is_enabled: false,
                    identity: Some(allowed_identity()),
                    decided_at: 2,
                })
                .await
                .expect("a decision");
        })
    });
    fixture
        .services
        .set_git_client(Arc::new(real_git_with_range_and_hook(None, Some(change))));

    // Act
    let found = find_after(&fixture, &previous).await.status;

    // Assert
    assert_eq!(statuses(found)[&api], waits(NodePublishWait::Declined));
}
