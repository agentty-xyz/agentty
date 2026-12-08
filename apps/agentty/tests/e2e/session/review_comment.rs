//! Forge review comments and resolution.

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use agentty::db::{DB_DIR, DB_FILE};
use agentty::domain::session_message::SessionMessageKind;
use testty::assertion;
use testty::frame::TerminalFrame;
use testty::proof::report::ProofReport;
use testty::region::Region;
use testty::scenario::Scenario;
use testty::step::Step;

use super::fixture::{
    E2eResult, GIT_STUB_SUBCOMMAND, run_git, seed_review_ready_session_with_review_request,
    seed_sessions_startup_tab, write_forge_stand_in,
};
use crate::common;
use crate::common::{BuilderEnv, FeatureTest, ReleaseGate};

/// User-authored prompt retained in composer history after review resolution.
const REVIEW_HISTORY_PROMPT_TEXT: &str = "Explain the review status loader";

/// Diff panel title suffix rendered while changed files own the right pane.
const DIFF_PANEL_TITLE_MARKER: &str = ") Diff — ";

/// Review comment sidebar heading rendered once linked comments are loaded.
const COMMENTS_PANEL_TITLE_MARKER: &str = "Comments (";

/// Comment detail title rendered only while review comments own the right
/// pane.
const COMMENT_DETAIL_TITLE_MARKER: &str = "Comment — ";

/// Selection checkbox rendered once linked review threads finish loading.
const UNSELECTED_COMMENT_MARKER: &str = "[ ] ";

/// Transcript notice added once a finished turn's auto-commit succeeds.
const TURN_COMMITTED_TEXT: &str = "[Commit] committed with hash";

/// Loader labels the session view renders while a turn or its auto-commit is
/// still running.
const ACTIVE_TURN_LOADER_LABELS: [&str; 2] = ["Working...", "Committing..."];

/// Longest a queued review turn may wait for the earlier turn's post-turn work
/// before the stub agent starts it.
const REVIEW_TURN_START_TIMEOUT: Duration = Duration::from_secs(15);

/// Seeds one unresolved thread whose latest comment is a prior Agentty reply.
async fn seed_addressed_review_comment(env: &BuilderEnv) -> Result<(), Box<dyn std::error::Error>> {
    seed_review_ready_session_with_review_request(env).await?;
    seed_sessions_startup_tab(env).await?;

    let gh_path = env.stub_bin.join("gh");
    write_forge_stand_in(
        &gh_path,
        r#"#!/bin/sh
case "$*" in
  *"auth status"*)
    exit 0
    ;;
  # The status query also selects `reviewThreads(first:`, so match it first.
  *"mergeStateStatus"*)
    printf '%s\n' '{"data":{"repository":{"pullRequest":{"number":42,"title":"Review-ready session shortcuts","state":"OPEN","url":"https://github.com/agentty-xyz/agentty/pull/42","baseRefName":"main","headRefName":"wt/review-s","isDraft":false,"mergeStateStatus":"BLOCKED","reviewDecision":"REVIEW_REQUIRED","mergedAt":null}}}}'
    ;;
  *"reviewThreads(first:"*)
    cat <<'JSON'
[{"data":{"repository":{"pullRequest":{"reviewThreads":{"nodes":[{"id":"thread-addressed","diffSide":"RIGHT","isOutdated":false,"isResolved":false,"line":2,"path":"src/main.rs","startLine":null,"subjectType":"LINE","comments":{"nodes":[{"author":{"login":"alice"},"body":"Please explain this output.","viewerDidAuthor":false},{"author":{"login":"agentty-bot"},"body":"No change is needed.\n\n<!-- agentty review resolution:123e4567-e89b-12d3-a456-426614174000 -->","viewerDidAuthor":true}],"pageInfo":{"hasNextPage":false,"endCursor":null}}},{"id":"thread-reviewer-marker","diffSide":"RIGHT","isOutdated":false,"isResolved":false,"line":2,"path":"src/reviewer.rs","startLine":null,"subjectType":"LINE","comments":{"nodes":[{"author":{"login":"mallory"},"body":"Still needs work.\n\n<!-- agentty review resolution:123e4567-e89b-12d3-a456-426614174000 -->","viewerDidAuthor":false}],"pageInfo":{"hasNextPage":false,"endCursor":null}}}],"pageInfo":{"hasNextPage":false,"endCursor":null}}}}}}]
JSON
    ;;
  *"comments(first:"*)
    printf '%s\n' '[{"data":{"repository":{"pullRequest":{"comments":{"nodes":[],"pageInfo":{"hasNextPage":false,"endCursor":null}}}}}}]'
    ;;
  *)
    echo "unexpected gh invocation: $*" >&2
    exit 1
    ;;
esac
"#,
    )?;
    #[cfg(unix)]
    std::fs::set_permissions(&gh_path, std::fs::Permissions::from_mode(0o750))?;

    Ok(())
}

/// Seeds the linked-review fixture with a delayed Claude turn so the feature
/// scenario can observe the review-resolution loader in progress.
async fn seed_review_comment_agent_resolution(
    env: &BuilderEnv,
) -> Result<(), Box<dyn std::error::Error>> {
    seed_review_ready_session_with_review_request(env).await?;
    let session_worktree = env.agentty_root.join("wt").join("review-s");
    std::fs::remove_dir_all(&session_worktree)?;
    let session_worktree_path = session_worktree.to_string_lossy().into_owned();
    run_git(
        &env.workdir,
        &[
            "worktree",
            "add",
            session_worktree_path.as_str(),
            "wt/review-s",
        ],
    )?;
    run_git(
        &session_worktree,
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/agentty-xyz/agentty.git",
        ],
    )?;
    std::fs::create_dir_all(session_worktree.join("src"))?;
    std::fs::write(
        session_worktree.join("src/main.rs"),
        "fn main() {\n    println!(\"review\");\n}\n",
    )?;

    (async {
        let database = common::open_database(env).await?;
        database
            .sessions()
            .update_session_model("review-shortcut-0001", "claude-haiku-5-5")
            .await?;
        database
            .sessions()
            .append_session_message(
                "review-shortcut-0001",
                SessionMessageKind::UserPrompt,
                REVIEW_HISTORY_PROMPT_TEXT,
            )
            .await
    })
    .await?;

    let claude_path = env.stub_bin.join("claude");
    std::fs::write(
        &claude_path,
        r#"#!/bin/sh
if [ "$1" = "update" ]; then exit 0; fi
if [ "$1" = "--version" ]; then printf 'claude 0.0.0-test\n'; exit 0; fi
IFS= read -r prompt
case "$prompt" in
  *"Generate the canonical session commit message"*)
    printf '%s\n' '{"type":"result","subtype":"success","result":"{\"answer\":\"Address review comments\"}","usage":{"input_tokens":5,"output_tokens":9}}'
    exit 0
    ;;
