//! Fix the failing checks of a published node's pull request with a fixer
//! node, against a fake forge on this machine.
//!
//! The fake forge is a bare repository and a `gh` stand-in that reads it.
//! The project's `origin` names a GitHub address, which the host records
//! and publishes to, and only the stand-in `git` rewrites it to the bare
//! repository, inside the host's own network repositories; see
//! [`BuilderEnv::route_origin_to`]. Agentty itself never learns of the
//! rewrite, so its refusal of addresses on this machine stays in force.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ag_session::{CommitIdentity, GraphExecutionRef, SessionNodePublish, TaskWorktreeId};
use ag_store::{NodeFollowUpLedger, NodePublishIntent, NodePullRequestFound};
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
use crate::common::{self, BuilderEnv, FeatureTest};

/// Graph whose node `api` owns the published worktree.
const GRAPH: &str = "fix-graph";

/// The GitHub address the project's `origin` names.
pub(super) const FORGE_ADDRESS: &str = "git@github.com:acme/repo.git";

/// The fake forge of one scenario, in a directory of its own: a bare
/// repository whose node branch draft `#12` carries.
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

    /// The file naming the commit whose checks fail.
    fn red_file(&self) -> PathBuf {
        self.directory.path().join("red")
    }

    /// The file the forge's `gh` creates once it marked draft `#12` ready
    /// for review.
    fn marked_ready(&self) -> PathBuf {
        self.directory.path().join("marked-ready")
    }

    /// Where the app's `git` logs every push it attempts, in the scenario
    /// whose `origin` the host never recorded.
    fn push_log(&self) -> PathBuf {
        self.directory.path().join("git-push.log")
    }

    /// Where the forge's `gh` logs the calls it does not serve.
    fn unexpected_log(&self) -> PathBuf {
        self.directory.path().join("gh-unexpected.log")
    }

    /// The commit whose checks fail.
    fn red_commit(&self) -> std::io::Result<String> {
        Ok(std::fs::read_to_string(self.red_file())?.trim().to_string())
    }

    /// The commit the node branch points at on the forge.
    fn branch_tip(&self) -> Result<String, Box<dyn std::error::Error>> {
        run_git_stdout(
            &self.bare(),
            &[
                "rev-parse",
                &format!("refs/heads/{}", node_worktree().branch()),
            ],
        )
    }

    /// The fix the forge holds: `fixed.txt` at the node branch's tip, when
    /// that tip is not the commit whose checks fail.
    fn pushed_fix(&self) -> Option<String> {
        let tip = self.branch_tip().ok()?;
        if tip == self.red_commit().ok()? {
            return None;
        }

        run_git_stdout(&self.bare(), &["show", &format!("{tip}:fixed.txt")]).ok()
    }
}

/// The node `api`'s worktree.
fn node_worktree() -> TaskWorktreeId {
    TaskWorktreeId::for_node(&SESSION.into(), GRAPH, "api")
}

/// The folder of the node `api`'s worktree in `env`.
fn node_folder(env: &BuilderEnv) -> PathBuf {
    env.agentty_root
        .join("wt")
        .join(node_worktree().directory_name())
}

/// What a scenario seeds beyond the red draft of
/// [`seed_failing_node_draft`].
#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum Seed {
    /// Nothing more: the fixer is still to come.
    Red,
    /// The fixer's commit, already pushed to the draft.
    Fixed,
    /// `origin` names the bare repository itself, a path on this machine,
    /// and the host recorded no remote for the session.
    UnrecordedOriginOnThisMachine,
}

