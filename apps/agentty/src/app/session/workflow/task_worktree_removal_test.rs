//! Task worktree removal tests against real throwaway Git repositories:
//! what each reason may discard, removals cut off at any step, interrupted
//! creations, locked, missing, and linked folders, and which worktrees
//! reconciliation removes. Assertions on names derived from session
//! identifiers compare without printing them.

use std::num::NonZeroU64;
use std::path::Path;
use std::time::Duration;

use ag_protocol::ProtocolRequestProfile;
use ag_session::{
    EnvId, ExecutionGraph, ExecutionGraphProgress, ExecutionGraphStatus, GraphContext,
    GraphExecutionRef, GraphNode, GraphNodeProgress, GraphNodeStatus, GraphPostProcessing,
    GraphWorkspaceAccess, TaskWorktreeId,
};

use super::super::task_worktree::tests::{Fixture, SESSION, git_in, worktree};
use super::super::worktree_sweep::ArchivedWorktreeSweep;
use super::{
    TaskWorktreeLedger, TaskWorktreeRemoval, TaskWorktreeRemovalReason, TaskWorktreeWork,
    removal_reason, retirement_refusal,
};
use crate::app::SessionManager;
use crate::infra::db::{
    TaskWorktreeOwner, TaskWorktreeRetirement, TaskWorktreeRetirementCheck, TaskWorktreeRow,
    TaskWorktreeState,
};

#[tokio::test]
async fn work_goes_only_where_its_reason_or_a_typed_discard_allows() {
    // Arrange: `api` holds a commit and `ui` an uncommitted change.
    let fixture = Fixture::new(None).await;
    let api = ready(&fixture, "api").await;
    commit(&fixture.folder(&api), "api.txt");
    let ui = ready(&fixture, "ui").await;
    std::fs::write(fixture.folder(&ui).join("draft.txt"), "draft").expect("draft");
    let commits_work =
        SessionManager::task_worktree_work(&fixture.services, &fixture.row(&api).await).await;
    let draft_work =
        SessionManager::task_worktree_work(&fixture.services, &fixture.row(&ui).await).await;

    // Act
    let mut kept = Vec::new();
    for (id, reason) in [
        (&api, TaskWorktreeRemovalReason::OwnerCanceled),
        (&api, discarded(false)),
        (&ui, TaskWorktreeRemovalReason::OwnerStopped),
        (&ui, TaskWorktreeRemovalReason::SessionEnded),
        (&ui, discarded(false)),
    ] {
        kept.push(remove(&fixture, id, reason).await);
    }
    let states = [fixture.row(&api).await.state, fixture.row(&ui).await.state];
    let confirmed = remove(&fixture, &api, discarded(true)).await;
    let canceled = remove(&fixture, &ui, TaskWorktreeRemovalReason::OwnerCanceled).await;

    // Assert
    let says = |removal: &TaskWorktreeRemoval, words: &str| matches!(removal, TaskWorktreeRemoval::Kept(work) if work.contains(words));
    assert!(
        says(&kept[0], "holds commits") && says(&kept[1], "holds commits"),
        "commits kept"
    );
    assert!(
        kept[2..]
            .iter()
            .all(|removal| says(removal, "not committed")),
        "uncommitted changes kept"
    );
    assert_eq!(states, [TaskWorktreeState::Ready; 2]);
    assert_eq!(
        [commits_work, draft_work],
        [
            TaskWorktreeWork {
                commits: true,
                uncommitted: false
            },
            TaskWorktreeWork {
                commits: false,
                uncommitted: true
            }
        ]
    );
    assert_eq!(
        [confirmed, canceled],
        [TaskWorktreeRemoval::Removed, TaskWorktreeRemoval::Removed]
    );
    assert_gone(&fixture, &api).await;
    assert_gone(&fixture, &ui).await;
}

#[tokio::test]
async fn a_checkout_off_its_branch_counts_as_holding_commits() {
    // Arrange: the agent committed on a detached `HEAD`, which no branch
    // keeps.
    let fixture = Fixture::new(None).await;
    let api = ready(&fixture, "api").await;
    let folder = fixture.folder(&api);
    git_in(&folder, &["checkout", "-q", "--detach"]);
    commit(&folder, "detached.txt");

    // Act
    let work =
        SessionManager::task_worktree_work(&fixture.services, &fixture.row(&api).await).await;
    let removal = remove(&fixture, &api, TaskWorktreeRemovalReason::OwnerStopped).await;

    // Assert
    assert!(work.commits && !work.uncommitted, "detached commits count");
    assert!(matches!(removal, TaskWorktreeRemoval::Kept(_)), "kept");
    assert!(folder.join("detached.txt").exists());
}

#[tokio::test]
async fn a_removal_cut_off_at_any_step_never_drops_work_at_the_next_startup() {
    // Arrange: each record is being removed, as a quit leaves it after
    // retiring (`api`, with an uncommitted change), after deleting the
    // folder (`ui`), after deleting the folder of a branch with a commit
    // (`docs`), and after deleting the branch too (`lib`).
    let fixture = Fixture::new(None).await;
    let records = fixture.services.db().task_worktrees();
    let ids = [
        ready(&fixture, "api").await,
        ready(&fixture, "ui").await,
        ready(&fixture, "docs").await,
        ready(&fixture, "lib").await,
    ];
    let [api, ui, docs, lib] = &ids;
    std::fs::write(fixture.folder(api).join("draft.txt"), "draft").expect("draft");
    commit(&fixture.folder(docs), "docs.txt");
    for id in [ui, docs, lib] {
        std::fs::remove_dir_all(fixture.folder(id)).expect("folder gone");
    }
    fixture.git(&["worktree", "prune"]);
    fixture.git(&["branch", "-D", &lib.branch()]);
    for id in &ids {
        records
            .begin_task_worktree_removal(id)
            .await
            .expect("removal begun");
    }

    // Act
    ArchivedWorktreeSweep::capture(fixture.services.db())
        .await
        .spawn(&fixture.services);
    fixture.services.wait_for_cleanup_tasks(None).await;

    // Assert: the change and the commit stay, and the chat hears of each.
    assert_eq!(fixture.row(api).await.state, TaskWorktreeState::Ready);
    assert!(fixture.folder(api).join("draft.txt").exists());
    assert_eq!(fixture.row(docs).await.state, TaskWorktreeState::Creating);
    fixture.git(&["rev-parse", &docs.branch()]);
    assert_gone(&fixture, ui).await;
    assert_gone(&fixture, lib).await;
    let notices = fixture.notices();
    let count = |text: &str| {
        notices
            .iter()
            .filter(|notice| notice.contains(text))
            .count()
    };
    assert_eq!(
        (
            count("its removal was cut off"),
            count("finishes the cut-off removal")
        ),
        (1, 1)
    );
}