esac
sleep 10
printf '%s\n' '{"type":"system","subtype":"init"}'
printf '%s\n' '{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Processed the selected review threads."}]}}'
printf '%s\n' '{"type":"result","subtype":"success","result":"{\"answer\":\"Processed the selected review threads.\",\"questions\":[],\"review_comment_outcomes\":[{\"reply\":\"Added the explanation.\",\"resolution\":\"fixed\",\"thread_id\":\"thread-inline\"},{\"reply\":\"The whole-file change is not needed because the scoped update covers the request.\",\"resolution\":\"fixed\",\"thread_id\":\"thread-file\"}]}","usage":{"input_tokens":5,"output_tokens":9}}'
"#,
    )?;
    #[cfg(unix)]
    std::fs::set_permissions(&claude_path, std::fs::Permissions::from_mode(0o750))?;

    Ok(())
}

/// Seeds a two-thread review batch whose agent response omits one required
/// outcome so the UI can prove partial forge updates are rejected visibly.
async fn seed_incomplete_review_comment_outcomes(
    env: &BuilderEnv,
) -> Result<(), Box<dyn std::error::Error>> {
    seed_review_comment_agent_resolution(env).await?;

    let claude_path = env.stub_bin.join("claude");
    std::fs::write(
        &claude_path,
        r#"#!/bin/sh
if [ "$1" = "update" ]; then exit 0; fi
if [ "$1" = "--version" ]; then printf 'claude 0.0.0-test\n'; exit 0; fi
IFS= read -r prompt
case "$prompt" in
  *"Generate the canonical session commit message"*)
    printf '%s\n' '{"type":"result","subtype":"success","result":"{\"answer\":\"Address review comments\"}","usage":{"input_tokens":5,"output_tokens":9}}'
    exit 0
    ;;
esac
printf '%s\n' '{"type":"system","subtype":"init"}'
printf '%s\n' '{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Processed only one selected review thread."}]}}'
printf '%s\n' '{"type":"result","subtype":"success","result":"{\"answer\":\"Processed only one selected review thread.\",\"questions\":[],\"review_comment_outcomes\":[{\"reply\":\"Added the explanation.\",\"resolution\":\"fixed\",\"thread_id\":\"thread-inline\"}]}","usage":{"input_tokens":5,"output_tokens":9}}'
"#,
    )?;
    #[cfg(unix)]
    std::fs::set_permissions(&claude_path, std::fs::Permissions::from_mode(0o750))?;

    Ok(())
}

/// Verify linked review comments share one workspace with changed files and
/// the selected thread's current diff context.
#[tokio::test]
async fn test_session_review_comments() -> E2eResult {
    // Arrange
    FeatureTest::new("session_review_comments")
        .with_git()
        .with_terminal_size(160, 60)
        .zola(
            "Unified diff review comments",
            "Browse changed files and linked review comments in one diff workspace.",
            44,
        )
        .setup(|env| {
            Box::pin(async move {
                seed_review_ready_session_with_review_request(env).await?;
                seed_sessions_startup_tab(env).await
            })
        })
        .run(
            |scenario| {
                // Act
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::open_selected_session_view())
                    .press_key("d")
                    .wait_for_text(DIFF_PANEL_TITLE_MARKER, 5000)
                    .wait_for_text(COMMENTS_PANEL_TITLE_MARKER, 5000)
                    // Wait for both asynchronous panels before focusing a
                    // comment, avoiding a timing-dependent loading frame.
                    .wait_for_text("println!(\"review\")", 5000)
                    .wait_for_text("Unresolved", 5000)
                    .press_key("c")
                    .wait_for_text("Please explain why this review output is needed.", 5000)
                    .wait_for_text("Use stdout context.", 5000)
                    .wait_for_stable_frame(300, 5000)
                    .viewing_pause_ms(1500)
                    .capture_labeled(
                        "inline_review_comment",
                        "Multiline review comment with its attached code context",
                    )
                    .press_key("j")
                    .wait_for_text(
                        "This file-level comment is not attached to a code line.",
                        5000,
                    )
                    .wait_for_stable_frame(300, 5000)
                    .capture_labeled(
                        "file_review_comment",
                        "File-level review comment without a synthetic code anchor",
                    )
                    .press_key("j")
                    .wait_for_text("Original code context unavailable.", 5000)
                    .press_key("Space")
                    .wait_for_text("[x]", 5000)
                    .wait_for_stable_frame(300, 5000)
                    .capture_labeled(
                        "outdated_review_comment",
                        "Outdated comment without misleading current diff context",
                    )
                    .press_key("f")
                    .wait_for_text(DIFF_PANEL_TITLE_MARKER, 5000)
                    .wait_for_stable_frame(300, 5000)
            },
            |frame, report| {
                Box::pin(async move {
                    // Assert
                    let inline_frame = common::frame_from_capture(&report.captures[0]);
                    assert_inline_review_comment(&inline_frame);

                    let file_frame = common::frame_from_capture(&report.captures[1]);
                    let file_full = Region::full(file_frame.cols(), file_frame.rows());
                    assertion::assert_text_in_region(
                        &file_frame,
                        "file  ·  1 comments",
                        &file_full,
                    );
                    assertion::assert_text_in_region(
                        &file_frame,
                        "This file-level comment is not attached to a code line.",
                        &file_full,
                    );
                    assertion::assert_text_in_region(
                        &file_frame,
                        "Please review the whole file.",
                        &file_full,
                    );
                    assertion::assert_not_visible(&file_frame, "println!(\"review\")");

                    let outdated_frame = common::frame_from_capture(&report.captures[2]);
                    assert_outdated_review_comment(&outdated_frame);

                    let files_focus_region = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, "Files", &files_focus_region);
                    assertion::assert_text_in_region(
                        frame,
                        DIFF_PANEL_TITLE_MARKER,
                        &files_focus_region,
                    );
                    assertion::assert_not_visible(frame, COMMENT_DETAIL_TITLE_MARKER);
                })
            },
        )
        .await?;

    Ok(())
}

