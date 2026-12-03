//! Session merge, rebase, and push.

use std::error::Error;
use std::io;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

#[cfg(unix)]
use ag_session::test_support as model_fixture;
use agentty::db::{DB_DIR, DB_FILE};
use agentty::domain::session_message::SessionMessageKind;
use testty::assertion;
use testty::region::Region;
use tokio::sync::oneshot;

use super::fixture::{
    E2eResult, GIT_STUB_SUBCOMMAND, record_review_session_repository, run_git,
    seed_rebase_transcript_session_with_delay, seed_session_title_candidate_project,
};
use crate::common::{BuilderEnv, FeatureTest, SessionSeed};
use crate::{common, test_support};

/// Stable id for the session whose branch conflicts with `main`.
const MERGE_CONFLICT_SESSION_ID: &str = "merge-conflict-0001";

/// Seeds a review-ready worktree whose committed change conflicts with a
/// newer commit on the stored base branch.
async fn seed_merge_conflict_session(env: &BuilderEnv) -> Result<(), Box<dyn std::error::Error>> {
    seed_merge_conflict_session_with_model(env, model_fixture::CODEX_MODEL_ID).await
}

/// Seeds the merge-conflict fixture with a specific persisted agent model.
async fn seed_merge_conflict_session_with_model(
    env: &BuilderEnv,
    model: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    common::seed_session(
        env,
        SessionSeed::regular(MERGE_CONFLICT_SESSION_ID, model, "main", "Review")
            .with_title("Update shared configuration"),
    )
    .await?;

    (async {
        let database = common::open_database(env).await?;
        test_support::persist_active_tab_for_test(&database, agentty::app::Tab::Sessions).await
    })
    .await?;

    std::fs::write(env.workdir.join("shared.txt"), "initial\n")?;
    run_git(&env.workdir, &["add", "shared.txt"])?;
    run_git(&env.workdir, &["commit", "-m", "Add shared configuration"])?;

    let session_worktree =
        test_support::session_folder(&env.agentty_root.join("wt"), MERGE_CONFLICT_SESSION_ID);
    let session_worktree_text = session_worktree
        .to_str()
        .ok_or_else(|| std::io::Error::other("session worktree path is not UTF-8"))?;
    run_git(
        &env.workdir,
        &[
            "worktree",
            "add",
            "-b",
            "wt/merge-co",
            session_worktree_text,
            "main",
        ],
    )?;
    std::fs::write(session_worktree.join("shared.txt"), "session change\n")?;
    run_git(&session_worktree, &["add", "shared.txt"])?;
    run_git(
        &session_worktree,
        &["commit", "-m", "Change session configuration"],
    )?;

    std::fs::write(env.workdir.join("shared.txt"), "main change\n")?;
    run_git(&env.workdir, &["add", "shared.txt"])?;
    run_git(&env.workdir, &["commit", "-m", "Change main configuration"])?;

    Ok(())
}

/// Seeds an assisted rebase conflict whose staged resolution is rejected by
/// the effective pre-commit hook.
///
/// The `agy` stub also serves the focused review that starts once the
/// session returns to review. It answers that review with an empty, valid
/// result and leaves the worktree untouched. A malformed review would print a
/// long failure that scrolls the sync outcome out of the captured frame.
async fn seed_rebase_pre_commit_hook_session(
    env: &BuilderEnv,
    allow_repair: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    seed_merge_conflict_session_with_model(env, "gemini-4-argon").await?;

    let antigravity_path = env.stub_bin.join("agy");
    let script = r#"#!/bin/sh
if [ "$1" = "update" ]; then exit 0; fi
if [ "$1" = "--version" ]; then printf 'agy 1.6.0\n'; exit 0; fi

printf '%s\n' '{"event":"init","conversation_id":"rebase-hook-test","init":{"cwd":"stub"}}'
turn=0
while IFS= read -r prompt_event; do
  turn=$((turn + 1))
  case "$prompt_event" in
    *"Review the Git diff for display in a terminal UI."*)
      structured='{"project_impact":[],"suggestions":[]}'
      escaped='{\"project_impact\":[],\"suggestions\":[]}'
      ;;
    *"Repair the pre-commit hook failure"*)
      printf 'validated resolution\n' > shared.txt
      structured='{"answer":"Repaired the pre-commit hook failure."}'
      escaped='{\"answer\":\"Repaired the pre-commit hook failure.\"}'
      ;;
    *)
      printf 'resolved by rebase assistance\n' > shared.txt
      structured='{"answer":"Resolved the staged rebase conflict."}'
      escaped='{\"answer\":\"Resolved the staged rebase conflict.\"}'
      ;;
  esac
  printf '{"event":"step_update","step_update":{"conversation_id":"rebase-hook-test","step_index":%s,"state":"DONE","step_type":"agent_response","usage":{"input_tokens":4,"output_tokens":4}}}\n' "$turn"
  printf '{"event":"result","result":{"conversation_id":"rebase-hook-test","status":"SUCCESS","response":"%s","structured_output":%s,"error":"","duration_seconds":0.1,"num_turns":%s,"usage":{"input_tokens":4,"output_tokens":4,"thinking_tokens":0,"cache_read_tokens":0,"total_tokens":8}}}\n' "$escaped" "$structured" "$turn"
