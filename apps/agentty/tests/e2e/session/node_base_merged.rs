//! Move a node's pull request to its new base once the one below it
//! merged, against a fake forge on this machine.
//!
//! The fake forge is a bare repository and a `gh` stand-in that reads it, as
//! in [`super::node_check_fixer`]. Draft `#12` of node `api` merged on the
//! forge, which took its change as one commit on `main`, and draft `#13` of
//! node `ui` still targets `api`'s branch. The host rebases `ui` onto the
//! forge's `main`, tells `gh` to change draft `#13`'s base to it, and pushes
//! the rebased branch to the same draft. When the forge's merge commit also
//! changed the file `ui` added, the rebase conflicts: the host hands the
//! conflict to a fixer node, which resolves it, and the host then finishes
//! the move.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ag_session::{
    GraphCompletionGate, GraphDependency, GraphExecutionRef, NodePullRequestState, TaskWorktreeId,
};
use ag_store::{NodePublishIntent, NodePullRequestFound};
use ag_worker::{GraphAdmission, GraphEnvLocation};
use agentty::db::Database;
use testty::assertion;
use testty::region::Region;
use testty::step::Step;

use super::execution_graph::{
    SESSION, git_quietly, install_claude_stub, launch_restored_calls, seed_claude_worktree_session,
    standalone_graph,
};
use super::fixture::{E2eResult, run_git_stdout};
use super::node_check_fixer::{FORGE_ADDRESS, Seed, record_session_publishing};
use crate::common::{self, BuilderEnv, FeatureTest};

/// Graph whose node `ui` builds on node `api`.
pub(super) const GRAPH: &str = "stack-graph";

/// The fake forge of one scenario, in a directory of its own.
struct FakeForge {
    /// Directory holding the bare repository and the forge's notes.
    directory: tempfile::TempDir,
}

impl FakeForge {
    /// An empty fake forge.
    fn new() -> std::io::Result<Arc<Self>> {
        Ok(Arc::new(Self {
            directory: tempfile::TempDir::new()?,
        }))
    }

    /// The bare repository standing in for the forge's.
    fn bare(&self) -> PathBuf {
        self.directory.path().join("forge.git")
    }

    /// The clone the squash merge of draft `#12` is made in.
    fn clone_folder(&self) -> PathBuf {
        self.directory.path().join("merger")
    }

    /// The file the forge's `gh` creates once draft `#13`'s base changed.
    fn retargeted(&self) -> PathBuf {
        self.directory.path().join("retargeted")
    }

    /// Where the forge's `gh` logs the base changes it served.
    fn edit_log(&self) -> PathBuf {
        self.directory.path().join("gh-edit.log")
    }

    /// Where the forge's `gh` logs the calls it does not serve.
    fn unexpected_log(&self) -> PathBuf {
        self.directory.path().join("gh-unexpected.log")
    }

    /// The commit a branch points at on the forge.
    fn tip(&self, branch: &str) -> Result<String, Box<dyn std::error::Error>> {
        run_git_stdout(
            &self.bare(),
            &["rev-parse", &format!("refs/heads/{branch}")],
        )
    }
}

/// What the forge's merge commit of draft `#12` changed.
#[derive(Clone, Copy, Eq, PartialEq)]
enum Trunk {
    /// Only `api`'s file, so the rebase of `ui` onto it applies.
    KeepsUi,
    /// The file `ui` added too, so the rebase of `ui` onto it conflicts.
    ChangesUi,
}

/// The worktree of node `node_id`.
pub(super) fn node(node_id: &str) -> TaskWorktreeId {
    TaskWorktreeId::for_node(&SESSION.into(), GRAPH, node_id)
}

/// The folder of node `node_id`'s worktree in `env`.
pub(super) fn node_folder(env: &BuilderEnv, node_id: &str) -> PathBuf {
    env.agentty_root
        .join("wt")
        .join(node(node_id).directory_name())
}

