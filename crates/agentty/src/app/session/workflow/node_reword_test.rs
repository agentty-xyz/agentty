//! Rewording a node branch's own commits before it is published, against
//! real throwaway Git repositories and a bare `origin` on disk: which
//! commits are rebuilt and what they keep, how a pushed branch goes out
//! under the lease of its last commit, what waits, and that a second run
//! changes nothing.

use std::sync::Arc;

use ag_git::{CommitIdentity, CommitMessage, CommitRange, RangeCommit, RewordOutcome};
use ag_session::{
    EnvId, GraphNodeStatus, NodePublishWait, NodePullRequestState, TaskWorktreeId, reworded_wording,
};
use ag_store::{NodePublishIntent, TaskWorktreeRestack};

use super::super::node_publish::tests::{
    allowed_identity, find, graph_of, publishing, ready_worktree, standalone, use_graph, waits,
};
use super::super::node_restack::tests::{
    head_of, latest, notice, real_git, remote_head, write_commit,
};
use super::super::task::SESSION_COMMIT_COAUTHORED_BY_AGENTTY_TRAILER as TRAILER;
use super::super::task_worktree::tests::{Fixture, SESSION, git_in};
use crate::app::SessionManager;
use crate::app::node_pull_request::{NodePublishStatus, SessionNodePublishStatus};

#[tokio::test]
async fn an_unpushed_branch_is_reworded_from_its_first_unclean_commit_and_published_from_there() {
    // Arrange: a clean commit, then one that mentions someone, both the
    // host's own, by their own authors and on their own dates.
    let (fixture, api) = node_on_trunk().await;
    let clean = write_own_commit(&fixture, &api, "one.txt", "Add the api");
    write_own_commit(&fixture, &api, "two.txt", "Fix #12, thanks @alice");
    let before = identities(&fixture, &api);
    let old_head = head_of(&fixture, &api);

    // Act
    let found = statuses(find(&fixture).await);

    // Assert
    let head = head_of(&fixture, &api);
    assert_ne!(head, old_head);
    assert_eq!(found[&api], ready_at(&fixture, &api, &head).await);
    assert_eq!(
        git_in(&fixture.folder(&api), &["rev-parse", "HEAD~1"]),
        clean
    );
    assert_eq!(identities(&fixture, &api), before);
    assert!(
        git_in(&fixture.folder(&api), &["cat-file", "commit", "HEAD"])
            .ends_with(&format!("Fix # 12, thanks @ alice\n\n{TRAILER}")),
    );
    assert_eq!(
        git_in(&fixture.folder(&api), &["status", "--porcelain"]),
        ""
    );
    assert_eq!(
        git_in(
            &fixture.folder(&api),
            &["rev-parse", "--abbrev-ref", "HEAD"]
        ),
        api.branch()
    );
    let record = latest(&fixture, &api).await;
    assert_eq!(
        (record.state, record.pushed_commit.as_deref()),
        (NodePullRequestState::Open, Some(head.as_str()))
    );
    assert_eq!(remote_head(&fixture, &api), Some(head));
    let notices = fixture.written_notices();
    assert_eq!(notices.len(), 2, "{notices:?}");
    assert_eq!(notices[0], notice(&reworded_wording("api", 1)));
}

#[tokio::test]
async fn a_second_run_rewords_nothing_and_says_nothing() {
    // Arrange: a branch a first run reworded and published.
    let (mut fixture, api) = node_on_trunk().await;
    write_own_commit(&fixture, &api, "one.txt", "Fix #12 for @alice");
    find(&fixture).await;
    let head = head_of(&fixture, &api);
    fixture.written_notices();
    let mut git = real_git(&["reword_commits"]);
    git.expect_reword_commits().never();
    fixture.services.set_git_client(Arc::new(git));

    // Act
    let found = statuses(find(&fixture).await);

    // Assert
    assert_eq!(found[&api], ready_at(&fixture, &api, &head).await);
    assert_eq!(head_of(&fixture, &api), head);
    assert_eq!(fixture.written_notices(), Vec::<String>::new());
}