/// Verify that `Esc` returns review-comment focus to Files without leaving
/// Diff mode.
#[tokio::test]
async fn test_review_comments_escape_focuses_files() -> E2eResult {
    // Arrange, Act, Assert
    FeatureTest::new("review_comments_escape_focuses_files")
        .with_git()
        .with_terminal_size(160, 60)
        .setup(|env| {
            Box::pin(async move {
                seed_review_ready_session_with_review_request(env).await?;
                seed_sessions_startup_tab(env).await
            })
        })
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::open_selected_session_view())
                    .press_key("d")
                    .wait_for_text(DIFF_PANEL_TITLE_MARKER, 5000)
                    .wait_for_text(COMMENTS_PANEL_TITLE_MARKER, 5000)
                    .press_key("c")
                    .wait_for_text(COMMENT_DETAIL_TITLE_MARKER, 5000)
                    .press_key("Esc")
                    .step(common::wait_for_frame_text(
                        &["Files", DIFF_PANEL_TITLE_MARKER],
                        &[COMMENT_DETAIL_TITLE_MARKER],
                    ))
            },
            |frame, _report| {
                Box::pin(async move {
                    let full = Region::full(frame.cols(), frame.rows());

                    assertion::assert_text_in_region(frame, "Files", &full);
                    assertion::assert_text_in_region(frame, DIFF_PANEL_TITLE_MARKER, &full);
                    assertion::assert_text_in_region(frame, COMMENTS_PANEL_TITLE_MARKER, &full);
                    assertion::assert_not_visible(frame, COMMENT_DETAIL_TITLE_MARKER);
                })
            },
        )
        .await?;

    Ok(())
}

/// Verify an unchanged unresolved thread cannot be submitted again after an
/// Agentty reply, while remaining visible for reviewer follow-up.
#[tokio::test]
async fn test_review_comment_addressed_guard() -> E2eResult {
    // Arrange, Act, Assert
    FeatureTest::new("review_comment_addressed_guard")
        .with_git()
        .with_terminal_size(160, 60)
        .setup(|env| Box::pin(async move { seed_addressed_review_comment(env).await }))
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::open_selected_session_view())
                    .press_key("d")
                    .wait_for_text(DIFF_PANEL_TITLE_MARKER, 5000)
                    .wait_for_text(COMMENTS_PANEL_TITLE_MARKER, 5000)
                    .press_key("c")
                    .wait_for_text("addressed", 5000)
                    .press_key("Space")
                    .wait_for_stable_frame(300, 5000)
                    .capture_labeled(
                        "agentty_addressed",
                        "Agentty-authored marker disables unchanged feedback",
                    )
                    .press_key("j")
                    .step(common::wait_for_frame_text(
                        &["Still needs work."],
                        &["No change is needed."],
                    ))
                    .press_key("Space")
                    .step(common::wait_for_frame_text(
                        &["Still needs work.", "[x]", "Selected 1"],
                        &[],
                    ))
            },
            |frame, report| {
                Box::pin(async move {
                    let addressed_frame = common::frame_from_capture(&report.captures[0]);
                    let addressed_full =
                        Region::full(addressed_frame.cols(), addressed_frame.rows());
                    assertion::assert_text_in_region(
                        &addressed_frame,
                        "unresolved  ·  addressed",
                        &addressed_full,
                    );
                    assertion::assert_text_in_region(
                        &addressed_frame,
                        "No change is needed.",
                        &addressed_full,
                    );
                    assertion::assert_not_visible(&addressed_frame, "[x]");
                    assertion::assert_not_visible(&addressed_frame, "Selected 1");

                    let full = Region::full(frame.cols(), frame.rows());

                    assertion::assert_text_in_region(frame, "Still needs work.", &full);
                    assertion::assert_text_in_region(frame, "[x]", &full);
                    assertion::assert_text_in_region(frame, "Selected 1", &full);
                })
            },
        )
        .await?;

    Ok(())
}

/// Verifies grouped row placement and inline code-context rendering.
fn assert_inline_review_comment(frame: &TerminalFrame) {
    let full = Region::full(frame.cols(), frame.rows());
    let page_text = frame.text_in_region(&full);

    assertion::assert_text_in_region(frame, "Comments (6)", &full);
    assertion::assert_text_in_region(frame, "Files", &full);
    assertion::assert_text_in_region(frame, "Unresolved", &full);
    assertion::assert_text_in_region(frame, "Outdated", &full);
    assertion::assert_text_in_region(frame, "Resolved", &full);
    assertion::assert_text_in_region(frame, "Standalone", &full);
    assertion::assert_text_in_region(frame, "src/main.rs:1-2", &full);
    assertion::assert_text_in_region(frame, "Conversation", &full);
    assertion::assert_text_in_region(
        frame,
        "Please explain why this review output is needed.",
        &full,
    );
    assertion::assert_text_in_region(frame, "Use stdout context.", &full);
    assertion::assert_not_visible(frame, "hidden reviewer note");
    assertion::assert_not_visible(frame, "<strong>");
    assertion::assert_text_in_region(frame, "Code context", &full);
    assertion::assert_text_in_region(frame, "println!(\"review\")", &full);
    assert!(
        matches!(
            (
                page_text.find("Code context"),
                page_text.find("Conversation"),
                page_text.find("Outdated"),
                page_text.find("old.rs:2"),
                page_text.find("Resolved"),
                page_text.find("ro.rs:4"),
            ),
            (
                Some(code_context_index),
                Some(conversation_index),
                Some(outdated_group_index),
                Some(outdated_thread_index),
                Some(resolved_group_index),
                Some(resolved_outdated_thread_index),
            ) if code_context_index < conversation_index
                && outdated_group_index < outdated_thread_index
                && outdated_thread_index < resolved_group_index
                && resolved_group_index < resolved_outdated_thread_index
        ),
        "unexpected review comment layout:\n{page_text}"
    );
}