/// Seeds the completed graph `stack-graph` whose writers `api` and `ui`
/// committed in worktrees of their own, `ui` on top of `api`, the host
/// pushed both branches to `forge` and opened drafts `#12` and `#13`, and
/// the forge then merged `#12` as one commit on its `main`.
async fn seed_merged_base(env: &BuilderEnv, forge: &FakeForge, trunk: Trunk) -> E2eResult {
    let database = seed_claude_worktree_session(env).await?;
    let bare = forge.bare();
    let bare_text = bare.to_str().ok_or("UTF-8 forge path")?;
    git_quietly(
        &env.workdir,
        &["init", "-q", "--bare", "-b", "main", bare_text],
    )?;
    git_quietly(&env.workdir, &["push", "-q", bare_text, "main:main"])?;
    git_quietly(&env.workdir, &["remote", "add", "origin", FORGE_ADDRESS])?;
    env.route_origin_to(&env.workdir, FORGE_ADDRESS, &bare)?;
    record_session_publishing(&database, Seed::Red).await?;
    let mut graph = standalone_graph(GRAPH, &["api", "ui"])?;
    graph.nodes[1].dependencies.push(GraphDependency {
        node_id: "api".into(),
        gate: GraphCompletionGate::ExecutionSucceeded,
    });
    graph.validate()?;
    launch_restored_calls(&database, &graph).await?;
    let main = run_git_stdout(&env.workdir, &["rev-parse", "main"])?;
    let api = complete_node(env, &database, (&graph.id, graph.revision), "api", &main).await?;
    let ui = complete_node(env, &database, (&graph.id, graph.revision), "ui", &api).await?;
    for node_id in ["api", "ui"] {
        let branch = format!("HEAD:refs/heads/{}", node(node_id).branch());
        git_quietly(
            &node_folder(env, node_id),
            &["push", "-q", bare_text, &branch],
        )?;
    }
    merge_api_on_the_forge(env, forge, bare_text, trunk)?;
    seed_open_drafts(env, (&api, &ui)).await?;
    install_fake_forge_cli(env, forge)?;

    install_claude_stub(
        env,
        r#"#!/bin/sh
if [ "$1" = "update" ]; then exit 0; fi
if [ "$1" = "--version" ]; then printf 'claude 0.0.0-test\n'; exit 0; fi
IFS= read -r prompt
printf '%s\n' '{"type":"system","subtype":"init"}'
case "$prompt" in
  *'conflict markers'*) printf 'both\n' > ui.txt ;;
esac
printf '%s\n' '{"type":"result","subtype":"success","result":"{\"answer\":\"Done.\"}","usage":{"input_tokens":5,"output_tokens":9}}'
"#,
    )
}

/// Runs and finishes node `node_id` of the graph `(id, revision)`: its
/// worktree starts from `base`, holds one commit that writes
/// `<node_id>.txt`, and is ready. Returns the worktree's head.
pub(super) async fn complete_node(
    env: &BuilderEnv,
    database: &Database,
    (graph_id, revision): (&str, std::num::NonZeroU64),
    node_id: &str,
    base: &str,
) -> Result<String, Box<dyn std::error::Error>> {
    let folder = node_folder(env, node_id);
    let admission = database
        .graph_dispatch()
        .claim(
            graph_id,
            revision,
            node_id,
            &uuid::Uuid::new_v4().to_string(),
            &GraphEnvLocation::Folder(folder.clone()),
        )
        .await?;
    let GraphAdmission::Claimed(dispatch) = admission else {
        return Err("Expected the writer's claim".into());
    };
    git_quietly(
        &env.workdir,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            &node(node_id).branch(),
            folder.to_str().ok_or("UTF-8 worktree path")?,
            base,
        ],
    )?;
    let file = format!("{node_id}.txt");
    std::fs::write(folder.join(&file), format!("{node_id}\n"))?;
    git_quietly(&folder, &["add", &file])?;
    git_quietly(&folder, &["commit", "-q", "-m", &format!("Add {node_id}")])?;
    let worktrees = database.task_worktrees();
    worktrees
        .fix_task_worktree_base(&node(node_id), base)
        .await?;
    worktrees.mark_task_worktree_ready(&node(node_id)).await?;
    if let GraphExecutionRef::TaskAttempt { operation_id, .. } = &dispatch.record.execution {
        database
            .operations()
            .mark_session_operation_done(operation_id)
            .await?;
    }
    database
        .graph_dispatch()
        .finish(&dispatch, r#"{"answer":"Built."}"#)
        .await?;

    run_git_stdout(&folder, &["rev-parse", "HEAD"])
}

