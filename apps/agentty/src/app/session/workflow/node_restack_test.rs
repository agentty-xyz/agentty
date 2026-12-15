//! Restacking node branches whose base moved, against real throwaway Git
//! repositories and a bare `origin` on disk: what moves and is pushed under
//! its lease, what is left alone, how a conflict stops, and how a restack a
//! crash cut off at each step ends.

use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use ag_git::{GitClient, RealGitClient};
use ag_session::{
    EnvId, GraphNodeStatus, NodePullRequestState, RESTACK_CONFLICT_KEY_PREFIX, RestackBase,
    RestackCause, RestackFacts, RestackPlan, TaskWorktreeId, TranscriptNotice,
    restack_conflict_key, restack_conflict_wording, restack_stuck_wording, retargeted_key,
};
use ag_store::{NODE_FOLLOW_UP_KEYS_MAX, NodeFollowUpLedger, TaskWorktreeRestack};

use super::super::node_publish::tests::{
    Links, MOVE_WORKTREES, drafting_forge, drafting_forge_with_checks, drafting_forge_with_heads,
    find, graph_of, move_tables, publishing, ready_worktree, standalone, use_graph, writer,
};
use super::super::task_worktree::tests::{Fixture, SESSION, git_in, worktree};
use super::{bottom_up, with_latest_key};
use crate::app::SessionManager;

#[tokio::test]
async fn the_top_of_a_chain_moves_onto_the_amended_base_and_is_pushed_to_its_pull_request() {
    // Arrange: `api` pushed one more commit; `ui` was built on the one
    // before.
    let (fixture, api, ui) = chain("ui.txt").await;
    let old_ui = head_of(&fixture, &ui);
    let new_api = amend_api(&fixture, &api, "api.txt").await;

    // Act
    let moved = restack(&fixture).await;
    let row = fixture.row(&ui).await;
    find(&fixture).await;

    // Assert
    assert!(moved);
    assert_eq!(row.base_commit.as_deref(), Some(new_api.as_str()));
    assert_eq!(row.base_ref, Some(api.branch()));
    assert_eq!(row.restack, None);
    let new_ui = head_of(&fixture, &ui);
    assert_ne!(new_ui, old_ui);
    assert_eq!(parent_of(&fixture, &ui), new_api);
    let record = latest(&fixture, &ui).await;
    assert_eq!(
        (
            record.generation,
            record.state,
            record.display_id.as_deref()
        ),
        (1, NodePullRequestState::Open, Some("#2"))
    );
    assert_eq!(record.pushed_commit, Some(new_ui.clone()));
    assert_eq!(remote_head(&fixture, &ui), Some(new_ui));
    assert_eq!(
        fixture.written_notices(),
        [notice("Pushed node \"ui\" again to draft #2")]
    );
}

#[tokio::test]
async fn a_publishing_run_restacks_the_top_of_a_chain_and_pushes_it_in_one_more_run() {
    // Arrange: the amended `api` is not pushed yet.
    let (fixture, api, ui) = chain("ui.txt").await;
    write_commit(&fixture, &api, "api.txt", "more\n", "Extend the api");
    let new_api = head_of(&fixture, &api);

    // Act: the run has no deadline, as the shutdown's would cut it off on a
    // loaded machine between the restack and its push.
    fixture.services.check_node_publishing(SESSION);
    fixture.services.wait_for_cleanup_tasks_to_finish().await;

    // Assert
    assert_eq!(remote_head(&fixture, &api), Some(new_api.clone()));
    assert_eq!(parent_of(&fixture, &ui), new_api);
    assert_eq!(remote_head(&fixture, &ui), Some(head_of(&fixture, &ui)));
}

#[tokio::test]
async fn a_conflicting_rebase_leaves_the_branch_and_says_so_once() {
    // Arrange: `ui` and the amended `api` change the same file.
    let (mut fixture, api, ui) = chain("shared.txt").await;
    use_up_fixers(&fixture, &ui).await;
    let old_ui = head_of(&fixture, &ui);
    let old_base = fixture.row(&ui).await.base_commit;
    let new_api = amend_api(&fixture, &api, "shared.txt").await;

    // Act
    let moved = restack(&fixture).await;
    let notices = fixture.written_notices();
    let mut git = real_git(&["rebase_onto_start"]);
    git.expect_rebase_onto_start().never();
    fixture.services.set_git_client(Arc::new(git));
    let moved_again = restack(&fixture).await;

    // Assert
    let wording = restack_conflict_wording("ui", &api.branch(), 1);
    assert!(!moved);
    assert!(!moved_again);
    assert_eq!(head_of(&fixture, &ui), old_ui);
    assert!(!is_rebasing(&fixture, &ui));
    let row = fixture.row(&ui).await;
    assert_eq!((row.base_commit, row.restack), (old_base, None));
    assert_eq!(notices, [notice(&wording)]);
    assert_eq!(fixture.written_notices(), Vec::<String>::new());
    let record = latest(&fixture, &ui).await;
    assert_eq!(record.problem, Some(wording));
    assert_eq!(record.pushed_commit, Some(old_ui));
    assert_eq!(
        ledger(&fixture, &ui).await.handled_keys,
        [restack_conflict_key(&new_api)]
    );
}

#[tokio::test]
async fn a_conflict_before_the_pull_request_opened_is_tried_again_and_said_once() {
    // Arrange: `ui` is pushed, but the lookup of its pull request fails, so
    // it has none open; then `api` changes the file `ui` changed.
    let mut fixture = publishing(Some(true)).await;
    fixture
        .services
        .set_review_request_client(Arc::new(drafting_forge(vec![worktree("ui").branch()])));
    use_graph(
        &mut fixture,
        &graph_of(vec![standalone("api", &[]), standalone("ui", &["api"])]),
        GraphNodeStatus::Succeeded,
    );
    let api = ready_worktree(&fixture, "api", "main").await;
    write_commit(&fixture, &api, "shared.txt", "api\n", "Add the api");
    let ui = ready_worktree(&fixture, "ui", &api.branch()).await;
    write_commit(&fixture, &ui, "shared.txt", "ui\n", "Add the ui");
    find(&fixture).await;
    find(&fixture).await;
    let pushed = latest(&fixture, &ui).await;
    amend_api(&fixture, &api, "shared.txt").await;

    // Act
    let moved = restack(&fixture).await;
    let notices = fixture.written_notices();
    let moved_again = restack(&fixture).await;

    // Assert
    let wording = restack_conflict_wording("ui", &api.branch(), 1);
    assert_eq!(pushed.state, NodePullRequestState::Pushed);
    assert!(!moved);
    assert!(!moved_again);
    assert_eq!(notices, [notice(&wording)]);
    assert_eq!(fixture.written_notices(), Vec::<String>::new());
    assert_eq!(latest(&fixture, &ui).await.problem, Some(wording));
    assert_eq!(ledger(&fixture, &ui).await, NodeFollowUpLedger::default());
}

#[tokio::test]
async fn a_branch_on_the_base_branch_moves_onto_its_tip_once_the_forge_reports_a_conflict() {
    // Arrange: `main` moved on `origin` in another file.
    let (mut fixture, api) = on_trunk().await;
    let tip = advance_main(&fixture, "trunk.txt");
    let pushed = head_of(&fixture, &api);
    fixture
        .services
        .set_review_request_client(Arc::new(checks_forge(Ok(Some(pushed)))));

    // Act
    let moved = restack(&fixture).await;
    find(&fixture).await;

    // Assert
    assert!(moved);
    assert_eq!(fixture.row(&api).await.base_commit, Some(tip.clone()));
    assert_eq!(parent_of(&fixture, &api), tip);
    let record = latest(&fixture, &api).await;
    assert_eq!(record.display_id.as_deref(), Some("#1"));
    assert_eq!(record.pushed_commit, Some(head_of(&fixture, &api)));
    assert_eq!(remote_head(&fixture, &api), Some(head_of(&fixture, &api)));
}

