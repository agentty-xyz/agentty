//! Session transcript rendering and scrolling.

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

use ag_session::test_support as model_fixture;
use agentty::domain::session_message::SessionMessageKind;
use testty::assertion;
use testty::frame::TerminalFrame;
use testty::proof::report::ProofReport;
use testty::region::Region;
use testty::step::Step;

use super::fixture::{E2eResult, seed_project_settings};
use crate::common::{BuilderEnv, FeatureTest, ReleaseGate, SessionSeed};
use crate::{common, test_support};

const LOADER_SESSION_ID: &str = "loader-session-0001";

/// Returns every scrollbar row and the subset occupied by its thumb in the
/// session output's rightmost column, excluding the composer below it.
fn session_output_scrollbar_rows(frame: &TerminalFrame) -> (Vec<u16>, Vec<u16>) {
    let scrollbar_column = frame.cols().saturating_sub(2);
    let output_end_row = (0..frame.rows())
        .find(|row| frame.cell_text(*row, 1) == "╭")
        .unwrap_or(frame.rows());
    let mut scrollbar_rows = Vec::new();
    let mut thumb_rows = Vec::new();

    for row in 0..output_end_row {
        match frame.cell_text(row, scrollbar_column) {
            "█" => {
                scrollbar_rows.push(row);
                thumb_rows.push(row);
            }
            "│" => scrollbar_rows.push(row),
            _ => {}
        }
    }

    (scrollbar_rows, thumb_rows)
}

/// Seeds one review-ready session whose transcript contains a beautified
/// provider command failure.
async fn seed_session_with_beautified_agent_error(
    env: &BuilderEnv,
) -> Result<(), Box<dyn std::error::Error>> {
    common::seed_session(
        env,
        SessionSeed::regular("agent-error-0001", "claude-opus-5-5", "main", "Review")
            .with_title("Readable agent error"),
    )
    .await?;

    (async {
        let database = common::open_database(env).await?;
        database
            .sessions()
            .append_session_message(
                "agent-error-0001",
                SessionMessageKind::AssistantAnswer,
                "\
Agent command failed with exit code 1.

stdout:
```text
system | init | cwd: /tmp/test-agentty/wt/d4ab835d
proxy warning: retrying
rate_limit_event | rate_limit_status: rejected | rate_limit_reason: out_of_credits
assistant: hi
result error: rate_limit
message: You've hit your session limit - resets 12:10am (America/Los_Angeles)
api error status: 429
request id: req_011Cbfc7AF16gbH
duration: 283ms
```
",
            )
            .await
    })
    .await?;

    std::fs::create_dir_all(env.agentty_root.join("wt").join("agent-er"))?;

    Ok(())
}

/// Seeds one review-ready session whose transcript contains a markdown table.
async fn seed_session_with_markdown_table(
    env: &BuilderEnv,
) -> Result<(), Box<dyn std::error::Error>> {
    common::seed_session(
        env,
        SessionSeed::regular("markdown-table-0001", "claude-opus-5-5", "main", "Review")
            .with_title("Markdown table output"),
    )
    .await?;

    (async {
        let database = common::open_database(env).await?;
        database
            .sessions()
            .append_session_message(
                "markdown-table-0001",
                SessionMessageKind::AssistantAnswer,
                "\
| Message kind | Storage |
| --- | --- |
| User prompt | Session.output |
| Assistant markdown | session_message |
",
            )
            .await
    })
    .await?;

    std::fs::create_dir_all(env.agentty_root.join("wt").join("markdown"))?;

    Ok(())
}

/// Seeds one review-ready session whose user prompt contains markdown.
async fn seed_session_with_user_markdown(
    env: &BuilderEnv,
) -> Result<(), Box<dyn std::error::Error>> {
    common::seed_session(
        env,
        SessionSeed::regular("user-markdown-0001", "claude-opus-5-5", "main", "Review")
            .with_title("User markdown prompt"),
    )
    .await?;

    (async {
        let database = common::open_database(env).await?;
        database
            .sessions()
            .append_session_message(
                "user-markdown-0001",
                SessionMessageKind::UserPrompt,
                "\
Use **bold** and `code`. Review @crates/agentty/src/ui/markdown.rs.

| Input | Meaning |
| --- | --- |
| User prompt | Markdown |

```text
formatted blocks in user messages without words breaking
```

```mermaid {theme=default}
flowchart TD
    A[Start] --> B[Finish]
```
",
            )
            .await?;
        database
            .sessions()
            .append_session_message(
                "user-markdown-0001",
                SessionMessageKind::AssistantAnswer,
                "Assistant answer after the user markdown prompt.",
            )
            .await
    })
    .await?;

    std::fs::create_dir_all(env.agentty_root.join("wt").join("user-mar"))?;

    Ok(())
}

/// Seeds one review-ready session whose transcript contains inline markdown
/// styling adjacent to punctuation.
async fn seed_session_with_inline_markdown_punctuation(
    env: &BuilderEnv,
) -> Result<(), Box<dyn std::error::Error>> {
    common::seed_session(
        env,
        SessionSeed::regular("inline-md-0001", "claude-opus-5-5", "main", "Review")
            .with_title("Inline markdown punctuation"),
    )
    .await?;

    (async {
        let database = common::open_database(env).await?;
        database
            .sessions()
            .append_session_message(
                "inline-md-0001",
                SessionMessageKind::AssistantAnswer,
                "Use (`session_messages_from_rows`), then [`Image #1`].\n",
            )
            .await
    })
    .await?;

    std::fs::create_dir_all(env.agentty_root.join("wt").join("inline-m"))?;

    Ok(())
}

/// Seeds one review-ready session whose transcript contains inline right-arrow
/// math syntax.
async fn seed_session_with_inline_math(env: &BuilderEnv) -> Result<(), Box<dyn std::error::Error>> {
    common::seed_session(
        env,
        SessionSeed::regular("inline-math-0001", "claude-opus-5-5", "main", "Review")
            .with_title("Inline math output"),
    )
    .await?;

    (async {
        let database = common::open_database(env).await?;
        database
            .sessions()
            .append_session_message(
                "inline-math-0001",
                SessionMessageKind::AssistantAnswer,
                r"Continue $\rightarrow$, then **$\rightarrow$** and *$\rightarrow$*.
Display $$text **$\rightarrow$** and *$\rightarrow$* text$$ literally.
Code **`$\rightarrow$`** and *`$\rightarrow$`* literally.",
            )
            .await
    })
    .await?;

    std::fs::create_dir_all(env.agentty_root.join("wt").join("inline-m"))?;

    Ok(())
}