/// Makes the squash merge of draft `#12` on the forge: `main` takes `api`'s
/// change as one commit that is not `api`'s own.
fn merge_api_on_the_forge(
    env: &BuilderEnv,
    forge: &FakeForge,
    bare_text: &str,
    trunk: Trunk,
) -> E2eResult {
    let merger = forge.clone_folder();
    let merger_text = merger.to_str().ok_or("UTF-8 clone path")?;
    git_quietly(&env.workdir, &["clone", "-q", bare_text, merger_text])?;
    std::fs::write(merger.join("api.txt"), "api\n")?;
    git_quietly(&merger, &["add", "api.txt"])?;
    if trunk == Trunk::ChangesUi {
        std::fs::write(merger.join("ui.txt"), "trunk\n")?;
        git_quietly(&merger, &["add", "ui.txt"])?;
    }
    git_quietly(
        &merger,
        &[
            "-c",
            "user.name=Forge",
            "-c",
            "user.email=forge@example.com",
            "commit",
            "-q",
            "-m",
            "Add api (#12)",
        ],
    )?;

    git_quietly(&merger, &["push", "-q", "origin", "main"])
}

/// Records drafts `#12` of `api` and `#13` of `ui` open on GitHub at the
/// commits the host pushed, `#13` on `api`'s branch, read before the app's
/// pinned clock starts, so the app's polls of them are newer and their
/// readings are stored.
async fn seed_open_drafts(env: &BuilderEnv, (api, ui): (&str, &str)) -> E2eResult {
    env.close_database().await;
    let database = Database::open_with_busy_timeout_and_timestamp_source(
        &env.agentty_root
            .join(agentty::db::DB_DIR)
            .join(agentty::db::DB_FILE),
        ag_store::BACKGROUND_BUSY_TIMEOUT,
        Arc::new(|| common::PINNED_CLOCK_UNIX_SECONDS - 60),
    )
    .await?;
    let mut seeded = record_open_draft(&database, ("api", 12), None, api).await;
    if seeded.is_ok() {
        seeded = record_open_draft(&database, ("ui", 13), Some("api"), ui).await;
    }
    database.pool().close().await;

    seeded
}

/// Records draft `#<number>` of node `node_id` open on GitHub at `pushed`,
/// built on node `base`'s branch, or on `main` without one.
async fn record_open_draft(
    database: &Database,
    (node_id, number): (&str, u32),
    base: Option<&str>,
    pushed: &str,
) -> E2eResult {
    let worktree = node(node_id);
    let base_worktree = base.map(node);
    let records = database.node_pull_requests();
    records
        .begin_node_publish(
            &NodePublishIntent {
                worktree: worktree.clone(),
                generation: 1,
                graph_id: GRAPH.into(),
                node_id: node_id.into(),
                remote_name: "origin".into(),
                head_branch: worktree.branch(),
                base_branch: base_worktree
                    .as_ref()
                    .map_or_else(|| "main".into(), TaskWorktreeId::branch),
                base_worktree,
                intended_commit: pushed.into(),
            },
            None,
        )
        .await?;
    records.record_node_pushed(&worktree, 1, pushed).await?;
    records
        .record_node_pull_request_found(
            &worktree,
            1,
            &NodePullRequestFound {
                display_id: format!("#{number}"),
                forge_kind: ag_session::ForgeKind::GitHub,
                web_url: format!("https://github.com/acme/repo/pull/{number}"),
                title: format!("Add {node_id}"),
                is_draft: true,
            },
            NodePullRequestState::Open,
        )
        .await?;

    Ok(())
}