#[tokio::test]
async fn a_branch_that_conflicts_with_the_tip_of_its_base_branch_stays() {
    // Arrange: `main` moved on `origin` in the node's own file.
    let (mut fixture, api) = on_trunk().await;
    use_up_fixers(&fixture, &api).await;
    let tip = advance_main(&fixture, "api.txt");
    let pushed = head_of(&fixture, &api);
    fixture
        .services
        .set_review_request_client(Arc::new(checks_forge(Ok(Some(pushed.clone())))));

    // Act: the second run finds the same tip and fetches nothing.
    let moved = restack(&fixture).await;
    let notices = fixture.written_notices();
    let mut git = real_git(&["fetch_branch_tip"]);
    git.expect_fetch_branch_tip().never();
    fixture.services.set_git_client(Arc::new(git));
    let moved_again = restack(&fixture).await;

    // Assert
    assert!(!moved);
    assert!(!moved_again);
    assert_eq!(head_of(&fixture, &api), pushed);
    assert_eq!(
        notices,
        [notice(&restack_conflict_wording("api", "main", 1))]
    );
    assert_eq!(fixture.written_notices(), Vec::<String>::new());
    assert_eq!(
        ledger(&fixture, &api).await.handled_keys,
        [restack_conflict_key(&tip)]
    );
}

#[tokio::test]
async fn a_branch_on_the_base_branch_stays_without_a_conflict_the_forge_reports_at_its_head() {
    // Arrange: the forge fails, reports no conflict, or reports a conflict
    // of another head.
    let cases = [
        ("failing", Err(())),
        ("none", Ok(None)),
        ("stale", Ok(Some("f".repeat(40)))),
    ];
    for (case, answer) in cases {
        let (mut fixture, api) = on_trunk().await;
        advance_main(&fixture, "trunk.txt");
        let pushed = head_of(&fixture, &api);
        fixture
            .services
            .set_review_request_client(Arc::new(checks_forge(answer)));
        let mut git = real_git(&["fetch_branch_tip"]);
        git.expect_fetch_branch_tip().never();
        fixture.services.set_git_client(Arc::new(git));

        // Act
        let moved = restack(&fixture).await;

        // Assert
        assert!(!moved, "{case}");
        assert_eq!(head_of(&fixture, &api), pushed, "{case}");
    }
}

#[tokio::test]
async fn a_worktree_whose_remote_names_another_repository_fetches_nothing() {
    // Arrange
    let (mut fixture, api) = on_trunk().await;
    advance_main(&fixture, "trunk.txt");
    let pushed = head_of(&fixture, &api);
    fixture
        .services
        .set_review_request_client(Arc::new(checks_forge(Ok(Some(pushed.clone())))));
    let mut git = real_git(&["remote_url", "fetch_branch_tip"]);
    git.expect_remote_url()
        .returning(|_, _| Box::pin(async { Ok("https://github.com/other/repo.git".into()) }));
    git.expect_fetch_branch_tip().never();
    fixture.services.set_git_client(Arc::new(git));

    // Act
    let moved = restack(&fixture).await;

    // Assert
    assert!(!moved);
    assert_eq!(head_of(&fixture, &api), pushed);
}

#[tokio::test]
async fn a_base_branch_the_remote_lacks_fetches_nothing() {
    // Arrange
    let (mut fixture, api) = on_trunk().await;
    advance_main(&fixture, "trunk.txt");
    let pushed = head_of(&fixture, &api);
    fixture
        .services
        .set_review_request_client(Arc::new(checks_forge(Ok(Some(pushed.clone())))));
    let mut git = real_git(&["remote_branch_head", "fetch_branch_tip"]);
    git.expect_remote_branch_head()
        .returning(|_, _, _| Box::pin(async { Ok(None) }));
    git.expect_fetch_branch_tip().never();
    fixture.services.set_git_client(Arc::new(git));

    // Act
    let moved = restack(&fixture).await;

    // Assert
    assert!(!moved);
    assert_eq!(head_of(&fixture, &api), pushed);
}

#[tokio::test]
async fn a_rebase_whose_end_cannot_be_read_is_kept_for_the_next_recovery() {
    // Arrange: the ancestry read after the rebase fails.
    let (mut fixture, api, ui) = chain("ui.txt").await;
    let new_api = amend_api(&fixture, &api, "api.txt").await;
    let mut git = real_git(&["is_ancestor"]);
    git.expect_is_ancestor().returning(|_, _, _| {
        Box::pin(async { Err(ag_git::GitError::OutputParse("unreadable".into())) })
    });
    fixture.services.set_git_client(Arc::new(git));
    let moved = restack(&fixture).await;
    let stored = fixture.row(&ui).await.restack;
    fixture.services.set_git_client(Arc::new(real_git(&[])));

    // Act
    let finished = recover(&fixture).await;

    // Assert
    assert!(!moved);
    assert!(stored.is_some());
    assert!(finished);
    assert_eq!(parent_of(&fixture, &ui), new_api);
    assert_eq!(fixture.row(&ui).await.restack, None);
}

#[tokio::test]
async fn nothing_is_read_before_the_user_allows_publishing() {
    // Arrange
    let mut fixture = publishing(None).await;
    use_graph(
        &mut fixture,
        &graph_of(vec![standalone("api", &[])]),
        GraphNodeStatus::Succeeded,
    );
    let api = ready_worktree(&fixture, "api", "main").await;
    write_commit(&fixture, &api, "api.txt", "api\n", "Add the api");
    let mut git = real_git(&["ref_hash"]);
    git.expect_ref_hash().never();
    fixture.services.set_git_client(Arc::new(git));

    // Act
    let moved = restack(&fixture).await;

    // Assert
    assert!(!moved);
}

#[tokio::test]
async fn a_branch_whose_own_pull_request_closed_stays() {
    // Arrange: `ui`'s pull request closed, and `api` pushed again.
    let (fixture, api, ui) = chain("ui.txt").await;
    amend_api(&fixture, &api, "api.txt").await;
    finish(&fixture, &ui, NodePullRequestState::Closed).await;
    let before = fixture.row(&ui).await;

    // Act
    let moved = restack(&fixture).await;

    // Assert
    assert!(!moved);
    assert_eq!(fixture.row(&ui).await, before);
}

/// What a restack candidate loses before the restack runs.
#[derive(Clone, Copy, Debug)]
enum Lost {
    Owner,
    Graph,
    Node,
    Folder,
}

/// Asserts that `ui` stays on its base when it lost `lost`.
async fn assert_stays_without(lost: Lost) {
    // Arrange: `ui` loses its owner, its graph, its node, or its folder.
    let (mut fixture, api, ui) = chain("ui.txt").await;
    amend_api(&fixture, &api, "api.txt").await;
    let base = fixture.row(&ui).await.base_commit;
    match lost {
        Lost::Owner => {
            sqlx::query("UPDATE task_worktree SET graph_id = NULL, node_id = NULL WHERE id = ?")
                .bind(&ui.worktree_id)
                .execute(&fixture.pool)
                .await
                .expect("owner removed");
        }
        Lost::Graph => {
            let mut graphs = ag_store::MockGraphRepository::new();
            graphs.expect_progress().returning(|_| Ok(None));
            fixture.services.set_graph_repository(Arc::new(graphs));
        }
        Lost::Node => use_graph(
            &mut fixture,
            &graph_of(vec![standalone("api", &[])]),
            GraphNodeStatus::Succeeded,
        ),
        Lost::Folder => std::fs::remove_dir_all(fixture.folder(&ui)).expect("folder removed"),
    }

    // Act
    let moved = restack(&fixture).await;

    // Assert
    assert!(!moved, "{lost:?}");
    assert_eq!(fixture.row(&ui).await.base_commit, base, "{lost:?}");
}

#[tokio::test]
async fn a_worktree_without_an_owner_stays() {
    // Arrange, Act & Assert
    assert_stays_without(Lost::Owner).await;
}

#[tokio::test]
async fn a_worktree_without_a_graph_stays() {
    // Arrange, Act & Assert
    assert_stays_without(Lost::Graph).await;
}

#[tokio::test]
async fn a_worktree_without_its_node_stays() {
    // Arrange, Act & Assert
    assert_stays_without(Lost::Node).await;
}

#[tokio::test]
async fn a_worktree_without_a_readable_branch_stays() {
    // Arrange, Act & Assert
    assert_stays_without(Lost::Folder).await;
}

#[tokio::test]
async fn a_branch_on_the_session_branch_stays() {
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
    write_commit(&fixture, &api, "api.txt", "api\n", "Add the api");
    let head = head_of(&fixture, &api);

    // Act
    let moved = restack(&fixture).await;

    // Assert
    assert!(!moved);
    assert_eq!(head_of(&fixture, &api), head);
}

#[tokio::test]
async fn records_that_cannot_be_read_restack_nothing() {
    // Arrange
    let (fixture, api, ui) = chain("ui.txt").await;
    amend_api(&fixture, &api, "api.txt").await;
    let head = head_of(&fixture, &ui);
    move_tables(&fixture, &[MOVE_WORKTREES]).await;

    // Act
    let moved = restack(&fixture).await;

    // Assert
    assert!(!moved);
    assert_eq!(head_of(&fixture, &ui), head);
}