/// Seeds the completed graph `fix-graph` whose writer `api` committed in
/// its worktree, and the host pushed that commit to `forge`, where draft
/// `#12` holds it and its `unit-tests` check failed; `seed` says what else.
/// The session allows publishing to the GitHub repository `origin` names,
/// which the host recorded as the session's remote. The provider stub
/// fixes the check by writing `fixed.txt` in the fixer's worktree.
async fn seed_failing_node_draft(env: &BuilderEnv, forge: &FakeForge, seed: Seed) -> E2eResult {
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
    record_session_publishing(&database, seed).await?;
    let red_commit = seed_completed_writer(env, &database).await?;
    std::fs::write(forge.red_file(), &red_commit)?;
    let folder = node_folder(env);
    let mut pushed = red_commit;
    if seed == Seed::Fixed {
        std::fs::write(folder.join("fixed.txt"), "fixed\n")?;
        git_quietly(&folder, &["add", "fixed.txt"])?;
        git_quietly(&folder, &["commit", "-q", "-m", "Fix unit tests"])?;
        pushed = run_git_stdout(&folder, &["rev-parse", "HEAD"])?;
    }
    let branch = node_worktree().branch();
    git_quietly(
        &folder,
        &[
            "push",
            "-q",
            bare_text,
            &format!("HEAD:refs/heads/{branch}"),
        ],
    )?;
    if seed == Seed::UnrecordedOriginOnThisMachine {
        git_quietly(&env.workdir, &["remote", "set-url", "origin", bare_text])?;
        let log = forge.push_log().to_string_lossy().replace('\'', "'\"'\"'");
        env.install_git_stub(&format!(
            "case \" $* \" in\n  *\" push \"*) printf '%s\\n' \"$*\" >> '{log}' ;;\nesac\n"
        ))?;
    }
    seed_open_draft(env, &pushed, seed == Seed::Fixed).await?;
    install_fake_forge_cli(env, forge)?;

    install_claude_stub(
        env,
        r#"#!/bin/sh
if [ "$1" = "update" ]; then exit 0; fi
if [ "$1" = "--version" ]; then printf 'claude 0.0.0-test\n'; exit 0; fi
IFS= read -r prompt
printf '%s\n' '{"type":"system","subtype":"init"}'
case "$prompt" in
  *'has failed checks'*) printf 'fixed\n' > fixed.txt ;;
esac
printf '%s\n' '{"type":"result","subtype":"success","result":"{\"answer\":\"Fixed the unit tests.\"}","usage":{"input_tokens":5,"output_tokens":9}}'
"#,
    )
}

/// Records the user's decision to publish node branches to the GitHub
/// repository and, unless `seed` leaves it out, `origin`'s GitHub address
/// as the session's remote, as the host does when it makes the session's
/// worktree.
pub(super) async fn record_session_publishing(database: &Database, seed: Seed) -> E2eResult {
    record_session_publishing_to(
        database,
        seed,
        (FORGE_ADDRESS, "https://github.com/acme/repo"),
    )
    .await
}

/// Records the user's decision to publish node branches to the repository
/// at `repository_url` and, unless `seed` leaves it out, `address` as the
/// session's remote, as the host does when it makes the session's worktree.
pub(super) async fn record_session_publishing_to(
    database: &Database,
    seed: Seed,
    (address, repository_url): (&str, &str),
) -> E2eResult {
    if seed != Seed::UnrecordedOriginOnThisMachine {
        database
            .sessions()
            .record_session_remote(
                SESSION,
                &agentty::infra::db::SessionRemote {
                    fetch_url: address.into(),
                    push_urls: vec![address.into()],
                },
                Some(1_700_000_000),
            )
            .await?;
    }
    database
        .node_pull_requests()
        .record_session_node_publish(&SessionNodePublish {
            session_id: SESSION.into(),
            remote_name: "origin".into(),
            repository_url: repository_url.into(),
            is_enabled: true,
            identity: Some(CommitIdentity {
                name: "Test".into(),
                email: "test@test.com".into(),
            }),
            decided_at: 1,
        })
        .await?;

    Ok(())
}

/// Launches `fix-graph` and finishes its writer `api`, whose ready worktree
/// holds one commit on `main`, which it returns.
async fn seed_completed_writer(
    env: &BuilderEnv,
    database: &Database,
) -> Result<String, Box<dyn std::error::Error>> {
    let graph = standalone_graph(GRAPH, &["api"])?;
    launch_restored_calls(database, &graph).await?;
    let main = run_git_stdout(&env.workdir, &["rev-parse", "main"])?;
    let folder = node_folder(env);
    let admission = database
        .graph_dispatch()
        .claim(
            &graph.id,
            graph.revision,
            "api",
            &uuid::Uuid::from_u128(1).to_string(),
            &GraphEnvLocation::Folder(folder.clone()),
        )
        .await?;
    let GraphAdmission::Claimed(dispatch) = admission else {
        return Err("Expected the writer's claim".into());
    };
    let branch = node_worktree().branch();
    git_quietly(
        &env.workdir,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            &branch,
            folder.to_str().ok_or("UTF-8 worktree path")?,
            &main,
        ],
    )?;
    std::fs::write(folder.join("api.txt"), "api\n")?;
    git_quietly(&folder, &["add", "api.txt"])?;
    git_quietly(&folder, &["commit", "-q", "-m", "Add api"])?;
    let worktrees = database.task_worktrees();
    worktrees
        .fix_task_worktree_base(&node_worktree(), &main)
        .await?;
    worktrees.mark_task_worktree_ready(&node_worktree()).await?;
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