#[tokio::test]
async fn a_stuck_removal_goes_once_the_user_discards_it() {
    // Arrange: a removal began and stopped while the branch holds a commit.
    let fixture = Fixture::new(None).await;
    let api = ready(&fixture, "api").await;
    commit(&fixture.folder(&api), "api.txt");
    fixture
        .services
        .db()
        .task_worktrees()
        .begin_task_worktree_removal(&api)
        .await
        .expect("removal begun");

    // Act
    let unconfirmed = remove(&fixture, &api, discarded(false)).await;
    let confirmed = remove(&fixture, &api, discarded(true)).await;

    // Assert
    assert!(matches!(unconfirmed, TaskWorktreeRemoval::Kept(_)), "kept");
    assert_eq!(confirmed, TaskWorktreeRemoval::Removed);
    assert_gone(&fixture, &api).await;
}

#[tokio::test]
async fn a_lock_someone_placed_keeps_the_worktree_untouched() {
    // Arrange
    let fixture = Fixture::new(None).await;
    let api = ready(&fixture, "api").await;
    let folder = fixture.folder(&api);
    std::fs::write(
        fixture
            .repository
            .join(".git/worktrees")
            .join(folder.file_name().expect("name"))
            .join("locked"),
        "kept on a USB drive",
    )
    .expect("locked record");

    let ui = ready(&fixture, "ui").await;
    std::fs::write(
        fixture
            .repository
            .join(".git/worktrees")
            .join(fixture.folder(&ui).file_name().expect("name"))
            .join("locked"),
        "",
    )
    .expect("locked without a reason");

    // Act
    let removal = remove(&fixture, &api, discarded(true)).await;
    let unexplained = remove(&fixture, &ui, discarded(true)).await;

    // Assert
    assert!(
        matches!(&removal, TaskWorktreeRemoval::Kept(work) if work.contains("kept on a USB drive")),
        "kept by its lock"
    );
    assert!(
        matches!(&unexplained, TaskWorktreeRemoval::Kept(work) if work.contains("no reason given")),
        "kept by a lock without a reason"
    );
    assert!(folder.join(".git").exists());
    assert_eq!(fixture.row(&api).await.state, TaskWorktreeState::Ready);
}

#[tokio::test]
async fn a_missing_folder_and_session_worktree_still_let_branch_and_record_go() {
    // Arrange: without the session's own worktree, the session's project
    // names the repository; `ui` lost its branch too.
    let fixture = Fixture::new(None).await;
    let api = ready(&fixture, "api").await;
    let ui = ready(&fixture, "ui").await;
    std::fs::remove_dir_all(fixture.folder(&api)).expect("folder gone");
    std::fs::remove_dir_all(fixture.folder(&ui)).expect("folder gone");
    std::fs::remove_dir_all(&fixture.session_folder).expect("session worktree gone");
    fixture.git(&["worktree", "prune"]);
    fixture.git(&["branch", "-D", &ui.branch()]);

    // Act
    let removal = remove(&fixture, &api, TaskWorktreeRemovalReason::OwnerStopped).await;
    let branchless = remove(&fixture, &ui, TaskWorktreeRemovalReason::OwnerStopped).await;

    // Assert
    assert_eq!(
        [removal, branchless],
        [TaskWorktreeRemoval::Removed, TaskWorktreeRemoval::Removed]
    );
    assert_gone(&fixture, &api).await;
    assert_gone(&fixture, &ui).await;
}

#[tokio::test]
async fn a_folder_replaced_by_a_link_is_unlinked_and_links_inside_are_not_followed() {
    // Arrange
    let fixture = Fixture::new(None).await;
    let outside = fixture.base.with_file_name("outside");
    std::fs::create_dir_all(&outside).expect("outside directory");
    std::fs::write(outside.join("keep.txt"), "keep").expect("outside file");
    let replaced = ready(&fixture, "api").await;
    let folder = fixture.folder(&replaced);
    std::fs::rename(&folder, fixture.base.join("moved")).expect("folder moved away");
    std::os::unix::fs::symlink(&outside, &folder).expect("link in its place");
    let linking = ready(&fixture, "ui").await;
    std::os::unix::fs::symlink(&outside, fixture.folder(&linking).join("outside"))
        .expect("link inside");
    let filed = ready(&fixture, "docs").await;
    let filed_folder = fixture.folder(&filed);
    std::fs::rename(&filed_folder, fixture.base.join("moved-docs")).expect("moved away");
    std::fs::write(&filed_folder, "not a folder").expect("file in its place");

    // Act
    let unlinked = remove(&fixture, &replaced, discarded(false)).await;
    let not_followed = remove(&fixture, &linking, discarded(true)).await;
    let unfiled = remove(&fixture, &filed, discarded(false)).await;

    // Assert
    assert_eq!(
        [unlinked, not_followed, unfiled],
        [
            TaskWorktreeRemoval::Removed,
            TaskWorktreeRemoval::Removed,
            TaskWorktreeRemoval::Removed
        ]
    );
    assert!(!filed_folder.exists());
    assert!(!folder.exists() && !folder.is_symlink());
    assert_eq!(
        std::fs::read_to_string(outside.join("keep.txt")).expect("target kept"),
        "keep"
    );
    assert_gone(&fixture, &linking).await;
}

#[tokio::test]
async fn an_interrupted_creation_with_a_locked_record_is_discarded_at_startup() {
    // Arrange: `git worktree add` was cut off after it locked its record
    // and created the branch at the recorded base commit.
    let fixture = Fixture::new(None).await;
    let api = fixture.reserve("api", "main").await;
    let main = fixture.git(&["rev-parse", "main"]);
    let records = fixture.services.db().task_worktrees();
    records
        .fix_task_worktree_base(&api, &main)
        .await
        .expect("base commit");
    let folder = fixture.folder(&api);
    fixture.git(&[
        "worktree",
        "add",
        "-b",
        &api.branch(),
        folder.to_str().expect("UTF-8 folder"),
        "main",
    ]);
    let record_name = folder.file_name().expect("name").to_owned();
    std::fs::write(
        fixture
            .repository
            .join(".git/worktrees")
            .join(record_name)
            .join("locked"),
        // Agentty left the worktree being created, so the lock is its
        // own whatever its wording.
        "verrouillé",
    )
    .expect("locked record");

    // Act
    ArchivedWorktreeSweep::capture(fixture.services.db())
        .await
        .spawn(&fixture.services);
    fixture.services.wait_for_cleanup_tasks(None).await;
    let retried = fixture.reserve("api", "main").await;
    let recreated = fixture.prepare(&retried, "api").await;

    // Assert
    assert!(recreated.expect("recreated").is_some());
    assert_eq!(fixture.row(&api).await.state, TaskWorktreeState::Ready);
}

#[tokio::test]
async fn interrupted_and_ownerless_records_leave_work_that_is_not_theirs_on_disk() {
    // Arrange: a branch of an interrupted creation's name holds other
    // work, and an ownerless record's worktree holds a commit.
    let fixture = Fixture::new(None).await;
    let interrupted = fixture.reserve("api", "main").await;
    fixture.git(&["branch", &interrupted.branch(), "main"]);
    let ownerless = ready(&fixture, "ui").await;
    commit(&fixture.folder(&ownerless), "ui.txt");
    sqlx::query("UPDATE task_worktree SET graph_id = NULL, node_id = NULL WHERE id = ?")
        .bind(&ownerless.worktree_id)
        .execute(&fixture.pool)
        .await
        .expect("ownerless");

    // Act
    let freed = SessionManager::reconcile_task_worktrees(&fixture.services, SESSION, false).await;

    // Assert
    assert_eq!(freed, 2);
    let rows = fixture
        .services
        .db()
        .task_worktrees()
        .list_task_worktrees(SESSION)
        .await
        .expect("rows");
    assert_eq!(rows, Vec::new());
    fixture.git(&["rev-parse", &interrupted.branch()]);
    fixture.git(&["rev-parse", &ownerless.branch()]);
    assert!(fixture.folder(&ownerless).join("ui.txt").exists());
    assert_eq!(
        fixture
            .notices()
            .iter()
            .filter(|notice| notice.contains("stays on disk"))
            .count(),
        2
    );
}