#[tokio::test]
async fn a_worktree_another_holds_or_that_changed_since_the_plan_is_left_alone() {
    // Arrange: one plan, tried with the gate held, with a change left
    // uncommitted, from another base, with a commit added since it was
    // pushed, with a restack stored, and for a worktree with no record.
    let (mut fixture, api, ui) = chain("ui.txt").await;
    let new_api = amend_api(&fixture, &api, "api.txt").await;
    let pushed = head_of(&fixture, &ui);
    let mut git = real_git(&["rebase_onto_start"]);
    git.expect_rebase_onto_start().never();
    fixture.services.set_git_client(Arc::new(git));
    let plan = RestackPlan {
        below: Some(api.clone()),
        cause: RestackCause::BaseAmended,
        from_base: fixture.row(&ui).await.base_commit.expect("base commit"),
        onto_commit: new_api.clone(),
        onto_ref: api.branch(),
        worktree: ui.clone(),
    };
    let gate = fixture
        .services
        .graph_resources
        .environment(&EnvId::TaskWorktree(ui.clone()))
        .try_read_owned()
        .expect("gate");

    // Act
    let held = SessionManager::restack_node_worktree(&fixture.services, &plan).await;
    drop(gate);
    std::fs::write(fixture.folder(&ui).join("ui.txt"), "edited\n").expect("edit");
    let dirty = SessionManager::restack_node_worktree(&fixture.services, &plan).await;
    git_in(
        &fixture.folder(&ui),
        &["checkout", "--quiet", "--", "ui.txt"],
    );
    let elsewhere = RestackPlan {
        from_base: "f".repeat(40),
        ..plan.clone()
    };
    let other_base = SessionManager::restack_node_worktree(&fixture.services, &elsewhere).await;
    write_commit(&fixture, &ui, "local.txt", "local\n", "Add a local change");
    let local = head_of(&fixture, &ui);
    let unpushed = SessionManager::restack_node_worktree(&fixture.services, &plan).await;
    let kept = head_of(&fixture, &ui);
    let row = fixture.row(&ui).await;
    git_in(
        &fixture.folder(&ui),
        &["reset", "--quiet", "--hard", &pushed],
    );
    begin_by_hand(&fixture, &ui, &api.branch(), &new_api).await;
    let restacking = SessionManager::restack_node_worktree(&fixture.services, &plan).await;
    let gone = RestackPlan {
        worktree: worktree("gone"),
        ..plan.clone()
    };
    let missing = SessionManager::restack_node_worktree(&fixture.services, &gone).await;

    // Assert
    for (case, moved) in [
        ("held", held),
        ("dirty", dirty),
        ("other base", other_base),
        ("unpushed", unpushed),
        ("restacking", restacking),
        ("missing", missing),
    ] {
        assert!(!moved.expect("no failure"), "{case}");
    }
    assert_eq!(kept, local);
    assert_eq!((row.base_commit, row.restack), (Some(plan.from_base), None));
    assert_eq!(head_of(&fixture, &ui), pushed);
}

#[tokio::test]
async fn a_rebase_that_fails_before_any_change_puts_the_base_back() {
    // Arrange
    let (mut fixture, api, ui) = chain("ui.txt").await;
    let old_base = fixture.row(&ui).await.base_commit;
    amend_api(&fixture, &api, "api.txt").await;
    let head = head_of(&fixture, &ui);
    let mut git = real_git(&["rebase_onto_start"]);
    git.expect_rebase_onto_start().returning(|_, _, _| {
        Box::pin(async { Err(ag_git::GitError::OutputParse("no rebase".into())) })
    });
    fixture.services.set_git_client(Arc::new(git));

    // Act
    let moved = restack(&fixture).await;

    // Assert
    assert!(!moved);
    let row = fixture.row(&ui).await;
    assert_eq!((row.base_commit, row.restack), (old_base, None));
    assert_eq!(head_of(&fixture, &ui), head);
    assert_eq!(fixture.written_notices(), Vec::<String>::new());
}

#[tokio::test]
async fn a_conflict_whose_abort_failed_is_ended_by_the_next_recovery() {
    // Arrange: the abort after the conflict fails, which leaves the
    // worktree as a crash there would.
    let (mut fixture, api, ui) = chain("shared.txt").await;
    let old_base = fixture.row(&ui).await.base_commit;
    let head = head_of(&fixture, &ui);
    amend_api(&fixture, &api, "shared.txt").await;
    let mut git = real_git(&["abort_rebase"]);
    git.expect_abort_rebase()
        .returning(|_| Box::pin(async { Err(ag_git::GitError::OutputParse("no abort".into())) }));
    fixture.services.set_git_client(Arc::new(git));
    let moved = restack(&fixture).await;
    let is_stopped = is_rebasing(&fixture, &ui);
    let stored = fixture.row(&ui).await.restack;
    let notices = fixture.written_notices();
    fixture.services.set_git_client(Arc::new(real_git(&[])));

    // Act
    let finished = recover(&fixture).await;

    // Assert
    assert!(!moved);
    assert!(is_stopped);
    assert!(stored.is_some());
    assert_eq!(
        notices,
        [notice(&restack_stuck_wording("ui", &api.branch()))]
    );
    assert!(!finished);
    assert!(!is_rebasing(&fixture, &ui));
    assert_eq!(head_of(&fixture, &ui), head);
    let row = fixture.row(&ui).await;
    assert_eq!((row.base_commit, row.restack), (old_base, None));
}

#[tokio::test]
async fn a_restack_cut_off_before_its_rebase_is_abandoned() {
    // Arrange
    let (fixture, api, ui) = chain("ui.txt").await;
    let before = fixture.row(&ui).await;
    let new_api = amend_api(&fixture, &api, "api.txt").await;
    begin_by_hand(&fixture, &ui, &api.branch(), &new_api).await;

    // Act
    let finished = recover(&fixture).await;

    // Assert
    assert!(!finished);
    let row = fixture.row(&ui).await;
    assert_eq!((row.base_commit, row.restack), (before.base_commit, None));
}

#[tokio::test]
async fn a_restack_another_run_settled_since_it_was_listed_is_left_alone() {
    // Arrange
    let (fixture, _api, ui) = chain("ui.txt").await;
    let before = fixture.row(&ui).await;
    let git_head = head_of(&fixture, &ui);

    // Act
    let finished = SessionManager::settle_stored_restack(&fixture.services, &ui)
        .await
        .expect("settled");

    // Assert
    assert!(!finished);
    assert_eq!(fixture.row(&ui).await.base_commit, before.base_commit);
    assert_eq!(head_of(&fixture, &ui), git_head);
    assert_eq!(fixture.written_notices(), Vec::<String>::new());
}

#[tokio::test]
async fn a_restack_cut_off_while_stopped_on_a_conflict_is_aborted_and_abandoned() {
    // Arrange
    let (fixture, api, ui) = chain("shared.txt").await;
    let before = fixture.row(&ui).await;
    let head = head_of(&fixture, &ui);
    let new_api = amend_api(&fixture, &api, "shared.txt").await;
    begin_by_hand(&fixture, &ui, &api.branch(), &new_api).await;
    let old_base = before.base_commit.clone().expect("base");
    let rebased = git_may_fail(
        &fixture.folder(&ui),
        &["rebase", "--onto", &new_api, &old_base],
    );

    // Act
    let finished = recover(&fixture).await;

    // Assert
    assert!(!rebased);
    assert!(!finished);
    assert!(!is_rebasing(&fixture, &ui));
    assert_eq!(head_of(&fixture, &ui), head);
    let row = fixture.row(&ui).await;
    assert_eq!((row.base_commit, row.restack), (before.base_commit, None));
}

#[tokio::test]
async fn a_restack_cut_off_after_its_rebase_finishes_and_is_pushed() {
    // Arrange
    let (fixture, api, ui) = chain("ui.txt").await;
    let old_base = fixture.row(&ui).await.base_commit.expect("base");
    let new_api = amend_api(&fixture, &api, "api.txt").await;
    begin_by_hand(&fixture, &ui, &api.branch(), &new_api).await;
    git_in(
        &fixture.folder(&ui),
        &["rebase", "--quiet", "--onto", &new_api, &old_base],
    );

    // Act
    let finished = recover(&fixture).await;
    find(&fixture).await;

    // Assert
    assert!(finished);
    let row = fixture.row(&ui).await;
    assert_eq!((row.base_commit, row.restack), (Some(new_api), None));
    assert_eq!(remote_head(&fixture, &ui), Some(head_of(&fixture, &ui)));
}