/// Seeds one review-ready session whose transcript contains mermaid flowchart,
/// entity-relationship, and sequence fenced blocks. The flowchart includes an
/// extended shape, an `&` fan-out, and bidirectional arrows, while the sequence
/// diagram includes a skipped control block.
async fn seed_session_with_mermaid_output(
    env: &BuilderEnv,
) -> Result<(), Box<dyn std::error::Error>> {
    common::seed_session(
        env,
        SessionSeed::regular("mermaid-chat-0001", "claude-opus-5-5", "main", "Review")
            .with_title("Mermaid diagram output"),
    )
    .await?;

    (async {
        let database = common::open_database(env).await?;
        database
            .sessions()
            .append_session_message(
                "mermaid-chat-0001",
                SessionMessageKind::AssistantAnswer,
                "\
Here is the merge flow and the data model:

```mermaid
flowchart TD
    A{{User starts session}} --> B{Choose action}
    B -->|Route request| C[Send prompt] & D[Open diff view]
    C <--> E[Agent works in worktree]
    E --> F[Run checks]
    F <-- G[Report result]
    D --> G
```

```mermaid
erDiagram
    CUSTOMER ||--o{ ORDER : places
    CUSTOMER ||--|| ACCOUNT : owns
```

```mermaid
sequenceDiagram
    participant User
    participant Agentty
    participant Agent
    User->>Agentty: Start new session
    alt Agent available
    Agentty->>Agent: Send prompt
    Agent-->>Agentty: Stream result
    end
```
",
            )
            .await
    })
    .await?;

    std::fs::create_dir_all(env.agentty_root.join("wt").join("mermaid-"))?;

    Ok(())
}