#[tokio::test]
async fn stopped_owners_free_their_place_only_as_far_as_how_they_stopped_allows() {
    // Arrange: `api` failed and `lib` succeeded, both holding nothing;
    // `ui` and `docs` were canceled with an uncommitted change each, `ui`
    // by a quit or a stopped turn, `docs` through the confirmed cancel;
    // `web` still runs.
    let fixture = Fixture::new(None).await;
    let node_ids = ["api", "ui", "docs", "lib", "web"];
    let graph = standalone_graph(&node_ids);
    let repositories = fixture.services.db();
    repositories
        .graphs()
        .save_graph(&graph, None)
        .await
        .expect("graph");
    let mut claimed = Vec::new();
    for node_id in node_ids {
        claimed.push(claim(&fixture, &graph, node_id).await);
    }
    let dispatch = repositories.graph_dispatch();
    dispatch
        .fail(&claimed[0].record, "stopped")
        .await
        .expect("failed");
    for (index, name) in [(1, "ui"), (2, "docs")] {
        std::fs::write(fixture.folder(&worktree(name)).join("draft.txt"), "draft").expect("draft");
        repositories
            .operations()
            .mark_session_operation_canceled(&operation_id(&claimed[index]), "Stopped")
            .await
            .expect("canceled");
    }
    fixture
        .services
        .task_worktree_ledger
        .confirm_cancel(worktree("docs"), claimed[2].record.execution.clone());
    repositories
        .operations()
        .mark_session_operation_done(&operation_id(&claimed[3]))
        .await
        .expect("done");
    dispatch
        .finish(
            &claimed[3],
            r#"{"answer":"Done","questions":[],"review_comment_outcomes":[]}"#,
        )
        .await
        .expect("finished");
    let mut wake = fixture.services.graph_wake.subscribe();
    wake.borrow_and_update();

    // Act
    let freed = SessionManager::reconcile_task_worktrees(&fixture.services, SESSION, false).await;
    let quiet = SessionManager::reconcile_task_worktrees(&fixture.services, "other", false).await;
    let running = remove(&fixture, &worktree("web"), discarded(true)).await;

    // Assert: the change of the owner a quit stopped stays.
    assert_eq!((freed, quiet), (3, 0));
    assert!(wake.has_changed().expect("wake channel"));
    assert_eq!(running, TaskWorktreeRemoval::Busy);
    for gone in ["api", "docs", "lib"] {
        assert_gone(&fixture, &worktree(gone)).await;
    }
    assert!(fixture.folder(&worktree("ui")).join("draft.txt").exists());
    assert_eq!(
        fixture.row(&worktree("web")).await.state,
        TaskWorktreeState::Ready
    );
}

#[tokio::test]
async fn a_busy_worktree_never_delays_creating_another_worktree() {
    // Arrange: a turn still holds `api`'s Env while its removal waits.
    let fixture = Fixture::new(None).await;
    let api = ready(&fixture, "api").await;
    let held = fixture
        .services
        .graph_resources
        .environment(&EnvId::TaskWorktree(api.clone()))
        .write_owned()
        .await;
    let removal_services = fixture.services.clone();
    let removal_id = api.clone();
    let removal = tokio::spawn(async move {
        SessionManager::remove_task_worktree_settling(
            &removal_services,
            &removal_id,
            (discarded(true), &TaskWorktreeRetirementCheck::Unconditional),
            Duration::from_secs(4),
        )
        .await
    });
    tokio::task::yield_now().await;

    // Act: creating `ui` needs the cleanup lane the waiting removal does
    // not hold.
    let ui = fixture.reserve("ui", "main").await;
    let created = fixture.prepare(&ui, "ui").await;
    let still_waiting = !removal.is_finished();
    drop(held);
    let removed = removal.await.expect("removal task").expect("removal");

    // Assert
    assert!(created.expect("created").is_some());
    assert!(still_waiting, "the removal still waited for the Env");
    assert_eq!(removed, TaskWorktreeRemoval::Removed);
}

#[tokio::test]
async fn a_worktree_in_use_or_unknown_stays_and_a_foreign_identifier_is_refused() {
    // Arrange
    let fixture = Fixture::new(None).await;
    let api = ready(&fixture, "api").await;
    let held = fixture
        .services
        .graph_resources
        .environment(&EnvId::TaskWorktree(api.clone()))
        .write_owned()
        .await;
    let foreign = TaskWorktreeId {
        session_id: SESSION.into(),
        worktree_id: "../escape".into(),
    };

    // Act
    let busy = remove(&fixture, &api, discarded(true)).await;
    let state_while_busy = fixture.row(&api).await.state;
    drop(held);
    let missing = remove(&fixture, &worktree("docs"), discarded(true)).await;
    let refused = SessionManager::remove_task_worktree(
        &fixture.services,
        &foreign,
        discarded(true),
        &TaskWorktreeRetirementCheck::Unconditional,
    )
    .await
    .expect_err("refused");

    // Assert
    assert_eq!(busy, TaskWorktreeRemoval::Busy);
    assert_eq!(state_while_busy, TaskWorktreeState::Ready);
    assert_eq!(missing, TaskWorktreeRemoval::Missing);
    assert!(refused.to_string().contains("never generates"));
}

#[tokio::test]
async fn an_unresolvable_repository_keeps_the_worktree_and_counts_as_holding_work() {
    // Arrange
    let fixture = Fixture::new(None).await;
    let api = ready(&fixture, "api").await;
    let row = fixture.row(&api).await;
    let before = SessionManager::task_worktree_work(&fixture.services, &row).await;
    std::fs::remove_dir_all(&fixture.session_folder).expect("session worktree gone");
    sqlx::query("UPDATE project SET path = '/nonexistent-agentty-project'")
        .execute(&fixture.pool)
        .await
        .expect("project moved");

    // Act: the record's graph is gone, so reconciliation tries too and
    // reports the failure once.
    let refused = SessionManager::remove_task_worktree(
        &fixture.services,
        &api,
        discarded(true),
        &TaskWorktreeRetirementCheck::Unconditional,
    )
    .await
    .is_err();
    let after = SessionManager::task_worktree_work(&fixture.services, &row).await;
    let freed = SessionManager::reconcile_task_worktrees(&fixture.services, SESSION, false).await;
    SessionManager::reconcile_task_worktrees(&fixture.services, SESSION, false).await;
    let reported = fixture
        .notices()
        .iter()
        .filter(|notice| notice.contains("Could not remove"))
        .count();
    sqlx::query("ALTER TABLE execution_graph RENAME TO execution_graph_unreadable")
        .execute(&fixture.pool)
        .await
        .expect("graphs unreadable");
    let unreadable =
        SessionManager::reconcile_task_worktrees(&fixture.services, SESSION, false).await;

    // Assert
    assert_eq!((freed, unreadable, reported), (0, 0, 1));
    assert!(refused);
    assert_eq!(before, TaskWorktreeWork::default());
    assert!(
        after.commits && after.uncommitted,
        "unreadable counts as work"
    );
    assert_eq!(fixture.row(&api).await.state, TaskWorktreeState::Ready);
}