#[tokio::test]
async fn a_restack_whose_branch_moved_elsewhere_is_stuck_and_says_so_once() {
    // Arrange: after the restack began, the branch took another commit on
    // its old base.
    let (fixture, api, ui) = chain("ui.txt").await;
    let new_api = amend_api(&fixture, &api, "api.txt").await;
    let restack = begin_by_hand(&fixture, &ui, &api.branch(), &new_api).await;
    write_commit(&fixture, &ui, "other.txt", "other\n", "Add another file");

    // Act
    let finished = recover(&fixture).await;
    let again = recover(&fixture).await;

    // Assert
    let wording = restack_stuck_wording("ui", &api.branch());
    assert!(!finished);
    assert!(!again);
    assert_eq!(fixture.row(&ui).await.restack, Some(restack));
    assert_eq!(latest(&fixture, &ui).await.problem, Some(wording.clone()));
    assert_eq!(fixture.written_notices(), [notice(&wording)]);
}

#[tokio::test]
async fn a_rebase_still_under_way_after_its_abort_is_stuck() {
    // Arrange
    let (mut fixture, api, ui) = chain("ui.txt").await;
    let new_api = amend_api(&fixture, &api, "api.txt").await;
    let restack = begin_by_hand(&fixture, &ui, &api.branch(), &new_api).await;
    let mut git = real_git(&["in_progress_operation", "abort_rebase"]);
    git.expect_in_progress_operation()
        .returning(|_| Box::pin(async { Ok(Some(ag_git::InProgressGitOperation::Rebase)) }));
    git.expect_abort_rebase()
        .times(1)
        .returning(|_| Box::pin(async { Ok(()) }));
    fixture.services.set_git_client(Arc::new(git));

    // Act
    let finished = recover(&fixture).await;

    // Assert
    assert!(!finished);
    assert_eq!(fixture.row(&ui).await.restack, Some(restack));
    assert_eq!(
        latest(&fixture, &ui).await.problem,
        Some(restack_stuck_wording("ui", &api.branch()))
    );
}

#[tokio::test]
async fn a_recovery_that_fails_or_finds_the_gate_held_keeps_the_restack() {
    // Arrange: the ancestry read fails, then another holds the gate.
    let (mut fixture, api, ui) = chain("ui.txt").await;
    let new_api = amend_api(&fixture, &api, "api.txt").await;
    let restack = begin_by_hand(&fixture, &ui, &api.branch(), &new_api).await;
    let mut git = real_git(&["is_ancestor"]);
    git.expect_is_ancestor().returning(|_, _, _| {
        Box::pin(async { Err(ag_git::GitError::OutputParse("unreadable".into())) })
    });
    fixture.services.set_git_client(Arc::new(git));
    let failed = recover(&fixture).await;
    fixture.services.set_git_client(Arc::new(real_git(&[])));
    let gate = fixture
        .services
        .graph_resources
        .environment(&EnvId::TaskWorktree(ui.clone()))
        .try_read_owned()
        .expect("gate");

    // Act
    let held = recover(&fixture).await;

    // Assert
    drop(gate);
    assert!(!failed);
    assert!(!held);
    assert_eq!(fixture.row(&ui).await.restack, Some(restack));
}

#[tokio::test]
async fn a_recovery_that_cannot_list_the_worktrees_ends_nothing() {
    // Arrange
    let (fixture, _, _) = chain("ui.txt").await;
    move_tables(&fixture, &[MOVE_WORKTREES]).await;

    // Act
    let finished = recover(&fixture).await;

    // Assert
    assert!(!finished);
}

#[tokio::test]
async fn settling_a_worktree_without_a_stored_restack_does_nothing() {
    // Arrange
    let (fixture, _, ui) = chain("ui.txt").await;

    // Act
    let stored = SessionManager::settle_restack(&fixture.services, &ui).await;
    let missing = SessionManager::settle_restack(&fixture.services, &worktree("gone")).await;

    // Assert
    assert_eq!(stored.expect("settled"), None);
    assert_eq!(missing.expect("settled"), None);
}

#[test]
fn worktrees_are_ordered_bottom_up_keeping_their_order_at_each_depth() {
    // Arrange: `ui` on `api` on `main`, `tests` on a worktree not listed,
    // and `docs` on `main`.
    let facts = |id: &str, base: RestackBase| RestackFacts {
        base,
        base_commit: "b".repeat(40),
        branch: worktree(id).branch(),
        is_dirty: false,
        is_node_running: false,
        is_restacking: false,
        local_head: "h".repeat(40),
        merged_into: None,
        pushed_commit: None,
        worktree: worktree(id),
    };
    let main = || RestackBase::Branch {
        branch: "main".into(),
        has_conflict: false,
        remote_tip: None,
    };
    let listed = vec![
        facts("ui", RestackBase::Node(worktree("api"))),
        facts("tests", RestackBase::Node(worktree("gone"))),
        facts("api", main()),
        facts("docs", main()),
    ];

    // Act
    let ordered = bottom_up(listed.into_iter());

    // Assert
    let ids = ordered
        .iter()
        .map(|facts| facts.worktree.clone())
        .collect::<Vec<_>>();
    assert_eq!(
        ids,
        [
            worktree("api"),
            worktree("docs"),
            worktree("ui"),
            worktree("tests")
        ]
    );
}

#[test]
fn a_conflict_key_replaces_an_earlier_conflict_and_keeps_other_keys() {
    // Arrange
    let ledger = NodeFollowUpLedger {
        fix_attempt_count: 2,
        handled_keys: vec![restack_conflict_key(&"a".repeat(40)), "check:lint".into()],
    };

    // Act
    let next = with_latest_key(
        &ledger,
        RESTACK_CONFLICT_KEY_PREFIX,
        &restack_conflict_key(&"b".repeat(40)),
    );

    // Assert
    assert_eq!(
        next,
        Some(NodeFollowUpLedger {
            fix_attempt_count: 2,
            handled_keys: vec!["check:lint".into(), restack_conflict_key(&"b".repeat(40))],
        })
    );
}

#[tokio::test]
async fn a_conflict_a_full_ledger_has_no_room_for_is_still_said() {
    // Arrange: `ui`'s ledger holds as many other keys as it may.
    let (fixture, api, ui) = chain("shared.txt").await;
    let records = fixture.services.db().node_pull_requests();
    let empty = ledger(&fixture, &ui).await;
    let full = NodeFollowUpLedger {
        handled_keys: (0..NODE_FOLLOW_UP_KEYS_MAX)
            .map(|key| format!("check:{key}"))
            .collect(),
        ..empty.clone()
    };
    assert!(
        records
            .record_node_follow_up(&ui, 1, &empty, &full)
            .await
            .expect("ledger write")
    );
    amend_api(&fixture, &api, "shared.txt").await;

    // Act
    let moved = restack(&fixture).await;

    // Assert
    assert!(!moved);
    assert_eq!(
        fixture.written_notices(),
        [notice(&restack_conflict_wording("ui", &api.branch(), 1))]
    );
    assert_eq!(ledger(&fixture, &ui).await, full);
}

#[tokio::test]
async fn the_top_moves_onto_the_branch_its_base_merged_into_and_its_pull_request_follows() {
    // Arrange: `api` merged into `main`, its worktree is gone, and the forge
    // still has `ui`'s pull request on `api`'s branch.
    let (mut fixture, api, ui) = chain("ui.txt").await;
    let tip = merge_api(&fixture, &api).await;
    free(&fixture, &api).await;
    let forge = Forge::new(api.branch(), Ok(ag_forge::ReviewRequestState::Open), Ok(()));
    fixture.services.set_review_request_client(forge.client());

    // Act
    let moved = restack(&fixture).await;
    let restacked = fixture.written_notices();
    let moved_again = restack(&fixture).await;
    find(&fixture).await;

    // Assert
    let row = fixture.row(&ui).await;
    assert!(moved);
    assert!(!moved_again);
    assert_eq!(
        (row.base_commit, row.base_ref, row.restack),
        (Some(tip.clone()), Some("main".to_string()), None)
    );
    assert_eq!(forge.moves(), [("#2".to_string(), "main".to_string())]);
    assert_eq!(forge.links(), Vec::<ag_forge::LinkStackInput>::new());
    assert_eq!(
        restacked,
        [notice(
            "Rebased node \"ui\" onto main after draft #1 merged"
        )]
    );
    assert_eq!(
        ledger(&fixture, &ui).await.handled_keys,
        [retargeted_key(&tip)]
    );
    assert_eq!(parent_of(&fixture, &ui), tip);
    let record = latest(&fixture, &ui).await;
    assert_eq!(
        (
            record.generation,
            record.state,
            record.problem,
            record.base_branch,
            record.base_worktree,
        ),
        (
            1,
            NodePullRequestState::Open,
            None,
            "main".to_string(),
            None
        )
    );
    assert_eq!(record.pushed_commit, Some(head_of(&fixture, &ui)));
    assert_eq!(remote_head(&fixture, &ui), Some(head_of(&fixture, &ui)));
    assert_eq!(
        fixture.written_notices(),
        [notice("Pushed node \"ui\" again to draft #2")]
    );
    let displayed = fixture
        .services
        .db()
        .node_pull_requests()
        .list_node_pull_request_display_ids(&ui)
        .await
        .expect("display ids");
    assert_eq!(displayed, [(1, "#2".to_string())]);
}