/// Verifies that an outdated thread stays actionable without stale context.
fn assert_outdated_review_comment(frame: &TerminalFrame) {
    let full = Region::full(frame.cols(), frame.rows());

    assertion::assert_text_in_region(frame, "unresolved  ·  outdated", &full);
    assertion::assert_text_in_region(frame, "Original code context unavailable.", &full);
    assertion::assert_text_in_region(frame, "This comment refers to an earlier diff.", &full);
    assertion::assert_text_in_region(frame, "[x]", &full);
    assertion::assert_not_visible(frame, "println!(\"review\")");
    assertion::assert_text_in_region(frame, COMMENT_DETAIL_TITLE_MARKER, &full);
}

/// Verify actionable review threads can be selected and submitted to the
/// active session agent as one evaluation batch.
#[tokio::test]
async fn session_review_comment_agent_resolution() -> E2eResult {
    // Arrange, Act, Assert
    FeatureTest::new("session_review_comment_agent_resolution")
        .with_git()
        .with_terminal_size(160, 60)
        .zola(
            "Batch review comment selection",
            "Select linked review comments, then submit one agent evaluation batch.",
            45,
        )
        .setup(|env| Box::pin(async move { seed_review_comment_agent_resolution(env).await }))
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::switch_to_tab("Sessions"))
                    .compose(&common::open_selected_session_view())
                    .press_key("d")
                    .wait_for_text(DIFF_PANEL_TITLE_MARKER, 5000)
                    .wait_for_text(COMMENTS_PANEL_TITLE_MARKER, 5000)
                    .press_key("c")
                    .wait_for_text(COMMENT_DETAIL_TITLE_MARKER, 5000)
                    .wait_for_text(UNSELECTED_COMMENT_MARKER, 5000)
                    .press_key("Space")
                    .wait_for_text("[x]", 5000)
                    .press_key("j")
                    .press_key("Space")
                    .wait_for_text("Selected 2", 5000)
                    .viewing_pause_ms(1500)
                    .capture_labeled(
                        "review_comment_batch",
                        "Comments selected before batch evaluation",
                    )
                    .press_key("Enter")
                    .wait_for_text("Resolving 2 review comments...", 5000)
                    .viewing_pause_ms(1500)
                    .capture_labeled(
                        "agent_review_comment_resolution",
                        "Selected comments submitted to the session agent",
                    )
                    .wait_for_text("Processed the selected review threads.", 15000)
                    // The auto-commit notice follows only a finished turn.
                    .wait_for_text(TURN_COMMITTED_TEXT, 15000)
                    .press_key("Enter")
                    .wait_for_text("Type your message", 5000)
                    .press_key("Up")
                    .wait_for_text(REVIEW_HISTORY_PROMPT_TEXT, 5000)
                    .capture_labeled(
                        "review_comment_prompt_history",
                        "Composer history retains only user-authored prompts",
                    )
            },
            |frame, report| {
                Box::pin(async move {
                    let selection_frame = common::frame_from_capture(&report.captures[0]);
                    let selection_full =
                        Region::full(selection_frame.cols(), selection_frame.rows());
                    assertion::assert_text_in_region(&selection_frame, "[x]", &selection_full);
                    assertion::assert_text_in_region(
                        &selection_frame,
                        "Selected 2",
                        &selection_full,
                    );
                    let loader_frame = common::frame_from_capture(&report.captures[1]);
                    let loader_full = Region::full(loader_frame.cols(), loader_frame.rows());
                    assertion::assert_text_in_region(
                        &loader_frame,
                        "Resolving 2 review comments...",
                        &loader_full,
                    );
                    let full = Region::full(frame.cols(), frame.rows());

                    assertion::assert_text_in_region(frame, REVIEW_HISTORY_PROMPT_TEXT, &full);
                    assertion::assert_not_visible(
                        frame,
                        "Evaluate the following selected forge review comments",
                    );
                    assertion::assert_not_visible(frame, "Thread ID: thread-inline");
                    assertion::assert_not_visible(frame, "Requested action:");
                })
            },
        )
        .await?;

    Ok(())
}

/// Verify an incomplete structured outcome batch produces a visible warning
/// and does not silently apply only the reported thread.
#[tokio::test]
async fn test_review_comment_incomplete_outcomes() -> E2eResult {
    // Arrange, Act, Assert
    FeatureTest::new("review_comment_incomplete_outcomes")
        .with_git()
        .with_terminal_size(160, 60)
        .setup(|env| Box::pin(async move { seed_incomplete_review_comment_outcomes(env).await }))
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::switch_to_tab("Sessions"))
                    .compose(&common::open_selected_session_view())
                    .press_key("d")
                    .wait_for_text(DIFF_PANEL_TITLE_MARKER, 5000)
                    .wait_for_text(COMMENTS_PANEL_TITLE_MARKER, 5000)
                    .press_key("c")
                    .wait_for_text(COMMENT_DETAIL_TITLE_MARKER, 5000)
                    .wait_for_text(UNSELECTED_COMMENT_MARKER, 5000)
                    .press_key("Space")
                    .press_key("j")
                    .press_key("Space")
                    .wait_for_text("Selected 2", 5000)
                    .press_key("Enter")
                    .wait_for_text("Processed only one selected review thread.", 10000)
                    .wait_for_text("exactly one valid outcome for 1 of 2", 10000)
            },
            |frame, _report| {
                Box::pin(async move {
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(
                        frame,
                        "exactly one valid outcome for 1 of 2",
                        &full,
                    );
                    assertion::assert_text_in_region(
                        frame,
                        "No review replies were posted or threads",
                        &full,
                    );
                    assertion::assert_text_in_region(
                        frame,
                        "resolved. Reopen review comments to retry",
                        &full,
                    );
                })
            },
        )
        .await?;

    Ok(())
}