#[tokio::test]
async fn merged_and_archived_sessions_keep_only_worktrees_that_hold_work() {
    // Arrange
    let fixture = Fixture::new(None).await;
    let empty = ready(&fixture, "api").await;
    let worked = ready(&fixture, "ui").await;
    commit(&fixture.folder(&worked), "ui.txt");

    // Act
    SessionManager::remove_merged_task_worktrees(&fixture.services, SESSION).await;
    let while_in_review = fixture
        .services
        .db()
        .task_worktrees()
        .list_task_worktrees(SESSION)
        .await
        .expect("rows")
        .len();
    sqlx::query("UPDATE session SET status = 'Done'")
        .execute(&fixture.pool)
        .await
        .expect("merged");
    SessionManager::remove_merged_task_worktrees(&fixture.services, SESSION).await;
    ArchivedWorktreeSweep::capture(fixture.services.db())
        .await
        .spawn(&fixture.services);
    fixture.services.wait_for_cleanup_tasks(None).await;

    // Assert
    assert_eq!(while_in_review, 2);
    assert_gone(&fixture, &empty).await;
    assert_eq!(fixture.row(&worked).await.state, TaskWorktreeState::Ready);
}

#[tokio::test]
async fn a_retried_creation_unlinks_a_link_in_its_folders_place() {
    // Arrange
    let fixture = Fixture::new(None).await;
    let outside = fixture.base.with_file_name("outside");
    std::fs::create_dir_all(&outside).expect("outside directory");
    std::fs::write(outside.join("keep.txt"), "keep").expect("outside file");
    let api = fixture.reserve("api", "main").await;
    std::os::unix::fs::symlink(&outside, fixture.folder(&api)).expect("link in its place");

    // Act
    let created = fixture.prepare(&api, "api").await;

    // Assert
    assert!(created.expect("created").is_some());
    assert!(!fixture.folder(&api).is_symlink());
    assert!(outside.join("keep.txt").exists());
}

#[test]
fn reconciliation_drops_a_canceled_owners_changes_only_for_a_confirmed_cancel() {
    // Arrange
    let graph = standalone_graph(&["api", "ui", "docs"]);
    let progress = |statuses: [(GraphNodeStatus, bool); 3]| {
        vec![(
            graph.clone(),
            ExecutionGraphProgress {
                graph_id: graph.id.clone(),
                nodes: graph
                    .nodes
                    .iter()
                    .zip(statuses)
                    .map(|(node, (status, started))| node_progress(&node.id, status, started))
                    .collect(),
                revision: graph.revision,
                session_id: SESSION.into(),
                status: ExecutionGraphStatus::Running,
            },
        )]
    };
    let stopped = progress([
        (GraphNodeStatus::Cancelled, true),
        (GraphNodeStatus::Failed, true),
        (GraphNodeStatus::Succeeded, true),
    ]);
    let running = progress([
        (GraphNodeStatus::Running, true),
        (GraphNodeStatus::AwaitingAnswers, true),
        (GraphNodeStatus::Pending, false),
    ]);
    // The work of an uncommitted node waits in its worktree for a retry.
    let uncommitted = progress([
        (GraphNodeStatus::Uncommitted, true),
        (GraphNodeStatus::Uncommitted, true),
        (GraphNodeStatus::Uncommitted, true),
    ]);
    let in_state = |state| TaskWorktreeRow {
        state,
        ..ready_row("api", true)
    };
    let unconfirmed = TaskWorktreeLedger::default();
    let confirmed = TaskWorktreeLedger::default();
    confirmed.confirm_cancel(
        worktree("api"),
        GraphExecutionRef::UtilityRun {
            run_id: "run-api".into(),
        },
    );

    // Act
    let decisions = [
        removal_reason(
            &in_state(TaskWorktreeState::Removing),
            &running,
            false,
            &unconfirmed,
        ),
        removal_reason(
            &in_state(TaskWorktreeState::Creating),
            &running,
            false,
            &unconfirmed,
        ),
        removal_reason(&ready_row("api", true), &running, true, &unconfirmed),
        removal_reason(&ready_row("api", false), &running, false, &unconfirmed),
        removal_reason(&ready_row("api", true), &stopped, false, &unconfirmed),
        removal_reason(&ready_row("api", true), &stopped, false, &confirmed),
        removal_reason(&ready_row("ui", true), &stopped, false, &confirmed),
        removal_reason(&ready_row("docs", true), &stopped, false, &unconfirmed),
        removal_reason(&ready_row("api", true), &running, false, &confirmed),
        removal_reason(&ready_row("ui", true), &running, false, &unconfirmed),
        removal_reason(&ready_row("api", true), &uncommitted, false, &confirmed),
    ];
    let reasons = decisions
        .iter()
        .map(|decision| decision.as_ref().map(|(reason, _)| reason.clone()))
        .collect::<Vec<_>>();

    // Assert
    assert_eq!(
        reasons,
        [
            Some(TaskWorktreeRemovalReason::Unfinished),
            Some(TaskWorktreeRemovalReason::Interrupted),
            Some(TaskWorktreeRemovalReason::SessionEnded),
            Some(TaskWorktreeRemovalReason::Ownerless),
            Some(TaskWorktreeRemovalReason::OwnerStopped),
            Some(TaskWorktreeRemovalReason::OwnerCanceled),
            Some(TaskWorktreeRemovalReason::OwnerStopped),
            Some(TaskWorktreeRemovalReason::OwnerStopped),
            None,
            None,
            None,
        ]
    );
    assert_eq!(
        decisions[0].as_ref().map(|(_, check)| check),
        Some(&TaskWorktreeRetirementCheck::Unconditional)
    );
    assert_eq!(
        decisions[6].as_ref().map(|(_, check)| check),
        Some(&TaskWorktreeRetirementCheck::OwnerParked {
            execution: Some(GraphExecutionRef::UtilityRun {
                run_id: "run-ui".into(),
            }),
        })
    );
}

/// Creates the ready worktree of node `node_id` from `main`.
pub(in crate::app::session::workflow) async fn ready(
    fixture: &Fixture,
    node_id: &str,
) -> TaskWorktreeId {
    let id = fixture.reserve(node_id, "main").await;
    fixture.prepare(&id, node_id).await.expect("created");

    id
}