#[tokio::test]
async fn a_pull_request_the_forge_already_moved_is_not_moved_again() {
    // Arrange
    let (mut fixture, api, ui) = chain("ui.txt").await;
    let tip = merge_api(&fixture, &api).await;
    let forge = Forge::new(
        "main".into(),
        Ok(ag_forge::ReviewRequestState::Open),
        Ok(()),
    );
    fixture.services.set_review_request_client(forge.client());

    // Act
    let moved = restack(&fixture).await;

    // Assert
    assert!(moved);
    assert_eq!(forge.moves(), Vec::<(String, String)>::new());
    assert_eq!(
        ledger(&fixture, &ui).await.handled_keys,
        [retargeted_key(&tip)]
    );
    assert_eq!(latest(&fixture, &ui).await.problem, None);
}

#[tokio::test]
async fn a_move_the_forge_refuses_is_said_once_tried_again_and_keeps_the_base_shown() {
    // Arrange
    let (mut fixture, api, ui) = chain("ui.txt").await;
    merge_api(&fixture, &api).await;
    let forge = Forge::new(
        api.branch(),
        Ok(ag_forge::ReviewRequestState::Open),
        Err(()),
    );
    fixture.services.set_review_request_client(forge.client());

    // Act
    let moved = restack(&fixture).await;
    let first = fixture.written_notices();
    restack(&fixture).await;
    find(&fixture).await;

    // Assert
    assert!(moved);
    let wording = ag_session::NodePullRequestNotice {
        display_id: "#2",
        forge: ag_session::ForgeKind::GitHub,
        is_draft: true,
        node: "ui",
    }
    .retarget_failed("main");
    assert_eq!(
        first,
        [
            notice("Rebased node \"ui\" onto main after draft #1 merged"),
            notice(&wording)
        ]
    );
    assert_eq!(forge.moves().len(), 2);
    assert_eq!(
        ledger(&fixture, &ui).await.handled_keys,
        Vec::<String>::new()
    );
    let record = latest(&fixture, &ui).await;
    assert_eq!(record.generation, 1);
    assert_eq!(
        (record.base_branch, record.base_worktree),
        (api.branch(), Some(api.clone()))
    );
    assert_eq!(remote_head(&fixture, &ui), Some(head_of(&fixture, &ui)));
}

#[tokio::test]
async fn a_pull_request_that_cannot_be_read_is_said_and_tried_again() {
    // Act and Assert
    assert_unmoved_after_read(Err(())).await;
}

#[tokio::test]
async fn a_pull_request_that_finished_is_left_alone() {
    // Act and Assert
    assert_unmoved_after_read(Ok(ag_forge::ReviewRequestState::Closed)).await;
}

/// Restacks a branch whose base merged while the forge answers its pull
/// request's read with `read`, and checks nothing was moved or kept, and a
/// problem was stored for a read that failed only.
async fn assert_unmoved_after_read(read: Result<ag_forge::ReviewRequestState, ()>) {
    // Arrange
    let (mut fixture, api, ui) = chain("ui.txt").await;
    merge_api(&fixture, &api).await;
    let forge = Forge::new(api.branch(), read, Ok(()));
    fixture.services.set_review_request_client(forge.client());

    // Act
    restack(&fixture).await;

    // Assert
    let problem = latest(&fixture, &ui).await.problem;
    assert_eq!(forge.moves(), Vec::<(String, String)>::new());
    assert_eq!(problem.is_some(), read.is_err());
    assert_eq!(
        ledger(&fixture, &ui).await.handled_keys,
        Vec::<String>::new()
    );
}

#[tokio::test]
async fn a_full_ledger_still_moves_the_pull_request_and_tries_the_read_again() {
    // Arrange: `ui`'s ledger holds as many other keys as it may.
    let (mut fixture, api, ui) = chain("ui.txt").await;
    merge_api(&fixture, &api).await;
    let records = fixture.services.db().node_pull_requests();
    let empty = ledger(&fixture, &ui).await;
    let full = NodeFollowUpLedger {
        handled_keys: (0..NODE_FOLLOW_UP_KEYS_MAX)
            .map(|key| format!("check:{key}"))
            .collect(),
        ..empty.clone()
    };
    assert!(
        records
            .record_node_follow_up(&ui, 1, &empty, &full)
            .await
            .expect("ledger write")
    );
    let forge = Forge::new(api.branch(), Ok(ag_forge::ReviewRequestState::Open), Ok(()));
    fixture.services.set_review_request_client(forge.client());

    // Act
    restack(&fixture).await;
    restack(&fixture).await;

    // Assert
    assert_eq!(forge.moves().len(), 1);
    assert_eq!(ledger(&fixture, &ui).await, full);
}

#[tokio::test]
async fn a_pull_request_that_moves_leaves_the_stack_it_was_in_for_one_on_its_new_base() {
    // Arrange: `top` is built on `ui`, which is built on `api`, and all three
    // were linked into one stack.
    let (mut fixture, api, ui, top) = long_chain().await;
    merge_api(&fixture, &api).await;
    let forge = Forge::new(api.branch(), Ok(ag_forge::ReviewRequestState::Open), Ok(()));
    fixture.services.set_review_request_client(forge.client());

    // Act
    let moved = restack(&fixture).await;

    // Assert
    assert!(moved);
    assert_eq!(
        forge.links(),
        [ag_forge::LinkStackInput {
            base_branch: "main".into(),
            display_ids: vec!["#2".into(), "#3".into()],
        }]
    );
    for id in [&ui, &top] {
        assert_eq!(latest(&fixture, id).await.stack_number, Some(1));
    }
}

#[tokio::test]
async fn a_branch_that_left_a_merged_base_is_not_moved_again_as_the_trunk_advances() {
    // Arrange
    let (mut fixture, api, ui) = chain("ui.txt").await;
    merge_api(&fixture, &api).await;
    restack(&fixture).await;
    let moved_to = head_of(&fixture, &ui);
    advance_main(&fixture, "later.txt");
    let mut git = real_git(&["fetch_branch_tip", "remote_branch_head"]);
    git.expect_fetch_branch_tip().never();
    git.expect_remote_branch_head().never();
    fixture.services.set_git_client(Arc::new(git));

    // Act
    let moved = restack(&fixture).await;

    // Assert
    assert!(!moved);
    assert_eq!(head_of(&fixture, &ui), moved_to);
}

#[tokio::test]
async fn a_branch_that_left_a_merged_base_follows_its_trunk_again_when_the_forge_reports_a_conflict()
 {
    // Arrange: `ui` moved onto `main`, which then moved on in another file.
    let (mut fixture, api, ui) = chain("ui.txt").await;
    merge_api(&fixture, &api).await;
    let forge = Forge::new(api.branch(), Ok(ag_forge::ReviewRequestState::Open), Ok(()));
    fixture.services.set_review_request_client(forge.client());
    restack(&fixture).await;
    find(&fixture).await;
    let tip = advance_main(&fixture, "later.txt");
    let pushed = head_of(&fixture, &ui);
    fixture
        .services
        .set_review_request_client(Arc::new(checks_forge(Ok(Some(pushed)))));

    // Act
    let moved = restack(&fixture).await;

    // Assert
    assert!(moved);
    assert_eq!(fixture.row(&ui).await.base_commit, Some(tip.clone()));
    assert_eq!(parent_of(&fixture, &ui), tip);
}