/// Seeds one review-ready session whose flowchart chains into a three-way
/// labelled fan-out that merges back into one node.
async fn seed_session_with_fan_out_mermaid_output(
    env: &BuilderEnv,
) -> Result<(), Box<dyn std::error::Error>> {
    let session_id = "fan-out-mermaid-0001";
    common::seed_session(
        env,
        SessionSeed::regular(session_id, model_fixture::CODEX_MODEL_ID, "main", "Review")
            .with_title("Fan-out Mermaid output"),
    )
    .await?;

    (async {
        let database = common::open_database(env).await?;
        database
            .sessions()
            .append_session_message(
                session_id,
                SessionMessageKind::AssistantAnswer,
                "\
```mermaid
flowchart TD
    A[Op::Compact] --> B[abort tasks, spawn CompactTask]
    B --> C[path]
    C -->|TokenBudget| D[fresh context window]
    C --> E[append CompactionTrigger]
    C -->|unsupported| F[local summary turn]
    D --> G[install replacement history]
    E --> G
    F --> G
```
",
            )
            .await
    })
    .await?;

    std::fs::create_dir_all(env.agentty_root.join("wt").join("fan-out-"))?;

    Ok(())
}

/// Seeds one review-ready session with the cyclic orchestration flow that
/// previously fell back to a plain code block.
async fn seed_session_with_cyclic_mermaid_output(
    env: &BuilderEnv,
) -> Result<(), Box<dyn std::error::Error>> {
    common::seed_session(
        env,
        SessionSeed::regular("cyclic-mermaid-0001", "claude-opus-5-5", "main", "Review")
            .with_title("Cyclic Mermaid output"),
    )
    .await?;

    (async {
        let database = common::open_database(env).await?;
        database
            .sessions()
            .append_session_message(
                "cyclic-mermaid-0001",
                SessionMessageKind::AssistantAnswer,
                "\
```mermaid
flowchart LR
    U[User and TUI] --> C[Orchestrator controller]
    M[Agent model] --> P[Typed command response]
    P --> C
    C --> S[ag-session service]
    S --> A[Agentty host adapter]
    A --> W[Session workers]
    W --> E[Session events]
    E --> C
    C --> M
```
",
            )
            .await
    })
    .await?;

    std::fs::create_dir_all(env.agentty_root.join("wt").join("cyclic-m"))?;

    Ok(())
}

/// Seeds one review-ready session with a left-to-right telemetry flow that is
/// wider than its session output panel and must use the compact layout.
async fn seed_session_with_compact_mermaid_output(
    env: &BuilderEnv,
) -> Result<(), Box<dyn std::error::Error>> {
    common::seed_session(
        env,
        SessionSeed::regular("compact-mermaid-0001", "qwen3-coder-plus", "main", "Review")
            .with_title("Compact Mermaid output"),
    )
    .await?;

    (async {
        let database = common::open_database(env).await?;
        database
            .sessions()
            .append_session_message(
                "compact-mermaid-0001",
                SessionMessageKind::AssistantAnswer,
                "\
```mermaid
flowchart LR
    Q[Qwen complete] --> T[Tracing spans and events]
    Q --> M[OTel metrics API]
    T --> S[Trace and log providers]
    M --> P[Meter provider]
    S --> O[OTLP HTTP protobuf]
    P --> O
    O --> C[Collector on port 4318]
    C --> B[Telemetry backends]
    B --> G[Grafana on port 3000]
```
",
            )
            .await
    })
    .await?;

    std::fs::create_dir_all(env.agentty_root.join("wt").join("compact-"))?;

    Ok(())
}

/// Seeds one review-ready session whose assistant answer begins a line with a
/// workflow-notice prefix that must remain assistant text.
async fn seed_session_with_typed_marker_collision(
    env: &BuilderEnv,
) -> Result<(), Box<dyn std::error::Error>> {
    let session_id = "typed-marker-0001";
    common::seed_session(
        env,
        SessionSeed::regular(session_id, model_fixture::CODEX_MODEL_ID, "main", "Review")
            .with_title("Typed marker collision"),
    )
    .await?;

    (async {
        let database = common::open_database(env).await?;
        database
            .sessions()
            .append_session_message(
                session_id,
                SessionMessageKind::UserPrompt,
                "explain merge label output",
            )
            .await?;
        database
            .sessions()
            .append_session_message(
                session_id,
                SessionMessageKind::AssistantAnswer,
                "Assistant output before marker.\n[Merge] this is literal assistant text.",
            )
            .await
    })
    .await?;

    std::fs::create_dir_all(test_support::session_folder(
        &env.agentty_root.join("wt"),
        session_id,
    ))?;

    Ok(())
}

/// Seeds one in-progress session so the session view can show the active
/// Tachyonfx loader at the bottom of a full transcript without a live backend.
async fn seed_active_loader_session(env: &BuilderEnv) -> Result<(), Box<dyn std::error::Error>> {
    common::seed_session(
        env,
        SessionSeed::regular(
            LOADER_SESSION_ID,
            model_fixture::CODEX_MODEL_ID,
            "main",
            "InProgress",
        )
        .with_title("Loader session"),
    )
    .await?;

    let database = common::open_database(env).await?;
    database
        .sessions()
        .append_session_message(
            LOADER_SESSION_ID,
            SessionMessageKind::AssistantAnswer,
            &"Completed output line\n".repeat(60),
        )
        .await?;

    std::fs::create_dir_all(test_support::session_folder(
        &env.agentty_root.join("wt"),
        LOADER_SESSION_ID,
    ))?;

    Ok(())
}

/// Seeds one review-ready session with enough output to overflow a compact
/// transcript viewport.
async fn seed_session_with_scrollable_output(
    env: &BuilderEnv,
) -> Result<(), Box<dyn std::error::Error>> {
    const SESSION_ID: &str = "scroll-output-0001";

    common::seed_session(
        env,
        SessionSeed::regular(SESSION_ID, model_fixture::CODEX_MODEL_ID, "main", "Review")
            .with_title("Scrollable output"),
    )
    .await?;

    let output = (0..60)
        .map(|line_index| format!("Transcript line {line_index:02} {}", "x".repeat(60)))
        .collect::<Vec<_>>()
        .join("\n");

    (async {
        let database = common::open_database(env).await?;
        database
            .sessions()
            .append_session_message(SESSION_ID, SessionMessageKind::AssistantAnswer, &output)
            .await
    })
    .await?;

    std::fs::create_dir_all(test_support::session_folder(
        &env.agentty_root.join("wt"),
        SESSION_ID,
    ))?;

    Ok(())
}

/// Verify that session output renders beautified provider command failures
/// with readable JSONL event summaries instead of raw event payloads.
#[tokio::test]
async fn session_view_agent_error_output() -> E2eResult {
    // Arrange, Act, Assert
    FeatureTest::new("session_view_agent_error_output")
        .setup(|env| Box::pin(async move { seed_session_with_beautified_agent_error(env).await }))
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::switch_to_tab("Sessions"))
                    .press_key("Enter")
                    .wait_for_text("result error: rate_limit", 5000)
                    .capture_labeled(
                        "agent_error",
                        "Session view with beautified agent command error output",
                    )
            },
            |frame, _report| {
                Box::pin(async move {
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, "proxy warning: retrying", &full);
                    assertion::assert_text_in_region(frame, "result error: rate_limit", &full);
                    assertion::assert_text_in_region(
                        frame,
                        "message: You've hit your session limit",
                        &full,
                    );
                    assertion::assert_text_in_region(
                        frame,
                        "request id: req_011Cbfc7AF16gbH",
                        &full,
                    );
                })
            },
        )
        .await?;

    Ok(())
}

/// Verify that session output renders markdown pipe tables as aligned terminal
/// tables instead of showing the raw separator row.
#[tokio::test]
async fn session_view_markdown_table_output() -> E2eResult {
    // Arrange, Act, Assert
    FeatureTest::new("session_markdown_table_output")
        .setup(|env| Box::pin(async move { seed_session_with_markdown_table(env).await }))
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::switch_to_tab("Sessions"))
                    .press_key("Enter")
                    .wait_for_text("Session.output", 5000)
                    .capture_labeled(
                        "markdown_table",
                        "Session view with a rendered markdown table",
                    )
            },
            |frame, _report| {
                Box::pin(async move {
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, "Message kind", &full);
                    assertion::assert_text_in_region(frame, "Assistant markdown", &full);
                    assertion::assert_text_in_region(frame, "Session.output", &full);
                    assertion::assert_not_visible(frame, "| --- | --- |");
                })
            },
        )
        .await?;

    Ok(())
}

/// Verify that markdown in user prompts renders like markdown output while
/// retaining the visible prompt marker.
#[tokio::test]
async fn session_view_user_prompt_markdown_output() -> E2eResult {
    // Arrange, Act, Assert
    FeatureTest::new("session_user_prompt_markdown_output")
        .setup(|env| Box::pin(async move { seed_session_with_user_markdown(env).await }))
        // Keep the entire markdown fixture visible below the session header.
        .with_terminal_size(80, 40)
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::switch_to_tab("Sessions"))
                    .press_key("Enter")
                    .wait_for_text("User prompt", 5000)
                    .capture_labeled(
                        "user_prompt_markdown",
                        "Session view with rendered markdown in a user prompt",
                    )
            },
            |frame, _report| {
                Box::pin(async move {
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(
                        frame,
                        "@crates/agentty/src/ui/markdown.rs",
                        &full,
                    );
                    assertion::assert_text_in_region(frame, "Use bold and code.", &full);
                    assertion::assert_text_in_region(frame, "User prompt", &full);
                    assertion::assert_text_in_region(frame, "Markdown", &full);
                    assertion::assert_text_in_region(frame, "without words breaking", &full);
                    assertion::assert_text_in_region(frame, "Start", &full);
                    assertion::assert_text_in_region(frame, "Finish", &full);
                    assertion::assert_text_in_region(frame, "▼", &full);
                    assertion::assert_not_visible(frame, "**bold**");
                    assertion::assert_not_visible(frame, "`code`");
                    assertion::assert_not_visible(frame, "| --- | --- |");
                    assertion::assert_not_visible(frame, "flowchart TD");
                })
            },
        )
        .await?;

    Ok(())
}

/// Verify that reopening a cached session after a theme switch repaints
/// transcript messages with the newly active theme.
#[tokio::test]
async fn session_view_theme_switch_repaints_cached_messages() -> E2eResult {
    // Arrange, Act, Assert
    FeatureTest::new("session_theme_switch_repaints_cached_messages")
        .setup(|env| Box::pin(async move { seed_session_with_user_markdown(env).await }))
        // Cache and repaint the same visible messages across the theme switch.
        .with_terminal_size(80, 40)
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::switch_to_tab("Sessions"))
                    .press_key("Enter")
                    .wait_for_text("Use bold and code.", 5000)
                    .press_key("q")
                    .wait_for_text("User markdown prompt", 5000)
                    .compose(&common::switch_to_tab("Settings"))
                    .press_key("Enter")
                    .wait_for_text("Select setting value", 3000)
                    .press_key("j")
                    .press_key("Enter")
                    .wait_for_text("Agentty Green", 5000)
                    .press_key("Enter")
                    .wait_for_text("Select setting value", 3000)
                    .press_key("j")
                    .press_key("Enter")
                    .wait_for_text("Dark Horizon", 5000)
                    .compose(&common::switch_to_tab("Platform"))
                    .compose(&common::switch_to_tab("Projects"))
                    .compose(&common::switch_to_tab("Sessions"))
                    .wait_for_text("User markdown prompt", 5000)
                    .press_key("Enter")
                    .wait_for_text("Use bold and code.", 5000)
            },
            |frame, _report| {
                Box::pin(async move {
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, "Use bold and code.", &full);
                })
            },
        )
        .await?;

    Ok(())
}

/// Verify that inline markdown styling adjacent to punctuation does not add
/// spaces inside brackets or parentheses.
#[tokio::test]
async fn session_view_inline_markdown_punctuation_spacing() -> E2eResult {
    // Arrange, Act, Assert
    FeatureTest::new("session_inline_markdown_punctuation_spacing")
        .setup(|env| {
            Box::pin(async move { seed_session_with_inline_markdown_punctuation(env).await })
        })
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::switch_to_tab("Sessions"))
                    .press_key("Enter")
                    .wait_for_text("[Image #1]", 5000)
                    .capture_labeled(
                        "inline_markdown_punctuation",
                        "Session view with inline markdown punctuation spacing",
                    )
            },
            |frame, _report| {
                Box::pin(async move {
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(
                        frame,
                        "Use (session_messages_from_rows), then [Image #1].",
                        &full,
                    );
                    assertion::assert_not_visible(frame, "( session_messages_from_rows )");
                    assertion::assert_not_visible(frame, "[ Image #1 ]");
                })
            },
        )
        .await?;

    Ok(())
}

/// Verify that inline right-arrow math syntax renders as a Unicode arrow in
/// session chat.
#[tokio::test]
async fn session_view_inline_right_arrow_math() -> E2eResult {
    // Arrange, Act, Assert
    FeatureTest::new("session_inline_right_arrow_math")
        .setup(|env| Box::pin(async move { seed_session_with_inline_math(env).await }))
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::switch_to_tab("Sessions"))
                    .press_key("Enter")
                    .wait_for_text("Continue →, then → and →.", 5000)
                    .wait_for_text(
                        r"Display $$text **$\rightarrow$** and *$\rightarrow$* text$$ literally.",
                        5000,
                    )
                    .wait_for_text(r"Code `$\rightarrow$` and `$\rightarrow$` literally.", 5000)
                    .capture_labeled(
                        "inline_right_arrow_math",
                        "Session view with rendered inline right-arrow math",
                    )
            },
            |frame, _report| {
                Box::pin(async move {
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, "Continue →, then → and →.", &full);
                    assertion::assert_text_in_region(
                        frame,
                        r"Display $$text **$\rightarrow$** and *$\rightarrow$* text$$ literally.",
                        &full,
                    );
                    assertion::assert_text_in_region(
                        frame,
                        r"Code `$\rightarrow$` and `$\rightarrow$` literally.",
                        &full,
                    );
                    assertion::assert_not_visible(frame, r"Continue $\rightarrow$");
                })
            },
        )
        .await?;

    Ok(())
}

/// Verify that typed assistant output is not reclassified as a workflow notice
/// just because it starts a line with a notice-looking prefix.
#[tokio::test]
async fn session_view_preserves_typed_assistant_marker_lines() -> E2eResult {
    // Arrange, Act, Assert
    FeatureTest::new("session_typed_assistant_marker_lines")
        .setup(|env| Box::pin(async move { seed_session_with_typed_marker_collision(env).await }))
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::switch_to_tab("Sessions"))
                    .press_key("Enter")
                    .wait_for_text("[Merge] this is literal assistant text.", 5000)
                    .capture_labeled(
                        "typed_assistant_marker",
                        "Typed assistant line that looks like a workflow notice",
                    )
            },
            |frame, _report| {
                Box::pin(async move {
                    let full = Region::full(frame.cols(), frame.rows());
                    let view_text = frame.text_in_region(&full);
                    assertion::assert_text_in_region(
                        frame,
                        "[Merge] this is literal assistant text.",
                        &full,
                    );
                    assert!(!view_text.contains("Change Summary"));
                })
            },
        )
        .await?;

    Ok(())
}

/// Verify that active session output uses the Tachyonfx loader glyph instead
/// of dot-based working copy, with a fixed blank row before the composer.
#[tokio::test]
async fn session_active_loader_uses_tachyonfx_glyph() -> E2eResult {
    // Arrange, Act, Assert
    FeatureTest::new("session_active_loader")
        .setup(|env| Box::pin(async move { seed_active_loader_session(env).await }))
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::switch_to_tab("Sessions"))
                    .press_key("Enter")
                    .wait_for_text("Working...", 5000)
                    .wait_for_stable_frame(300, 5000)
                    .viewing_pause_ms(1500)
                    .capture_labeled(
                        "session_active_loader",
                        "Active session view with Tachyonfx loader",
                    )
                    .press_key("g")
                    .step(common::wait_for_frame_text(
                        &["Completed output line"],
                        &["Working..."],
                    ))
                    .capture_labeled(
                        "scrolled_transcript",
                        "Composer margin remains blank while reading earlier output",
                    )
            },
            |frame, report| {
                Box::pin(async move {
                    let active_frame = common::frame_from_capture(&report.captures[0]);
                    let full = Region::full(active_frame.cols(), active_frame.rows());
                    assertion::assert_text_in_region(&active_frame, "▌▌▌ Working...", &full);
                    let loader_row = active_frame.find_text("Working...")[0].rect.row;
                    let composer_row = (0..frame.rows())
                        .find(|row| frame.cell_text(*row, 1) == "╭")
                        .expect("composer top border");
                    assert_eq!(composer_row, loader_row + 2);
                    assert_eq!(active_frame.row_text(composer_row - 1).trim(), "");
                    assertion::assert_not_visible(frame, "Working...");
                    assert_eq!(frame.row_text(composer_row - 1).trim(), "");
                })
            },
        )
        .await?;

    Ok(())
}

/// Verify navigation past 65,535 rows across hundreds of styled messages.
#[tokio::test]
async fn session_long_transcript_scrolls() -> E2eResult {
    // Arrange, Act, Assert
    FeatureTest::new("session_long_transcript_scrolls")
        .with_terminal_size(80, 20)
        .setup(|env| {
            Box::pin(async move {
                seed_session_with_scrollable_output(env).await?;
                let database = common::open_database(env).await?;
                for index in 0..256 {
                    database
                        .sessions()
                        .append_session_message(
                            "scroll-output-0001",
                            SessionMessageKind::AssistantAnswer,
                            &format!(
                                "```text\n{}\n```\n\n## Message {index:04}\n\n**Styled** output \
                                 with `code` and 界.",
                                "History row\n".repeat(256)
                            ),
                        )
                        .await?;
                }

                Ok(())
            })
        })
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::switch_to_tab("Sessions"))
                    .press_key("Enter")
                    .wait_for_text("Message 0255", 5000)
                    .press_key("g")
                    .wait_for_text("Transcript line 00", 5000)
                    .capture_labeled("oldest", "Oldest rows of a long transcript")
                    .press_key("Ctrl+d")
                    .step(common::wait_for_frame_text(
                        &["Transcript line"],
                        &["Transcript line 00"],
                    ))
                    .capture_labeled("page_down", "Half-page scroll through cached rows")
                    .write_text("G")
                    .wait_for_text("Message 0255", 5000)
                    .capture_labeled("newest", "Return to the newest styled rows")
            },
            |frame, report| {
                Box::pin(async move {
                    let oldest = common::frame_from_capture(&report.captures[0]);
                    let page_down = common::frame_from_capture(&report.captures[1]);
                    let oldest_region = Region::full(oldest.cols(), oldest.rows());
                    assertion::assert_text_in_region(&oldest, "Transcript line 00", &oldest_region);
                    assertion::assert_not_visible(&page_down, "Transcript line 00");
                    assertion::assert_text_in_region(
                        frame,
                        "Message 0255",
                        &Region::full(frame.cols(), frame.rows()),
                    );
                    assertion::assert_text_in_region(
                        frame,
                        "Styled output with code and 界.",
                        &Region::full(frame.cols(), frame.rows()),
                    );
                })
            },
        )
        .await?;

    Ok(())
}

/// Verify that overflowing session output shows a scrollbar in the panel's
/// rightmost column and returning to the list clears the chat page.
#[tokio::test]
async fn session_output_scrollbar_is_visible() -> E2eResult {
    // Arrange, Act, Assert
    FeatureTest::new("session_output_scrollbar")
        .with_git()
        .with_terminal_size(80, 20)
        .setup(|env| Box::pin(async move { seed_session_with_scrollable_output(env).await }))
        .zola(
            "Session output scrollbar",
            "Track your position while scrolling through long session transcripts.",
            43,
        )
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::switch_to_tab("Sessions"))
                    .press_key("Enter")
                    .wait_for_text("Scrollable output (+", 5000)
                    .press_key("g")
                    .wait_for_text("Transcript line 00", 5000)
                    .wait_for_stable_frame(300, 5000)
                    .viewing_pause_ms(1500)
                    .capture_labeled(
                        "session_output_scrollbar_top",
                        "Scrollbar thumb at the top of long session output",
                    )
                    .write_text("G")
                    .wait_for_text("Transcript line 59", 5000)
                    .wait_for_stable_frame(300, 5000)
                    .viewing_pause_ms(1500)
                    .capture_labeled(
                        "session_output_scrollbar_bottom",
                        "Scrollbar thumb at the bottom of long session output",
                    )
                    .compose(&common::return_to_session_list())
                    .capture_labeled(
                        "session_list_after_scrollbar",
                        "Session list after leaving scrolled session output",
                    )
            },
            |_frame, report| {
                Box::pin(async move {
                    assert_eq!(report.captures.len(), 3);

                    let top_frame = common::frame_from_capture(&report.captures[0]);
                    let bottom_frame = common::frame_from_capture(&report.captures[1]);
                    let list_frame = common::frame_from_capture(&report.captures[2]);
                    let (top_scrollbar_rows, top_thumb_rows) =
                        session_output_scrollbar_rows(&top_frame);
                    let (bottom_scrollbar_rows, bottom_thumb_rows) =
                        session_output_scrollbar_rows(&bottom_frame);
                    let scrollbar_padding_column = top_frame.cols().saturating_sub(3);

                    assert!(top_scrollbar_rows.len() > top_thumb_rows.len());
                    assert!(bottom_scrollbar_rows.len() > bottom_thumb_rows.len());
                    assert!(
                        top_scrollbar_rows.iter().all(|row| {
                            top_frame.cell_text(*row, scrollbar_padding_column) == " "
                        })
                    );
                    assert!(bottom_scrollbar_rows.iter().all(|row| {
                        bottom_frame.cell_text(*row, scrollbar_padding_column) == " "
                    }));
                    assert_eq!(top_thumb_rows.first(), top_scrollbar_rows.first());
                    assert_eq!(bottom_thumb_rows.last(), bottom_scrollbar_rows.last());
                    assert!(
                        top_thumb_rows.last() < bottom_thumb_rows.first(),
                        "expected the scrollbar thumb to move from top to bottom"
                    );
                    assert!(
                        list_frame
                            .text_in_region(&Region::full(list_frame.cols(), list_frame.rows()))
                            .chars()
                            .all(|character| character != '█'),
                        "expected no stale scrollbar thumb after returning to the session list"
                    );
                })
            },
        )
        .await?;

    Ok(())
}

/// Verify session output renders mermaid flowchart, entity-relationship, and
/// sequence fenced blocks as Unicode diagrams instead of raw mermaid source.
#[tokio::test]
async fn session_view_mermaid_output() -> E2eResult {
    // Arrange, Act, Assert
    FeatureTest::new("session_mermaid_output")
        .with_terminal_size(160, 72)
        .setup(|env| Box::pin(async move { seed_session_with_mermaid_output(env).await }))
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::switch_to_tab("Sessions"))
                    .press_key("Enter")
                    .wait_for_text("Stream result", 5000)
                    .wait_for_stable_frame(300, 5000)
                    .viewing_pause_ms(1500)
                    .capture_labeled(
                        "session_mermaid_output",
                        "Session chat with rendered mermaid diagrams",
                    )
            },
            |frame, _report| {
                Box::pin(async move {
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, "User starts session", &full);
                    assertion::assert_text_in_region(frame, "Send prompt", &full);
                    assertion::assert_text_in_region(frame, "Report result", &full);
                    assertion::assert_text_in_region(frame, "Open diff view", &full);
                    assertion::assert_text_in_region(frame, "▲", &full);
                    assertion::assert_text_in_region(frame, "▼", &full);
                    assertion::assert_text_in_region(frame, "CUSTOMER", &full);
                    assertion::assert_text_in_region(frame, "places", &full);
                    assertion::assert_text_in_region(frame, "Start new session", &full);
                    assertion::assert_text_in_region(frame, "Stream result", &full);
                    assertion::assert_not_visible(frame, "flowchart TD");
                    assertion::assert_not_visible(frame, "erDiagram");
                    assertion::assert_not_visible(frame, "sequenceDiagram");
                    assertion::assert_not_visible(frame, "Agent available");
                })
            },
        )
        .await?;

    Ok(())
}

/// Verify a labelled fan-out that merges back renders with one port per edge,
/// both labels on their own edges, and no crossing.
#[tokio::test]
async fn session_view_fan_out_mermaid_output() -> E2eResult {
    // Arrange, Act, Assert
    FeatureTest::new("session_fan_out_mermaid_output")
        .with_terminal_size(140, 50)
        .setup(|env| Box::pin(async move { seed_session_with_fan_out_mermaid_output(env).await }))
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::switch_to_tab("Sessions"))
                    .compose(&common::open_selected_session_view())
                    .wait_for_text("install replacement history", 5000)
                    .capture_labeled(
                        "session_fan_out_mermaid_output",
                        "Labelled Mermaid fan-out that merges back in session chat",
                    )
            },
            |frame, _report| {
                Box::pin(async move {
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, "└┬─┬─┬─┘", &full);
                    assertion::assert_text_in_region(
                        frame,
                        "─TokenBudget────────┘ │ └───────unsupported─",
                        &full,
                    );
                    assertion::assert_text_in_region(frame, "┐         │         ┌", &full);
                    assertion::assert_text_in_region(frame, "▼         ▼         ▼", &full);
                    assertion::assert_not_visible(frame, "┼");
                    assertion::assert_not_visible(frame, "flowchart TD");
                })
            },
        )
        .await?;

    Ok(())
}

/// Verify cyclic flowcharts in session output render as Unicode diagrams
/// instead of falling back to the raw Mermaid fenced block.
#[tokio::test]
async fn session_view_cyclic_mermaid_output() -> E2eResult {
    // Arrange, Act, Assert
    FeatureTest::new("session_cyclic_mermaid_output")
        .with_terminal_size(100, 60)
        .setup(|env| Box::pin(async move { seed_session_with_cyclic_mermaid_output(env).await }))
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::switch_to_tab("Sessions"))
                    .press_key("Enter")
                    .wait_for_text("Orchestrator controller", 5000)
                    .wait_for_stable_frame(300, 5000)
                    .capture_labeled(
                        "session_cyclic_mermaid_output",
                        "Cyclic Mermaid flowchart rendered in session chat",
                    )
            },
            |frame, _report| {
                Box::pin(async move {
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, "Orchestrator controller", &full);
                    assertion::assert_text_in_region(frame, "Typed command response", &full);
                    assertion::assert_text_in_region(frame, "Session events", &full);
                    assertion::assert_text_in_region(
                        frame,
                        "Session events ───▶ Orchestrator controller",
                        &full,
                    );
                    assertion::assert_text_in_region(
                        frame,
                        "Orchestrator controller ───▶ Agent model",
                        &full,
                    );
                    assertion::assert_not_visible(frame, "flowchart LR");
                })
            },
        )
        .await?;

    Ok(())
}

/// Verify an over-wide left-to-right flowchart uses the compact top-down
/// terminal layout instead of falling back to raw Mermaid source.
#[tokio::test]
async fn session_view_compact_mermaid_output() -> E2eResult {
    // Arrange, Act, Assert
    FeatureTest::new("session_compact_mermaid_output")
        .with_terminal_size(100, 40)
        .setup(|env| Box::pin(async move { seed_session_with_compact_mermaid_output(env).await }))
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::switch_to_tab("Sessions"))
                    .compose(&common::open_selected_session_view())
                    .write_text("g")
                    .wait_for_text("Qwen complete", 5000)
                    .capture_labeled(
                        "session_compact_mermaid_output_top",
                        "Top of compacted over-wide Mermaid flow",
                    )
                    .write_text("j".repeat(80))
                    .write_text("k".repeat(80))
                    .write_text("g")
                    .wait_for_text("Qwen complete", 5000)
                    .write_text("G")
                    .wait_for_text("Grafana on port 3000", 5000)
                    .wait_for_stable_frame(300, 5000)
                    .viewing_pause_ms(1500)
                    .capture_labeled(
                        "session_compact_mermaid_output_bottom",
                        "Bottom of compacted over-wide Mermaid flow",
                    )
                    .write_text("q")
                    .step(common::wait_for_session_list())
            },
            |frame, report| {
                Box::pin(async move {
                    assertion::assert_not_visible(frame, "Grafana on port 3000");
                    assertion::assert_text_in_region(
                        frame,
                        "Compact Mermaid output",
                        &Region::full(frame.cols(), frame.rows()),
                    );
                    assert_eq!(report.captures.len(), 2);
                    let top_frame = common::frame_from_capture(&report.captures[0]);
                    let bottom_frame = common::frame_from_capture(&report.captures[1]);
                    let top_region = Region::full(top_frame.cols(), top_frame.rows());
                    let bottom_region = Region::full(bottom_frame.cols(), bottom_frame.rows());

                    assertion::assert_text_in_region(&top_frame, "Qwen complete", &top_region);
                    assertion::assert_text_in_region(
                        &top_frame,
                        "Tracing spans and events",
                        &top_region,
                    );
                    assertion::assert_text_in_region(
                        &bottom_frame,
                        "Grafana on port 3000",
                        &bottom_region,
                    );
                    assertion::assert_text_in_region(&bottom_frame, "▼", &bottom_region);
                    assertion::assert_not_visible(&top_frame, "flowchart LR");
                    assertion::assert_not_visible(&bottom_frame, "flowchart LR");
                })
            },
        )
        .await?;

    Ok(())
}

/// Turn summaries precede their answer or failure notice in saved history,
/// in columns, while legacy usage footers saved after an answer still show.
#[tokio::test]
async fn test_session_activity_footers() -> E2eResult {
    // Arrange, Act, Assert
    FeatureTest::new("session_activity_footers")
        .with_terminal_size(100, 40)
        .setup(|env| {
            Box::pin(async move {
                common::seed_session(
                    env,
                    SessionSeed::regular("activity-0001", "claude-opus-5-5", "main", "Review")
                        .with_title("Activity history"),
                )
                .await?;
                std::fs::create_dir_all(env.agentty_root.join("wt").join("activity"))?;
                let database = common::open_database(env).await?;
                for (kind, text) in [
                    (SessionMessageKind::UserPrompt, "First prompt"),
                    (SessionMessageKind::AssistantAnswer, "First answer"),
                    (
                        SessionMessageKind::ActivitySummary,
                        "Tools: Read ×2\nSkills: review ×1",
                    ),
                    (SessionMessageKind::UserPrompt, "Second prompt"),
                    (
                        SessionMessageKind::ActivitySummary,
                        "turn-summary v1\n3 tools · 0s\nEdited\t✓\tsrc/lib.rs\t+3 −1\t1 \
                         edit\nFailed\t✓\tcargo test 2>&1 | tail -5\texit 101\t→ rerun exit \
                         0\nRan\t2 commands\n─ Worked 0s · 3 tools · 1 failed (1 nonzero exit), \
                         all recovered",
                    ),
                    (SessionMessageKind::AssistantAnswer, "Second answer"),
                    (SessionMessageKind::UserPrompt, "Third prompt"),
                    (
                        SessionMessageKind::ActivitySummary,
                        "turn-summary v1\n1 tool · 0s\nFailed\t✗\tcargo build\texit 1\t\nRan\t1 \
                         command\n─ Worked 0s · 1 tool · 1 failed (1 nonzero exit)",
                    ),
                    (
                        SessionMessageKind::WorkflowNotice,
                        "[Error] Agent assistance failed.",
                    ),
                ] {
                    database
                        .sessions()
                        .append_session_message("activity-0001", kind, text)
                        .await?;
                }
                Ok(())
            })
        })
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::switch_to_tab("Sessions"))
                    .press_key("Enter")
                    .step(common::wait_for_frame_text(
                        &[
                            "First answer",
                            "Tools: Read ×2",
                            "Second answer",
                            "[Error] Agent assistance failed.",
                        ],
                        &[],
                    ))
            },
            |frame, _report| {
                Box::pin(async move {
                    let full = Region::full(frame.cols(), frame.rows());
                    for text in [
                        "Skills: review ×1",
                        "Edited    ✓ src/lib.rs",
                        "+3 −1",
                        "exit 101",
                        "→ rerun exit 0",
                        "─ Worked 0s · 3 tools · 1 failed (1 nonzero exit), all recovered ─",
                        "Failed    ✗ cargo build",
                    ] {
                        assertion::assert_text_in_region(frame, text, &full);
                    }
                    let text = frame.all_text();
                    let positions = [
                        "First answer",
                        "Tools: Read",
                        "Skills: review",
                        "Second prompt",
                        "Edited",
                        "─ Worked 0s · 3 tools",
                        "Second answer",
                        "Third prompt",
                        "─ Worked 0s · 1 tool",
                        "[Error] Agent assistance failed.",
                    ]
                    .map(|label| text.find(label).expect(label));
                    assert!(positions.windows(2).all(|pair| pair[0] < pair[1]));
                    // The format marker is left out of the view.
                    assertion::assert_not_visible(frame, "turn-summary v1");
                })
            },
        )
        .await?;

    Ok(())
}

/// Tool and skill status is visible before the final provider result arrives.
#[tokio::test]
async fn test_session_live_activity() -> E2eResult {
    // Arrange, Act, Assert
    let running = ReleaseGate::new()?;
    let settled = ReleaseGate::new()?;
    let thinking = ReleaseGate::new()?;
    let hold_running = running.shell_wait();
    let hold_settled = settled.shell_wait();
    let hold_thinking = thinking.shell_wait();
    FeatureTest::new("session_live_activity")
        .with_git()
        .with_terminal_size(100, 40)
        .setup(move |env| Box::pin(async move {
            let script = r#"#!/bin/sh
if [ "$1" = "update" ]; then exit 0; fi
if [ "$1" = "--version" ]; then printf 'claude 0.0.0-test\n'; exit 0; fi
IFS= read -r input
case "$input" in
  *"Generate a concise, commit-style title"*) answer='Activity demo' ;;
  *"Stream activity demo"*)
    printf '%s\n' '{"type":"assistant","message":{"content":[{"type":"tool_use","id":"old","name":"Bash","input":{"command":"obsolete-command"}}]}}'
    printf '%s\n' '{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"old","content":"done"}]}}'
    printf '%s\n' '{"type":"assistant","message":{"content":[{"type":"tool_use","id":"mcp","name":"mcp__posthog__query","input":{"query":"SELECT 1"}}]}}'
    printf '%s\n' '{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"mcp","content":"ok"}]}}'
    printf '%s\n' '{"type":"assistant","message":{"content":[{"type":"tool_use","id":"view","name":"Read","input":{"file_path":"src/example.rs"}},{"type":"tool_use","id":"grep","name":"Grep","input":{"pattern":"fn main"}}]}}'
    printf '%s\n' '{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"view","content":"fn main() {}"},{"type":"tool_result","tool_use_id":"grep","content":"src/example.rs"}]}}'
    printf '%s\n' '{"type":"assistant","message":{"content":[{"type":"tool_use","id":"read","name":"Bash","input":{"command":"printf activity-details-with-a-long-literal-xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx-hidden-command-tail"}},{"type":"tool_use","id":"skill","name":"Skill","input":{"skill":"review"}}]}}'
    printf '%s\n' '{"type":"assistant","message":{"content":[{"type":"tool_use","id":"group","name":"Bash","input":{"command":"{ cargo fmt; cargo test; }"}}]}}'
    __RUNNING_GATE__
    printf '%s\n' '{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"read","content":"activity-details\nsecond output line"},{"type":"tool_result","tool_use_id":"skill","is_error":true,"content":"first error line\nsecond error line\nhidden third error line"}]}}'
    printf '%s\n' '{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"group","is_error":true,"content":"group failed"}]}}'
    printf '%s\n' '{"type":"assistant","message":{"content":[{"type":"tool_use","id":"edit","name":"Edit","input":{"replace_all":false,"file_path":"src/example.rs","old_string":"hidden-old-content","new_string":"hidden-new-content"}}]}}'
    __SETTLED_GATE__
    printf '%s\n' '{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"edit","content":"edited"}]}}'
    __THINKING_GATE__
    answer='Activity demo finished' ;;
  *) answer='Ready' ;;
esac
result='{\"answer\":\"'"$answer"'\"}'
printf '{"type":"result","subtype":"success","result":"%s","usage":{"input_tokens":5,"output_tokens":9}}\n' "$result"
"#
                .replace("__RUNNING_GATE__", &hold_running)
                .replace("__SETTLED_GATE__", &hold_settled)
                .replace("__THINKING_GATE__", &hold_thinking);
            let path = env.stub_bin.join("claude");
            std::fs::write(&path, script)?;
            #[cfg(unix)]
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o750))?;
            seed_project_settings(env, &[("DefaultSmartModel", "claude-haiku-5-5")]).await
        }))
        .run(move |scenario| {
            scenario
                .compose(&common::wait_for_agentty_startup())
                .compose(&common::switch_to_tab("Sessions"))
                .press_key("a")
                .press_key("Enter")
                .wait_for_text("Tab: focus | Enter: send", 5000)
                .write_text("Stream activity demo")
                .press_key("Enter")
                .wait_for_text("printf activity-details", 15000)
                .wait_for_text("posthog/query ×1", 15000)
                .wait_for_text("Running   { cargo fmt; cargo test; }", 15000)
                .capture_labeled("running", "Totals, the last finished call, and running calls")
                .compose(&running.release())
                .wait_for_text("│ group failed", 10000)
                .wait_for_text("Edit      src/example.rs", 10000)
                .capture_labeled("settled", "Only the last finished call stays")
                .compose(&settled.release())
                .wait_for_text("✓ Edit", 10000)
                .capture_labeled("thinking", "The last finished call remains between calls")
                .compose(&thinking.release())
                // The summary is published before live-row cleanup completes.
                // Wait for turn finalization before asserting the final frame.
                .step(wait_for_finalized_live_activity())
        }, |frame, report| Box::pin(async move {
            assert_live_activity_report(frame, report);
        }))
        .await?;

    Ok(())
}

/// Wait until the live-activity turn has finished: the answer and saved
/// turn summary render while the live timeline and its status line are
/// gone.
fn wait_for_finalized_live_activity() -> Step {
    Step::eventually(
        Duration::from_secs(15),
        Duration::from_millis(50),
        |frame| {
            let full = Region::full(frame.cols(), frame.rows());
            assertion::match_text_in_region(frame, "Activity demo finished", &full)?;
            assertion::match_text_in_region(frame, "─ Worked 0s · 8 tools", &full)?;
            for hidden in ["Working...", "Committing...", "  ·  step "] {
                assertion::match_not_visible(frame, hidden)?;
            }

            Ok(())
        },
    )
}

/// Checks the timeline's call block as calls start and finish: the totals,
/// only the last finished call, and the running calls, and a status line
/// that leads with a status word and names the running call's kind, then the
/// saved turn summary that replaces them above the answer.
fn assert_live_activity_report(frame: &TerminalFrame, report: &ProofReport) {
    let running = common::frame_from_capture(&report.captures[0]);
    let running_full = Region::full(running.cols(), running.rows());
    for row in [
        "7 tools · 3 running · 3 commands · 1 read · 1 search · posthog/query ×1 · review ×1",
        "✓ Search    fn main",
        "Running   printf activity-details",
        "Skill     review",
        "Running   { cargo fmt; cargo test; }",
        "Working  ·  Running a command 0s  ·  step 1  ·  turn 0s",
    ] {
        assertion::assert_text_in_region(&running, row, &running_full);
    }
    let running_text = running.all_text();
    assert!(
        running_text
            .lines()
            .any(|line| line.contains("printf") && line.contains("..."))
    );
    // The overlay paints the spinner in the glyph column and, under the
    // pinned clock, `0s` right-aligned at the row's end.
    let group_row = running_text
        .lines()
        .find(|line| line.contains("Running   { cargo fmt; cargo test; }"))
        .map_or_default(str::trim);
    assert!(
        group_row.starts_with("⠋ Running   { cargo fmt; cargo test; }"),
        "{group_row}"
    );
    assert!(group_row.ends_with(" 0s"), "{group_row}");
    // Earlier finished calls are not repeated, and the status line names
    // only the kind of the running call whose row already names its target.
    for hidden in [
        "obsolete-command",
        "SELECT 1",
        "✓ Read",
        "Running { cargo fmt",
        "hidden-command-tail",
        "Working...",
        "Tools:",
        "Status:",
        "error line",
    ] {
        assert!(!running_text.contains(hidden), "{hidden}");
    }

    let settled = common::frame_from_capture(&report.captures[1]);
    let settled_full = Region::full(settled.cols(), settled.rows());
    for row in [
        "8 tools · 2 failed · 1 running · 3 commands · 1 edit · 1 read · 1 search",
        "✗ Ran       { cargo fmt; cargo test; }",
        "│ group failed",
        "Edit      src/example.rs",
        "Working  ·  Editing a file 0s  ·  step 1",
    ] {
        assertion::assert_text_in_region(&settled, row, &settled_full);
    }
    let settled_text = settled.all_text();
    for hidden in [
        "printf activity-details",
        "✗ Skill",
        "error line",
        "Editing src/example.rs",
        "second output line",
        "hidden-new-content",
        "replace_all",
    ] {
        assert!(!settled_text.contains(hidden), "{hidden}");
    }

    let thinking = common::frame_from_capture(&report.captures[2]);
    let thinking_full = Region::full(thinking.cols(), thinking.rows());
    assertion::assert_text_in_region(&thinking, "✓ Edit      src/example.rs", &thinking_full);
    assert!(!thinking.all_text().contains("Activity demo finished"));

    let full = Region::full(frame.cols(), frame.rows());
    let text = frame.all_text();
    let summary = [
        "8 tools · 0s",
        "Edited    ✓ src/example.rs  +1 −1  1 edit",
        "Failed    ✗ review                      failed",
        "✗ { cargo fmt; cargo test; }  failed",
        "Explored  1 read · 1 search · ran 3 commands",
        "Used      posthog/query ×1 · review ×1",
        "─ Worked 0s · 8 tools · 2 failed (2 errors) ─",
        "Activity demo finished",
    ];
    for row in summary {
        assertion::assert_text_in_region(frame, row, &full);
    }
    let positions = summary.map(|label| text.find(label));
    assert!(positions.windows(2).all(|pair| pair[0] < pair[1]));
    for hidden in ["✓ Ran", "│ group failed", "error line", "Tools:", "✓ Edit"] {
        assert!(!text.contains(hidden), "{hidden}");
    }
}