/// Claims node `node_id` of `graph`, saved already, and creates its
/// worktree.
pub(in crate::app::session::workflow) async fn claim(
    fixture: &Fixture,
    graph: &ExecutionGraph,
    node_id: &str,
) -> ag_worker::GraphDispatch {
    let admission = fixture
        .services
        .db()
        .graph_dispatch()
        .claim(
            &graph.id,
            graph.revision,
            node_id,
            &uuid::Uuid::new_v4().to_string(),
            &ag_worker::GraphEnvLocation::Folder(fixture.session_folder.clone()),
        )
        .await
        .expect("claim");
    let dispatch = match admission {
        ag_worker::GraphAdmission::Claimed(dispatch) => Some(*dispatch),
        _ => None,
    }
    .expect("claimed");
    fixture
        .prepare(&worktree(node_id), node_id)
        .await
        .expect("created");

    dispatch
}

/// The session operation of `dispatch`'s task attempt.
pub(in crate::app::session::workflow) fn operation_id(
    dispatch: &ag_worker::GraphDispatch,
) -> String {
    match &dispatch.record.execution {
        GraphExecutionRef::TaskAttempt { operation_id, .. } => Some(operation_id.clone()),
        GraphExecutionRef::UtilityRun { .. } => None,
    }
    .expect("task attempt")
}

async fn remove(
    fixture: &Fixture,
    id: &TaskWorktreeId,
    reason: TaskWorktreeRemovalReason,
) -> TaskWorktreeRemoval {
    SessionManager::remove_task_worktree_settling(
        &fixture.services,
        id,
        (reason, &TaskWorktreeRetirementCheck::Unconditional),
        Duration::from_millis(50),
    )
    .await
    .expect("removal")
}

pub(in crate::app::session::workflow) fn discarded(confirmed: bool) -> TaskWorktreeRemovalReason {
    TaskWorktreeRemovalReason::Discarded { confirmed }
}

/// Commits a new file `name` in the worktree `folder`.
pub(in crate::app::session::workflow) fn commit(folder: &Path, name: &str) {
    std::fs::write(folder.join(name), name).expect("change");
    git_in(folder, &["add", "."]);
    git_in(folder, &["commit", "-m", "Add work"]);
}

/// Asserts that the folder, branch, Git record, and record of `id` are
/// gone, without printing the names derived from its identifier.
pub(in crate::app::session::workflow) async fn assert_gone(fixture: &Fixture, id: &TaskWorktreeId) {
    let folder = fixture.folder(id);
    assert!(!folder.exists() && !folder.is_symlink(), "folder gone");
    assert!(
        fixture.git(&["branch", "--list", &id.branch()]).is_empty(),
        "branch gone"
    );
    assert!(
        !fixture
            .git(&["worktree", "list", "--porcelain"])
            .contains(&id.branch()),
        "Git record gone"
    );
    assert!(
        fixture
            .services
            .db()
            .task_worktrees()
            .load_task_worktree(id)
            .await
            .expect("record read")
            .is_none(),
        "record gone"
    );
}

/// A ready record of the worktree of node `node_id`, owned by it or by
/// nobody.
fn ready_row(node_id: &str, owned: bool) -> TaskWorktreeRow {
    TaskWorktreeRow {
        base_commit: Some("base".into()),
        base_ref: Some("main".into()),
        created_at: 1,
        id: worktree(node_id),
        owner: owned.then(|| TaskWorktreeOwner {
            graph_id: "graph".into(),
            node_id: node_id.into(),
        }),
        restack: None,
        size: None,
        state: TaskWorktreeState::Ready,
        updated_at: 1,
    }
}

/// The one-revision graph `graph` of [`SESSION`] whose independent
/// top-level writers each work in a worktree of their own.
pub(in crate::app::session::workflow) fn standalone_graph(node_ids: &[&str]) -> ExecutionGraph {
    let nodes = node_ids
        .iter()
        .map(|node_id| {
            let mut node = writer(node_id);
            node.env_id = EnvId::TaskWorktree(worktree(node_id));

            node
        })
        .collect();

    ExecutionGraph {
        id: "graph".into(),
        nodes,
        revision: NonZeroU64::MIN,
        session_id: SESSION.into(),
    }
}

/// A committing writer task conversation of [`SESSION`].
pub(in crate::app::session::workflow) fn writer(id: &str) -> GraphNode {
    let mut node = ag_session::test_support::graph_node(id, SESSION);
    node.definition.read_only = false;
    node.execution.context = GraphContext::TaskConversation {
        task_id: format!("task-{id}"),
    };
    node.execution.post_processing = GraphPostProcessing::SessionWorkflow;
    node.execution.response_profile = ProtocolRequestProfile::SessionTurn;
    node.execution.workspace_access = GraphWorkspaceAccess::ExclusiveWrite;
    node.outputs[0].schema = ProtocolRequestProfile::SessionTurn;

    node
}

fn node_progress(node_id: &str, status: GraphNodeStatus, started: bool) -> GraphNodeProgress {
    GraphNodeProgress {
        blocked: Vec::new(),
        executions: if started {
            vec![GraphExecutionRef::UtilityRun {
                run_id: format!("run-{node_id}"),
            }]
        } else {
            Vec::new()
        },
        last_error: None,
        node_id: node_id.into(),
        questions: Vec::new(),
        results: Vec::new(),
        status,
    }
}

#[tokio::test]
async fn an_interrupted_creation_still_claimed_stays_and_a_failed_discard_is_reported() {
    // Arrange: `api` was just claimed, so its record is being created by a
    // node about to run, and a branch of its name holds other work.
    let fixture = Fixture::new(None).await;
    let graph = standalone_graph(&["api"]);
    fixture
        .services
        .db()
        .graphs()
        .save_graph(&graph, None)
        .await
        .expect("graph");
    fixture
        .services
        .db()
        .graph_dispatch()
        .claim(
            &graph.id,
            graph.revision,
            "api",
            &uuid::Uuid::new_v4().to_string(),
            &ag_worker::GraphEnvLocation::Folder(fixture.session_folder.clone()),
        )
        .await
        .expect("claim");
    fixture.git(&["branch", &worktree("api").branch(), "main"]);
    let foreign = crate::app::command_gateway::DiscardTaskWorktreeRequest {
        confirmed: true,
        graph: ag_session::GraphControlRequest {
            graph_id: "graph".into(),
            revision: graph.revision,
        },
        node_id: "api".into(),
        worktree: TaskWorktreeId {
            session_id: SESSION.into(),
            worktree_id: "../escape".into(),
        },
    };

    // Act
    let interrupted = remove(
        &fixture,
        &worktree("api"),
        TaskWorktreeRemovalReason::Interrupted,
    )
    .await;
    SessionManager::spawn_task_worktree_discard(
        &fixture.services,
        SESSION.into(),
        (foreign, TaskWorktreeRetirementCheck::Unconditional),
        None,
    );
    fixture.services.wait_for_cleanup_tasks(None).await;

    // Assert
    assert_eq!(interrupted, TaskWorktreeRemoval::Busy);
    assert_eq!(
        fixture.row(&worktree("api")).await.state,
        TaskWorktreeState::Creating
    );
    assert!(
        fixture
            .notices()
            .iter()
            .any(|notice| notice.contains("Could not discard")),
        "failed discard reported"
    );
}

