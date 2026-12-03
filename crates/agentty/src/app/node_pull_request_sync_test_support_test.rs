//! Seeds node pull request records for the tests of the poll, the sync
//! orchestrator, and the reducer.

use ag_session::{ForgeKind, NodePullRequestState, TaskWorktreeId};
use ag_store::{NodePublishIntent, NodePullRequestFound};

use crate::infra::db::AppRepositories;

/// Records generation 1 of `worktree`, node `api` into `main`, as pushed at
/// `pushed` and open as GitHub draft `#<number>` of `o/r`, through the
/// store's own transitions. The worktree's session must exist.
///
/// # Panics
/// Panics when the store refuses a step.
pub(crate) async fn seed_open_node_pull_request(
    db: &AppRepositories,
    worktree: &TaskWorktreeId,
    number: u32,
    pushed: &str,
) {
    let records = db.node_pull_requests();
    let intent = NodePublishIntent {
        worktree: worktree.clone(),
        generation: 1,
        graph_id: "graph".into(),
        node_id: "api".into(),
        remote_name: "origin".into(),
        head_branch: format!("wt/{}", worktree.worktree_id),
        base_branch: "main".into(),
        base_worktree: None,
        intended_commit: pushed.into(),
    };
    records
        .begin_node_publish(&intent, None)
        .await
        .expect("begin");
    records
        .record_node_pushed(worktree, 1, pushed)
        .await
        .expect("pushed");
    let found = NodePullRequestFound {
        display_id: format!("#{number}"),
        forge_kind: ForgeKind::GitHub,
        web_url: format!("https://github.com/o/r/pull/{number}"),
        title: "Add api".into(),
        is_draft: true,
    };
    records
        .record_node_pull_request_found(worktree, 1, &found, NodePullRequestState::Open)
        .await
        .expect("found");
}