done
"#;
    std::fs::write(&antigravity_path, script)?;
    #[cfg(unix)]
    std::fs::set_permissions(&antigravity_path, std::fs::Permissions::from_mode(0o750))?;

    let pre_commit_hook = env.workdir.join(".git").join("hooks").join("pre-commit");
    let hook_script = if allow_repair {
        "#!/bin/sh\nif [ \"$(git show :shared.txt)\" = \"validated resolution\" ]; then exit 0; \
         fi\nprintf 'resolved conflict rejected by pre-commit hook\\n' >&2\nexit 1\n"
    } else {
        "#!/bin/sh\nprintf 'resolved conflict rejected by pre-commit hook\\n' >&2\nexit 1\n"
    };
    std::fs::write(&pre_commit_hook, hook_script)?;
    #[cfg(unix)]
    std::fs::set_permissions(&pre_commit_hook, std::fs::Permissions::from_mode(0o750))?;

    Ok(())
}

/// Seeds a review-ready transcript and delays its Git rebase long enough to
/// inspect the in-progress session output ordering.
async fn seed_rebase_transcript_session(
    env: &BuilderEnv,
) -> Result<(), Box<dyn std::error::Error>> {
    seed_rebase_transcript_session_with_delay(env, "sleep 5").await?;
    let database = common::open_database(env).await?;
    database
        .sessions()
        .update_session_focused_review(
            "review-shortcut-0001",
            Some(agentty::domain::review::FocusedReviewStatus::Partial),
            Some("42".to_string()),
            Some("Pre-rebase finding.\n\nPartial review: interrupted".to_string()),
        )
        .await?;

    Ok(())
}

/// Seeds one synced published session whose next completed turn appends a
/// durable commit notice and then starts a delayed auto-push, leaving the
/// earlier sync result, the turn commit notice, and the auto-push progress row
/// visible in one frame.
async fn seed_published_session_output_chronology(
    env: &BuilderEnv,
) -> Result<(), Box<dyn std::error::Error>> {
    seed_session_title_candidate_project(env).await?;

    let session_id = "review-shortcut-0001";
    common::seed_session(
        env,
        SessionSeed::regular(session_id, "claude-haiku-5-5", "main", "Review")
            .with_title("Chronological session output"),
    )
    .await?;

    // The session worktree must stay a linked worktree of the project
    // checkout; a standalone repository trips the session isolation guard and
    // the turn never starts.
    let remote_path = env.agentty_root.join("chronology-remote.git");
    let remote_path_text = remote_path.to_string_lossy().into_owned();
    run_git(&env.workdir, &["init", "--bare", remote_path_text.as_str()])?;
    run_git(
        &env.workdir,
        &["remote", "add", "origin", remote_path_text.as_str()],
    )?;
    run_git(&env.workdir, &["push", "--set-upstream", "origin", "main"])?;

    let session_worktree = test_support::session_folder(&env.agentty_root.join("wt"), session_id);
    let session_worktree_text = session_worktree.to_string_lossy().into_owned();
    run_git(
        &env.workdir,
        &[
            "worktree",
            "add",
            "-b",
            "wt/review-s",
            session_worktree_text.as_str(),
        ],
    )?;
    run_git(
        &session_worktree,
        &["push", "--set-upstream", "origin", "wt/review-s"],
    )?;
    record_review_session_repository(env).await?;

    (async {
        let database = common::open_database(env).await?;
        database
            .sessions()
            .record_session_published_push(
                session_id,
                "origin/wt/review-s",
                "1111111111111111111111111111111111111111",
            )
            .await?;
        database
            .sessions()
            .append_session_message(
                session_id,
                SessionMessageKind::WorkflowNotice,
                "\n[Sync] Successfully synced wt/review-s onto origin/main\n",
            )
            .await
    })
    .await?;

    let real_git = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .map(|path| path.join("git"))
        .find(|path| path.is_file())
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "git not found"))?;
    let git_path = env.stub_bin.join("git");
    let script = format!(
        r#"#!/bin/sh
{GIT_STUB_SUBCOMMAND}
case "$cmd" in
  push)
    if [ -n "${{AGENTTY_TEST_PUSH_GATE:-}}" ]; then
      while [ ! -f "$AGENTTY_TEST_PUSH_GATE/release" ]; do sleep 0.01; done
    else
      sleep 8
    fi
    ;;
