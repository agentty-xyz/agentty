//! Linking node chains into GitHub stacks after a publishing run: a chain
//! is linked once, again only when it gains a member, a link the forge does
//! not make is said once per session and reason, a fork links one line, and
//! a forge without stacks is never asked.

use std::sync::{Arc, Mutex};

use ag_forge::{LinkStackInput, ReviewRequestError, StackLinkOutcome, StackUnavailable};
use ag_session::{
    ForgeKind, GraphNodeStatus, NodePullRequest, NodePullRequestState, STACK_LINK_KEY,
    TaskWorktreeId, TranscriptNotice, stack_unavailable_key,
};
use ag_store::{
    NODE_FOLLOW_UP_KEYS_MAX, NodeFollowUpLedger, NodePublishIntent, NodePullRequestFound,
};
use tracing::instrument::WithSubscriber;
use tracing_subscriber::layer::SubscriberExt;

use super::super::node_publish::tests::{
    MOVE_DECISIONS, MOVE_RECORDS, github_forge, graph_of, move_tables, publishing, standalone,
    use_graph,
};
use super::super::node_push::tests::LogCapture;
use super::super::task_worktree::tests::{Fixture, SESSION, worktree};
use crate::app::SessionManager;

/// What the stand-in forge answered, and the inputs it was asked to link.
type Links = Arc<Mutex<Vec<LinkStackInput>>>;

/// A fixture whose user allowed publishing to GitHub, whose graph lists
/// `nodes` as `(node, dependencies)`, and whose forge answers each link with
/// `outcome`, keeping the inputs it was asked to link.
async fn linking(
    nodes: &[(&str, &[&str])],
    outcome: impl Fn() -> Result<StackLinkOutcome, ReviewRequestError> + Send + 'static,
) -> (Fixture, Links) {
    let mut fixture = publishing(Some(true)).await;
    use_graph(
        &mut fixture,
        &graph_of(
            nodes
                .iter()
                .map(|(node, dependencies)| standalone(node, dependencies))
                .collect(),
        ),
        GraphNodeStatus::Succeeded,
    );
    let links = Links::default();
    let asked = Arc::clone(&links);
    let mut forge = github_forge();
    forge.expect_link_stack().returning(move |_, input| {
        asked.lock().expect("links").push(input);
        let answer = outcome();

        Box::pin(async move { answer })
    });
    fixture.services.set_review_request_client(Arc::new(forge));

    (fixture, links)
}

/// Records node `node`'s pull request `#<number>` open on `forge`, based on
/// node `base`'s branch, or on `main` without one.
async fn open(fixture: &Fixture, node: &str, base: Option<&str>, number: u32, forge: ForgeKind) {
    let id = worktree(node);
    let commit = format!("{number:040}");
    let records = fixture.services.db().node_pull_requests();
    let intent = NodePublishIntent {
        worktree: id.clone(),
        generation: 1,
        graph_id: "graph".into(),
        node_id: node.into(),
        remote_name: "origin".into(),
        head_branch: id.branch(),
        base_branch: base.map_or_else(|| "main".into(), |base| worktree(base).branch()),
        base_worktree: base.map(worktree),
        intended_commit: commit.clone(),
    };
    records
        .begin_node_publish(&intent, None)
        .await
        .expect("intent");
    records
        .record_node_pushed(&id, 1, &commit)
        .await
        .expect("pushed");
    let found = NodePullRequestFound {
        display_id: format!("#{number}"),
        forge_kind: forge,
        // The forge's answered address, which the notice never uses.
        web_url: format!("https://forge.invalid/answered/{number}"),
        title: format!("Add {node}"),
        is_draft: true,
    };
    records
        .record_node_pull_request_found(&id, 1, &found, NodePullRequestState::Open)
        .await
        .expect("found");
}

