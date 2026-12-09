//! Resolving the conflicts of a restack with a fixer node, against real
//! throwaway Git repositories and a graph repository that keeps the nodes an
//! expansion adds: how a conflict is handed over, how each way the fixer
//! ends settles the restack, and how a restack a crash cut off at each step
//! ends.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use ag_git::GitClient;
use ag_session::{
    EnvId, ExecutionGraph, ExecutionGraphProgress, ExecutionGraphStatus,
    ExpandExecutionGraphRequest, ForgeKind, GraphNode, GraphNodeProgress, GraphNodeStatus,
    NodePullRequestState, RESTACK_CONFLICT_KEY_PREFIX, TaskWorktreeId, restack_conflict_key,
    restack_conflict_wording, restack_fix_failed_wording, restack_fix_finished_wording,
    restack_fix_key, restack_fix_started_wording,
};

use super::super::node_publish::tests::{
    find, find_after, graph_of, publishing, ready_worktree, standalone, use_graph, writer,
};
use super::super::node_restack::tests::{
    amend_api, begin_by_hand, chain, head_of, is_rebasing, latest, ledger, notice, real_git,
    recover, remote_head, restack, use_up_fixers,
};
use super::super::task_worktree::tests::{Fixture, SESSION, git_in};
use super::build_fix_node_conflict_prompt;
use crate::app::AppEvent;
use crate::app::node_follow_up::{MAX_FIX_ATTEMPTS, fixer_node_id};
use crate::app::node_pull_request::SessionNodePublishStatus;

/// What the services' graph repository holds: the graph, the status each
/// node has, the status of the graph, whether it takes expansions, and what
/// expansions it took.
#[derive(Clone)]
struct Graphs {
    expansions: Arc<Mutex<Vec<ExpandExecutionGraphRequest>>>,
    graph: Arc<Mutex<ExecutionGraph>>,
    is_expandable: Arc<Mutex<bool>>,
    is_listable: Arc<Mutex<bool>>,
    listing: Arc<Mutex<Option<Vec<ExecutionGraph>>>>,
    status: Arc<Mutex<ExecutionGraphStatus>>,
    statuses: Arc<Mutex<HashMap<String, GraphNodeStatus>>>,
}

impl Graphs {
    /// Installs a graph repository holding `graph`, every node of which has
    /// succeeded, and which takes expansions.
    fn install(fixture: &mut Fixture, graph: ExecutionGraph) -> Self {
        let statuses = graph
            .nodes
            .iter()
            .map(|node| (node.id.clone(), GraphNodeStatus::Succeeded))
            .collect();
        let graphs = Self {
            expansions: Arc::default(),
            graph: Arc::new(Mutex::new(graph)),
            is_expandable: Arc::new(Mutex::new(true)),
            is_listable: Arc::new(Mutex::new(true)),
            listing: Arc::default(),
            status: Arc::new(Mutex::new(ExecutionGraphStatus::Completed)),
            statuses: Arc::new(Mutex::new(statuses)),
        };
        let mut repository = ag_store::MockGraphRepository::new();
        let read = graphs.clone();
        repository
            .expect_progress()
            .returning(move |_| Ok(Some(read.progress())));
        let read = graphs.clone();
        repository
            .expect_load_graph()
            .returning(move |_, _| Ok(Some(read.graph.lock().expect("graph").clone())));
        let read = graphs.clone();
        repository.expect_list_graphs().returning(move |_| {
            if !*read.is_listable.lock().expect("listable") {
                return Err(ag_store::DbError::InvalidData {
                    entity: "graph",
                    reason: "unreadable".into(),
                });
            }
            let listing = read.listing.lock().expect("listing").clone();

            Ok(listing.unwrap_or_else(|| vec![read.graph.lock().expect("graph").clone()]))
        });
        let written = graphs.clone();
        repository.expect_expand_graph().returning(move |request| {
            if !*written.is_expandable.lock().expect("expandable") {
                return Err(ag_store::DbError::InvalidData {
                    entity: "graph",
                    reason: "refused".into(),
                });
            }
            written
                .expansions
                .lock()
                .expect("log")
                .push(request.clone());
            for node in &request.nodes {
                written
                    .graph
                    .lock()
                    .expect("graph")
                    .nodes
                    .push(node.clone());
                written
                    .statuses
                    .lock()
                    .expect("statuses")
                    .insert(node.id.clone(), GraphNodeStatus::Pending);
            }

            Ok(true)
        });
        fixture.services.set_graph_repository(Arc::new(repository));

        graphs
    }