esac
exec '{}' "$@"
"#,
        real_git.display()
    );
    std::fs::write(&git_path, script)?;
    #[cfg(unix)]
    std::fs::set_permissions(&git_path, std::fs::Permissions::from_mode(0o750))?;

    Ok(())
}

/// Verify that a session branch conflicting with its stored base is marked in
/// both the Sessions list and the open session header.
#[tokio::test]
async fn test_session_merge_conflict_alert() -> E2eResult {
    // Arrange, Act, Assert
    FeatureTest::new("session_merge_conflict_alert")
        .with_git()
        .setup(|env| Box::pin(async move { seed_merge_conflict_session(env).await }))
        .zola(
            "See merge conflicts before syncing",
            "Agentty marks sessions whose branch conflicts with its base branch in the list and \
             session view.",
            45,
        )
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .wait_for_text("[merge conflict]", 10000)
                    .viewing_pause_ms(1500)
                    .capture_labeled(
                        "session_list_alert",
                        "The conflicting session is marked beside its title",
                    )
                    .press_key("Enter")
                    .wait_for_text("Merge conflict with main", 5000)
                    .viewing_pause_ms(1500)
                    .capture_labeled(
                        "session_view_alert",
                        "The session header names the conflicting base branch",
                    )
            },
            |frame, report| {
                Box::pin(async move {
                    let list_frame = common::frame_from_capture(&report.captures[0]);
                    let list_region = Region::full(list_frame.cols(), list_frame.rows());
                    assertion::assert_text_in_region(&list_frame, "[merge conflict]", &list_region);

                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, "Merge conflict with main", &full);
                })
            },
        )
        .await?;

    Ok(())
}

/// Verify assisted rebase conflict resolutions must pass the effective
/// pre-commit hook before Agentty continues the rebase.
#[tokio::test]
async fn test_session_rebase_pre_commit_hook_failure() -> E2eResult {
    // Arrange, Act, Assert
    // The three repair attempts and the follow-up focused review exceed the
    // default terminal height, so use a taller terminal to keep the sync error
    // visible.
    FeatureTest::new("session_rebase_pre_commit_hook_failure")
        .with_git()
        .with_terminal_size(120, 40)
        .setup(|env| Box::pin(async move { seed_rebase_pre_commit_hook_session(env, false).await }))
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .wait_for_text("[merge conflict]", 10000)
                    .press_key("Enter")
                    .wait_for_text("Merge conflict with main", 5000)
                    .press_key("r")
                    .wait_for_text("[Sync Error]", 15000)
                    .capture_labeled(
                        "rebase_pre_commit_hook_failure",
                        "Pre-commit hook blocks the assisted rebase resolution",
                    )
            },
            |frame, _report| {
                Box::pin(async move {
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, "[Sync Error]", &full);
                    assertion::assert_text_in_region(frame, "Pre-commit hook rejected", &full);
                    assertion::assert_text_in_region(frame, "resolved conflict rejected", &full);
                })
            },
        )
        .await?;

    Ok(())
}