/// Records node `node`'s GitHub pull request `#<number>` open.
async fn open_on_github(fixture: &Fixture, node: &str, base: Option<&str>, number: u32) {
    open(fixture, node, base, number, ForgeKind::GitHub).await;
}

/// Runs the link step of the fixture's session once.
async fn link(fixture: &Fixture) {
    SessionManager::link_node_stacks(&fixture.services, SESSION).await;
}

/// The latest record of node `node`.
async fn latest(fixture: &Fixture, node: &str) -> NodePullRequest {
    fixture
        .services
        .db()
        .node_pull_requests()
        .load_node_pull_request(&worktree(node))
        .await
        .expect("record read")
        .expect("record")
}

/// The stack numbers of `nodes`' latest records.
async fn stack_numbers(fixture: &Fixture, nodes: &[&str]) -> Vec<Option<u64>> {
    let mut numbers = Vec::new();
    for node in nodes {
        numbers.push(latest(fixture, node).await.stack_number);
    }

    numbers
}

/// The follow-up ledger of node `node`'s first generation.
async fn ledger(fixture: &Fixture, id: &TaskWorktreeId) -> NodeFollowUpLedger {
    fixture
        .services
        .db()
        .node_pull_requests()
        .load_node_follow_up(id, 1)
        .await
        .expect("ledger read")
        .expect("ledger")
}

/// The display ids each link asked for, in order.
fn asked(links: &Links) -> Vec<Vec<String>> {
    links
        .lock()
        .expect("links")
        .iter()
        .map(|input| input.display_ids.clone())
        .collect()
}

/// `ids` as owned display ids.
fn ids(ids: &[&str]) -> Vec<String> {
    ids.iter().map(|id| (*id).to_string()).collect()
}

/// A link the forge made as stack `number`.
fn linked(number: Option<u64>) -> StackLinkOutcome {
    StackLinkOutcome::Linked {
        stack_number: number,
    }
}

/// A link the forge did not make, the extension being missing.
fn extension_missing() -> StackLinkOutcome {
    StackLinkOutcome::Unavailable(StackUnavailable::ExtensionMissing)
}

/// The chat notice that the extension is missing, for `urls` on `base`.
fn missing_notice(base: &str, urls: &[u32]) -> String {
    let urls = urls
        .iter()
        .map(|number| format!("https://github.com/owner/repo/pull/{number}"))
        .collect::<Vec<_>>()
        .join(" ");

    TranscriptNotice::PullRequest.format(format!(
        "Could not link the pull requests into a GitHub stack (the `gh stack` extension is not \
         installed). Their bases are set by hand. To link them yourself: `gh stack link --base \
         {base} {urls}`."
    ))
}

#[tokio::test]
async fn a_chain_of_two_is_linked_once_on_the_branch_its_bottom_targets() {
    // Arrange
    let (fixture, links) = linking(&[("api", &[]), ("ui", &["api"])], || Ok(linked(Some(7)))).await;
    open_on_github(&fixture, "api", None, 1).await;
    open_on_github(&fixture, "ui", Some("api"), 2).await;

    // Act
    link(&fixture).await;
    link(&fixture).await;

    // Assert
    assert_eq!(asked(&links), [ids(&["#1", "#2"])]);
    assert_eq!(links.lock().expect("links")[0].base_branch, "main");
    assert_eq!(
        stack_numbers(&fixture, &["api", "ui"]).await,
        [Some(7), Some(7)]
    );
    assert_eq!(fixture.written_notices(), Vec::<String>::new());
}

#[tokio::test]
async fn a_third_member_links_the_whole_chain_again() {
    // Arrange
    let (fixture, links) = linking(&[("api", &[]), ("ui", &["api"]), ("docs", &["ui"])], || {
        Ok(linked(Some(7)))
    })
    .await;
    open_on_github(&fixture, "api", None, 1).await;
    open_on_github(&fixture, "ui", Some("api"), 2).await;
    link(&fixture).await;
    open_on_github(&fixture, "docs", Some("ui"), 3).await;

    // Act
    link(&fixture).await;

    // Assert
    assert_eq!(
        asked(&links),
        [ids(&["#1", "#2"]), ids(&["#1", "#2", "#3"])]
    );
    assert_eq!(
        stack_numbers(&fixture, &["api", "ui", "docs"]).await,
        [Some(7), Some(7), Some(7)]
    );
}