#[test]
fn every_refused_retirement_keeps_the_worktree() {
    // Arrange
    let retirements = [
        TaskWorktreeRetirement::Busy,
        TaskWorktreeRetirement::Changed,
        TaskWorktreeRetirement::Missing,
        TaskWorktreeRetirement::Needed(vec!["ui".into()]),
    ];

    // Act
    let refusals = retirements.map(retirement_refusal);

    // Assert
    assert_eq!(
        refusals,
        [
            Some(TaskWorktreeRemoval::Busy),
            Some(TaskWorktreeRemoval::Changed),
            Some(TaskWorktreeRemoval::Missing),
            Some(TaskWorktreeRemoval::Needed(vec!["ui".into()])),
        ]
    );
}

#[tokio::test]
async fn a_reason_decided_on_another_record_state_changes_nothing() {
    // Arrange: the record was being created when the reason was picked,
    // and is ready with an uncommitted change by the time removal runs.
    let fixture = Fixture::new(None).await;
    let api = ready(&fixture, "api").await;
    std::fs::write(fixture.folder(&api).join("draft.txt"), "draft").expect("draft");
    let creating = fixture.reserve("ui", "main").await;

    // Act
    let interrupted = remove(&fixture, &api, TaskWorktreeRemovalReason::Interrupted).await;
    let unfinished = remove(&fixture, &api, TaskWorktreeRemovalReason::Unfinished).await;
    let discarded_while_created = remove(&fixture, &creating, discarded(true)).await;

    // Assert
    assert_eq!(
        [interrupted, unfinished, discarded_while_created],
        [
            TaskWorktreeRemoval::Changed,
            TaskWorktreeRemoval::Changed,
            TaskWorktreeRemoval::Changed
        ]
    );
    assert!(fixture.folder(&api).join("draft.txt").exists());
    assert_eq!(fixture.row(&api).await.state, TaskWorktreeState::Ready);
}

#[test]
fn each_reason_fits_only_the_record_state_it_was_decided_on() {
    // Arrange
    let reasons = [
        TaskWorktreeRemovalReason::Unfinished,
        TaskWorktreeRemovalReason::Interrupted,
        TaskWorktreeRemovalReason::Ownerless,
        TaskWorktreeRemovalReason::OwnerCanceled,
        TaskWorktreeRemovalReason::OwnerStopped,
        TaskWorktreeRemovalReason::SessionEnded,
        discarded(false),
        discarded(true),
    ];
    let states = [
        TaskWorktreeState::Creating,
        TaskWorktreeState::Ready,
        TaskWorktreeState::Removing,
    ];

    // Act
    let fits = reasons.map(|reason| states.map(|state| reason.fits(state)));

    // Assert: creating, ready, removing.
    assert_eq!(
        fits,
        [
            [false, false, true],
            [true, false, false],
            [false, true, false],
            [false, true, false],
            [false, true, false],
            [false, true, false],
            [false, true, true],
            [false, true, true],
        ]
    );
}

#[tokio::test]
async fn a_session_cancel_nobody_confirmed_keeps_worktrees_that_hold_work() {
    // Arrange: a session-API caller canceled the session; `api` holds
    // nothing and `ui` an uncommitted change.
    let fixture = Fixture::new(None).await;
    let api = ready(&fixture, "api").await;
    let ui = ready(&fixture, "ui").await;
    std::fs::write(fixture.folder(&ui).join("draft.txt"), "draft").expect("draft");
    let docs = ready(&fixture, "docs").await;
    commit(&fixture.folder(&docs), "docs.txt");

    // Act
    SessionManager::spawn_canceled_session_cleanup(
        &fixture.services,
        fixture.session_folder.clone(),
        format!("wt/{}", &SESSION[..8]),
        (true, false),
        SESSION.to_string(),
    );
    fixture.services.wait_for_cleanup_tasks(None).await;

    // Assert
    assert_gone(&fixture, &api).await;
    assert!(fixture.folder(&ui).join("draft.txt").exists());
    assert_eq!(fixture.row(&ui).await.state, TaskWorktreeState::Ready);
    assert!(
        fixture
            .notices()
            .iter()
            .any(|notice| notice.contains("Kept 2 standalone worktrees that hold work")),
        "the chat says what stayed"
    );
}

#[tokio::test]
async fn a_confirmed_cancel_covers_only_the_removal_it_was_given_for() {
    // Arrange: the user canceled `api`, whose child `tests` has not run
    // yet, so the worktree stays; `tests` then runs there and fails with an
    // uncommitted change.
    let fixture = Fixture::new(None).await;
    let mut graph = standalone_graph(&["api"]);
    let mut tests = writer("tests");
    tests.env_id = EnvId::TaskWorktree(worktree("api"));
    tests.parent_id = Some("api".into());
    graph.nodes.push(tests);
    let repositories = fixture.services.db();
    repositories
        .graphs()
        .save_graph(&graph, None)
        .await
        .expect("graph");
    let api = claim(&fixture, &graph, "api").await;
    repositories
        .operations()
        .mark_session_operation_canceled(&operation_id(&api), "Stopped")
        .await
        .expect("canceled");
    let ledger = &fixture.services.task_worktree_ledger;
    ledger.confirm_cancel(worktree("api"), api.record.execution.clone());

    // Act
    let needed = SessionManager::reconcile_task_worktrees(&fixture.services, SESSION, false).await;
    let forgotten = !ledger.confirms_cancel(&worktree("api"), &api.record.execution);
    let tests = claim_in(&fixture, &graph, "tests").await;
    std::fs::write(fixture.folder(&worktree("api")).join("draft.txt"), "draft").expect("draft");
    repositories
        .graph_dispatch()
        .fail(&tests.record, "failed")
        .await
        .expect("failed");
    let after_child =
        SessionManager::reconcile_task_worktrees(&fixture.services, SESSION, false).await;

    // Assert
    assert_eq!((needed, after_child), (0, 0));
    assert!(
        forgotten,
        "the confirmation lapsed with the needed worktree"
    );
    assert!(fixture.folder(&worktree("api")).join("draft.txt").exists());
}

#[test]
fn the_ledger_keeps_one_confirmation_per_worktree_for_its_latest_execution() {
    // Arrange
    let ledger = TaskWorktreeLedger::default();
    let run = |id: &str| GraphExecutionRef::UtilityRun { run_id: id.into() };
    ledger.confirm_cancel(worktree("api"), run("first"));
    ledger.confirm_cancel(worktree("api"), run("second"));

    // Act
    let earlier = ledger.confirms_cancel(&worktree("api"), &run("first"));
    let latest = ledger.confirms_cancel(&worktree("api"), &run("second"));
    let other = ledger.confirms_cancel(&worktree("ui"), &run("second"));
    ledger.forget_cancel(&worktree("api"));
    let after_forgetting = ledger.confirms_cancel(&worktree("api"), &run("second"));
    ledger.confirm_session_cancel(SESSION);
    let session_cancels = [
        ledger.take_session_cancel(SESSION),
        ledger.take_session_cancel(SESSION),
    ];

    // Assert
    assert_eq!(
        [earlier, latest, other, after_forgetting],
        [false, true, false, false]
    );
    assert_eq!(session_cancels, [true, false]);
}