/// Records draft `#12` of `api`'s branch open on GitHub at `pushed`, the
/// commit the host pushed, read before the app's pinned clock starts, so
/// the app's polls of it are newer and their readings are stored. With
/// `checks_seen`, an earlier poll already saw the draft's one passing check
/// at `pushed`, because the host acts on a draft's finished checks only once
/// two polls in a row show the same ones and the app's next scheduled poll
/// comes long after the scenario's wait.
async fn seed_open_draft(env: &BuilderEnv, pushed: &str, checks_seen: bool) -> E2eResult {
    env.close_database().await;
    let database = Database::open_with_busy_timeout_and_timestamp_source(
        &env.agentty_root
            .join(agentty::db::DB_DIR)
            .join(agentty::db::DB_FILE),
        ag_store::BACKGROUND_BUSY_TIMEOUT,
        Arc::new(|| common::PINNED_CLOCK_UNIX_SECONDS - 60),
    )
    .await?;
    let mut seeded = record_open_draft(&database, pushed).await;
    if seeded.is_ok() && checks_seen {
        seeded = record_checks_seen(&database, pushed).await;
    }
    database.pool().close().await;

    seeded
}

/// Records draft `#12` of `api`'s branch open on GitHub at `pushed` in
/// `database`.
async fn record_open_draft(database: &Database, pushed: &str) -> E2eResult {
    let worktree = node_worktree();
    let records = database.node_pull_requests();
    records
        .begin_node_publish(
            &NodePublishIntent {
                worktree: worktree.clone(),
                generation: 1,
                graph_id: GRAPH.into(),
                node_id: "api".into(),
                remote_name: "origin".into(),
                head_branch: worktree.branch(),
                base_branch: "main".into(),
                base_worktree: None,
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
                display_id: "#12".into(),
                forge_kind: ag_session::ForgeKind::GitHub,
                web_url: "https://github.com/acme/repo/pull/12".into(),
                title: "Add api".into(),
                is_draft: true,
            },
            ag_session::NodePullRequestState::Open,
        )
        .await?;

    Ok(())
}

/// Records in `database` that a poll saw draft `#12`'s one passing check at
/// `pushed`, as the host notes it for the next poll to act on; see
/// `settled_key` in the host's follow-up planner.
async fn record_checks_seen(database: &Database, pushed: &str) -> E2eResult {
    let worktree = node_worktree();
    let records = database.node_pull_requests();
    let previous = records
        .load_node_follow_up(&worktree, 1)
        .await?
        .ok_or("the draft's follow-up ledger")?;
    let next = NodeFollowUpLedger {
        handled_keys: vec![format!("settled:{pushed}:1-0-0")],
        ..previous.clone()
    };
    if !records
        .record_node_follow_up(&worktree, 1, &previous, &next)
        .await?
    {
        return Err("the follow-up ledger moved while seeding".into());
    }

    Ok(())
}