/// Installs the `gh` of `forge`: draft `#12` is merged at `api`'s branch tip,
/// draft `#13` is open at `ui`'s tip with every check passing and targets
/// `api`'s branch until its base is changed to `main`, which only that
/// change does. Every other call fails and is logged, except `gh stack`,
/// which is not installed.
fn install_fake_forge_cli(env: &BuilderEnv, forge: &FakeForge) -> E2eResult {
    let quote = |path: &Path| path.to_string_lossy().replace('\'', "'\"'\"'");
    let gh_path = env.stub_bin.join("gh");
    std::fs::write(
        &gh_path,
        format!(
            r#"#!/bin/sh
api_tip=$(git --git-dir='{bare}' rev-parse --verify -q 'refs/heads/{api_branch}')
ui_tip=$(git --git-dir='{bare}' rev-parse --verify -q 'refs/heads/{ui_branch}')
case "$*" in
  *"auth status"*) exit 0 ;;
  "stack "*) echo 'unknown command "stack" for "gh"' >&2; exit 1 ;;
  *"repos/acme/repo/pulls/12")
    printf '{{"number":12,"title":"Add api","state":"closed","merged_at":"2026-01-01T00:00:00Z","draft":false,"base":{{"ref":"main","repo":{{"id":1}}}},"head":{{"sha":"%s","repo":{{"id":1}}}}}}\n' "$api_tip"
    ;;
  *"repos/acme/repo/pulls/13")
    base='{api_branch}'
    if [ -e '{retargeted}' ]; then base=main; fi
    printf '{{"number":13,"title":"Add ui","state":"open","merged_at":null,"draft":true,"base":{{"ref":"%s","repo":{{"id":1}}}},"head":{{"sha":"%s","repo":{{"id":1}}}}}}\n' "$base" "$ui_tip"
    ;;
  "pr edit 13 --repo github.com/acme/repo --base main")
    printf '%s\n' "$*" >> '{edits}'
    : > '{retargeted}'
    ;;
  *headRefOid*" owner=acme "*" repo=repo "*" number=13"|*headRefOid*" owner=acme "*" repo=repo "*" number=13 "*)
    printf '[{{"data":{{"repository":{{"pullRequest":{{"headRefOid":"%s","mergeable":"MERGEABLE","statusCheckRollup":{{"contexts":{{"nodes":[{{"__typename":"CheckRun","name":"unit-tests","status":"COMPLETED","conclusion":"SUCCESS","detailsUrl":"https://github.com/acme/repo/actions/runs/7"}}],"pageInfo":{{"hasNextPage":false,"endCursor":null}}}}}}}}}}}}}}]\n' "$ui_tip"
    ;;
  *)
    printf '%s\n' "$*" >> '{log}'
    exit 1
    ;;
esac
"#,
            bare = quote(&forge.bare()),
            api_branch = node("api").branch(),
            ui_branch = node("ui").branch(),
            retargeted = quote(&forge.retargeted()),
            edits = quote(&forge.edit_log()),
            log = quote(&forge.unexpected_log()),
        ),
    )?;
    std::fs::set_permissions(&gh_path, std::fs::Permissions::from_mode(0o750))?;

    Ok(())
}

/// Waits until `forge` holds a rebased `ui` branch: its parent is the tip of
/// `main` and it is no longer the commit seeded.
fn wait_for_pushed_rebase(forge: Arc<FakeForge>) -> Step {
    Step::eventually(
        Duration::from_secs(30),
        Duration::from_millis(100),
        move |frame| {
            let ui = forge.tip(&node("ui").branch());
            let main = forge.tip("main");
            if let (Ok(ui), Ok(main)) = (ui, main)
                && run_git_stdout(&forge.bare(), &["rev-parse", &format!("{ui}^")]).ok()
                    == Some(main)
            {
                return Ok(());
            }

            // Retries on the next poll; on timeout the failure names the wait.
            assertion::match_text_in_region(
                frame,
                "the forge holds the rebased ui branch",
                &Region::full(frame.cols(), frame.rows()),
            )
        },
    )
}