#[tokio::test]
async fn a_pushed_branch_is_reworded_and_pushed_to_the_same_pull_request_under_its_lease() {
    // Arrange
    let (fixture, api, pushed) = pushed_unclean_node().await;
    let opened = latest(&fixture, &api).await;
    fixture.written_notices();

    // Act
    let found = statuses(find(&fixture).await);

    // Assert
    let head = head_of(&fixture, &api);
    assert_ne!(head, pushed);
    assert_eq!(remote_head(&fixture, &api), Some(head.clone()));
    assert_eq!(found[&api], ready_at(&fixture, &api, &head).await);
    let record = latest(&fixture, &api).await;
    assert_eq!(opened.pushed_commit, Some(pushed));
    assert_eq!(
        (
            record.generation,
            record.state,
            record.display_id.as_deref(),
            record.pushed_commit.as_deref()
        ),
        (
            opened.generation,
            NodePullRequestState::Open,
            opened.display_id.as_deref(),
            Some(head.as_str())
        )
    );
    assert_eq!(
        fixture.written_notices(),
        [
            notice(&reworded_wording("api", 1)),
            notice("Pushed node \"api\" again to draft #1"),
        ]
    );
}

#[tokio::test]
async fn a_pull_request_that_merged_or_closed_is_left_as_it_is_and_the_branch_waits() {
    for state in [NodePullRequestState::Merged, NodePullRequestState::Closed] {
        // Arrange: the unclean commit was pushed and its pull request is
        // finished, so a new head would begin another generation.
        let (fixture, api, pushed) = pushed_unclean_node().await;
        fixture
            .services
            .db()
            .node_pull_requests()
            .record_node_pull_request_finished(&api, 1, state)
            .await
            .expect("finished");
        fixture.written_notices();

        // Act
        let found = statuses(find(&fixture).await);

        // Assert
        assert_eq!(found[&api], waits(NodePublishWait::UncleanCommitMessage));
        assert_eq!(head_of(&fixture, &api), pushed, "{state:?}");
        assert_eq!(latest(&fixture, &api).await.generation, 1, "{state:?}");
        assert_eq!(remote_head(&fixture, &api), Some(pushed), "{state:?}");
        assert_eq!(fixture.written_notices(), Vec::<String>::new());
    }
}

#[tokio::test]
async fn a_commit_another_identity_wrote_is_not_rebuilt() {
    // Arrange: the host's own trailer on a commit someone else wrote.
    let (fixture, api) = node_on_trunk().await;
    let folder = fixture.folder(&api);
    std::fs::write(folder.join("one.txt"), "one\n").expect("file");
    git_in(&folder, &["add", "one.txt"]);
    git_in(
        &folder,
        &[
            "-c",
            "user.name=Someone",
            "-c",
            "user.email=someone@example.com",
            "commit",
            "--quiet",
            "-m",
            &format!("Fix #12 for @alice\n\n{TRAILER}"),
        ],
    );
    let head = head_of(&fixture, &api);

    // Act
    let found = statuses(find(&fixture).await);

    // Assert
    assert_eq!(found[&api], waits(NodePublishWait::UncleanCommitMessage));
    assert_eq!(head_of(&fixture, &api), head);
}

#[tokio::test]
async fn a_worktree_built_on_the_branch_without_a_pull_request_holds_the_reword_back() {
    // Arrange: `ui` starts from the unclean commit of `api` and has no
    // record, so no restack could move it onto reworded commits.
    let mut fixture = publishing(Some(true)).await;
    use_graph(
        &mut fixture,
        &graph_of(vec![standalone("api", &[]), standalone("ui", &["api"])]),
        GraphNodeStatus::Succeeded,
    );
    let api = ready_worktree(&fixture, "api", "main").await;
    write_own_commit(&fixture, &api, "one.txt", "Fix #12 for @alice");
    ready_worktree(&fixture, "ui", &api.branch()).await;
    let head = head_of(&fixture, &api);

    // Act
    let found = statuses(find(&fixture).await);

    // Assert
    assert_eq!(
        found[&api],
        waits(NodePublishWait::UncleanCommitUnderDependents)
    );
    assert_eq!(head_of(&fixture, &api), head);
}

#[tokio::test]
async fn a_worktree_built_on_the_branch_with_a_pull_request_does_not_hold_the_reword_back() {
    // Arrange: `ui` has a record, which a restack moves onto the new head.
    let mut fixture = publishing(Some(true)).await;
    use_graph(
        &mut fixture,
        &graph_of(vec![standalone("api", &[]), standalone("ui", &["api"])]),
        GraphNodeStatus::Succeeded,
    );
    let api = ready_worktree(&fixture, "api", "main").await;
    write_own_commit(&fixture, &api, "one.txt", "Fix #12 for @alice");
    let ui = ready_worktree(&fixture, "ui", &api.branch()).await;
    fixture
        .services
        .db()
        .node_pull_requests()
        .begin_node_publish(
            &NodePublishIntent {
                worktree: ui.clone(),
                generation: 1,
                graph_id: "graph".into(),
                node_id: "ui".into(),
                remote_name: "origin".into(),
                head_branch: ui.branch(),
                base_branch: api.branch(),
                base_worktree: Some(api.clone()),
                intended_commit: head_of(&fixture, &ui),
            },
            None,
        )
        .await
        .expect("intent");
    let head = head_of(&fixture, &api);

    // Act
    statuses(find(&fixture).await);

    // Assert
    assert_ne!(head_of(&fixture, &api), head);
}