/// Installs the `gh` of `forge`: draft `#12`'s head is the node branch's
/// tip there, its `unit-tests` check fails at the commit seeded red and
/// passes at any other, and it stays a draft until it is marked ready for
/// review. Every other call fails and is logged.
fn install_fake_forge_cli(env: &BuilderEnv, forge: &FakeForge) -> E2eResult {
    let quote = |path: &Path| path.to_string_lossy().replace('\'', "'\"'\"'");
    let gh_path = env.stub_bin.join("gh");
    std::fs::write(
        &gh_path,
        format!(
            r#"#!/bin/sh
tip=$(git --git-dir='{bare}' rev-parse --verify -q 'refs/heads/{branch}')
case "$*" in
  *"auth status"*) exit 0 ;;
  *"repos/acme/repo/pulls/12")
    draft=true
    if [ -e '{ready}' ]; then draft=false; fi
    printf '{{"number":12,"title":"Add api","state":"open","merged_at":null,"draft":%s,"base":{{"ref":"main","repo":{{"id":1}}}},"head":{{"sha":"%s","repo":{{"id":1}}}}}}\n' "$draft" "$tip"
    ;;
  "pr ready 12 --repo github.com/acme/repo") : > '{ready}' ;;
  *headRefOid*" owner=acme "*" repo=repo "*" number=12"|*headRefOid*" owner=acme "*" repo=repo "*" number=12 "*)
    conclusion=SUCCESS
    if [ "$tip" = "$(cat '{red}')" ]; then conclusion=FAILURE; fi
    printf '[{{"data":{{"repository":{{"pullRequest":{{"headRefOid":"%s","mergeable":"MERGEABLE","statusCheckRollup":{{"contexts":{{"nodes":[{{"__typename":"CheckRun","name":"unit-tests","status":"COMPLETED","conclusion":"%s","detailsUrl":"https://github.com/acme/repo/actions/runs/7"}}],"pageInfo":{{"hasNextPage":false,"endCursor":null}}}}}}}}}}}}}}]\n' "$tip" "$conclusion"
    ;;
  *)
    printf '%s\n' "$*" >> '{log}'
    exit 1
    ;;
esac
"#,
            bare = quote(&forge.bare()),
            branch = node_worktree().branch(),
            red = quote(&forge.red_file()),
            log = quote(&forge.unexpected_log()),
            ready = quote(&forge.marked_ready()),
        ),
    )?;
    std::fs::set_permissions(&gh_path, std::fs::Permissions::from_mode(0o750))?;

    Ok(())
}

/// Waits until `forge` holds the fixer's commit on the node branch.
fn wait_for_pushed_fix(forge: Arc<FakeForge>) -> Step {
    Step::eventually(
        Duration::from_secs(30),
        Duration::from_millis(100),
        move |frame| {
            if forge.pushed_fix().is_some() {
                return Ok(());
            }

            // Retries on the next poll; on timeout the failure names the wait.
            assertion::match_text_in_region(
                frame,
                "the forge holds the fixer's commit",
                &Region::full(frame.cols(), frame.rows()),
            )
        },
    )
}

/// A red check of a published node's draft gets a fixer node, which runs in
/// the node's worktree; the host commits its fix and pushes it to the same
/// draft on the forge.
#[tokio::test]
async fn a_failing_node_check_gets_a_fixer_whose_commit_reaches_the_same_draft() -> E2eResult {
    // Arrange
    let forge = FakeForge::new()?;
    let seeded = Arc::clone(&forge);
    let pushed = Arc::clone(&forge);
    let checked = Arc::clone(&forge);
    FeatureTest::new("a_failing_node_check_gets_a_fixer")
        .with_git()
        .with_terminal_size(160, 40)
        .setup(move |env| {
            Box::pin(async move { seed_failing_node_draft(env, &seeded, Seed::Red).await })
        })
        .run(
            move |scenario| {
                // Act
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .wait_for_text("Graph controls", 5000)
                    .compose(&common::open_selected_session_view())
                    .wait_for_text("with node \"fix-", 15000)
                    .capture_labeled("fixing", "The chat names the fixer node")
                    .wait_for_text("again to draft #12", 30000)
                    .step(wait_for_pushed_fix(pushed))
                    .capture_labeled("pushed", "The fix reached the same draft")
            },
            move |_, report| {
                Box::pin(async move {
                    // Assert
                    let fixing = common::frame_from_capture(&report.captures[0]);
                    let full = Region::full(fixing.cols(), fixing.rows());
                    assertion::assert_text_in_region(
                        &fixing,
                        "Fixing 1 failing check: unit-tests of draft #12 for node \"api\" with \
                         node \"fix-",
                        &full,
                    );
                    let pushed = common::frame_from_capture(&report.captures[1]);
                    let full = Region::full(pushed.cols(), pushed.rows());
                    for expected in [
                        "[Commit] committed node fix-",
                        "Pushed node \"api\" again to draft #12",
                    ] {
                        assertion::assert_text_in_region(&pushed, expected, &full);
                    }
                    // The fix is amended into the node's own commit, which
                    // still holds the node's work and builds on `main`.
                    let tip = checked.branch_tip().expect("forge branch");
                    let bare = checked.bare();
                    let parent =
                        run_git_stdout(&bare, &["rev-parse", &format!("{tip}^")]).expect("parent");
                    let main = run_git_stdout(&bare, &["rev-parse", "main"]).expect("main");
                    let work = run_git_stdout(&bare, &["show", &format!("{tip}:api.txt")])
                        .expect("the node's work");
                    assert_eq!(checked.pushed_fix().as_deref(), Some("fixed"));
                    assert_eq!(work, "api");
                    assert_eq!(parent, main);
                    assert!(!checked.unexpected_log().exists());
                })
            },
        )
        .await?;

    Ok(())
}