/// The merge of the draft below moves the draft above onto the trunk: its
/// branch is rebased onto the forge's `main`, its draft gets `main` as its
/// base, the rebased branch reaches the same draft, and the merged node's
/// worktree is freed.
#[tokio::test]
async fn a_merged_base_moves_the_draft_above_it_onto_the_trunk() -> E2eResult {
    // Arrange
    let forge = FakeForge::new()?;
    let seeded = Arc::clone(&forge);
    let pushed = Arc::clone(&forge);
    let checked = Arc::clone(&forge);
    FeatureTest::new("a_merged_base_moves_the_draft_above_it")
        .with_git()
        .with_terminal_size(160, 40)
        .setup(move |env| {
            Box::pin(async move { seed_merged_base(env, &seeded, Trunk::KeepsUi).await })
        })
        .run(
            move |scenario| {
                // Act
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .wait_for_text("Graph controls", 5000)
                    .compose(&common::open_selected_session_view())
                    .wait_for_text(
                        "Rebased node \"ui\" onto main after draft #12 merged",
                        30000,
                    )
                    .wait_for_text("Pushed node \"ui\" again to draft #13", 30000)
                    .step(wait_for_pushed_rebase(pushed))
                    .capture_labeled("moved", "The chat says the draft moved onto main")
                    .press_key("w")
                    .wait_for_text("Worktrees 1/10", 10000)
                    .press_key("j")
                    .wait_for_text("PR #13 draft", 5000)
                    .capture_labeled("ui", "The draft shows main as its base")
            },
            move |_, report| {
                Box::pin(async move {
                    // Assert
                    let moved = common::frame_from_capture(&report.captures[0]);
                    let full = Region::full(moved.cols(), moved.rows());
                    for expected in [
                        "Draft #12 for node \"api\" was merged",
                        "Removed the worktree of node \"api\": draft #12 was merged",
                        "Rebased node \"ui\" onto main after draft #12 merged",
                        "Pushed node \"ui\" again to draft #13",
                    ] {
                        assertion::assert_text_in_region(&moved, expected, &full);
                    }
                    let ui = common::frame_from_capture(&report.captures[1]);
                    let full = Region::full(ui.cols(), ui.rows());
                    for expected in ["Worktrees 1/10", "PR #13 draft", "Base: main"] {
                        assertion::assert_text_in_region(&ui, expected, &full);
                    }
                    assertion::assert_not_visible(&ui, "base set by hand");
                    let edits = std::fs::read_to_string(checked.edit_log()).expect("edit log");
                    assert_eq!(
                        edits.trim(),
                        "pr edit 13 --repo github.com/acme/repo --base main"
                    );
                    assert!(!checked.unexpected_log().exists());
                })
            },
        )
        .await?;

    Ok(())
}

/// A merge that conflicts with the draft above it is resolved by a fixer
/// node: the chat says the conflict went to the node, the node's resolution
/// is committed on the forge's `main` and pushed to the same draft, whose
/// base becomes `main`.
#[tokio::test]
async fn a_conflicting_merged_base_is_resolved_by_a_fixer_node() -> E2eResult {
    // Arrange
    let forge = FakeForge::new()?;
    let seeded = Arc::clone(&forge);
    let pushed = Arc::clone(&forge);
    let checked = Arc::clone(&forge);
    FeatureTest::new("a_conflicting_merged_base_is_resolved_by_a_fixer_node")
        .with_git()
        .with_terminal_size(160, 40)
        .setup(move |env| {
            Box::pin(async move { seed_merged_base(env, &seeded, Trunk::ChangesUi).await })
        })
        .run(
            move |scenario| {
                // Act
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .wait_for_text("Graph controls", 5000)
                    .compose(&common::open_selected_session_view())
                    .wait_for_text("Rebasing node \"ui\" onto main conflicts in 1 file", 30000)
                    .capture_labeled("handed", "The chat says a fixer node resolves the conflict")
                    .wait_for_text(
                        "Resolved the conflicts of node \"ui\" with main; its pull request is \
                         updated",
                        60000,
                    )
                    .wait_for_text("Pushed node \"ui\" again to draft #13", 30000)
                    .step(wait_for_pushed_rebase(pushed))
                    .capture_labeled("resolved", "The chat says the conflict was resolved")
            },
            move |_, report| {
                Box::pin(async move {
                    // Assert
                    let handed = common::frame_from_capture(&report.captures[0]);
                    let full = Region::full(handed.cols(), handed.rows());
                    assertion::assert_text_in_region(
                        &handed,
                        "resolves them (attempt 1 of 3)",
                        &full,
                    );
                    let resolved = common::frame_from_capture(&report.captures[1]);
                    let full = Region::full(resolved.cols(), resolved.rows());
                    for expected in [
                        "Resolved the conflicts of node \"ui\" with main",
                        "Pushed node \"ui\" again to draft #13",
                    ] {
                        assertion::assert_text_in_region(&resolved, expected, &full);
                    }
                    let tip = checked.tip(&node("ui").branch()).expect("ui tip");
                    let content =
                        run_git_stdout(&checked.bare(), &["show", &format!("{tip}:ui.txt")])
                            .expect("resolved file");
                    assert_eq!(content.trim(), "both");
                    let edits = std::fs::read_to_string(checked.edit_log()).expect("edit log");
                    assert_eq!(
                        edits.trim(),
                        "pr edit 13 --repo github.com/acme/repo --base main"
                    );
                    assert!(!checked.unexpected_log().exists());
                })
            },
        )
        .await?;

    Ok(())
}