#[tokio::test]
async fn an_object_store_that_changed_since_the_publishing_read_is_left_unreworded() {
    // Arrange: the store is clean for the publishing read and refused after.
    let (mut fixture, api) = unclean_node().await;
    let head = head_of(&fixture, &api);
    let mut git = real_git(&["object_store_refusal", "reword_commits"]);
    git.expect_object_store_refusal()
        .times(1)
        .returning(|_, _| Box::pin(async { Ok(None) }));
    git.expect_object_store_refusal()
        .returning(|_, _| Box::pin(async { Ok(Some(ag_git::ObjectStoreRefusal::Alternates)) }));
    git.expect_reword_commits().never();
    fixture.services.set_git_client(Arc::new(git));

    // Act
    let found = statuses(find(&fixture).await);

    // Assert
    assert_eq!(found[&api], waits(NodePublishWait::ObjectAlternates));
    assert_eq!(head_of(&fixture, &api), head);
}

#[tokio::test]
async fn an_unclean_commit_under_one_the_host_did_not_write_waits_and_nothing_changes() {
    // Arrange: the host's own unclean commit, then a clean commit with no
    // trailer, which rewording the first would rebuild.
    let (mut fixture, api) = node_on_trunk().await;
    write_own_commit(&fixture, &api, "one.txt", "Fix #12 for @alice");
    write_commit(&fixture, &api, "two.txt", "two\n", "Add by hand");
    let head = head_of(&fixture, &api);
    never_rewords(&mut fixture);

    // Act
    let found = statuses(find(&fixture).await);

    // Assert
    assert_eq!(found[&api], waits(NodePublishWait::ForeignUncleanCommit));
    assert_eq!(head_of(&fixture, &api), head);
    assert_eq!(fixture.written_notices(), Vec::<String>::new());
}

#[tokio::test]
async fn an_unclean_commit_the_host_did_not_write_waits_and_nothing_changes() {
    // Arrange: no trailer, and one Git stored in UTF-16.
    let (mut fixture, api) = node_on_trunk().await;
    write_commit(&fixture, &api, "one.txt", "one\n", "Thanks @alice");
    git_in(
        &fixture.folder(&api),
        &[
            "-c",
            "i18n.commitEncoding=UTF-16LE",
            "commit",
            "--quiet",
            "--allow-empty",
            "-m",
            &format!("Fix #12\n\n{TRAILER}"),
        ],
    );
    let head = head_of(&fixture, &api);
    never_rewords(&mut fixture);

    // Act
    let found = statuses(find(&fixture).await);

    // Assert
    assert_eq!(found[&api], waits(NodePublishWait::ForeignUncleanCommit));
    assert_eq!(head_of(&fixture, &api), head);
}

#[tokio::test]
async fn a_merge_commit_among_the_unclean_ones_is_refused_and_waits() {
    // Arrange: the host's own commit on a side branch merged into the
    // node's branch with an unclean message.
    let (fixture, api) = node_on_trunk().await;
    let folder = fixture.folder(&api);
    git_in(&folder, &["switch", "--quiet", "-c", "side"]);
    write_own_commit(&fixture, &api, "side.txt", "Add the side");
    git_in(&folder, &["switch", "--quiet", &api.branch()]);
    write_own_commit(&fixture, &api, "one.txt", "Add the api");
    git_in(
        &folder,
        &[
            "merge",
            "--quiet",
            "--no-ff",
            "-m",
            &format!("Merge @alice\n\n{TRAILER}"),
            "side",
        ],
    );
    let head = head_of(&fixture, &api);

    // Act
    let found = statuses(find(&fixture).await);

    // Assert
    assert_eq!(
        found[&api],
        waits(NodePublishWait::UnrewordableCommitHistory)
    );
    assert_eq!(head_of(&fixture, &api), head);
    assert_eq!(git_in(&folder, &["status", "--porcelain"]), "");
}