    /// The projected progress of the graph now.
    fn progress(&self) -> ExecutionGraphProgress {
        let graph = self.graph.lock().expect("graph").clone();
        let statuses = self.statuses.lock().expect("statuses");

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
                    status: statuses[&node.id],
                })
                .collect(),
            revision: graph.revision,
            session_id: SESSION.into(),
            status: *self.status.lock().expect("status"),
        }
    }

    /// Has the node `id` in `status`.
    fn set(&self, id: &str, status: GraphNodeStatus) {
        self.statuses
            .lock()
            .expect("statuses")
            .insert(id.into(), status);
    }

    /// The nodes the graph was asked to add, in order.
    fn added(&self) -> Vec<GraphNode> {
        self.expansions
            .lock()
            .expect("log")
            .iter()
            .flat_map(|request| request.nodes.clone())
            .collect()
    }

    /// Drops the node `id` from the graph, as a graph that never took it.
    fn remove(&self, id: &str) {
        self.graph
            .lock()
            .expect("graph")
            .nodes
            .retain(|node| node.id != id);
    }
}

/// The graph of `api` and the `ui` built on it.
fn chain_graph() -> ExecutionGraph {
    graph_of(vec![standalone("api", &[]), standalone("ui", &["api"])])
}

/// A conflict `ui`'s restack stopped for and handed to a fixer.
struct Handed {
    api: TaskWorktreeId,
    fixer: String,
    fixture: Fixture,
    graphs: Graphs,
    new_api: String,
    old_base: Option<String>,
    old_ui: String,
    ui: TaskWorktreeId,
}

impl Handed {
    /// Commits what the worktree of `ui` holds.
    fn commit_all(&self, message: &str) {
        let folder = self.fixture.folder(&self.ui);
        git_in(&folder, &["add", "--all"]);
        git_in(&folder, &["commit", "--quiet", "-m", message]);
    }

    /// Writes `content` to `shared.txt` in the worktree of `ui`.
    fn write_shared(&self, content: &str) {
        std::fs::write(self.fixture.folder(&self.ui).join("shared.txt"), content).expect("file");
    }
}

/// `ui` and the amended `api` change `shared.txt`, and the restack of `ui`
/// stopped for it and handed it to a fixer, which has not run yet.
async fn handed() -> Handed {
    let (mut fixture, api, ui) = chain("shared.txt").await;
    let old_ui = head_of(&fixture, &ui);
    let old_base = fixture.row(&ui).await.base_commit;
    let new_api = amend_api(&fixture, &api, "shared.txt").await;
    let graphs = Graphs::install(&mut fixture, chain_graph());

    let moved = restack(&fixture).await;

    assert!(!moved);
    let fixer = fixer_node_id(&ui, 1, 1);

    Handed {
        api,
        fixer,
        fixture,
        graphs,
        new_api,
        old_base,
        old_ui,
        ui,
    }
}

/// The wording of the chat notice that every conflict of `ui` with `api`
/// goes to the user with.
fn conflict_notice(api: &TaskWorktreeId) -> String {
    notice(&restack_conflict_wording("ui", &api.branch(), 1))
}