#[tokio::test]
async fn a_link_the_forge_does_not_make_is_said_once_across_runs() {
    // Arrange
    let (fixture, links) = linking(&[("api", &[]), ("ui", &["api"]), ("docs", &["ui"])], || {
        Ok(extension_missing())
    })
    .await;
    open_on_github(&fixture, "api", None, 1).await;
    open_on_github(&fixture, "ui", Some("api"), 2).await;

    // Act
    link(&fixture).await;
    let first = fixture.written_notices();
    link(&fixture).await;
    open_on_github(&fixture, "docs", Some("ui"), 3).await;
    link(&fixture).await;

    // Assert
    assert_eq!(first, [missing_notice("main", &[1, 2])]);
    assert_eq!(fixture.written_notices(), Vec::<String>::new());
    assert_eq!(
        asked(&links),
        [ids(&["#1", "#2"]), ids(&["#1", "#2", "#3"])]
    );
    assert_eq!(
        stack_numbers(&fixture, &["api", "ui", "docs"]).await,
        [None, None, None]
    );
    let told = stack_unavailable_key(&StackUnavailable::ExtensionMissing);
    for node in ["api", "ui", "docs"] {
        assert_eq!(
            ledger(&fixture, &worktree(node)).await.handled_keys,
            [STACK_LINK_KEY.to_string(), told.clone()],
            "{node}"
        );
    }
}

#[tokio::test]
async fn a_ledger_with_room_for_one_key_keeps_the_link_and_says_nothing() {
    // Arrange: every ledger of the chain has room for one more key.
    let (fixture, links) = linking(
        &[("api", &[]), ("ui", &["api"])],
        || Ok(extension_missing()),
    )
    .await;
    open_on_github(&fixture, "api", None, 1).await;
    open_on_github(&fixture, "ui", Some("api"), 2).await;
    let nearly_full = NodeFollowUpLedger {
        fix_attempt_count: 0,
        handled_keys: (1..NODE_FOLLOW_UP_KEYS_MAX)
            .map(|key| format!("ci:{key}"))
            .collect(),
    };
    for node in ["api", "ui"] {
        fixture
            .services
            .db()
            .node_pull_requests()
            .record_node_follow_up(
                &worktree(node),
                1,
                &NodeFollowUpLedger::default(),
                &nearly_full,
            )
            .await
            .expect("nearly full ledger");
    }

    // Act
    link(&fixture).await;
    link(&fixture).await;

    // Assert
    assert_eq!(asked(&links).len(), 1);
    assert_eq!(fixture.written_notices(), Vec::<String>::new());
    let keys = ledger(&fixture, &worktree("api")).await.handled_keys;
    assert_eq!(keys.len(), NODE_FOLLOW_UP_KEYS_MAX);
    assert_eq!(keys.last().map(String::as_str), Some(STACK_LINK_KEY));
}

#[tokio::test]
async fn a_fork_links_its_first_dependent_and_leaves_the_second_out() {
    // Arrange
    let (fixture, links) = linking(
        &[("api", &[]), ("ui", &["api"]), ("docs", &["api"])],
        || Ok(linked(Some(4))),
    )
    .await;
    open_on_github(&fixture, "api", None, 1).await;
    open_on_github(&fixture, "ui", Some("api"), 2).await;
    open_on_github(&fixture, "docs", Some("api"), 3).await;

    // Act
    link(&fixture).await;

    // Assert
    assert_eq!(asked(&links), [ids(&["#1", "#2"])]);
    assert_eq!(
        stack_numbers(&fixture, &["api", "ui", "docs"]).await,
        [Some(4), Some(4), None]
    );
}