#[tokio::test]
async fn a_branch_that_moved_while_rewording_waits_unreworded() {
    // Arrange: Git answers that the head moved.
    let (mut fixture, api) = node_on_trunk().await;
    write_own_commit(&fixture, &api, "one.txt", "Fix #12 for @alice");
    let head = head_of(&fixture, &api);
    let mut git = real_git(&["reword_commits"]);
    git.expect_reword_commits()
        .times(1)
        .returning(|_, _, _, _, _| Box::pin(async { Ok(RewordOutcome::HeadMoved) }));
    fixture.services.set_git_client(Arc::new(git));

    // Act
    let found = statuses(find(&fixture).await);

    // Assert
    assert_eq!(found[&api], waits(NodePublishWait::UncleanCommitMessage));
    assert_eq!(head_of(&fixture, &api), head);
    assert_eq!(fixture.written_notices(), Vec::<String>::new());
}

#[tokio::test]
async fn a_worktree_whose_gate_another_holds_is_busy_and_unchanged() {
    // Arrange
    let (fixture, api) = unclean_node().await;
    let head = head_of(&fixture, &api);
    let gate = fixture
        .services
        .graph_resources
        .environment(&EnvId::TaskWorktree(api.clone()))
        .try_read_owned()
        .expect("gate");

    // Act
    let busy =
        SessionManager::reword_node_worktree(&fixture.services, &api, Some(&allowed_identity()))
            .await;

    // Assert
    drop(gate);
    assert_eq!(busy.expect("answered"), Some(NodePublishWait::WorktreeBusy));
    assert_eq!(head_of(&fixture, &api), head);
}

#[tokio::test]
async fn a_worktree_that_is_not_settled_where_a_reword_needs_is_left_for_the_next_read() {
    // Arrange: a worktree that is gone, one with a restack stored, one whose
    // nodes still work, one with an uncommitted file, and one whose history
    // is longer than the host reads.
    let (mut fixture, api) = unclean_node().await;
    let head = head_of(&fixture, &api);
    let gone = ag_session::TaskWorktreeId {
        session_id: SESSION.into(),
        worktree_id: "gone".into(),
    };
    let mut answers = Vec::new();
    let reword = |fixture: &Fixture, id: TaskWorktreeId| {
        let services = fixture.services.clone();

        async move {
            SessionManager::reword_node_worktree(&services, &id, Some(&allowed_identity())).await
        }
    };
    answers.push(("gone", reword(&fixture, gone).await));
    store_restack(&fixture, &api).await;
    answers.push(("restacking", reword(&fixture, api.clone()).await));
    fixture
        .services
        .db()
        .task_worktrees()
        .abandon_task_worktree_restack(&api)
        .await
        .expect("restack ended");
    std::fs::write(fixture.folder(&api).join("draft.txt"), "draft").expect("file");
    answers.push(("dirty", reword(&fixture, api.clone()).await));
    std::fs::remove_file(fixture.folder(&api).join("draft.txt")).expect("removed");
    let mut long = real_git(&["read_commit_range"]);
    long.expect_read_commit_range()
        .returning(|_, _, _| Box::pin(async { Ok(CommitRange::TooManyCommits) }));
    fixture.services.set_git_client(Arc::new(long));
    answers.push(("long", reword(&fixture, api.clone()).await));
    fixture.services.set_git_client(Arc::new(real_git(&[])));
    let running = graph_of(vec![standalone("api", &[])]);
    use_graph(&mut fixture, &running, GraphNodeStatus::Running);
    answers.push(("running", reword(&fixture, api.clone()).await));

    // Assert
    for (case, answer) in answers {
        assert_eq!(answer.expect("answered"), None, "{case}");
    }
    assert_eq!(head_of(&fixture, &api), head);
    assert_eq!(fixture.written_notices(), Vec::<String>::new());
}

#[tokio::test]
async fn a_branch_with_clean_messages_is_left_alone() {
    // Arrange
    let (fixture, api) = node_on_trunk().await;
    write_own_commit(&fixture, &api, "one.txt", "Add the api");
    let head = head_of(&fixture, &api);

    // Act
    let answer =
        SessionManager::reword_node_worktree(&fixture.services, &api, Some(&allowed_identity()))
            .await;

    // Assert
    assert_eq!(answer.expect("answered"), None);
    assert_eq!(head_of(&fixture, &api), head);
}