#[tokio::test]
async fn a_branch_follows_the_node_its_base_merged_into_when_that_one_merges_too() {
    // Arrange: `ui`'s pull request merged into `api`'s branch, which `top`
    // moved onto, and `api`'s pull request then merged into `main`.
    let (mut fixture, api, ui, top) = long_chain().await;
    finish(&fixture, &ui, NodePullRequestState::Merged).await;
    let forge = Forge::new(ui.branch(), Ok(ag_forge::ReviewRequestState::Open), Ok(()));
    fixture.services.set_review_request_client(forge.client());
    let first = restack(&fixture).await;
    // The branch's push is recorded without the network.
    let pushed = head_of(&fixture, &top);
    sqlx::query("UPDATE node_pull_request SET pushed_commit = ? WHERE worktree_id = ?")
        .bind(&pushed)
        .bind(&top.worktree_id)
        .execute(&fixture.pool)
        .await
        .expect("push recorded");
    let on_api = fixture.row(&top).await.base_ref;
    let parent_on_api = parent_of(&fixture, &top);
    fixture.written_notices();
    let api_head = head_of(&fixture, &api);
    finish(&fixture, &api, NodePullRequestState::Merged).await;
    let tip = advance_main(&fixture, "later.txt");

    // Act
    let second = restack(&fixture).await;

    // Assert
    assert!(first);
    assert_eq!(on_api, Some(api.branch()));
    assert_eq!(parent_on_api, api_head);
    assert!(second);
    let row = fixture.row(&top).await;
    assert_eq!(
        (row.base_commit, row.base_ref),
        (Some(tip.clone()), Some("main".to_string()))
    );
    assert_eq!(parent_of(&fixture, &top), tip);
    assert_eq!(
        fixture.written_notices(),
        [notice(
            "Rebased node \"top\" onto main after draft #1 merged"
        ),]
    );
}

#[tokio::test]
async fn a_dirty_branch_on_a_merged_base_waits() {
    // Arrange
    let (mut fixture, api, ui) = chain("ui.txt").await;
    merge_api(&fixture, &api).await;
    std::fs::write(fixture.folder(&ui).join("ui.txt"), "edited\n").expect("edit");
    let before = head_of(&fixture, &ui);
    let mut git = real_git(&["rebase_onto_start", "fetch_branch_tip"]);
    git.expect_rebase_onto_start().never();
    git.expect_fetch_branch_tip().never();
    fixture.services.set_git_client(Arc::new(git));

    // Act
    let moved = restack(&fixture).await;

    // Assert
    assert!(!moved);
    assert_eq!(head_of(&fixture, &ui), before);
}

#[tokio::test]
async fn a_move_with_no_merged_base_to_name_says_nothing() {
    // Arrange: plans whose base has no node, or no record.
    let (fixture, api, ui) = chain("ui.txt").await;
    let plan = |below| RestackPlan {
        below,
        cause: RestackCause::BaseMerged,
        from_base: "a".repeat(40),
        onto_commit: "b".repeat(40),
        onto_ref: "main".into(),
        worktree: ui.clone(),
    };

    // Act
    for below in [None, Some(worktree("gone"))] {
        SessionManager::say_rebased_after_merge(&fixture.services, &plan(below), "ui")
            .await
            .expect("said");
    }
    let said = fixture.written_notices();

    // Assert
    assert_eq!(said, Vec::<String>::new());
    assert!(fixture.row(&api).await.restack.is_none());
}

#[tokio::test]
async fn a_move_refused_for_a_record_without_a_forge_is_not_said() {
    // Arrange
    let (mut fixture, api, ui) = chain("ui.txt").await;
    merge_api(&fixture, &api).await;
    sqlx::query("UPDATE node_pull_request SET forge_kind = NULL WHERE worktree_id = ?")
        .bind(&ui.worktree_id)
        .execute(&fixture.pool)
        .await
        .expect("forge cleared");
    let forge = Forge::new(
        api.branch(),
        Ok(ag_forge::ReviewRequestState::Open),
        Err(()),
    );
    fixture.services.set_review_request_client(forge.client());

    // Act
    restack(&fixture).await;

    // Assert
    assert_eq!(forge.moves().len(), 1);
    assert_eq!(
        fixture.written_notices(),
        [notice(
            "Rebased node \"ui\" onto main after draft #1 merged"
        )]
    );
}

#[tokio::test]
async fn a_conflicting_move_onto_the_branch_a_base_merged_into_stays_and_says_so_once() {
    // Arrange: `main` took a change to the file `ui` changed.
    let (mut fixture, api, ui) = chain("shared.txt").await;
    use_up_fixers(&fixture, &ui).await;
    let old_ui = head_of(&fixture, &ui);
    let tip = merge_api(&fixture, &api).await;
    let forge = Forge::new(api.branch(), Ok(ag_forge::ReviewRequestState::Open), Ok(()));
    fixture.services.set_review_request_client(forge.client());

    // Act
    let moved = restack(&fixture).await;
    let notices = fixture.written_notices();
    let mut git = real_git(&["rebase_onto_start", "fetch_branch_tip"]);
    git.expect_rebase_onto_start().never();
    git.expect_fetch_branch_tip().never();
    fixture.services.set_git_client(Arc::new(git));
    let moved_again = restack(&fixture).await;

    // Assert
    assert!(!moved);
    assert!(!moved_again);
    assert_eq!(head_of(&fixture, &ui), old_ui);
    assert_eq!(
        notices,
        [notice(&restack_conflict_wording("ui", "main", 1))]
    );
    assert_eq!(forge.moves(), Vec::<(String, String)>::new());
    assert_eq!(
        ledger(&fixture, &ui).await.handled_keys,
        [restack_conflict_key(&tip)]
    );
}

#[tokio::test]
async fn a_branch_pushed_but_without_a_pull_request_opens_it_on_the_branch_its_base_merged_into() {
    // Arrange: `ui` is pushed, but the lookup of its pull request fails, so
    // it has none open; then `api` merges.
    let mut fixture = publishing(Some(true)).await;
    fixture
        .services
        .set_review_request_client(Arc::new(drafting_forge(vec![worktree("ui").branch()])));
    use_graph(
        &mut fixture,
        &graph_of(vec![standalone("api", &[]), standalone("ui", &["api"])]),
        GraphNodeStatus::Succeeded,
    );
    let api = ready_worktree(&fixture, "api", "main").await;
    write_commit(&fixture, &api, "shared.txt", "api\n", "Add the api");
    let ui = ready_worktree(&fixture, "ui", &api.branch()).await;
    write_commit(&fixture, &ui, "ui.txt", "ui\n", "Add the ui");
    find(&fixture).await;
    find(&fixture).await;
    assert_eq!(
        latest(&fixture, &ui).await.state,
        NodePullRequestState::Pushed
    );
    merge_api(&fixture, &api).await;
    fixture
        .services
        .set_review_request_client(Arc::new(drafting_forge(Vec::new())));
    fixture.written_notices();

    // Act
    let moved = restack(&fixture).await;
    find(&fixture).await;

    // Assert
    assert!(moved);
    let record = latest(&fixture, &ui).await;
    assert_eq!(
        (
            record.state,
            record.base_branch,
            record.base_worktree,
            record.generation
        ),
        (NodePullRequestState::Open, "main".to_string(), None, 1)
    );
    assert_eq!(record.pushed_commit, Some(head_of(&fixture, &ui)));
}

#[tokio::test]
async fn a_ledger_that_cannot_be_read_leaves_the_pull_request_where_it_is() {
    // Arrange: `ui` already left its merged base, and the ledgers' column is
    // gone.
    let (mut fixture, api, ui) = chain("ui.txt").await;
    merge_api(&fixture, &api).await;
    let forge = Forge::new(api.branch(), Ok(ag_forge::ReviewRequestState::Open), Ok(()));
    fixture.services.set_review_request_client(forge.client());
    restack(&fixture).await;
    sqlx::query("ALTER TABLE node_pull_request RENAME COLUMN handled_keys TO moved_keys")
        .execute(&fixture.pool)
        .await
        .expect("column moved");

    // Act
    let moved = restack(&fixture).await;

    // Assert
    assert!(!moved);
    assert_eq!(forge.moves().len(), 1);
    assert_eq!(latest(&fixture, &ui).await.generation, 1);
}