#[tokio::test]
async fn merge_requests_on_gitlab_are_never_linked_or_noticed() {
    // Arrange
    let (fixture, links) = linking(
        &[("api", &[]), ("ui", &["api"])],
        || Ok(extension_missing()),
    )
    .await;
    open(&fixture, "api", None, 1, ForgeKind::GitLab).await;
    open(&fixture, "ui", Some("api"), 2, ForgeKind::GitLab).await;

    // Act
    link(&fixture).await;

    // Assert
    assert_eq!(asked(&links), Vec::<Vec<String>>::new());
    assert_eq!(fixture.written_notices(), Vec::<String>::new());
    assert_eq!(stack_numbers(&fixture, &["api", "ui"]).await, [None, None]);
}

#[tokio::test]
async fn a_link_without_a_number_takes_a_members_number_or_is_not_offered_again() {
    // Arrange: `api` and `ui` link without a number; then `docs` joins a
    // chain whose members hold stack 5.
    let (fixture, links) = linking(&[("api", &[]), ("ui", &["api"]), ("docs", &["ui"])], || {
        Ok(linked(None))
    })
    .await;
    open_on_github(&fixture, "api", None, 1).await;
    open_on_github(&fixture, "ui", Some("api"), 2).await;

    // Act
    link(&fixture).await;
    link(&fixture).await;
    let unnumbered = stack_numbers(&fixture, &["api", "ui"]).await;
    let records = fixture.services.db().node_pull_requests();
    for node in ["api", "ui"] {
        records
            .record_node_pull_request_stack(&worktree(node), 1, Some(5))
            .await
            .expect("stack");
    }
    open_on_github(&fixture, "docs", Some("ui"), 3).await;
    link(&fixture).await;

    // Assert
    assert_eq!(unnumbered, [None, None]);
    assert_eq!(
        asked(&links),
        [ids(&["#1", "#2"]), ids(&["#1", "#2", "#3"])]
    );
    assert_eq!(
        stack_numbers(&fixture, &["api", "ui", "docs"]).await,
        [Some(5), Some(5), Some(5)]
    );
    assert_eq!(
        ledger(&fixture, &worktree("api")).await.handled_keys,
        [STACK_LINK_KEY]
    );
    assert_eq!(fixture.written_notices(), Vec::<String>::new());
}

#[tokio::test]
async fn a_failed_link_is_offered_again_by_the_next_run() {
    // Arrange
    let (fixture, links) = linking(&[("api", &[]), ("ui", &["api"])], || {
        Err(ReviewRequestError::OperationFailed {
            forge_kind: ForgeKind::GitHub,
            message: "unavailable".into(),
        })
    })
    .await;
    open_on_github(&fixture, "api", None, 1).await;
    open_on_github(&fixture, "ui", Some("api"), 2).await;
    let logged = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::Registry::default().with(LogCapture(Arc::clone(&logged)));

    // Act
    link(&fixture).with_subscriber(subscriber).await;
    link(&fixture).await;

    // Assert
    let logged = logged.lock().expect("logged").join("\n");
    assert!(logged.contains("unavailable"), "{logged}");
    assert_eq!(asked(&links), [ids(&["#1", "#2"]), ids(&["#1", "#2"])]);
    assert_eq!(stack_numbers(&fixture, &["api", "ui"]).await, [None, None]);
    assert_eq!(fixture.written_notices(), Vec::<String>::new());
}