/// A publishing fixture with one settled node `api` on `main` holding no
/// commit.
async fn node_on_trunk() -> (Fixture, TaskWorktreeId) {
    let mut fixture = publishing(Some(true)).await;
    use_graph(
        &mut fixture,
        &graph_of(vec![standalone("api", &[])]),
        GraphNodeStatus::Succeeded,
    );
    let api = ready_worktree(&fixture, "api", "main").await;

    (fixture, api)
}

/// A node `api` on `main` whose one commit mentions someone, published
/// under an older cleaner that found it clean, with an open pull request,
/// and the pushed commit.
async fn pushed_unclean_node() -> (Fixture, TaskWorktreeId, String) {
    let (mut fixture, api) = node_on_trunk().await;
    write_own_commit(&fixture, &api, "one.txt", "Fix #12 for @alice");
    let mut older = real_git(&["read_commit_range"]);
    older.expect_read_commit_range().returning(|_, _, _| {
        Box::pin(async {
            Ok(CommitRange::Commits(vec![RangeCommit {
                id: "0".repeat(40),
                author: Some(allowed_commit_identity()),
                committer: Some(allowed_commit_identity()),
                message: CommitMessage::Text("Fix\n".into()),
            }]))
        })
    });
    fixture.services.set_git_client(Arc::new(older));
    find(&fixture).await;
    let pushed = head_of(&fixture, &api);
    fixture.services.set_git_client(Arc::new(real_git(&[])));

    (fixture, api, pushed)
}

/// [`node_on_trunk`] with one commit of the host's own whose message
/// mentions someone.
async fn unclean_node() -> (Fixture, TaskWorktreeId) {
    let (fixture, api) = node_on_trunk().await;
    write_own_commit(&fixture, &api, "one.txt", "Fix #12 for @alice");

    (fixture, api)
}

/// Commits a file in `id` with `subject` and the host's trailer, as a node
/// does, and returns the commit.
fn write_own_commit(fixture: &Fixture, id: &TaskWorktreeId, file: &str, subject: &str) -> String {
    write_commit(
        fixture,
        id,
        file,
        &format!("{subject}\n"),
        &format!("{subject}\n\n{TRAILER}"),
    );

    head_of(fixture, id)
}

/// Fails the test when anything is reworded.
fn never_rewords(fixture: &mut Fixture) {
    let mut git = real_git(&["reword_commits"]);
    git.expect_reword_commits().never();
    fixture.services.set_git_client(Arc::new(git));
}

/// What `git log` shows of each commit of `id` since `main`, apart from its
/// message: tree, author, and committer with their dates.
fn identities(fixture: &Fixture, id: &TaskWorktreeId) -> String {
    git_in(
        &fixture.folder(id),
        &[
            "log",
            "--reverse",
            "--date=raw",
            "--format=%T %an <%ae> %ad %cn <%ce> %cd",
            "main..HEAD",
        ],
    )
}

/// Stores a restack of `id`, as a host cut off right after would have left it.
async fn store_restack(fixture: &Fixture, id: &TaskWorktreeId) {
    let row = fixture.row(id).await;
    let restack = TaskWorktreeRestack {
        from_commit: head_of(fixture, id),
        from_base_ref: row.base_ref.expect("base ref"),
        from_base_commit: row.base_commit.expect("base commit"),
    };
    let begun = fixture
        .services
        .db()
        .task_worktrees()
        .begin_task_worktree_restack(id, &restack, "main", &head_of(fixture, id))
        .await
        .expect("restack stored");
    assert!(begun);
}

/// Ready from the base commit of `id` to `head`.
async fn ready_at(fixture: &Fixture, id: &TaskWorktreeId, head: &str) -> NodePublishStatus {
    NodePublishStatus::Ready {
        base: fixture.row(id).await.base_commit.expect("base commit"),
        head: head.to_string(),
        identity: Some(allowed_identity()),
    }
}

/// The status of every worktree, from a status that read them.
fn statuses(
    status: SessionNodePublishStatus,
) -> std::collections::HashMap<TaskWorktreeId, NodePublishStatus> {
    match status {
        SessionNodePublishStatus::Worktrees(statuses) => statuses,
        SessionNodePublishStatus::Session(_) => std::collections::HashMap::new(),
    }
}

/// The identity of [`allowed_identity`] as a commit names it.
fn allowed_commit_identity() -> CommitIdentity {
    let allowed = allowed_identity();

    CommitIdentity {
        name: allowed.name,
        email: allowed.email,
    }
}