/// Verify a failed hook is repaired, restaged, and rechecked before the
/// paused rebase completes through the existing agent conversation.
#[tokio::test]
async fn test_session_rebase_repairs_pre_commit_hook_failure() -> E2eResult {
    // Arrange, Act, Assert
    FeatureTest::new("session_rebase_pre_commit_hook_repair")
        .with_git()
        .with_terminal_size(120, 40)
        .setup(|env| Box::pin(async move { seed_rebase_pre_commit_hook_session(env, true).await }))
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .wait_for_text("[merge conflict]", 10000)
                    .press_key("Enter")
                    .wait_for_text("Merge conflict with main", 5000)
                    .press_key("r")
                    .wait_for_text("[Sync] Successfully synced", 15000)
                    .capture_labeled(
                        "rebase_hook_repaired",
                        "Rebase completes after the agent repairs the rejected resolution",
                    )
            },
            |frame, _report| {
                Box::pin(async move {
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(
                        frame,
                        "Repaired the pre-commit hook failure.",
                        &full,
                    );
                    assertion::assert_text_in_region(frame, "[Sync] Successfully synced", &full);
                    assertion::assert_not_visible(frame, "[Sync Error]");
                })
            },
        )
        .await?;

    Ok(())
}

/// Verify a conflict-free manual rebase keeps the completed answer and focused
/// review visible while the workflow status tail animates.
#[tokio::test]
async fn session_rebase_keeps_completed_transcript_stable() -> E2eResult {
    // Arrange, Act, Assert
    FeatureTest::new("session_rebase_transcript_stability")
        .with_git()
        .setup(|env| Box::pin(async move { seed_rebase_transcript_session(env).await }))
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::switch_to_tab("Sessions"))
                    .press_key("Enter")
                    .wait_for_text("Completed answer before rebase.", 5000)
                    .wait_for_text("Pre-rebase finding.", 5000)
                    .press_key("r")
                    .wait_for_text("Rebasing...", 5000)
                    .capture_labeled(
                        "rebase_transcript_stable",
                        "Completed transcript remains stable during rebase",
                    )
            },
            |frame, _report| {
                Box::pin(async move {
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(
                        frame,
                        "Completed answer before rebase.",
                        &full,
                    );
                    assertion::assert_not_visible(frame, "Change Summary");
                    assertion::assert_text_in_region(frame, "Pre-rebase finding.", &full);
                    assertion::assert_text_in_region(frame, "Rebasing...", &full);
                })
            },
        )
        .await?;

    Ok(())
}

/// Verify a conflict-free rebase keeps the focused review after completion
/// and reopening the session view.
#[tokio::test]
async fn session_rebase_keeps_focused_review_after_completion() -> E2eResult {
    // Arrange, Act, Assert
    FeatureTest::new("session_rebase_keeps_focused_review")
        .with_git()
        .setup(|env| Box::pin(async move { seed_rebase_transcript_session(env).await }))
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::switch_to_tab("Sessions"))
                    .press_key("Enter")
                    .wait_for_text("Pre-rebase finding.", 5000)
                    .press_key("r")
                    .wait_for_text("[Sync] Successfully synced", 20000)
                    .press_key("Esc")
                    .press_key("Enter")
                    .wait_for_text("Pre-rebase finding.", 5000)
            },
            |frame, _report| {
                Box::pin(async move {
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, "Pre-rebase finding.", &full);
                    assertion::assert_text_in_region(frame, "[Sync] Successfully synced", &full);
                })
            },
        )
        .await?;

    Ok(())
}