/// A publishing fixture like [`chain`] with a third node, `top`, built on
/// `ui` and pushed with its draft `#3` open, all three linked into stack 1.
async fn long_chain() -> (Fixture, TaskWorktreeId, TaskWorktreeId, TaskWorktreeId) {
    let mut fixture = publishing(Some(true)).await;
    use_graph(
        &mut fixture,
        &graph_of(vec![
            standalone("api", &[]),
            standalone("ui", &["api"]),
            standalone("top", &["ui"]),
        ]),
        GraphNodeStatus::Succeeded,
    );
    let api = ready_worktree(&fixture, "api", "main").await;
    write_commit(&fixture, &api, "shared.txt", "api\n", "Add the api");
    let ui = ready_worktree(&fixture, "ui", &api.branch()).await;
    write_commit(&fixture, &ui, "ui.txt", "ui\n", "Add the ui");
    let top = ready_worktree(&fixture, "top", &ui.branch()).await;
    write_commit(&fixture, &top, "top.txt", "top\n", "Add the top");
    for _ in 0..3 {
        find(&fixture).await;
    }
    for id in [&api, &ui, &top] {
        let record = latest(&fixture, id).await;
        assert_eq!(record.state, NodePullRequestState::Open);
    }
    SessionManager::link_node_stacks(&fixture.services, SESSION).await;
    fixture.written_notices();

    (fixture, api, ui, top)
}

/// The pull request of `api` merges, as a squash merge does: `main` on
/// `origin` takes its change as one commit, and its record is merged.
/// Returns the new tip of `main`.
async fn merge_api(fixture: &Fixture, api: &TaskWorktreeId) -> String {
    let tip = advance_main(fixture, "shared.txt");
    finish(fixture, api, NodePullRequestState::Merged).await;

    tip
}

/// Frees the worktree `id`: its folder and its row are gone.
async fn free(fixture: &Fixture, id: &TaskWorktreeId) {
    let folder = fixture.folder(id);
    fixture.git(&[
        "worktree",
        "remove",
        "--force",
        folder.to_str().expect("UTF-8 folder"),
    ]);
    sqlx::query("DELETE FROM task_worktree WHERE id = ?")
        .bind(&id.worktree_id)
        .execute(&fixture.pool)
        .await
        .expect("row removed");
}

/// A forge for [`ag_forge::MockReviewRequestClient`] tests of moving pull
/// requests, which keeps what it was asked to move and to link.
struct Forge {
    links: Links,
    moves: Arc<std::sync::Mutex<Vec<(String, String)>>>,
    client: Arc<ag_forge::MockReviewRequestClient>,
}

impl Forge {
    /// A forge that shows every pull request in `read`'s state on
    /// `target` until a move succeeds, then on `main`, and answers a move
    /// with `moved`.
    fn new(
        target: String,
        read: Result<ag_forge::ReviewRequestState, ()>,
        moved: Result<(), ()>,
    ) -> Self {
        let links = Links::default();
        let sent = Arc::new(std::sync::Mutex::new(Vec::new()));
        let is_moved = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let shown = is_moved.clone();
        let mut forge = drafting_forge_with_heads(
            Vec::new(),
            || Ok(ag_forge::ReviewRequestAttention::default()),
            move || {
                let branch = if shown.load(std::sync::atomic::Ordering::SeqCst) {
                    "main".to_string()
                } else {
                    target.clone()
                };

                read.map(|state| (state, branch)).map_err(|()| {
                    ag_forge::ReviewRequestError::OperationFailed {
                        forge_kind: ag_session::ForgeKind::GitHub,
                        message: "unavailable".into(),
                    }
                })
            },
            links.clone(),
        );
        let asked = sent.clone();
        forge
            .expect_retarget_review_request()
            .returning(move |_, display_id, target_branch| {
                asked
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push((display_id, target_branch));
                is_moved.store(moved.is_ok(), std::sync::atomic::Ordering::SeqCst);
                let answer = moved.map_err(|()| ag_forge::ReviewRequestError::OperationFailed {
                    forge_kind: ag_session::ForgeKind::GitHub,
                    message: "refused".into(),
                });

                Box::pin(async move { answer })
            });

        Self {
            client: Arc::new(forge),
            links,
            moves: sent,
        }
    }

    /// The forge as the services' client.
    fn client(&self) -> Arc<ag_forge::MockReviewRequestClient> {
        self.client.clone()
    }