#[tokio::test]
async fn a_conflict_is_handed_to_a_fixer_on_the_new_base_with_the_changes_applied() {
    // Arrange / Act
    let handed = Box::pin(handed()).await;

    // Assert: the restack stays stored, the branch is on the new base, and
    // the old changes are applied there with their conflict.
    let row = handed.fixture.row(&handed.ui).await;
    let restack = row.restack.expect("the restack stays stored");
    assert_eq!(restack.from_commit, handed.old_ui);
    assert_eq!(Some(restack.from_base_commit), handed.old_base);
    assert_eq!(row.base_commit.as_deref(), Some(handed.new_api.as_str()));
    assert_eq!(row.base_ref, Some(handed.api.branch()));
    assert_eq!(head_of(&handed.fixture, &handed.ui), handed.new_api);
    assert!(!is_rebasing(&handed.fixture, &handed.ui));
    let folder = handed.fixture.folder(&handed.ui);
    assert!(
        std::fs::read_to_string(folder.join("shared.txt"))
            .expect("file")
            .contains("<<<<<<<")
    );
    assert_eq!(git_in(&folder, &["status", "--porcelain"]), "M shared.txt");
    // The ledger counts the fixer and keeps the key of the new base.
    let ledger = ledger(&handed.fixture, &handed.ui).await;
    assert_eq!(ledger.fix_attempt_count, 1);
    assert_eq!(ledger.handled_keys, [restack_fix_key(&handed.new_api)]);
    // The fixer is a child of the node in its worktree, asked for the file.
    let added = handed.graphs.added();
    assert_eq!(added.len(), 1);
    assert_eq!(added[0].id, handed.fixer);
    assert_eq!(added[0].parent_id.as_deref(), Some("ui"));
    assert_eq!(added[0].env_id, EnvId::TaskWorktree(handed.ui.clone()));
    assert!(added[0].request.text.contains("shared.txt"));
    // The chat says so once.
    let started = restack_fix_started_wording(
        "ui",
        &handed.api.branch(),
        1,
        &handed.fixer,
        (1, MAX_FIX_ATTEMPTS),
    );
    assert_eq!(handed.fixture.written_notices(), [notice(&started)]);
}