/// Verify `r` in the session list confirms and then syncs every syncable
/// session of the active project.
#[tokio::test]
async fn session_list_syncs_all_sessions() -> E2eResult {
    // Arrange, Act, Assert
    FeatureTest::new("session_list_sync_all_sessions")
        .with_git()
        .setup(|env| {
            Box::pin(async move { seed_rebase_transcript_session_with_delay(env, "true").await })
        })
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::switch_to_tab("Sessions"))
                    .press_key("r")
                    .wait_for_text("Confirm Sync", 3000)
                    .wait_for_text("Sync 1 session", 3000)
                    .press_key("y")
                    .press_key("Enter")
                    .wait_for_text("[Sync] Successfully synced", 20000)
            },
            |frame, _report| {
                Box::pin(async move {
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, "[Sync] Successfully synced", &full);
                    assertion::assert_not_visible(frame, "Confirm Sync");
                })
            },
        )
        .await?;

    Ok(())
}

/// Verify post-turn auto-push progress renders below every durable notice that
/// preceded it — the earlier sync result and the completed turn's commit
/// notice — preserving workflow chronology in session output.
#[tokio::test]
async fn test_session_output_chronology() -> E2eResult {
    // Arrange, Act, Assert
    FeatureTest::new("session_output_chronology")
        .with_git()
        .with_terminal_size(120, 30)
        .setup(|env| Box::pin(async move { seed_published_session_output_chronology(env).await }))
        .zola(
            "Chronological session output",
            "Follow sync, commit, and auto-push progress in execution order.",
            44,
        )
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::switch_to_tab("Sessions"))
                    .press_key("Enter")
                    .wait_for_text("[Sync] Successfully synced", 5000)
                    .press_key("Enter")
                    .wait_for_text("Type your message", 5000)
                    .write_text("Continue after the sync")
                    .press_key("Enter")
                    .wait_for_text("Got it. What would you like me to do?", 30000)
                    .wait_for_text("Auto-pushing", 10000)
                    .viewing_pause_ms(1000)
                    .capture_labeled(
                        "session_output_chronology",
                        "Earlier sync and commit results remain above later auto-push progress",
                    )
            },
            |frame, _report| {
                Box::pin(async move {
                    let full = Region::full(frame.cols(), frame.rows());
                    let view_text = frame.text_in_region(&full);
                    // Row lookup goes through the rendered lines instead of
                    // `find_text` because unpainted terminal cells drop the
                    // spaces inside multi-word notices.
                    let notice_row =
                        |needle: &str| view_text.lines().position(|line| line.contains(needle));
                    for needle in [
                        "[Sync] Successfully synced",
                        "[Commit] No changes to commit.",
                        "Auto-pushing published branch",
                    ] {
                        assert!(
                            notice_row(needle).is_some(),
                            "missing `{needle}` in frame:\n{view_text}"
                        );
                    }

                    let sync_row =
                        notice_row("[Sync] Successfully synced").expect("sync result row");
                    let commit_row = notice_row("[Commit] No changes to commit.")
                        .expect("turn commit notice row");
                    let auto_push_row =
                        notice_row("Auto-pushing published branch").expect("auto-push status row");

                    assert!(sync_row < commit_row);
                    assert!(commit_row < auto_push_row);
                })
            },
        )
        .await?;

    Ok(())
}

/// Verify session sync queues behind an active published-branch auto-push
/// without blocking session-view input or redraws.
#[tokio::test]
async fn session_sync_remains_responsive_during_auto_push() -> E2eResult {
    // Arrange, Act, Assert
    FeatureTest::new("session_sync_responsive_during_auto_push")
        .with_git()
        .with_terminal_size(120, 30)
        .setup(|env| Box::pin(async move { seed_published_session_output_chronology(env).await }))
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::switch_to_tab("Sessions"))
                    .compose(&common::open_selected_session_view())
                    .wait_for_text("[Sync] Successfully synced", 5000)
                    .press_key("Enter")
                    .wait_for_text("Type your message", 5000)
                    .write_text("Continue after the sync")
                    .press_key("Enter")
                    .wait_for_text("Got it. What would you like me to do?", 30000)
                    .wait_for_text("Auto-pushing", 10000)
                    .press_key("r")
                    .press_key("?")
                    .wait_for_text("Keybindings", 3000)
                    .capture_labeled(
                        "responsive_during_auto_push",
                        "Session help opens while sync waits behind auto-push",
                    )
                    .press_key("q")
                    .wait_for_text("[Sync] Successfully synced", 15000)
            },
            |frame, report| {
                Box::pin(async move {
                    let help_frame = common::frame_from_capture(&report.captures[0]);
                    let help_full = Region::full(help_frame.cols(), help_frame.rows());
                    assertion::assert_text_in_region(&help_frame, "Keybindings", &help_full);

                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, "[Sync] Successfully synced", &full);
                    assertion::assert_not_visible(frame, "active session worker is unavailable");
                })
            },
        )
        .await?;

    Ok(())
}