#[tokio::test]
async fn a_full_ledger_keeps_its_member_offered_and_the_notice_unsaid() {
    // Arrange: every ledger of the chain is full.
    let (fixture, links) = linking(
        &[("api", &[]), ("ui", &["api"])],
        || Ok(extension_missing()),
    )
    .await;
    open_on_github(&fixture, "api", None, 1).await;
    open_on_github(&fixture, "ui", Some("api"), 2).await;
    let full = NodeFollowUpLedger {
        fix_attempt_count: 0,
        handled_keys: (0..NODE_FOLLOW_UP_KEYS_MAX)
            .map(|key| format!("ci:{key}"))
            .collect(),
    };
    for node in ["api", "ui"] {
        fixture
            .services
            .db()
            .node_pull_requests()
            .record_node_follow_up(&worktree(node), 1, &NodeFollowUpLedger::default(), &full)
            .await
            .expect("full ledger");
    }

    // Act
    link(&fixture).await;
    link(&fixture).await;

    // Assert
    assert_eq!(asked(&links).len(), 2);
    assert_eq!(fixture.written_notices(), Vec::<String>::new());
    assert_eq!(ledger(&fixture, &worktree("api")).await, full);
}

#[tokio::test]
async fn nothing_is_linked_while_the_session_may_not_publish_or_its_graph_is_gone() {
    // Arrange: the user declined in one session, the decision cannot be
    // read in another, and the graph is gone in the third.
    let mut fixtures = Vec::new();
    for _ in 0..3 {
        let (fixture, links) =
            linking(&[("api", &[]), ("ui", &["api"])], || Ok(linked(Some(7)))).await;
        open_on_github(&fixture, "api", None, 1).await;
        open_on_github(&fixture, "ui", Some("api"), 2).await;
        fixtures.push((fixture, links));
    }
    fixtures[0]
        .0
        .services
        .db()
        .node_pull_requests()
        .record_session_node_publish(&ag_session::SessionNodePublish {
            session_id: SESSION.into(),
            remote_name: "origin".into(),
            repository_url: "https://github.com/owner/repo".into(),
            is_enabled: false,
            identity: None,
            decided_at: 2,
        })
        .await
        .expect("declined");
    move_tables(&fixtures[1].0, &[MOVE_DECISIONS]).await;
    let mut graphs = ag_store::MockGraphRepository::new();
    graphs.expect_progress().returning(|_| Ok(None));
    fixtures[2]
        .0
        .services
        .set_graph_repository(Arc::new(graphs));

    for (case, (fixture, links)) in ["declined", "unreadable", "gone"].iter().zip(&fixtures) {
        // Act
        link(fixture).await;

        // Assert
        assert_eq!(asked(links), Vec::<Vec<String>>::new(), "{case}");
    }
}

#[tokio::test]
async fn a_store_that_fails_before_or_after_the_link_stops_the_step_and_logs_it() {
    // Arrange: one session cannot list its records; in the other, the
    // records move aside while the forge links.
    let (unlisted, unlisted_links) =
        linking(&[("api", &[]), ("ui", &["api"])], || Ok(linked(Some(7)))).await;
    let mut moved = publishing(Some(true)).await;
    move_tables(&unlisted, &[MOVE_RECORDS]).await;
    let pool = moved.pool.clone();
    use_graph(
        &mut moved,
        &graph_of(vec![standalone("api", &[]), standalone("ui", &["api"])]),
        GraphNodeStatus::Succeeded,
    );
    let mut forge = github_forge();
    forge.expect_link_stack().returning(move |_, _| {
        let pool = pool.clone();

        Box::pin(async move {
            sqlx::query(MOVE_RECORDS)
                .execute(&pool)
                .await
                .expect("records moved");

            Ok(linked(Some(7)))
        })
    });
    moved.services.set_review_request_client(Arc::new(forge));
    open_on_github(&moved, "api", None, 1).await;
    open_on_github(&moved, "ui", Some("api"), 2).await;

    // Act
    link(&unlisted).await;
    link(&moved).await;

    // Assert
    assert_eq!(asked(&unlisted_links), Vec::<Vec<String>>::new());
    assert_eq!(moved.written_notices(), Vec::<String>::new());
}