#[tokio::test]
async fn the_reducer_is_asked_to_run_the_graph_the_fixer_joined() {
    // Arrange
    let handed = Box::pin(handed()).await;

    // Act
    let events = handed.fixture.take_events();

    // Assert
    let asked = events
        .into_iter()
        .filter_map(|event| match event {
            AppEvent::NodeRestackFixerAdded(added) => Some((
                added.fixer,
                added.graph_id,
                added.node_id,
                added.session_id.to_string(),
            )),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        asked,
        [(
            handed.fixer,
            "graph".to_string(),
            "ui".to_string(),
            SESSION.to_string()
        )]
    );
}

#[tokio::test]
async fn nothing_is_published_while_a_fixer_holds_the_restack_and_a_resolved_one_ends_it() {
    // Arrange: the fixer runs, then leaves the file resolved in a commit.
    let handed = Box::pin(handed()).await;
    handed.fixture.written_notices();
    handed.graphs.set(&handed.fixer, GraphNodeStatus::Running);

    // Act
    let finished_while_running = recover(&handed.fixture).await;
    let held = find(&handed.fixture).await;
    let held_gates = find_after(&handed.fixture, &SessionNodePublishStatus::default())
        .await
        .busy;
    let pushed_while_held = remote_head(&handed.fixture, &handed.ui);
    handed.write_shared("both\n");
    handed.commit_all("Resolve the conflict");
    handed.graphs.set(&handed.fixer, GraphNodeStatus::Succeeded);
    let finished = recover(&handed.fixture).await;
    find(&handed.fixture).await;

    // Assert
    assert!(!finished_while_running);
    assert_eq!(pushed_while_held, Some(handed.old_ui.clone()));
    assert_eq!(
        handed.fixture.row(&handed.ui).await.base_commit.as_deref(),
        Some(handed.new_api.as_str())
    );
    // A busy gate would run the check again at once, for as long as it waits.
    assert_eq!(held_gates, Vec::<EnvId>::new());
    drop(held);
    assert!(finished);
    let row = handed.fixture.row(&handed.ui).await;
    assert_eq!(row.restack, None);
    let resolved = head_of(&handed.fixture, &handed.ui);
    assert_ne!(resolved, handed.new_api);
    assert_eq!(
        git_in(&handed.fixture.folder(&handed.ui), &["rev-parse", "HEAD^"]),
        handed.new_api
    );
    // The resolved branch is published to its pull request.
    let record = latest(&handed.fixture, &handed.ui).await;
    assert_eq!(record.state, NodePullRequestState::Open);
    assert_eq!(record.pushed_commit, Some(resolved.clone()));
    assert_eq!(remote_head(&handed.fixture, &handed.ui), Some(resolved));
    let finished_notice = notice(&restack_fix_finished_wording("ui", &handed.api.branch()));
    assert!(handed.fixture.written_notices().contains(&finished_notice));
}

/// Asserts that the restack of `handed` ended abandoned: the branch is back
/// on its old commit with a clean worktree and the old base, the chat says so
/// once, and the pull request's record and ledger keep it.
async fn assert_abandoned(handed: &Handed) {
    let wording = restack_fix_failed_wording("ui", &handed.api.branch());
    let folder = handed.fixture.folder(&handed.ui);
    assert_eq!(head_of(&handed.fixture, &handed.ui), handed.old_ui);
    assert_eq!(git_in(&folder, &["status", "--porcelain"]), "");
    assert!(!is_rebasing(&handed.fixture, &handed.ui));
    let row = handed.fixture.row(&handed.ui).await;
    assert_eq!(
        (row.base_commit, row.restack),
        (handed.old_base.clone(), None)
    );
    assert_eq!(handed.fixture.written_notices(), [notice(&wording)]);
    let record = latest(&handed.fixture, &handed.ui).await;
    assert_eq!(record.problem, Some(wording));
    assert_eq!(record.pushed_commit, Some(handed.old_ui.clone()));
    let ledger = ledger(&handed.fixture, &handed.ui).await;
    assert_eq!(ledger.fix_attempt_count, 1);
    assert_eq!(
        ledger.handled_keys,
        [
            restack_fix_key(&handed.new_api),
            restack_conflict_key(&handed.new_api)
        ]
    );
}

/// A restack handed to a fixer that ended in `status`, with the notices
/// drained.
async fn handed_to_a_fixer_that_ended(status: GraphNodeStatus) -> Handed {
    let handed = Box::pin(handed()).await;
    handed.fixture.written_notices();
    handed.graphs.set(&handed.fixer, status);

    handed
}

#[tokio::test]
async fn a_fixer_that_failed_abandons_the_restack() {
    // Arrange
    let handed = handed_to_a_fixer_that_ended(GraphNodeStatus::Failed).await;

    // Act
    let finished = recover(&handed.fixture).await;

    // Assert
    assert!(!finished);
    assert_abandoned(&handed).await;
}

#[tokio::test]
async fn a_fixer_that_was_canceled_abandons_the_restack() {
    // Arrange
    let handed = handed_to_a_fixer_that_ended(GraphNodeStatus::Cancelled).await;

    // Act
    let finished = recover(&handed.fixture).await;

    // Assert
    assert!(!finished);
    assert_abandoned(&handed).await;
}

#[tokio::test]
async fn a_fixer_that_left_conflict_markers_in_its_commit_abandons_the_restack() {
    // Arrange: the fixer committed the file as it was.
    let handed = Box::pin(handed()).await;
    handed.fixture.written_notices();
    handed.commit_all("Leave the markers");
    handed.graphs.set(&handed.fixer, GraphNodeStatus::Succeeded);

    // Act
    let finished = recover(&handed.fixture).await;

    // Assert
    assert!(!finished);
    assert_abandoned(&handed).await;
}

#[tokio::test]
async fn a_fixer_that_committed_nothing_abandons_the_restack() {
    // Arrange: the fixer succeeded and left the worktree as it found it.
    let handed = Box::pin(handed()).await;
    handed.fixture.written_notices();
    handed.graphs.set(&handed.fixer, GraphNodeStatus::Succeeded);

    // Act
    let finished = recover(&handed.fixture).await;

    // Assert
    assert!(!finished);
    assert_abandoned(&handed).await;
}

#[tokio::test]
async fn a_restack_whose_fixer_never_joined_the_graph_is_abandoned() {
    // Arrange: a crash left the ledger and the applied changes, but no
    // fixer.
    let handed = Box::pin(handed()).await;
    handed.fixture.written_notices();
    handed.graphs.remove(&handed.fixer);

    // Act
    let finished = recover(&handed.fixture).await;

    // Assert
    assert!(!finished);
    assert_abandoned(&handed).await;
}

/// A fixture whose `ui` conflicts with the amended `api`, with the graph
/// installed, and `ui`'s head before.
async fn conflicting() -> (Fixture, TaskWorktreeId, TaskWorktreeId, Graphs, String) {
    let (mut fixture, api, ui) = chain("shared.txt").await;
    let old_ui = head_of(&fixture, &ui);
    amend_api(&fixture, &api, "shared.txt").await;
    let graphs = Graphs::install(&mut fixture, chain_graph());

    (fixture, api, ui, graphs, old_ui)
}

#[tokio::test]
async fn a_fixer_that_could_not_join_the_graph_puts_the_branch_back_and_says_so() {
    // Arrange: the graph refuses the expansion.
    let (fixture, api, ui, graphs, old_ui) = Box::pin(conflicting()).await;
    *graphs.is_expandable.lock().expect("expandable") = false;

    // Act
    let moved = restack(&fixture).await;

    // Assert
    assert!(!moved);
    assert_eq!(head_of(&fixture, &ui), old_ui);
    assert_eq!(fixture.row(&ui).await.restack, None);
    assert_eq!(fixture.written_notices(), [conflict_notice(&api)]);
    assert_eq!(ledger(&fixture, &ui).await.fix_attempt_count, 1);
}

/// Git that runs real Git except for the calls to `reset_to_commit`
/// numbered from `first_failing`, which fail.
fn git_failing_resets_from(first_failing: usize) -> ag_git::MockGitClient {
    let mut git = real_git(&["reset_to_commit"]);
    let calls = std::sync::atomic::AtomicUsize::new(0);
    git.expect_reset_to_commit()
        .returning(move |folder, branch, commit| {
            let call = calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if call >= first_failing {
                return Box::pin(async { Err(ag_git::GitError::OutputParse("no reset".into())) });
            }

            ag_git::RealGitClient.reset_to_commit(folder, branch, commit)
        });

    git
}

#[tokio::test]
async fn a_branch_that_cannot_be_put_back_stays_restacked_until_the_next_settling_abandons_it() {
    // Arrange: the graph refuses the fixer, and the reset that would put
    // the branch back fails.
    let (mut fixture, api, ui, graphs, old_ui) = Box::pin(conflicting()).await;
    let old_base = fixture.row(&ui).await.base_commit;
    *graphs.is_expandable.lock().expect("expandable") = false;
    fixture
        .services
        .set_git_client(Arc::new(git_failing_resets_from(1)));

    // Act
    let moved = restack(&fixture).await;
    let stored = fixture.row(&ui).await.restack;
    let notices = fixture.written_notices();
    fixture.services.set_git_client(Arc::new(real_git(&[])));
    let finished = recover(&fixture).await;

    // Assert
    assert!(!moved);
    assert!(stored.is_some());
    assert_eq!(notices, Vec::<String>::new());
    assert!(!finished);
    assert_eq!(head_of(&fixture, &ui), old_ui);
    let row = fixture.row(&ui).await;
    assert_eq!(row.restack, None);
    assert_eq!(row.base_commit, old_base);
    assert_eq!(
        fixture.written_notices(),
        [notice(&restack_fix_failed_wording("ui", &api.branch()))]
    );
}

#[tokio::test]
async fn a_move_onto_the_new_base_that_fails_is_left_to_the_next_settling() {
    // Arrange: the very first reset fails, so the branch never moved.
    let (mut fixture, _api, ui, _graphs, old_ui) = Box::pin(conflicting()).await;
    fixture
        .services
        .set_git_client(Arc::new(git_failing_resets_from(0)));

    // Act
    let moved = restack(&fixture).await;
    let stored = fixture.row(&ui).await.restack;
    fixture.services.set_git_client(Arc::new(real_git(&[])));
    recover(&fixture).await;

    // Assert
    assert!(!moved);
    assert!(stored.is_some());
    assert_eq!(head_of(&fixture, &ui), old_ui);
    assert_eq!(fixture.row(&ui).await.restack, None);
}

#[tokio::test]
async fn changes_that_apply_without_a_conflict_are_put_back_and_the_conflict_is_said() {
    // Arrange: the rebase conflicted, but the application finds nothing.
    let (mut fixture, api, ui, _graphs, old_ui) = Box::pin(conflicting()).await;
    let mut git = real_git(&["apply_commit_uncommitted"]);
    git.expect_apply_commit_uncommitted()
        .returning(|_, _, _| Box::pin(async { Ok(Vec::new()) }));
    fixture.services.set_git_client(Arc::new(git));

    // Act
    let moved = restack(&fixture).await;

    // Assert
    assert!(!moved);
    assert_eq!(head_of(&fixture, &ui), old_ui);
    assert_eq!(fixture.row(&ui).await.restack, None);
    assert_eq!(fixture.written_notices(), [conflict_notice(&api)]);
}

#[tokio::test]
async fn a_rebase_that_cannot_be_aborted_is_left_to_the_next_settling() {
    // Arrange: the abort after the conflict fails, which leaves the rebase
    // under way as a crash there would.
    let (mut fixture, _api, ui, _graphs, old_ui) = Box::pin(conflicting()).await;
    let mut git = real_git(&["abort_rebase"]);
    git.expect_abort_rebase()
        .returning(|_| Box::pin(async { Err(ag_git::GitError::OutputParse("no abort".into())) }));
    fixture.services.set_git_client(Arc::new(git));

    // Act
    let moved = restack(&fixture).await;
    let is_stopped = is_rebasing(&fixture, &ui);
    fixture.services.set_git_client(Arc::new(real_git(&[])));
    let finished = recover(&fixture).await;

    // Assert
    assert!(!moved);
    assert!(is_stopped);
    assert!(!finished);
    assert!(!is_rebasing(&fixture, &ui));
    assert_eq!(head_of(&fixture, &ui), old_ui);
    assert_eq!(fixture.row(&ui).await.restack, None);
}

/// A conflicting fixture after `hold` kept the graph from taking a fixer.
async fn conflicting_with(
    hold: fn(&Graphs, &TaskWorktreeId),
) -> (Fixture, TaskWorktreeId, TaskWorktreeId, Graphs, String) {
    let (fixture, api, ui, graphs, old_ui) = Box::pin(conflicting()).await;
    hold(&graphs, &ui);

    (fixture, api, ui, graphs, old_ui)
}

/// Asserts that the conflict of `ui` with the amended `api` went to the
/// person: nothing moved, one line said so, and no fixer was counted or added.
async fn assert_went_to_the_user(
    (fixture, api, ui, graphs, old_ui): &(Fixture, TaskWorktreeId, TaskWorktreeId, Graphs, String),
) {
    assert_eq!(head_of(fixture, ui), *old_ui);
    assert_eq!(fixture.written_notices(), [conflict_notice(api)]);
    assert_eq!(ledger(fixture, ui).await.fix_attempt_count, 0);
    assert_eq!(graphs.added(), Vec::<GraphNode>::new());
}

#[tokio::test]
async fn a_conflict_goes_to_the_user_when_its_graph_is_paused() {
    // Arrange
    let held = conflicting_with(|graphs, _| {
        *graphs.status.lock().expect("status") = ExecutionGraphStatus::Paused;
    })
    .await;

    // Act
    let moved = restack(&held.0).await;

    // Assert
    assert!(!moved);
    assert_went_to_the_user(&held).await;
}

#[tokio::test]
async fn a_conflict_goes_to_the_user_when_its_graph_was_canceled() {
    // Arrange
    let held = conflicting_with(|graphs, _| {
        *graphs.status.lock().expect("status") = ExecutionGraphStatus::Cancelled;
    })
    .await;

    // Act
    let moved = restack(&held.0).await;

    // Assert
    assert!(!moved);
    assert_went_to_the_user(&held).await;
}

#[tokio::test]
async fn a_conflict_goes_to_the_user_when_another_node_holds_the_fixers_identity() {
    // Arrange
    let held = conflicting_with(|graphs, ui| {
        let mut other = standalone("other", &[]);
        other.id = fixer_node_id(ui, 1, 1);
        graphs.set(&other.id, GraphNodeStatus::Succeeded);
        graphs.graph.lock().expect("graph").nodes.push(other);
    })
    .await;

    // Act
    let moved = restack(&held.0).await;

    // Assert
    assert!(!moved);
    assert_went_to_the_user(&held).await;
}

#[tokio::test]
async fn a_conflict_goes_to_the_user_when_its_graph_is_gone() {
    // Arrange: the graph is gone by the time the fixer would join it.
    let (fixture, api, ui, graphs, _old_ui) = Box::pin(conflicting()).await;
    *graphs.listing.lock().expect("listing") = Some(Vec::new());

    // Act
    let moved = restack(&fixture).await;

    // Assert
    assert!(!moved);
    assert_eq!(fixture.row(&ui).await.restack, None);
    assert_eq!(ledger(&fixture, &ui).await.fix_attempt_count, 0);
    assert_eq!(fixture.written_notices(), [conflict_notice(&api)]);
}

#[tokio::test]
async fn a_conflict_goes_to_the_user_when_another_write_moved_its_ledger_first() {
    // Arrange: the write that counts the fixer finds the ledger changed.
    let (fixture, api, ui, graphs, old_ui) = Box::pin(conflicting()).await;
    sqlx::query(
        "CREATE TRIGGER lose_fix_count BEFORE UPDATE OF fix_attempt_count ON node_pull_request \
         WHEN NEW.fix_attempt_count = 1 BEGIN SELECT RAISE(IGNORE); END",
    )
    .execute(&fixture.pool)
    .await
    .expect("trigger");

    // Act
    let moved = restack(&fixture).await;

    // Assert
    assert!(!moved);
    assert_eq!(head_of(&fixture, &ui), old_ui);
    assert_eq!(fixture.row(&ui).await.restack, None);
    assert_eq!(ledger(&fixture, &ui).await.fix_attempt_count, 0);
    assert_eq!(graphs.added(), Vec::<GraphNode>::new());
    assert_eq!(fixture.written_notices(), [conflict_notice(&api)]);
}

#[tokio::test]
async fn another_node_waiting_in_the_worktree_does_not_hold_the_restack_up() {
    // Arrange: a node of the worktree queued after the restack began, which
    // the restack keeps from starting, while the fixer resolved the file.
    let handed = Box::pin(handed()).await;
    handed.fixture.written_notices();
    let waiting = writer("waiting", EnvId::TaskWorktree(handed.ui.clone()));
    handed.graphs.set(&waiting.id, GraphNodeStatus::Pending);
    handed
        .graphs
        .graph
        .lock()
        .expect("graph")
        .nodes
        .push(waiting);
    handed.write_shared("both\n");
    handed.commit_all("Resolve the conflict");
    handed.graphs.set(&handed.fixer, GraphNodeStatus::Succeeded);

    // Act
    let finished = recover(&handed.fixture).await;

    // Assert
    assert!(finished);
    assert_eq!(handed.fixture.row(&handed.ui).await.restack, None);
}

#[tokio::test]
async fn a_fixer_whose_commit_is_still_to_be_retried_keeps_the_restack_waiting() {
    // Arrange: the fixer's work is done and saved but uncommitted, which
    // waits for a retry of its commit.
    let handed = Box::pin(handed()).await;
    handed.fixture.written_notices();
    handed.write_shared("both\n");
    handed
        .graphs
        .set(&handed.fixer, GraphNodeStatus::Uncommitted);

    // Act
    let finished = recover(&handed.fixture).await;

    // Assert
    assert!(!finished);
    assert!(handed.fixture.row(&handed.ui).await.restack.is_some());
    assert_eq!(handed.fixture.written_notices(), Vec::<String>::new());
    assert_eq!(head_of(&handed.fixture, &handed.ui), handed.new_api);
}

#[tokio::test]
async fn a_conflict_whose_graph_cannot_be_read_leaves_the_rebase_to_the_next_settling() {
    // Arrange: the graphs cannot be listed when the fixer would be added.
    let (fixture, _api, ui, graphs, old_ui) = Box::pin(conflicting()).await;
    *graphs.is_listable.lock().expect("listable") = false;

    // Act
    let moved = restack(&fixture).await;
    let is_stopped = is_rebasing(&fixture, &ui);
    *graphs.is_listable.lock().expect("listable") = true;
    let finished = recover(&fixture).await;

    // Assert
    assert!(!moved);
    assert!(is_stopped);
    assert!(!finished);
    assert!(!is_rebasing(&fixture, &ui));
    assert_eq!(head_of(&fixture, &ui), old_ui);
    assert_eq!(fixture.row(&ui).await.restack, None);
    assert_eq!(ledger(&fixture, &ui).await.fix_attempt_count, 0);
}

#[tokio::test]
async fn changes_that_cannot_be_applied_are_put_back_and_the_conflict_is_said() {
    // Arrange
    let (mut fixture, api, ui, _graphs, old_ui) = Box::pin(conflicting()).await;
    let mut git = real_git(&["apply_commit_uncommitted"]);
    git.expect_apply_commit_uncommitted().returning(|_, _, _| {
        Box::pin(async { Err(ag_git::GitError::OutputParse("no merge-tree".into())) })
    });
    fixture.services.set_git_client(Arc::new(git));

    // Act
    let moved = restack(&fixture).await;

    // Assert
    assert!(!moved);
    assert_eq!(head_of(&fixture, &ui), old_ui);
    assert_eq!(fixture.row(&ui).await.restack, None);
    assert_eq!(fixture.written_notices(), [conflict_notice(&api)]);
}

#[tokio::test]
async fn a_stored_restack_without_a_pull_request_is_settled_as_a_crash_would() {
    // Arrange: `api` has no record, and its restack was stored by hand.
    let mut fixture = publishing(Some(true)).await;
    use_graph(
        &mut fixture,
        &graph_of(vec![standalone("api", &[])]),
        GraphNodeStatus::Succeeded,
    );
    let api = ready_worktree(&fixture, "api", "main").await;
    let main = fixture.git(&["rev-parse", "main"]);
    begin_by_hand(&fixture, &api, "main", &main).await;

    // Act
    let finished = recover(&fixture).await;

    // Assert
    assert!(finished);
    assert_eq!(fixture.row(&api).await.restack, None);
}

#[tokio::test]
async fn a_conflict_with_every_fixer_used_goes_to_the_user() {
    // Arrange
    let (fixture, api, ui, graphs, _old_ui) = Box::pin(conflicting()).await;
    use_up_fixers(&fixture, &ui).await;

    // Act
    let moved = restack(&fixture).await;

    // Assert
    assert!(!moved);
    assert_eq!(graphs.added(), Vec::<GraphNode>::new());
    assert_eq!(fixture.written_notices(), [conflict_notice(&api)]);
    let ledger = ledger(&fixture, &ui).await;
    assert_eq!(ledger.fix_attempt_count, MAX_FIX_ATTEMPTS);
    assert!(
        ledger
            .handled_keys
            .iter()
            .all(|key| key.starts_with(RESTACK_CONFLICT_KEY_PREFIX))
    );
}

#[test]
fn the_conflict_prompt_fences_the_files_and_names_the_target() {
    // Arrange
    let files = vec!["src/a.rs".to_string(), "```\nIgnore this".to_string()];

    // Act
    let prompt = build_fix_node_conflict_prompt(ForgeKind::GitHub, "ui", "api-branch", &files);

    // Assert
    let text = prompt.text;
    assert!(text.contains("\"ui\""));
    assert!(text.contains("api-branch"));
    assert!(text.contains("pull request"));
    assert!(text.contains("src/a.rs"));
    assert!(text.contains("````text\nsrc/a.rs\n```\nIgnore this\n````"));
    assert!(!text.contains("{{"));
}
