//! The inspector shows the pull request each standalone node's worktree
//! opened, and `v` opens it only at the address the repository's remote
//! composes.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use ag_forge::RealReviewRequestClient;
use ag_session::{ForgeKind, NodePullRequestState, NodeStackPlace, STACK_LINK_KEY, TaskWorktreeId};
use ag_store::{
    NodeFollowUpLedger, NodePublishIntent, NodePullRequestFound, NodePullRequestStatus,
};
use crossterm::event::KeyCode;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Cell;

use super::{inspector, press, render_inspector, seed_parked_owner};
use crate::app::graph_view::GraphViewAction;
use crate::infra::browser::MockBrowserClient;
use crate::presentation::app_mode::AppMode;
use crate::presentation::execution_graph::GraphView;
use crate::test_support::{new_test_app_with_clients, test_app_clients};
use crate::ui::markdown::MarkdownRenderCache;
use crate::ui::page::execution_graph::render;

const COMMIT: &str = "1111111111111111111111111111111111111111";
const GITHUB: &str = "https://github.com/acme/repo";

/// Where the remote `sess` recorded when it started points, or that it
/// recorded none.
#[derive(Clone)]
enum Origin {
    At(&'static str),
    NoRecord,
}

/// An app whose browser records the addresses it opens, with `sess` and
/// its graph of two standalone nodes seeded.
async fn seeded() -> (
    crate::app::App,
    tempfile::TempDir,
    TaskWorktreeId,
    Arc<Mutex<Vec<String>>>,
) {
    let opened = Arc::new(Mutex::new(Vec::new()));
    let mut browser = MockBrowserClient::new();
    let sink = Arc::clone(&opened);
    browser
        .expect_open()
        .returning(move |url| sink.lock().expect("opened").push(url.to_string()));
    let (mut app, directory) =
        new_test_app_with_clients(test_app_clients().with_browser_client(Arc::new(browser))).await;
    let (_repository, worktree, _graph) = seed_parked_owner(&mut app, directory.path()).await;

    (app, directory, worktree, opened)
}

/// Records the publishing of `worktree`, and what it reached: `pushed`, an
/// open pull request `found`, or that one merged.
async fn publish(
    app: &crate::app::App,
    worktree: &TaskWorktreeId,
    reached: NodePullRequestState,
    found: Option<(&str, ForgeKind, &str)>,
) {
    let records = app.services.db().node_pull_requests();
    records
        .begin_node_publish(
            &NodePublishIntent {
                worktree: worktree.clone(),
                generation: 1,
                graph_id: "graph".into(),
                node_id: "first".into(),
                remote_name: "origin".into(),
                head_branch: worktree.branch(),
                base_branch: "main".into(),
                base_worktree: None,
                intended_commit: COMMIT.into(),
            },
            None,
        )
        .await
        .expect("intent");
    if reached == NodePullRequestState::Publishing {
        return;
    }
    records
        .record_node_pushed(worktree, 1, COMMIT)
        .await
        .expect("pushed");
    if let Some((display_id, forge_kind, web_url)) = found {
        records
            .record_node_pull_request_found(
                worktree,
                1,
                &NodePullRequestFound {
                    display_id: display_id.into(),
                    forge_kind,
                    web_url: web_url.into(),
                    title: "Add first".into(),
                    is_draft: true,
                },
                NodePullRequestState::Open,
            )
            .await
            .expect("found");
    }
    if matches!(
        reached,
        NodePullRequestState::Merged | NodePullRequestState::Closed
    ) {
        records
            .record_node_pull_request_finished(worktree, 1, reached)
            .await
            .expect("finished");
    }
}

/// Gives `sess` the remote `origin` names as the one recorded when it
/// started, or none.
async fn point_remote_at(app: &mut crate::app::App, origin: Origin) {
    if let Origin::At(url) = origin {
        app.services
            .db()
            .sessions()
            .record_session_remote(
                "sess",
                &crate::infra::db::SessionRemote {
                    fetch_url: url.to_string(),
                    push_urls: vec![url.to_string()],
                },
                Some(1_700_000_000),
            )
            .await
            .expect("remote");
    }
    app.services
        .set_review_request_client(Arc::new(RealReviewRequestClient::in_scratch_root(
            PathBuf::from("/dev/null/agentty-test-home/tmp/forge"),
        )));
}

/// Shows `view` in `app` over a remote at `origin` and presses `v`,
/// returning the notice. The view is loaded before the remote is swapped,
/// since loading reads the worktree through Git.
async fn press_v(app: &mut crate::app::App, view: &GraphView, origin: Origin) -> String {
    point_remote_at(app, origin).await;
    app.mode = AppMode::ExecutionGraph(Box::new(view.clone()));
    press(app, KeyCode::Char('v')).await;

    match &app.mode {
        AppMode::ExecutionGraph(view) => view.notice.clone(),
        _ => String::new(),
    }
}

#[tokio::test]
async fn a_node_without_a_record_has_no_pull_request_row() {
    // Arrange: the worktree waits, as it does for the user's decision.
    let (app, _directory, _worktree, _opened) = seeded().await;

    // Act
    let view = inspector(&app).await;

    // Assert
    assert!(view.pull_requests.is_empty());
    assert!(!render_inspector_of(&view).contains("Pull request"));
}

/// Draws `view` as the terminal would, returning its text.
fn render_inspector_of(view: &GraphView) -> String {
    let markdown = MarkdownRenderCache::default();
    let mut terminal = Terminal::new(TestBackend::new(200, 40)).expect("terminal");
    terminal
        .draw(|frame| render(frame, frame.area(), view, &markdown))
        .expect("render");

    terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(Cell::symbol)
        .collect()
}

#[tokio::test]
async fn each_stage_of_a_published_node_shows_in_its_row_and_details() {
    // Arrange
    let (app, _directory, worktree, _opened) = seeded().await;
    let url = format!("{GITHUB}/pull/12");
    let records = app.services.db().node_pull_requests();
    publish(&app, &worktree, NodePullRequestState::Publishing, None).await;
    let publishing = inspector(&app).await;
    records
        .record_node_publish_problem(&worktree, 1, Some("Sign in to the forge first".into()))
        .await
        .expect("problem");
    let failed = inspector(&app).await;
    records
        .record_node_publish_problem(&worktree, 1, None)
        .await
        .expect("cleared");
    records
        .record_node_pushed(&worktree, 1, COMMIT)
        .await
        .expect("pushed");
    let pushed = inspector(&app).await;
    records
        .record_node_pull_request_found(
            &worktree,
            1,
            &NodePullRequestFound {
                display_id: "#12".into(),
                forge_kind: ForgeKind::GitHub,
                web_url: url.clone(),
                title: "Add first".into(),
                is_draft: true,
            },
            NodePullRequestState::Open,
        )
        .await
        .expect("found");
    let draft = inspector(&app).await;
    records
        .record_node_pull_request_status(
            &worktree,
            1,
            &NodePullRequestStatus {
                is_draft: false,
                pushed_commit: Some(COMMIT.into()),
                refreshed_at: 9_000_000_000,
                status_summary: Some("2 checks failed".into()),
            },
        )
        .await
        .expect("status");
    let ready = inspector(&app).await;
    records
        .record_node_pull_request_finished(&worktree, 1, NodePullRequestState::Merged)
        .await
        .expect("merged");
    let merged = inspector(&app).await;

    // Act
    let texts = [publishing, failed, pushed, draft, ready, merged].map(|view| {
        view.pull_requests
            .get("first")
            .map(|line| line.text.clone())
    });
    let shown = render_inspector_of(&inspector(&app).await);

    // Assert
    assert_eq!(
        texts,
        [
            Some("publishing".to_string()),
            Some("publishing · problem: Sign in to the forge first".to_string()),
            Some("pushed, no pull request yet".to_string()),
            Some("PR #12 draft".to_string()),
            Some("PR #12 · 2 checks failed".to_string()),
            Some("PR #12 merged".to_string()),
        ]
    );
    assert!(shown.contains("PR #12 merged"));
    assert!(shown.contains(&format!("Address: {url}")));
    assert!(shown.contains("Base: main"));
    assert!(shown.contains("v open pull request"));
    assert!(!shown.contains("Stack:"));
}

#[tokio::test]
async fn a_closed_gitlab_merge_request_is_worded_in_the_forges_own_terms() {
    // Arrange
    let (app, _directory, worktree, _opened) = seeded().await;
    let url = "https://gitlab.com/group/project/-/merge_requests/4";
    publish(
        &app,
        &worktree,
        NodePullRequestState::Closed,
        Some(("!4", ForgeKind::GitLab, url)),
    )
    .await;

    // Act
    let shown = render_inspector_of(&inspector(&app).await);

    // Assert
    assert!(shown.contains("MR !4 closed"));
    assert!(shown.contains("v open merge request"));
}

#[tokio::test]
async fn a_linked_pull_request_shows_its_stack_in_its_row_and_details() {
    // Arrange
    let (app, _directory, worktree, _opened) = seeded().await;
    let url = format!("{GITHUB}/pull/12");
    publish(
        &app,
        &worktree,
        NodePullRequestState::Open,
        Some(("#12", ForgeKind::GitHub, &url)),
    )
    .await;
    app.services
        .db()
        .node_pull_requests()
        .record_node_pull_request_stack(&worktree, 1, Some(7))
        .await
        .expect("stack");

    // Act
    let view = inspector(&app).await;
    let shown = render_inspector_of(&view);

    // Assert
    assert_eq!(
        view.pull_requests.get("first").map(|line| line.stack),
        Some(NodeStackPlace::Stack(7))
    );
    assert!(shown.contains("PR #12 draft · stack 7"), "{shown}");
    assert!(shown.contains("Base: main (stack 7)"), "{shown}");
}

#[tokio::test]
async fn only_the_selected_graphs_records_of_the_session_show() {
    // Arrange: another graph's record of a node with the same id.
    let (app, _directory, worktree, _opened) = seeded().await;
    let records = app.services.db().node_pull_requests();
    records
        .begin_node_publish(
            &NodePublishIntent {
                worktree: worktree.clone(),
                generation: 1,
                graph_id: "other-graph".into(),
                node_id: "first".into(),
                remote_name: "origin".into(),
                head_branch: worktree.branch(),
                base_branch: "main".into(),
                base_worktree: None,
                intended_commit: COMMIT.into(),
            },
            None,
        )
        .await
        .expect("intent");

    // Act
    let view = inspector(&app).await;

    // Assert
    assert!(view.pull_requests.is_empty());
}

#[tokio::test]
async fn v_opens_the_address_the_remote_composes_for_the_pull_request() {
    // Arrange
    let (mut app, _directory, worktree, opened) = seeded().await;
    let url = format!("{GITHUB}/pull/12");
    publish(
        &app,
        &worktree,
        NodePullRequestState::Open,
        Some(("#12", ForgeKind::GitHub, &url)),
    )
    .await;
    let view = inspector(&app).await;

    // Act
    let notice = press_v(&mut app, &view, Origin::At("git@github.com:acme/repo.git")).await;

    // Assert
    assert_eq!(notice, "Opening #12 in the browser");
    assert_eq!(*opened.lock().expect("opened"), [url]);
}

#[tokio::test]
async fn v_refuses_an_address_another_repository_or_forge_owns() {
    // The stored address names another project, or the remote another forge.
    for origin in [
        "https://github.com/acme/repo.git",
        "https://gitlab.com/acme/repo.git",
    ] {
        // Arrange
        let (mut app, _directory, worktree, opened) = seeded().await;
        publish(
            &app,
            &worktree,
            NodePullRequestState::Open,
            Some((
                "#12",
                ForgeKind::GitHub,
                "https://github.com/other/repo/pull/12",
            )),
        )
        .await;
        let view = inspector(&app).await;

        // Act
        let notice = press_v(&mut app, &view, Origin::At(origin)).await;

        // Assert
        assert_eq!(
            notice, "Not opened: the address stored for #12 is not on this repository's remote",
            "{origin}"
        );
        assert!(opened.lock().expect("opened").is_empty());
    }
}

#[tokio::test]
async fn v_refuses_a_session_without_a_recorded_remote_or_one_on_no_forge() {
    for (origin, expected) in [
        (
            Origin::NoRecord,
            "Not opened: this session has no remote recorded from when it started, so its address \
             cannot be checked",
        ),
        (
            Origin::At("/srv/acme/repo.git"),
            "Not opened: this repository's remote is not on a supported forge",
        ),
        (
            Origin::At("https://example.com/acme/repo.git"),
            "Not opened: this repository's remote is not on a supported forge",
        ),
    ] {
        // Arrange
        let (mut app, _directory, worktree, opened) = seeded().await;
        publish(
            &app,
            &worktree,
            NodePullRequestState::Open,
            Some(("#12", ForgeKind::GitHub, &format!("{GITHUB}/pull/12"))),
        )
        .await;
        let view = inspector(&app).await;

        // Act
        let has_record = !matches!(origin, Origin::NoRecord);
        let notice = press_v(&mut app, &view, origin).await;

        // Assert
        assert_eq!(notice, expected);
        assert!(opened.lock().expect("opened").is_empty());
        let recorded = app
            .services
            .db()
            .sessions()
            .load_session_remote("sess")
            .await
            .expect("record read");
        assert_eq!(recorded.is_some(), has_record);
    }
}

#[tokio::test]
async fn v_says_so_when_there_is_no_pull_request_or_no_address_yet() {
    // Arrange
    let (mut app, _directory, worktree, opened) = seeded().await;
    let waiting = inspector(&app).await;
    publish(&app, &worktree, NodePullRequestState::Pushed, None).await;
    let pushed_view = inspector(&app).await;
    let origin = || Origin::At("https://github.com/acme/repo.git");

    // Act
    let none = press_v(&mut app, &waiting, origin()).await;
    let pushed = press_v(&mut app, &pushed_view, origin()).await;

    // Assert
    assert_eq!(none, "This node has no pull request yet");
    assert_eq!(pushed, "Its pull request has no address to open yet");
    assert!(opened.lock().expect("opened").is_empty());
}

#[tokio::test]
async fn the_inspector_text_of_an_unpublished_session_is_unchanged() {
    // Arrange
    let (mut app, _directory, _worktree, _opened) = seeded().await;
    let view = inspector(&app).await;
    app.mode = AppMode::ExecutionGraph(Box::new(view));

    // Act
    let shown = render_inspector(&app);

    // Assert
    assert!(!shown.contains("v open"));
}

#[tokio::test]
async fn a_chain_linked_without_a_number_shows_in_a_stack_and_a_failed_one_its_hand_set_base() {
    // Arrange: `second` opened on `first`'s branch, and both were offered
    // to a link.
    let (app, _directory, first, _opened) = seeded().await;
    let url = format!("{GITHUB}/pull/12");
    publish(
        &app,
        &first,
        NodePullRequestState::Open,
        Some(("#12", ForgeKind::GitHub, &url)),
    )
    .await;
    let second = TaskWorktreeId::for_node(&"sess".into(), "graph", "second");
    let records = app.services.db().node_pull_requests();
    records
        .begin_node_publish(
            &NodePublishIntent {
                worktree: second.clone(),
                generation: 1,
                graph_id: "graph".into(),
                node_id: "second".into(),
                remote_name: "origin".into(),
                head_branch: second.branch(),
                base_branch: first.branch(),
                base_worktree: Some(first.clone()),
                intended_commit: COMMIT.into(),
            },
            None,
        )
        .await
        .expect("intent");
    records
        .record_node_pushed(&second, 1, COMMIT)
        .await
        .expect("pushed");
    records
        .record_node_pull_request_found(
            &second,
            1,
            &NodePullRequestFound {
                display_id: "#13".into(),
                forge_kind: ForgeKind::GitHub,
                web_url: format!("{GITHUB}/pull/13"),
                title: "Add second".into(),
                is_draft: true,
            },
            NodePullRequestState::Open,
        )
        .await
        .expect("found");
    let linked = NodeFollowUpLedger {
        fix_attempt_count: 0,
        handled_keys: vec![STACK_LINK_KEY.into()],
    };
    for worktree in [&first, &second] {
        records
            .record_node_follow_up(worktree, 1, &NodeFollowUpLedger::default(), &linked)
            .await
            .expect("offered");
    }

    // Act
    let unnumbered = inspector(&app).await;
    let mut refused = linked.clone();
    refused
        .handled_keys
        .push("stack-unavailable:extension-missing".into());
    records
        .record_node_follow_up(&second, 1, &linked, &refused)
        .await
        .expect("refused");
    let hand_set = inspector(&app).await;

    // Assert
    let place = |view: &GraphView, node: &str| view.pull_requests.get(node).map(|line| line.stack);
    assert_eq!(
        place(&unnumbered, "first"),
        Some(NodeStackPlace::Unnumbered)
    );
    assert_eq!(
        place(&unnumbered, "second"),
        Some(NodeStackPlace::Unnumbered)
    );
    assert_eq!(place(&hand_set, "first"), Some(NodeStackPlace::Unnumbered));
    assert_eq!(place(&hand_set, "second"), Some(NodeStackPlace::HandSet));
}

/// Gives the repository of `sess` a bare `origin` that already holds the
/// branch of `worktree`, and returns where that branch points there.
fn push_branch_to_origin(
    repository: &std::path::Path,
    origin: &std::path::Path,
    worktree: &TaskWorktreeId,
) -> String {
    let git = |directory: &std::path::Path, arguments: &[&str]| {
        let output = std::process::Command::new("git")
            .args(arguments)
            .current_dir(directory)
            .output()
            .expect("git runs");
        assert!(output.status.success(), "git failed with {}", output.status);

        String::from_utf8(output.stdout).expect("UTF-8")
    };
    std::fs::create_dir_all(origin).expect("origin folder");
    git(origin, &["init", "--bare", "--initial-branch=main"]);
    git(
        repository,
        &["remote", "add", "origin", origin.to_str().expect("UTF-8")],
    );
    git(repository, &["push", "origin", &worktree.branch()]);

    remote_branch(origin, worktree)
}

/// Where the branch of `worktree` points in the bare repository `origin`,
/// or nothing when it is gone.
fn remote_branch(origin: &std::path::Path, worktree: &TaskWorktreeId) -> String {
    let output = std::process::Command::new("git")
        .args(["rev-parse", "--verify", "--quiet", &worktree.branch()])
        .current_dir(origin)
        .output()
        .expect("git runs");

    String::from_utf8(output.stdout).expect("UTF-8")
}

#[tokio::test]
async fn discarding_a_worktree_leaves_its_open_pull_request_and_pushed_branch() {
    // Arrange: nothing needs `first`'s worktree, whose branch holds work and
    // is pushed, with an open draft pull request on it. The forge client
    // has no expectations, so any call to the forge fails the test.
    let (mut app, directory, worktree, _opened) = seeded().await;
    let repository = directory.path().join("repository");
    let origin = directory.path().join("origin.git");
    super::withdraw_second(
        app.services.db(),
        &crate::app::execution_graph::tests::graph(),
    )
    .await;
    super::branch_with_work(&repository, &worktree);
    let pushed = push_branch_to_origin(&repository, &origin, &worktree);
    publish(
        &app,
        &worktree,
        NodePullRequestState::Open,
        Some((
            "#12",
            ForgeKind::GitHub,
            "https://github.com/acme/repo/pull/12",
        )),
    )
    .await;
    app.services
        .set_review_request_client(Arc::new(ag_forge::MockReviewRequestClient::new()));
    let view = inspector(&app).await;
    let before = app
        .services
        .db()
        .node_pull_requests()
        .load_node_pull_request(&worktree)
        .await
        .expect("read");

    // Act
    let admitted = app
        .apply_graph_view_action(&view, GraphViewAction::DiscardWorktree { confirmed: true })
        .await;
    app.services.wait_for_cleanup_tasks(None).await;

    // Assert
    assert!(admitted.is_ok(), "admitted");
    assert!(
        app.services
            .db()
            .task_worktrees()
            .load_task_worktree(&worktree)
            .await
            .expect("read")
            .is_none(),
        "the worktree is gone"
    );
    assert_eq!(
        app.services
            .db()
            .node_pull_requests()
            .load_node_pull_request(&worktree)
            .await
            .expect("read"),
        before,
        "the record is untouched"
    );
    assert!(before.is_some_and(|record| record.state == NodePullRequestState::Open));
    assert_eq!(
        remote_branch(&origin, &worktree),
        pushed,
        "the remote branch is neither deleted nor moved"
    );
}

#[tokio::test]
async fn canceling_a_session_leaves_its_open_pull_request_and_pushed_branch() {
    // Arrange
    let (mut app, directory, worktree, _opened) = seeded().await;
    let repository = directory.path().join("repository");
    let origin = directory.path().join("origin.git");
    super::branch_with_work(&repository, &worktree);
    let pushed = push_branch_to_origin(&repository, &origin, &worktree);
    publish(
        &app,
        &worktree,
        NodePullRequestState::Open,
        Some((
            "#12",
            ForgeKind::GitHub,
            "https://github.com/acme/repo/pull/12",
        )),
    )
    .await;
    app.services
        .set_review_request_client(Arc::new(ag_forge::MockReviewRequestClient::new()));
    let before = app
        .services
        .db()
        .node_pull_requests()
        .load_node_pull_request(&worktree)
        .await
        .expect("read");

    // Act
    // The confirmation named the worktree this cancel deletes.
    app.services
        .task_worktree_ledger
        .confirm_session_cancel("sess");
    let service = app.session_view_service();
    let session_id = "sess".into();
    let request = service.cancel_session(&session_id);
    let canceled = app.drive_session_request(request).await;
    app.services.wait_for_cleanup_tasks(None).await;

    // Assert
    assert!(canceled.is_ok(), "{canceled:?}");
    assert!(
        app.services
            .db()
            .task_worktrees()
            .load_task_worktree(&worktree)
            .await
            .expect("read")
            .is_none(),
        "the worktree went with the session"
    );
    assert_eq!(
        app.services
            .db()
            .node_pull_requests()
            .load_node_pull_request(&worktree)
            .await
            .expect("read"),
        before,
        "the record is untouched"
    );
    assert!(before.is_some_and(|record| record.state == NodePullRequestState::Open));
    assert_eq!(remote_branch(&origin, &worktree), pushed);
}

#[tokio::test]
async fn the_clause_names_the_open_pull_requests_of_a_session_or_of_one_node() {
    // Arrange
    let (app, _directory, worktree, _opened) = seeded().await;
    let unpublished = app.stay_open_clause("sess", None).await;
    publish(
        &app,
        &worktree,
        NodePullRequestState::Open,
        Some((
            "#12",
            ForgeKind::GitHub,
            "https://github.com/acme/repo/pull/12",
        )),
    )
    .await;

    // Act
    let session = app.stay_open_clause("sess", None).await;
    let node = app.stay_open_clause("sess", Some(("graph", "first"))).await;
    let other_node = app
        .stay_open_clause("sess", Some(("graph", "second")))
        .await;
    let other_graph = app.stay_open_clause("sess", Some(("other", "first"))).await;
    let other_session = app.stay_open_clause("other", None).await;

    // Assert
    let clause = "The draft pull request #12 stays open and its remote branch is not deleted.";
    assert_eq!(unpublished, "");
    assert_eq!(session, clause);
    assert_eq!(node, clause);
    assert_eq!(other_node, "");
    assert_eq!(other_graph, "");
    assert_eq!(other_session, "");
}

#[tokio::test]
async fn a_finished_pull_request_stays_out_of_the_clause() {
    // Arrange
    let (app, _directory, worktree, _opened) = seeded().await;
    publish(
        &app,
        &worktree,
        NodePullRequestState::Merged,
        Some((
            "#12",
            ForgeKind::GitHub,
            "https://github.com/acme/repo/pull/12",
        )),
    )
    .await;

    // Act
    let clause = app.stay_open_clause("sess", None).await;

    // Assert
    assert_eq!(clause, "");
}