#[tokio::test]
async fn a_branch_that_gains_a_commit_during_removal_keeps_it_and_its_record() {
    // Arrange: the user's own shell commits on the branch while removal
    // deletes the folder it inspected.
    let shell = std::sync::Arc::new(ShellCommitFs {
        checkout_at: std::sync::Mutex::new(None),
        commit_on: std::sync::Mutex::new(None),
        fails: std::sync::atomic::AtomicBool::new(false),
        inner: crate::infra::fs::RealFsClient,
    });
    let fixture = Fixture::with_fs_client(None, std::sync::Arc::clone(&shell) as _).await;
    let api = ready(&fixture, "api").await;
    *shell.commit_on.lock().expect("target") = Some((fixture.repository.clone(), api.branch()));

    // Act
    let removal = remove(&fixture, &api, discarded(true)).await;

    // Assert
    assert!(
        matches!(&removal, TaskWorktreeRemoval::Restored { ready: false, work } if work.contains("gained commits")),
        "kept as holding work"
    );
    assert_eq!(fixture.row(&api).await.state, TaskWorktreeState::Creating);
    let log = fixture.git(&["log", "-1", "--format=%s", &api.branch()]);
    assert!(log == "Shell commit", "the shell's commit survives");
}

/// Real filesystem that, as it deletes a worktree folder, has the user's
/// shell commit on that worktree's branch first, or fails the deletion.
struct ShellCommitFs {
    /// Repository, branch, and path at which the user's shell checks the
    /// branch out again as the worktree folder goes.
    checkout_at: std::sync::Mutex<Option<(std::path::PathBuf, String, std::path::PathBuf)>>,
    commit_on: std::sync::Mutex<Option<(std::path::PathBuf, String)>>,
    fails: std::sync::atomic::AtomicBool,
    inner: crate::infra::fs::RealFsClient,
}

impl crate::infra::fs::FsClient for ShellCommitFs {
    fn cleanup_agent_artifacts(
        &self,
        root: std::path::PathBuf,
    ) -> crate::infra::fs::FsFuture<Result<(), crate::infra::fs::FsError>> {
        self.inner.cleanup_agent_artifacts(root)
    }

    fn create_dir_all(
        &self,
        path: std::path::PathBuf,
    ) -> crate::infra::fs::FsFuture<Result<(), crate::infra::fs::FsError>> {
        self.inner.create_dir_all(path)
    }

    fn directory_size(
        &self,
        path: std::path::PathBuf,
        max_entries: usize,
    ) -> crate::infra::fs::FsFuture<
        Result<crate::infra::fs::DirectorySize, crate::infra::fs::FsError>,
    > {
        self.inner.directory_size(path, max_entries)
    }

    fn remove_dir_all(
        &self,
        path: std::path::PathBuf,
    ) -> crate::infra::fs::FsFuture<Result<(), crate::infra::fs::FsError>> {
        if self.fails.load(std::sync::atomic::Ordering::SeqCst) {
            return Box::pin(async {
                Err(crate::infra::fs::FsError::Io(std::io::Error::other("busy")))
            });
        }
        if let Some((repository, branch, path)) = self.checkout_at.lock().expect("target").take() {
            git_in(
                &repository,
                &[
                    "worktree",
                    "add",
                    "-q",
                    "-f",
                    &path.to_string_lossy(),
                    &branch,
                ],
            );
        }
        if let Some((repository, branch)) = self.commit_on.lock().expect("target").take() {
            let tree = git_in(&repository, &["rev-parse", &format!("{branch}^{{tree}}")]);
            let commit = git_in(
                &repository,
                &["commit-tree", &tree, "-p", &branch, "-m", "Shell commit"],
            );
            git_in(
                &repository,
                &["update-ref", &format!("refs/heads/{branch}"), &commit],
            );
        }

        self.inner.remove_dir_all(path)
    }

    fn remove_dir(
        &self,
        path: std::path::PathBuf,
    ) -> crate::infra::fs::FsFuture<Result<(), crate::infra::fs::FsError>> {
        self.inner.remove_dir(path)
    }

    fn read_file(
        &self,
        path: std::path::PathBuf,
    ) -> crate::infra::fs::FsFuture<Result<Vec<u8>, crate::infra::fs::FsError>> {
        self.inner.read_file(path)
    }

    fn read_file_prefix(
        &self,
        path: std::path::PathBuf,
        max_bytes: u64,
    ) -> crate::infra::fs::FsFuture<Result<Vec<u8>, crate::infra::fs::FsError>> {
        self.inner.read_file_prefix(path, max_bytes)
    }

    fn write_file(
        &self,
        path: std::path::PathBuf,
        contents: Vec<u8>,
    ) -> crate::infra::fs::FsFuture<Result<(), crate::infra::fs::FsError>> {
        self.inner.write_file(path, contents)
    }

    fn remove_file(
        &self,
        path: std::path::PathBuf,
    ) -> crate::infra::fs::FsFuture<Result<(), crate::infra::fs::FsError>> {
        self.inner.remove_file(path)
    }

    fn canonicalize(
        &self,
        path: std::path::PathBuf,
    ) -> crate::infra::fs::FsFuture<Result<std::path::PathBuf, crate::infra::fs::FsError>> {
        self.inner.canonicalize(path)
    }

    fn available_space(
        &self,
        path: std::path::PathBuf,
    ) -> crate::infra::fs::FsFuture<Result<u64, crate::infra::fs::FsError>> {
        self.inner.available_space(path)
    }

    fn exists(&self, path: std::path::PathBuf) -> bool {
        self.inner.exists(path)
    }

    fn is_dir(&self, path: std::path::PathBuf) -> bool {
        self.inner.is_dir(path)
    }

    fn is_file(&self, path: std::path::PathBuf) -> bool {
        self.inner.is_file(path)
    }

    fn is_symlink(&self, path: std::path::PathBuf) -> bool {
        self.inner.is_symlink(path)
    }
}

/// Claims node `node_id` of `graph`, whose worktree exists already.
pub(in crate::app::session::workflow) async fn claim_in(
    fixture: &Fixture,
    graph: &ExecutionGraph,
    node_id: &str,
) -> ag_worker::GraphDispatch {
    let admission = fixture
        .services
        .db()
        .graph_dispatch()
        .claim(
            &graph.id,
            graph.revision,
            node_id,
            &uuid::Uuid::new_v4().to_string(),
            &ag_worker::GraphEnvLocation::Folder(fixture.session_folder.clone()),
        )
        .await
        .expect("claim");

    match admission {
        ag_worker::GraphAdmission::Claimed(dispatch) => Some(*dispatch),
        _ => None,
    }
    .expect("claimed")
}

#[tokio::test]
async fn a_removal_that_fails_after_retiring_leaves_the_record_being_removed() {
    // Arrange
    let shell = std::sync::Arc::new(ShellCommitFs {
        checkout_at: std::sync::Mutex::new(None),
        commit_on: std::sync::Mutex::new(None),
        fails: std::sync::atomic::AtomicBool::new(false),
        inner: crate::infra::fs::RealFsClient,
    });
    let fixture = Fixture::with_fs_client(None, std::sync::Arc::clone(&shell) as _).await;
    let api = ready(&fixture, "api").await;
    shell.fails.store(true, std::sync::atomic::Ordering::SeqCst);

    // Act
    let failed = SessionManager::remove_task_worktree_settling(
        &fixture.services,
        &api,
        (discarded(true), &TaskWorktreeRetirementCheck::Unconditional),
        Duration::from_millis(50),
    )
    .await;

    // Assert
    assert!(failed.is_err(), "the failure is returned");
    assert_eq!(fixture.row(&api).await.state, TaskWorktreeState::Removing);
}