    /// The pull requests it was asked to move, as display id and branch.
    fn moves(&self) -> Vec<(String, String)> {
        self.moves
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// The stacks it was asked to link.
    fn links(&self) -> Vec<ag_forge::LinkStackInput> {
        self.links
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

/// A publishing fixture with settled nodes `api` on `main` and `ui` on
/// `api`'s branch, each with one commit, `ui`'s writing `ui_file`, both
/// pushed with their drafts `#1` and `#2` open, and the notices drained.
pub(in crate::app::session::workflow) async fn chain(
    ui_file: &str,
) -> (Fixture, TaskWorktreeId, TaskWorktreeId) {
    let mut fixture = publishing(Some(true)).await;
    use_graph(
        &mut fixture,
        &graph_of(vec![standalone("api", &[]), standalone("ui", &["api"])]),
        GraphNodeStatus::Succeeded,
    );
    let api = ready_worktree(&fixture, "api", "main").await;
    write_commit(&fixture, &api, "shared.txt", "api\n", "Add the api");
    let ui = ready_worktree(&fixture, "ui", &api.branch()).await;
    write_commit(&fixture, &ui, ui_file, "ui\n", "Add the ui");
    // Worktrees reserved in the same second are read in identity order, so
    // `ui` may wait for `api` until a second run.
    find(&fixture).await;
    find(&fixture).await;
    for id in [&api, &ui] {
        let record = latest(&fixture, id).await;
        assert_eq!(record.state, NodePullRequestState::Open);
        assert_eq!(record.pushed_commit, Some(head_of(&fixture, id)));
    }
    fixture.written_notices();

    (fixture, api, ui)
}

/// A publishing fixture with one settled node `api` on `main` holding one
/// commit that writes `api.txt`, pushed with its draft `#1` open, and the
/// notices drained.
pub(in crate::app::session::workflow) async fn on_trunk() -> (Fixture, TaskWorktreeId) {
    let mut fixture = publishing(Some(true)).await;
    use_graph(
        &mut fixture,
        &graph_of(vec![standalone("api", &[])]),
        GraphNodeStatus::Succeeded,
    );
    let api = ready_worktree(&fixture, "api", "main").await;
    write_commit(&fixture, &api, "api.txt", "api\n", "Add the api");
    find(&fixture).await;
    let record = latest(&fixture, &api).await;
    assert_eq!(record.state, NodePullRequestState::Open);
    assert_eq!(record.pushed_commit, Some(head_of(&fixture, &api)));
    fixture.written_notices();

    (fixture, api)
}

/// Commits a change to `file` in `api`, publishes it, drains the notices,
/// and returns the new head.
pub(in crate::app::session::workflow) async fn amend_api(
    fixture: &Fixture,
    api: &TaskWorktreeId,
    file: &str,
) -> String {
    write_commit(fixture, api, file, "more\n", "Extend the api");
    find(fixture).await;
    let head = head_of(fixture, api);
    assert_eq!(remote_head(fixture, api), Some(head.clone()));
    fixture.written_notices();

    head
}

/// Commits a change to `file` on `main` in the repository, pushes it to
/// `origin`, and returns the new tip.
pub(in crate::app::session::workflow) fn advance_main(fixture: &Fixture, file: &str) -> String {
    std::fs::write(fixture.repository.join(file), "trunk\n").expect("file");
    fixture.git(&["add", file]);
    fixture.git(&["commit", "--quiet", "-m", "Move the trunk"]);
    fixture.git(&["push", "--quiet", "origin", "main"]);

    fixture.git(&["rev-parse", "main"])
}

/// Writes `content` to `file` in the worktree `id` and commits it.
pub(in crate::app::session::workflow) fn write_commit(
    fixture: &Fixture,
    id: &TaskWorktreeId,
    file: &str,
    content: &str,
    message: &str,
) {
    let folder = fixture.folder(id);
    std::fs::write(folder.join(file), content).expect("file");
    git_in(&folder, &["add", file]);
    git_in(&folder, &["commit", "--quiet", "-m", message]);
}

/// Stores that every conflict fixer of `id`'s pull request was used, so a
/// conflict goes to the user.
pub(in crate::app::session::workflow) async fn use_up_fixers(
    fixture: &Fixture,
    id: &TaskWorktreeId,
) {
    let empty = ledger(fixture, id).await;
    let used = NodeFollowUpLedger {
        fix_attempt_count: crate::app::node_follow_up::MAX_FIX_ATTEMPTS,
        ..empty.clone()
    };
    let stored = fixture
        .services
        .db()
        .node_pull_requests()
        .record_node_follow_up(id, 1, &empty, &used)
        .await
        .expect("ledger write");
    assert!(stored);
}

/// Runs a restack pass of the fixture's session.
pub(in crate::app::session::workflow) async fn restack(fixture: &Fixture) -> bool {
    SessionManager::restack_node_worktrees(&fixture.services, SESSION).await
}

/// Ends the fixture's session's stored restacks.
pub(in crate::app::session::workflow) async fn recover(fixture: &Fixture) -> bool {
    SessionManager::recover_node_restacks(&fixture.services, SESSION).await
}

/// Stores the restack of `id` onto `onto_commit` of `onto_ref`, as a host
/// that stopped right after would have left it, and returns it.
pub(in crate::app::session::workflow) async fn begin_by_hand(
    fixture: &Fixture,
    id: &TaskWorktreeId,
    onto_ref: &str,
    onto_commit: &str,
) -> TaskWorktreeRestack {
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
        .begin_task_worktree_restack(id, &restack, onto_ref, onto_commit)
        .await
        .expect("restack stored");
    assert!(begun);

    restack
}

/// Records the open generation 1 of `id` as `state`.
pub(in crate::app::session::workflow) async fn finish(
    fixture: &Fixture,
    id: &TaskWorktreeId,
    state: NodePullRequestState,
) {
    fixture
        .services
        .db()
        .node_pull_requests()
        .record_node_pull_request_finished(id, 1, state)
        .await
        .expect("finished");
}

pub(in crate::app::session::workflow) async fn latest(
    fixture: &Fixture,
    id: &TaskWorktreeId,
) -> ag_session::NodePullRequest {
    fixture
        .services
        .db()
        .node_pull_requests()
        .load_node_pull_request(id)
        .await
        .expect("record read")
        .expect("record")
}

/// The follow-up ledger of `id`'s generation 1.
pub(in crate::app::session::workflow) async fn ledger(
    fixture: &Fixture,
    id: &TaskWorktreeId,
) -> NodeFollowUpLedger {
    fixture
        .services
        .db()
        .node_pull_requests()
        .load_node_follow_up(id, 1)
        .await
        .expect("ledger read")
        .expect("ledger")
}

pub(in crate::app::session::workflow) fn head_of(fixture: &Fixture, id: &TaskWorktreeId) -> String {
    git_in(&fixture.folder(id), &["rev-parse", "HEAD"])
}

pub(in crate::app::session::workflow) fn parent_of(
    fixture: &Fixture,
    id: &TaskWorktreeId,
) -> String {
    git_in(&fixture.folder(id), &["rev-parse", "HEAD^"])
}

/// Whether a rebase is stopped in the worktree `id`.
pub(in crate::app::session::workflow) fn is_rebasing(
    fixture: &Fixture,
    id: &TaskWorktreeId,
) -> bool {
    let git_dir = git_in(&fixture.folder(id), &["rev-parse", "--absolute-git-dir"]);

    Path::new(&git_dir).join("rebase-merge").exists()
}

/// The commit the node's branch holds on `origin`, if it is there.
pub(in crate::app::session::workflow) fn remote_head(
    fixture: &Fixture,
    id: &TaskWorktreeId,
) -> Option<String> {
    let origin = fixture.base.with_file_name("origin.git");
    let reference = format!("refs/heads/{}", id.branch());
    let listed = git_in(
        &origin,
        &["for-each-ref", "--format=%(objectname)", &reference],
    );

    (!listed.is_empty()).then_some(listed)
}

/// Runs `git` with `args` in `folder` and returns whether it succeeded.
fn git_may_fail(folder: &Path, args: &[&str]) -> bool {
    Command::new("git")
        .args(args)
        .current_dir(folder)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .expect("git runs")
        .status
        .success()
}

/// The lasting chat notice `detail`.
pub(in crate::app::session::workflow) fn notice(detail: &str) -> String {
    TranscriptNotice::PullRequest.format(detail)
}

/// [`drafting_forge_with_checks`] whose checks of an open pull request report a
/// conflict with its target branch at the head `conflict` names, none
/// without one, or fail with `Err`.
fn checks_forge(conflict: Result<Option<String>, ()>) -> ag_forge::MockReviewRequestClient {
    drafting_forge_with_checks(Vec::new(), move || {
        conflict
            .clone()
            .map(|head| ag_forge::ReviewRequestAttention {
                has_merge_conflict: head.is_some(),
                head_commit: head.unwrap_or_default(),
                ..ag_forge::ReviewRequestAttention::default()
            })
            .map_err(|()| ag_forge::ReviewRequestError::OperationFailed {
                forge_kind: ag_session::ForgeKind::GitHub,
                message: "unavailable".into(),
            })
    })
}

/// Git that runs real Git for every call a publishing run, a reword, and a
/// restack make, except those in `instead`, whose expectations the test
/// sets.
pub(in crate::app::session::workflow) fn real_git(instead: &[&str]) -> ag_git::MockGitClient {
    let mut git = ag_git::MockGitClient::new();
    let real = |name: &str| !instead.contains(&name);
    git.expect_remote_refusal()
        .returning(|folder, remote| RealGitClient.remote_refusal(folder, remote));
    if real("remote_url") {
        git.expect_remote_url()
            .returning(|folder, remote| RealGitClient.remote_url(folder, remote));
    }
    git.expect_is_worktree_clean()
        .returning(|folder| RealGitClient.is_worktree_clean(folder));
    git.expect_head_hash()
        .returning(|folder| RealGitClient.head_hash(folder));
    if real("ref_hash") {
        git.expect_ref_hash()
            .returning(|folder, reference| RealGitClient.ref_hash(folder, reference));
    }
    git.expect_is_shallow_repository()
        .returning(|folder| RealGitClient.is_shallow_repository(folder));
    if real("object_store_refusal") {
        git.expect_object_store_refusal()
            .returning(|folder, common_dir| RealGitClient.object_store_refusal(folder, common_dir));
    }
    git.expect_repository_common_dir()
        .returning(|folder| RealGitClient.repository_common_dir(folder));
    git.expect_origin_addresses()
        .returning(|folder| RealGitClient.origin_addresses(folder));
    if real("read_commit_range") {
        git.expect_read_commit_range()
            .returning(|folder, base, head| RealGitClient.read_commit_range(folder, base, head));
    }
    if real("reword_commits") {
        git.expect_reword_commits()
            .returning(|folder, branch, base, head, messages| {
                RealGitClient.reword_commits(folder, branch, base, head, messages)
            });
    }
    git.expect_head_commit_message()
        .returning(|folder| RealGitClient.head_commit_message(folder));
    git.expect_commit_reaches()
        .returning(|folder, base, head| RealGitClient.commit_reaches(folder, base, head));
    git.expect_tracks_lfs_files()
        .returning(|folder, commit| RealGitClient.tracks_lfs_files(folder, commit));
    if real("fetch_branch_tip") {
        git.expect_fetch_branch_tip()
            .returning(|folder, url, branch| RealGitClient.fetch_branch_tip(folder, url, branch));
    }
    if real("remote_branch_head") {
        git.expect_remote_branch_head()
            .returning(|folder, remote, branch| {
                RealGitClient.remote_branch_head(folder, remote, branch)
            });
    }
    git.expect_push_commit_with_lease()
        .returning(|folder, remote, commit, branch, expected| {
            RealGitClient.push_commit_with_lease(folder, remote, commit, branch, expected)
        });
    if real("rebase_onto_start") {
        git.expect_rebase_onto_start()
            .returning(|folder, new_base, old_base| {
                RealGitClient.rebase_onto_start(folder, new_base, old_base)
            });
    }
    git.expect_list_conflicted_files()
        .returning(|folder| RealGitClient.list_conflicted_files(folder));
    if real("abort_rebase") {
        git.expect_abort_rebase()
            .returning(|folder| RealGitClient.abort_rebase(folder));
    }
    if real("in_progress_operation") {
        git.expect_in_progress_operation()
            .returning(|folder| RealGitClient.in_progress_operation(folder));
    }
    if real("is_ancestor") {
        git.expect_is_ancestor()
            .returning(|folder, ancestor, descendant| {
                RealGitClient.is_ancestor(folder, ancestor, descendant)
            });
    }
    if real("reset_to_commit") {
        git.expect_reset_to_commit()
            .returning(|folder, branch, commit| {
                RealGitClient.reset_to_commit(folder, branch, commit)
            });
    }
    if real("apply_commit_uncommitted") {
        git.expect_apply_commit_uncommitted()
            .returning(|folder, base, commit| {
                RealGitClient.apply_commit_uncommitted(folder, base, commit)
            });
    }
    if real("list_conflict_marker_files") {
        git.expect_list_conflict_marker_files()
            .returning(|folder, base, head| {
                RealGitClient.list_conflict_marker_files(folder, base, head)
            });
    }

    git
}