/// Installs gated turns around one selected review-comment batch.
async fn seed_queued_review_comment_turns(
    env: &BuilderEnv,
    slow_turn: &ReleaseGate,
    review_turn: &ReleaseGate,
    later_turn: &ReleaseGate,
) -> E2eResult {
    seed_review_comment_agent_resolution(env).await?;
    seed_review_publication_spies(env).await?;
    let claude_path = env.stub_bin.join("claude");
    let script = r#"#!/bin/sh
if [ "$1" = "update" ]; then exit 0; fi
if [ "$1" = "--version" ]; then printf 'claude 0.0.0-test\n'; exit 0; fi
IFS= read -r prompt
printf '%s\n' '{"type":"system","subtype":"init"}'
case "$prompt" in
  *"For this utility request"*)
    answer='Helper response'
    response='{ \"answer\": \"Helper response\" }'
    ;;
  *"Later queued edit"*)
    printf '%s\n' 'later-edit-started' >> "$AGENTTY_TEST_REVIEW_EVENTS"
    HOLD_LATER_TURN
    printf 'fn main() { println!("queued edit"); }\n' > src/main.rs
    answer='Later queued edit completed'
    response='{ \"answer\": \"Later queued edit completed\", \"review_comment_outcomes\": [{ \"reply\": \"Explained the output after the queued edit\", \"resolution\": \"fixed\", \"thread_id\": \"thread-inline\" }] }'
    printf '%s\n' 'later-edit-completed' >> "$AGENTTY_TEST_REVIEW_EVENTS"
    ;;
  *"Evaluate the following selected forge review comments"*)
    printf '%s\n' 'review-started' >> "$AGENTTY_TEST_REVIEW_EVENTS"
    HOLD_REVIEW_TURN
    answer='Queued review comment completed'
    response='{ \"answer\": \"Queued review comment completed\", \"review_comment_outcomes\": [{ \"reply\": \"Explained the output\", \"resolution\": \"fixed\", \"thread_id\": \"thread-inline\" }] }'
    ;;
  *"Earlier queued chat"*)
    answer='Earlier queued chat completed'
    response='{ \"answer\": \"Earlier queued chat completed\" }'
    ;;
  *"Start slow review work"*)
    HOLD_SLOW_TURN
    answer='Slow review work completed'
    response='{ \"answer\": \"Slow review work completed\" }'
    ;;
  *) answer='Helper response'; response='{ \"answer\": \"Helper response\" }' ;;
esac
printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"%s"}]}}\n' "$answer"
printf '{"type":"result","subtype":"success","result":"%s","usage":{"input_tokens":5,"output_tokens":9}}\n' "$response"
"#
        .replace("HOLD_SLOW_TURN", &slow_turn.shell_wait())
        .replace("HOLD_REVIEW_TURN", &review_turn.shell_wait())
        .replace("HOLD_LATER_TURN", &later_turn.shell_wait());
    std::fs::write(&claude_path, script)?;
    #[cfg(unix)]
    std::fs::set_permissions(&claude_path, std::fs::Permissions::from_mode(0o750))?;

    Ok(())
}