/// Verify an already-current branch is reported without claiming an update,
/// even after switching projects while the automatic push is running.
#[tokio::test]
async fn published_branch_push_survives_project_switching() -> E2eResult {
    // Arrange
    let push_gate = tempfile::tempdir()?;
    let release_path = push_gate.path().join("release");
    let (database_tx, database_rx) = oneshot::channel();
    let notice_persisted = Arc::new(AtomicBool::new(false));
    let scenario_notice_persisted = Arc::clone(&notice_persisted);
    let push_notice = "[Branch Push] Published branch already up to date; no remote update needed.";
    let scenario = FeatureTest::new("published_branch_push_survives_project_switching")
        .with_git()
        .env("AGENTTY_TEST_PUSH_GATE", push_gate.path().to_string_lossy())
        .setup(move |env| {
            Box::pin(async move {
                seed_published_session_output_chronology(env).await?;
                common::seed_second_project(env).await?;
                // The observer reads this pool after the shared fixture pool
                // closes, so it keeps its own.
                let db_path = env.agentty_root.join(DB_DIR).join(DB_FILE);
                database_tx
                    .send(common::open_fixture_database(&db_path).await?)
                    .map_err(|_| io::Error::other("branch-push notice observer was dropped"))?;

                Ok(())
            })
        })
        .run(
            move |scenario| {
                // Act
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::open_selected_session_view())
                    .wait_for_text("[Sync] Successfully synced", 5000)
                    .press_key("Enter")
                    .wait_for_text("Type your message", 5000)
                    .write_text("Continue after the sync")
                    .press_key("Enter")
                    .wait_for_text("Got it. What would you like me to do?", 30000)
                    .wait_for_text("Auto-pushing", 10000)
                    .step(common::wait_for_session_view())
                    .compose(&common::return_to_session_list())
                    .press_key("p")
                    .wait_for_text("Switch project", 5000)
                    .press_key("j")
                    .press_key("Enter")
                    .step(common::wait_for_active_project("zeta-project"))
                    .eventually(
                        Duration::from_secs(15),
                        Duration::from_millis(20),
                        move |frame| {
                            std::fs::write(&release_path, "release").expect("release branch push");
                            if scenario_notice_persisted.load(Ordering::Acquire) {
                                return common::match_active_project(frame, "zeta-project");
                            }

                            assertion::match_text_in_region(
                                frame,
                                "persisted branch-push notice",
                                &Region::full(frame.cols(), frame.rows()),
                            )
                        },
                    )
                    .press_key("p")
                    .wait_for_text("Switch project", 5000)
                    .press_key("Enter")
                    .step(common::wait_for_active_project("test-project"))
                    .press_key("j")
                    .press_key("Enter")
                    .wait_for_text("[Branch Push]", 5000)
                    .wait_for_text("Published branch already up to date", 5000)
            },
            |frame, _report| {
                Box::pin(async move {
                    // Assert
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, "[Branch Push]", &full);
                    assertion::assert_text_in_region(
                        frame,
                        "Published branch already up to date",
                        &full,
                    );
                    assertion::assert_not_visible(frame, "Auto-pushed published branch");
                })
            },
        );
    let observe_persistence = async {
        let database = database_rx.await?;
        loop {
            let messages = database
                .sessions()
                .load_session_messages("review-shortcut-0001")
                .await?;
            if messages.iter().any(|message| {
                message.kind == SessionMessageKind::WorkflowNotice.as_str()
                    && message.content.contains(push_notice)
            }) {
                // Wait for Agentty to persist completion while the owning
                // project remains inactive.
                notice_persisted.store(true, Ordering::Release);

                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        Ok::<(), Box<dyn Error>>(())
    };
    tokio::try_join!(scenario, observe_persistence)?;

    Ok(())
}