#[tokio::test]
async fn a_cut_off_removal_whose_checkout_fails_isolation_stays_being_removed() {
    // Arrange: the checkout moved to another branch and holds a change.
    let fixture = Fixture::new(None).await;
    let api = ready(&fixture, "api").await;
    let folder = fixture.folder(&api);
    git_in(&folder, &["checkout", "-q", "-b", "elsewhere"]);
    std::fs::write(folder.join("draft.txt"), "draft").expect("draft");
    fixture
        .services
        .db()
        .task_worktrees()
        .begin_task_worktree_removal(&api)
        .await
        .expect("removal begun");

    // Act
    let removal = remove(&fixture, &api, TaskWorktreeRemovalReason::Unfinished).await;

    // Assert
    assert!(
        matches!(removal, TaskWorktreeRemoval::Restored { ready: true, .. }),
        "kept"
    );
    assert_eq!(fixture.row(&api).await.state, TaskWorktreeState::Removing);
    assert!(folder.join("draft.txt").exists());
}

#[tokio::test]
async fn a_retried_creation_lifts_the_lock_its_interrupted_add_left() {
    // Arrange: `git worktree add` was cut off with its record locked.
    let fixture = Fixture::new(None).await;
    let api = fixture.reserve("api", "main").await;
    let main = fixture.git(&["rev-parse", "main"]);
    fixture
        .services
        .db()
        .task_worktrees()
        .fix_task_worktree_base(&api, &main)
        .await
        .expect("base commit");
    let folder = fixture.folder(&api);
    fixture.git(&[
        "worktree",
        "add",
        "-b",
        &api.branch(),
        folder.to_str().expect("UTF-8 folder"),
        "main",
    ]);
    std::fs::write(
        fixture
            .repository
            .join(".git/worktrees")
            .join(folder.file_name().expect("name"))
            .join("locked"),
        "initializing",
    )
    .expect("locked record");

    // Act
    let created = fixture.prepare(&api, "api").await;

    // Assert
    assert!(created.expect("recreated").is_some());
    assert_eq!(fixture.row(&api).await.state, TaskWorktreeState::Ready);
}

#[tokio::test]
async fn a_confirmed_cancel_never_outlives_a_removal_a_running_child_kept_busy() {
    // Arrange: the user canceled `api` while its child `tests`, which does
    // not depend on it, was already claimed in the same worktree.
    let fixture = Fixture::new(None).await;
    let mut graph = standalone_graph(&["api"]);
    let mut tests = writer("tests");
    tests.env_id = EnvId::TaskWorktree(worktree("api"));
    tests.parent_id = Some("api".into());
    graph.nodes.push(tests);
    let repositories = fixture.services.db();
    repositories
        .graphs()
        .save_graph(&graph, None)
        .await
        .expect("graph");
    let api = claim(&fixture, &graph, "api").await;
    repositories
        .operations()
        .mark_session_operation_canceled(&operation_id(&api), "Stopped")
        .await
        .expect("canceled");
    let tests = claim_in(&fixture, &graph, "tests").await;
    let ledger = &fixture.services.task_worktree_ledger;
    ledger.confirm_cancel(worktree("api"), api.record.execution.clone());

    // Act: the running child keeps the removal busy, then fails with an
    // uncommitted change.
    let busy = SessionManager::reconcile_task_worktrees(&fixture.services, SESSION, false).await;
    std::fs::write(fixture.folder(&worktree("api")).join("draft.txt"), "draft").expect("draft");
    repositories
        .graph_dispatch()
        .fail(&tests.record, "failed")
        .await
        .expect("failed");
    let after_child =
        SessionManager::reconcile_task_worktrees(&fixture.services, SESSION, false).await;

    // Assert
    assert_eq!((busy, after_child), (0, 0));
    assert!(fixture.folder(&worktree("api")).join("draft.txt").exists());
}

#[tokio::test]
async fn a_moved_checkout_keeps_its_branch_and_its_record() {
    // Arrange: the user moved `api`'s checkout with `git worktree move` and
    // left a change in it; its branch is still at its base.
    let fixture = Fixture::new(None).await;
    let api = ready(&fixture, "api").await;
    let moved = fixture.base.join("moved");
    fixture.git(&[
        "worktree",
        "move",
        &fixture.folder(&api).to_string_lossy(),
        &moved.to_string_lossy(),
    ]);
    std::fs::write(moved.join("draft.txt"), "draft").expect("draft");

    // Act
    let removal = remove(&fixture, &api, TaskWorktreeRemovalReason::SessionEnded).await;

    // Assert
    assert!(
        matches!(&removal, TaskWorktreeRemoval::Kept(work) if work.contains("checked out at another path")),
        "kept as in use elsewhere"
    );
    assert_eq!(fixture.row(&api).await.state, TaskWorktreeState::Ready);
    assert!(moved.join("draft.txt").exists());
    fixture.git(&["rev-parse", "--verify", &api.branch()]);
}

#[tokio::test]
async fn a_branch_checked_out_again_during_a_discard_keeps_it_and_says_what_happens_next() {
    // Arrange: the user's shell checks the branch out at another path while
    // the discard deletes the folder it inspected.
    let shell = std::sync::Arc::new(ShellCommitFs {
        checkout_at: std::sync::Mutex::new(None),
        commit_on: std::sync::Mutex::new(None),
        fails: std::sync::atomic::AtomicBool::new(false),
        inner: crate::infra::fs::RealFsClient,
    });
    let fixture = Fixture::with_fs_client(None, std::sync::Arc::clone(&shell) as _).await;
    let api = ready(&fixture, "api").await;
    let elsewhere = fixture.base.join("elsewhere");
    *shell.checkout_at.lock().expect("target") =
        Some((fixture.repository.clone(), api.branch(), elsewhere.clone()));
    let request = crate::app::command_gateway::DiscardTaskWorktreeRequest {
        confirmed: true,
        graph: ag_session::GraphControlRequest {
            graph_id: "graph".into(),
            revision: NonZeroU64::MIN,
        },
        node_id: "api".into(),
        worktree: api.clone(),
    };

    // Act
    let notice = SessionManager::discard_task_worktree(
        &fixture.services,
        SESSION,
        &request,
        &TaskWorktreeRetirementCheck::Unconditional,
    )
    .await;
    let next_pass =
        SessionManager::reconcile_task_worktrees(&fixture.services, SESSION, false).await;

    // Assert
    assert!(
        notice.contains("checked out at another path; its folder is gone"),
        "the chat says the branch stays"
    );
    assert_eq!(next_pass, 1, "the next pass frees its place");
    assert!(elsewhere.join(".git").exists());
    fixture.git(&["rev-parse", "--verify", &api.branch()]);
}