/// Enables publishing and records branch pushes, the two newest pushed commit
/// titles, and thread mutations without contacting a live forge.
async fn seed_review_publication_spies(env: &BuilderEnv) -> E2eResult {
    common::open_database(env)
        .await?
        .sessions()
        .record_session_published_push(
            "review-shortcut-0001",
            "origin/wt/review-s",
            "1111111111111111111111111111111111111111",
        )
        .await?;
    let real_git = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .map(|path| path.join("git"))
        .find(|path| path.is_file())
        .ok_or("git not found")?;
    let git_script = r#"#!/bin/sh
GIT_STUB_SUBCOMMAND_PLACEHOLDER
if [ "$cmd" = "push" ]; then
  printf '%s\n' push >> "$AGENTTY_TEST_REVIEW_EVENTS"
  pushed=
  for argument in "$@"; do
    case "$argument" in *:refs/heads/*) pushed=${argument%%:*} ;; esac
  done
  GIT_DIR="$(dirname "$GIT_OBJECT_DIRECTORY")" REAL_GIT log --format=%s -2 "$pushed" > "${AGENTTY_TEST_REVIEW_EVENTS}.pushed"
  printf '*\tHEAD:refs/heads/wt/review-s\t[new branch]\n'
  exit 0
fi
if [ "$cmd" = "ls-remote" ]; then
  published_hash=$(GIT_DIR="$(dirname "$GIT_OBJECT_DIRECTORY")" REAL_GIT rev-parse HEAD)
  printf '%s\trefs/heads/main\n%s\trefs/heads/wt/review-s\n' "$published_hash" "$published_hash"
  exit 0
fi
if [ "$cmd" = "fetch" ]; then exit 0; fi
exec REAL_GIT "$@"
"#
    .replace(
        "REAL_GIT",
        &format!("'{}'", real_git.to_string_lossy().replace('\'', "'\"'\"'")),
    )
    .replace("GIT_STUB_SUBCOMMAND_PLACEHOLDER", GIT_STUB_SUBCOMMAND);
    let git_path = env.stub_bin.join("git");
    std::fs::write(&git_path, git_script)?;
    let gh_path = env.stub_bin.join("gh");
    std::fs::rename(&gh_path, env.stub_bin.join("gh.fixture"))?;
    write_forge_stand_in(
        &gh_path,
        r#"#!/bin/sh
case "$*" in
  *"addPullRequestReviewThreadReply"*)
    printf '%s\n' reply >> "$AGENTTY_TEST_REVIEW_EVENTS"
    printf '%s\n' "$*" >> "${AGENTTY_TEST_REVIEW_EVENTS}.replies"
    ;;
  *"resolveReviewThread"*) printf '%s\n' resolve >> "$AGENTTY_TEST_REVIEW_EVENTS" ;;
esac
exec "${0}.fixture" "$@"
"#,
    )?;
    #[cfg(unix)]
    for path in [git_path, gh_path] {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o750))?;
    }

    Ok(())
}

/// Queued review work keeps its selected thread across earlier and later chat.
#[tokio::test]
async fn review_comments_queue_behind_running_turn_and_chat() -> E2eResult {
    // Arrange, Act, Assert
    let slow_turn = ReleaseGate::new()?;
    let review_turn = ReleaseGate::new()?;
    let later_turn = ReleaseGate::new()?;
    let events_directory = tempfile::tempdir()?;
    let events_path = events_directory.path().join("events");
    let waiting_events = events_path.clone();
    let start_events = events_path.clone();
    let (setup_slow_turn, setup_review_turn) = (slow_turn.clone(), review_turn.clone());
    let setup_later_turn = later_turn.clone();
    FeatureTest::new("review_comments_queue")
        .with_git()
        .with_terminal_size(160, 60)
        .env("AGENTTY_TEST_REVIEW_EVENTS", events_path.to_string_lossy())
        .setup(move |env| {
            Box::pin(async move {
                seed_queued_review_comment_turns(
                    env,
                    &setup_slow_turn,
                    &setup_review_turn,
                    &setup_later_turn,
                )
                .await
            })
        })
        .run(
            move |scenario| {
                start_queued_review_batch(scenario, &slow_turn, start_events.clone())
                    .press_key("Enter")
                    .wait_for_text("Type your message", 5000)
                    .write_text("Later queued edit")
                    .wait_for_text("Later queued edit", 3000)
                    .press_key("Enter")
                    .wait_for_text("≡ queued › Later queued edit", 5000)
                    .compose(&review_turn.release())
                    .wait_for_text("Queued review comment completed", 10000)
                    .eventually(
                        Duration::from_secs(10),
                        Duration::from_millis(20),
                        move |frame| {
                            let events = review_publication_events(&waiting_events)
                                .expect("review event log");
                            assert!(
                                events.iter().all(|event| matches!(
                                    event.as_str(),
                                    "review-started" | "later-edit-started"
                                )),
                                "Publishing started before the queued edit finished: {events:?}"
                            );
                            if events
                                .last()
                                .is_some_and(|event| event == "later-edit-started")
                            {
                                return Ok(());
                            }

                            assertion::match_text_in_region(
                                frame,
                                "Later queued edit started",
                                &Region::full(frame.cols(), frame.rows()),
                            )
                        },
                    )
                    .compose(&later_turn.release())
                    .wait_for_text("Later queued edit completed", 10000)
                    .step(wait_for_finished_turn(
                        "Replied to 1 review thread(s) and resolved 1 fixed thread(s).",
                        Duration::from_secs(10),
                    ))
            },
            move |frame, report| {
                Box::pin(async move {
                    assert_queued_review_frames(frame, report);
                    assert_eq!(
                        review_publication_events(&events_path).expect("review event log"),
                        [
                            "review-started",
                            "later-edit-started",
                            "later-edit-completed",
                            "push",
                            "reply",
                            "resolve"
                        ]
                    );
                    let replies = std::fs::read_to_string(events_path.with_extension("replies"))
                        .expect("recorded review replies");
                    assert!(replies.contains("Explained the output after the queued edit"));
                    let pushed = std::fs::read_to_string(events_path.with_extension("pushed"))
                        .expect("recorded pushed history");
                    assert_eq!(
                        pushed, "Helper response\nHelper response\n",
                        "Each file-changing turn on a published branch adds its own commit"
                    );
                })
            },
        )
        .await?;

    Ok(())
}

/// Starts selected review work after an active turn and an earlier queued chat.
fn start_queued_review_batch(
    scenario: Scenario,
    slow_turn: &ReleaseGate,
    events_path: PathBuf,
) -> Scenario {
    scenario
        .compose(&common::wait_for_agentty_startup())
        .compose(&common::switch_to_tab("Sessions"))
        .compose(&common::open_selected_session_view())
        .press_key("Enter")
        .wait_for_text("Type your message", 5000)
        .write_text("Start slow review work")
        .wait_for_text("Start slow review work", 3000)
        .press_key("Enter")
        .step(common::wait_for_session_view())
        .step(common::wait_for_frame_text(&["Working..."], &[]))
        .press_key("Enter")
        .wait_for_text("Type your message", 5000)
        .write_text("Earlier queued chat")
        .wait_for_text("Earlier queued chat", 3000)
        .press_key("Enter")
        .wait_for_text("≡ queued › Earlier queued chat", 5000)
        .press_key("c")
        .wait_for_text(COMMENT_DETAIL_TITLE_MARKER, 5000)
        .wait_for_text(UNSELECTED_COMMENT_MARKER, 5000)
        .press_key("Space")
        .wait_for_text("Selected 1", 5000)
        .press_key("Enter")
        .wait_for_text("≡ resolve 1 review comment", 5000)
        .capture_labeled(
            "waiting_review_comments",
            "Review comments join the visible queue",
        )
        .compose(&slow_turn.release())
        .wait_for_text("Earlier queued chat completed", 10000)
        .step(wait_for_review_turn_start(events_path))
        .wait_for_text("Resolving 1 review comment...", 5000)
        .capture_labeled(
            "running_review_comments",
            "Review comments start after earlier chat",
        )
}

/// Wait until the stub agent logs that the selected review turn began.
///
/// The review turn starts only after the earlier chat turn and its post-turn
/// work finish, which takes as long as the host's Git and database calls do.
/// The stub's own log is the signal that the turn began, so the loader wait
/// that follows no longer depends on how long that work took, and a failure
/// names whether the turn never began or began without showing its loader.
fn wait_for_review_turn_start(events_path: PathBuf) -> Step {
    Step::eventually(
        REVIEW_TURN_START_TIMEOUT,
        Duration::from_millis(50),
        move |frame| {
            let has_started = review_publication_events(&events_path)
                .is_ok_and(|events| events.iter().any(|event| event == "review-started"));
            if has_started {
                return Ok(());
            }

            assertion::match_text_in_region(
                frame,
                "The selected review turn started",
                &Region::full(frame.cols(), frame.rows()),
            )
        },
    )
}

/// Wait until `marker` renders and no active-turn loader remains, proving the
/// turn and its post-turn auto-commit have finished.
fn wait_for_finished_turn(marker: &'static str, timeout: Duration) -> Step {
    Step::eventually(timeout, Duration::from_millis(50), move |frame| {
        let full = Region::full(frame.cols(), frame.rows());
        assertion::match_text_in_region(frame, marker, &full)?;
        for label in ACTIVE_TURN_LOADER_LABELS {
            assertion::match_not_visible(frame, label)?;
        }

        Ok(())
    })
}

/// Returns calls made since the selected review turn began; earlier chat may
/// independently publish before the batch starts.
fn review_publication_events(path: &Path) -> std::io::Result<Vec<String>> {
    let events = std::fs::read_to_string(path)?;

    Ok(events
        .lines()
        .skip_while(|event| *event != "review-started")
        .map(str::to_string)
        .collect())
}

/// Checks the visible queue and completed answers independently of the call
/// log.
fn assert_queued_review_frames(frame: &TerminalFrame, report: &ProofReport) {
    let waiting = common::frame_from_capture(&report.captures[0]);
    let full = Region::full(waiting.cols(), waiting.rows());
    let waiting_text = waiting.text_in_region(&full);
    assertion::assert_text_in_region(&waiting, "≡ queued › Earlier queued chat", &full);
    assertion::assert_text_in_region(&waiting, "≡ resolve 1 review comment", &full);
    assert!(
        waiting_text.find("≡ queued › Earlier queued chat")
            < waiting_text.find("≡ resolve 1 review comment")
    );
    assertion::assert_not_visible(&waiting, "Resolving 1 review comment...");
    let running = common::frame_from_capture(&report.captures[1]);
    assertion::assert_not_visible(&running, "≡ resolve 1 review comment");
    let full = Region::full(frame.cols(), frame.rows());
    assertion::assert_text_in_region(frame, "Queued review comment completed", &full);
    assertion::assert_text_in_region(frame, "Later queued edit completed", &full);
    assertion::assert_not_visible(frame, "≡ queued › Later queued edit");
    assertion::assert_not_visible(frame, "Resolving 1 review comment...");
    assertion::assert_not_visible(frame, "≡ resolve 1 review comment");
}

/// A review submitted to an idle question session waits for its explicit
/// answer.
#[tokio::test]
async fn review_comments_wait_for_pending_clarification_without_earlier_work() -> E2eResult {
    // Arrange, Act, Assert
    review_comments_question_queue(false, false).await
}

/// A restored question session can queue review work before creating a worker
/// for its clarification answer.
#[tokio::test]
async fn restored_question_accepts_review_comments_before_answer() -> E2eResult {
    // Arrange, Act, Assert
    review_comments_question_queue(true, false).await
}

/// Recovery of an unstarted review operation must keep clarification visible
/// and block a newly submitted review until it is answered.
#[tokio::test]
async fn question_survives_restart_with_queued_review_comments() -> E2eResult {
    // Arrange, Act, Assert
    review_comments_question_queue(true, true).await
}

/// Exercises the same visible queue contract with live and restored questions.
async fn review_comments_question_queue(restored: bool, recover_queued_review: bool) -> E2eResult {
    let name = if recover_queued_review {
        "review_comments_recovered_question_queue"
    } else if restored {
        "review_comments_restored_question_queue"
    } else {
        "review_comments_question_queue"
    };
    FeatureTest::new(name)
        .with_git()
        .with_terminal_size(160, 60)
        .setup(move |env| {
            Box::pin(seed_review_comment_question(
                env,
                restored,
                recover_queued_review,
            ))
        })
        .run(
            move |scenario| {
                let scenario = scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::switch_to_tab("Sessions"));
                let scenario = if restored {
                    scenario.press_key("Enter")
                } else {
                    scenario
                        .compose(&common::open_selected_session_view())
                        .press_key("Enter")
                        .wait_for_text("Type your message", 5000)
                        .write_text("Ask for review clarification")
                        .wait_for_text("Ask for review clarification", 3000)
                        .press_key("Enter")
                };
                scenario
                    .wait_for_text("Question 1/1", 10000)
                    .press_key("Tab")
                    .wait_for_text("j/k: scroll", 5000)
                    .press_key("d")
                    .wait_for_text(COMMENTS_PANEL_TITLE_MARKER, 5000)
                    .press_key("c")
                    .wait_for_text(COMMENT_DETAIL_TITLE_MARKER, 5000)
                    .wait_for_text(UNSELECTED_COMMENT_MARKER, 5000)
                    .press_key("Space")
                    .wait_for_text("Selected 1", 5000)
                    .press_key("Enter")
                    .wait_for_text("≡ resolve 1 review comment", 5000)
                    .wait_for_text("Question 1/1", 5000)
                    .wait_for_stable_frame(300, 5000)
                    .capture_labeled(
                        "waiting_for_answer",
                        "Review waits for the pending clarification",
                    )
                    .press_key("Enter")
                    .wait_for_text("Clarification accepted", 10000)
                    .step(wait_for_finished_turn(
                        "Review completed after clarification",
                        Duration::from_secs(10),
                    ))
            },
            |frame, report| {
                Box::pin(async move {
                    let waiting = common::frame_from_capture(&report.captures[0]);
                    let full = Region::full(waiting.cols(), waiting.rows());
                    assertion::assert_text_in_region(&waiting, "Question 1/1", &full);
                    assertion::assert_text_in_region(&waiting, "Use existing behavior?", &full);
                    assertion::assert_text_in_region(&waiting, "≡ resolve 1 review comment", &full);
                    assertion::assert_not_visible(&waiting, "Resolving 1 review comment...");
                    assertion::assert_not_visible(&waiting, "Review completed after clarification");
                    assertion::assert_not_visible(frame, "≡ resolve 1 review comment");
                    assertion::assert_not_visible(frame, "Question 1/1");
                })
            },
        )
        .await?;

    Ok(())
}

/// Seeds a live or restored clarification and the deferred review response.
async fn seed_review_comment_question(
    env: &BuilderEnv,
    restored: bool,
    recover_queued_review: bool,
) -> E2eResult {
    seed_review_comment_agent_resolution(env).await?;
    if restored {
        let database = common::open_database(env).await?;
        database
            .sessions()
            .update_session_status_with_timing_at("review-shortcut-0001", "Question", 0)
            .await?;
        database
            .sessions()
            .update_session_questions(
                "review-shortcut-0001",
                r#"[{"text":"Use existing behavior?","options":["Yes"]}]"#,
            )
            .await?;
        if recover_queued_review {
            database
                .operations()
                .insert_session_operation(
                    "queued-review-before-restart",
                    "review-shortcut-0001",
                    "reply",
                )
                .await?;
        }
    }
    let claude_path = env.stub_bin.join("claude");
    std::fs::write(
        &claude_path,
        r#"#!/bin/sh
if [ "$1" = "update" ]; then exit 0; fi
if [ "$1" = "--version" ]; then printf 'claude 0.0.0-test\n'; exit 0; fi
IFS= read -r prompt
case "$prompt" in
  *"For this utility request"*)
    answer='Helper response'; response='{ \"answer\": \"Helper response\" }' ;;
  *"Evaluate the following selected forge review comments"*)
    sleep 2
    answer='Review completed after clarification'
    response='{ \"answer\": \"Review completed after clarification\", \"review_comment_outcomes\": [{ \"reply\": \"Explained the output\", \"resolution\": \"fixed\", \"thread_id\": \"thread-inline\" }] }' ;;
  *"Ask for review clarification"*)
    answer='Need clarification'
    response='{ \"answer\": \"Need clarification\", \"questions\": [{ \"text\": \"Use existing behavior?\", \"options\": [\"Yes\"] }] }' ;;
  *) answer='Clarification accepted'; response='{ \"answer\": \"Clarification accepted\" }' ;;
esac
printf '%s\n' '{"type":"system","subtype":"init"}'
printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"%s"}]}}\n' "$answer"
printf '{"type":"result","subtype":"success","result":"%s","usage":{"input_tokens":5,"output_tokens":9}}\n' "$response"
"#,
    )?;
    #[cfg(unix)]
    std::fs::set_permissions(&claude_path, std::fs::Permissions::from_mode(0o750))?;

    Ok(())
}

/// A clarification asked while addressing a forge thread must retain the
/// selected target when the answer resumes the agent.
#[tokio::test]
async fn test_review_comment_clarification_retains_target() -> E2eResult {
    // Arrange
    let inspection_db = Arc::new(OnceLock::new());
    let setup_db = Arc::clone(&inspection_db);
    FeatureTest::new("review_comment_clarification_retains_target")
        .with_git()
        .with_terminal_size(160, 60)
        .setup(move |env| {
            let setup_db = Arc::clone(&setup_db);
            Box::pin(async move {
                seed_review_comment_agent_resolution(env).await?;
                // The assertion reads this pool after the shared fixture
                // pool closes, so it keeps its own.
                let db_path = env.agentty_root.join(DB_DIR).join(DB_FILE);
                let database = common::open_fixture_database(&db_path).await?;
                assert!(setup_db.set(database).is_ok());
                let claude_path = env.stub_bin.join("claude");
                std::fs::write(&claude_path, r#"#!/bin/sh
if [ "$1" = "update" ]; then exit 0; fi
if [ "$1" = "--version" ]; then printf 'claude 0.0.0-test\n'; exit 0; fi
IFS= read -r prompt
case "$prompt" in
  *"For this utility request"*)
    response='{ \"answer\": \"Address review comments\" }' ;;
  *"This session still has unfinished forge review comments"*)
    response='{ \"answer\": \"Review completed with JSON output\", \"review_comment_outcomes\": [{ \"reply\": \"Clarified the JSON output\", \"resolution\": \"fixed\", \"thread_id\": \"thread-inline\" }] }' ;;
  *)
    response='{ \"answer\": \"Need a format decision\", \"questions\": [{ \"text\": \"Which output format?\", \"options\": [\"JSON\"] }] }' ;;
esac
printf '%s\n' '{"type":"system","subtype":"init"}'
printf '{"type":"result","subtype":"success","result":"%s","usage":{"input_tokens":5,"output_tokens":9}}\n' "$response"
"#)?;
                #[cfg(unix)]
                std::fs::set_permissions(&claude_path, std::fs::Permissions::from_mode(0o750))?;
                Ok(())
            })
        })
        .run(
            // Act
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::switch_to_tab("Sessions"))
                    .compose(&common::open_selected_session_view())
                    .press_key("d")
                    .wait_for_text(COMMENTS_PANEL_TITLE_MARKER, 5000)
                    .press_key("c")
                    .wait_for_text(COMMENT_DETAIL_TITLE_MARKER, 5000)
                    .wait_for_text(UNSELECTED_COMMENT_MARKER, 5000)
                    .press_key("Space")
                    .press_key("Enter")
                    .wait_for_text("Question 1/1", 10000)
                    .wait_for_text("Which output format?", 5000)
                    .press_key("Enter")
                    .step(wait_for_finished_turn(
                        "Review completed with JSON output",
                        Duration::from_secs(10),
                    ))
            },
            // Assert
            move |frame, _report| {
                let inspection_db = Arc::clone(&inspection_db);
                Box::pin(async move {
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, "Review completed with JSON output", &full);
                    assertion::assert_not_visible(frame, "No review replies were posted");
                    let operations = inspection_db.get().expect("fixture database").reviews()
                        .load_session_review_comment_resolutions("review-shortcut-0001")
                        .await.expect("accepted outcomes");
                    assert_eq!(operations.len(), 1);
                    assert_eq!(operations[0].thread_id, "thread-inline");
                    assert_eq!(operations[0].reply, "Clarified the JSON output");
                    assert!(operations[0].commit_hash.is_some());
                })
            },
        ).await?;

    Ok(())
}