/// Once the fixer's commit is on the draft, the next poll reads its checks
/// green: the host marks the draft ready for review instead of adding a
/// further fixer.
#[tokio::test]
async fn a_pushed_fix_reads_green_and_the_draft_becomes_ready() -> E2eResult {
    // Arrange
    let forge = FakeForge::new()?;
    let seeded = Arc::clone(&forge);
    FeatureTest::new("a_pushed_fix_reads_green_and_the_draft_becomes_ready")
        .with_git()
        .with_terminal_size(160, 40)
        .setup(move |env| {
            Box::pin(async move { seed_failing_node_draft(env, &seeded, Seed::Fixed).await })
        })
        .run(
            move |scenario| {
                // Act
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .wait_for_text("Graph controls", 5000)
                    .compose(&common::open_selected_session_view())
                    .wait_for_text("is ready for review", 15000)
                    .capture_labeled("ready", "The green draft is ready for review")
            },
            move |_, report| {
                Box::pin(async move {
                    // Assert
                    let ready = common::frame_from_capture(&report.captures[0]);
                    let full = Region::full(ready.cols(), ready.rows());
                    assertion::assert_text_in_region(
                        &ready,
                        "Draft #12 for node \"api\" passed its checks and is ready for review. \
                         Merge it on GitHub.",
                        &full,
                    );
                    assert!(!ready.all_text().contains("Fixing"));
                    assert!(forge.marked_ready().is_file());
                    assert!(!forge.unexpected_log().exists());
                })
            },
        )
        .await?;

    Ok(())
}

/// A session whose `origin` names the forge's bare repository itself, a
/// path on this machine the host never recorded, gets no push: the publish
/// run refuses the address and the fixer's commit stays local.
#[tokio::test]
async fn a_fix_is_not_pushed_to_an_unrecorded_origin_on_this_machine() -> E2eResult {
    // Arrange
    let forge = FakeForge::new()?;
    let seeded = Arc::clone(&forge);
    FeatureTest::new("a_fix_is_not_pushed_to_an_unrecorded_origin")
        .with_git()
        .with_terminal_size(160, 40)
        .setup(move |env| {
            Box::pin(async move {
                seed_failing_node_draft(env, &seeded, Seed::UnrecordedOriginOnThisMachine).await
            })
        })
        .run(
            |scenario| {
                // Act
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .wait_for_text("Graph controls", 5000)
                    .compose(&common::open_selected_session_view())
                    .wait_for_text("[Commit] committed node fix-", 30000)
                    // The refusal is a session status the screen does not
                    // show, so give the publish run that follows the commit
                    // the time a push takes elsewhere; any push it tried
                    // would be logged.
                    .wait_for_stable_frame(2000, 10000)
                    .capture_labeled("refused", "The fix is committed, not pushed")
            },
            move |_, report| {
                Box::pin(async move {
                    // Assert
                    let refused = common::frame_from_capture(&report.captures[0]).all_text();
                    assert!(!refused.contains("again to draft #12"));
                    assert_eq!(forge.branch_tip().ok(), forge.red_commit().ok());
                    assert!(!forge.push_log().exists());
                    assert!(!forge.unexpected_log().exists());
                })
            },
        )
        .await?;

    Ok(())
}
