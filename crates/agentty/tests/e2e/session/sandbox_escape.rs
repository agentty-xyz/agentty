//! Harness commands that leave the sandbox only after the user approves
//! them through the session's question.
//!
//! Sessions offer to leave the sandbox only while the native sandbox runs.
//! Where it cannot, as in the E2E container, which has no Bubblewrap,
//! commands already run without it, so the scenario stops after reporting
//! why. Unit tests in `ag-agent`, `ag-store`, and the `agentty` question
//! workflow cover the approval contract there.

use std::io::{self, Write as _};
use std::process::Stdio;
use std::time::Duration;

use serde_json::json;
use testty::assertion;
use testty::region::Region;
use tokio::process::Command;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::fixture::E2eResult;
use super::harness::{NO_LOCAL_SERVER, answer, switch_to_harness_muse_model};
use crate::common;
use crate::common::FeatureTest;

/// Prompt whose turn asks to run a command outside the sandbox.
const ESCAPE_PROMPT: &str = "Record the demo";
/// Command the scripted model asks to run outside the sandbox.
const ESCAPE_COMMAND: &str = "printf outside";
/// Reason the scripted model gives for leaving the sandbox.
const ESCAPE_REASON: &str = "recording needs the Podman machine";
/// Answer the scripted model gives once its command was refused.
const ASKED_ANSWER: &str = "Waiting for your approval.";
/// Answer the scripted model gives once its command ran.
const RAN_ANSWER: &str = "Recorded outside the sandbox.";
/// Answer that approves the command for the reply turn.
const RUN_ONCE: &str = "Run it outside the sandbox";
/// Scripts a model that asks to run [`ESCAPE_COMMAND`] outside the
/// sandbox, answers after the refusal, asks again in the reply turn that
/// carries the approval, and answers after the command ran.
async fn escaping_provider() -> MockServer {
    let server = MockServer::start().await;
    mount(
        &server,
        |body| body.contains(r#""tool_call_id":"call-run""#),
        answer(RAN_ANSWER),
        1,
    )
    .await;
    // The reply turn replays the first one, so only its own call decides.
    mount(
        &server,
        |body| body.contains(r#""tool_call_id":"call-ask""#) && !body.contains(RUN_ONCE),
        answer(ASKED_ANSWER),
        2,
    )
    .await;
    mount(
        &server,
        |body| body.contains(RUN_ONCE),
        escape_call("call-run"),
        3,
    )
    .await;
    mount(
        &server,
        |body| body.contains(ESCAPE_PROMPT),
        escape_call("call-ask"),
        4,
    )
    .await;

    server
}

/// Mounts `response` for the session turns' Chat Completions requests whose
/// body `matches`. Utility runs, such as the title and commit message,
/// quote the conversation but cannot ask to leave the sandbox, so they are
/// left unanswered.
async fn mount(
    server: &MockServer,
    matches: fn(&str) -> bool,
    response: ResponseTemplate,
    priority: u8,
) {
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(move |request: &wiremock::Request| {
            let body = String::from_utf8_lossy(&request.body);

            offers_escapes(&body) && matches(&body)
        })
        .respond_with(response)
        .with_priority(priority)
        .mount(server)
        .await;
}

/// Returns whether a request's `bash` tool lets the model ask to run a
/// command outside the sandbox, as only session turns' tools do.
fn offers_escapes(body: &str) -> bool {
    body.contains(r#""outside_sandbox_reason":{"#)
}

/// Returns one `bash` call `id` asking to run [`ESCAPE_COMMAND`] outside
/// the sandbox.
fn escape_call(id: &str) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "choices": [{
            "finish_reason": "tool_calls",
            "message": {
                "content": null,
                "tool_calls": [{
                    "id": id,
                    "type": "function",
                    "function": {
                        "name": "bash",
                        "arguments": json!({
                            "command": ESCAPE_COMMAND,
                            "outside_sandbox_reason": ESCAPE_REASON
                        }).to_string()
                    }
                }]
            }
        }],
        "usage": {"prompt_tokens": 10, "completion_tokens": 2, "total_tokens": 12}
    }))
}

/// Longest wait for the sandbox's trial launch, matching the harness's own
/// probe; a stalled sandbox counts as a gap.
const SANDBOX_TRIAL_TIMEOUT: Duration = Duration::from_secs(10);

/// Returns why the native sandbox cannot run session commands on this
/// host; `None` when it can. It makes the trial launch the harness makes
/// before running them inside it: Seatbelt on macOS, and on Linux
/// Bubblewrap with unprivileged user namespaces, plus Landlock, which
/// confines the writes session commands may make.
#[cfg(any(target_os = "linux", target_os = "macos"))]
async fn native_sandbox_gap() -> Option<&'static str> {
    #[cfg(target_os = "linux")]
    if landlock_abi() < LANDLOCK_ABI {
        return Some("Landlock is not enabled");
    }
    let (mut trial, launch_gap) = sandbox_trial();
    trial
        .args(["/bin/bash", "--noprofile", "--norc", "-c", ":"])
        .env_clear()
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let started = matches!(
        tokio::time::timeout(SANDBOX_TRIAL_TIMEOUT, trial.status()).await,
        Ok(Ok(status)) if status.success()
    );

    (!started).then_some(launch_gap)
}

/// Reports that this platform has no native sandbox.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
async fn native_sandbox_gap() -> Option<&'static str> {
    Some("this platform has no native sandbox")
}

/// Returns Seatbelt's trial launch and the gap its failure means.
#[cfg(target_os = "macos")]
fn sandbox_trial() -> (Command, &'static str) {
    let mut seatbelt = Command::new("/usr/bin/sandbox-exec");
    seatbelt.args(["-p", "(version 1)(allow default)"]);

    (seatbelt, "Seatbelt cannot start a sandbox")
}

/// Returns Bubblewrap's trial launch and the gap its failure means.
#[cfg(target_os = "linux")]
fn sandbox_trial() -> (Command, &'static str) {
    let mut bubblewrap = Command::new("/usr/bin/bwrap");
    bubblewrap.args([
        "--unshare-all",
        "--uid",
        "0",
        "--gid",
        "0",
        "--die-with-parent",
        "--ro-bind",
        "/",
        "/",
        "--",
    ]);

    (
        bubblewrap,
        "Bubblewrap is missing or cannot create user namespaces",
    )
}

/// Oldest Landlock ABI whose write grants the harness enforces.
#[cfg(target_os = "linux")]
const LANDLOCK_ABI: i64 = 3;

/// Returns the kernel's best Landlock ABI, negative when Landlock is
/// unavailable, asking the kernel the way the harness does rather than
/// reading securityfs, which containers often leave unmounted.
#[cfg(target_os = "linux")]
#[expect(unsafe_code, reason = "the Landlock kernel API has no libc wrapper")]
fn landlock_abi() -> i64 {
    /// Flag that asks `landlock_create_ruleset` for the ABI version.
    const CREATE_RULESET_VERSION: u32 = 1;

    // SAFETY: the version query passes no pointers and creates nothing.
    unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            std::ptr::null::<libc::c_void>(),
            0usize,
            CREATE_RULESET_VERSION,
        )
    }
}

/// The session asks before a command leaves the sandbox, showing the exact
/// command and the model's reason, and the reply turn runs the approved
/// command outside it. Where the native sandbox cannot run, there is no
/// sandbox to leave, so the scenario reports that coverage gap and stops.
#[tokio::test]
async fn test_harness_session_asks_before_running_a_command_outside_the_sandbox() -> E2eResult {
    if let Some(gap) = native_sandbox_gap().await {
        writeln!(
            io::stderr().lock(),
            "Coverage gap: the native sandbox cannot run here ({gap}), so sessions offer no way \
             to leave it and this scenario does not run."
        )?;

        return Ok(());
    }

    // Arrange
    let server = escaping_provider().await;

    // Act
    FeatureTest::new("harness_sandbox_escape")
        .with_git()
        .with_terminal_size(120, 36)
        .env("OPENAI_COMPATIBLE_BASE_URL", NO_LOCAL_SERVER)
        .env("MODEL_API_KEY", "test-key")
        .env("MODEL_API_BASE_URL", server.uri())
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::switch_to_tab("Sessions"))
                    .press_key("a")
                    .wait_for_text("Start immediately", 5000)
                    .press_key("Enter")
                    .step(common::wait_for_prompt_composer())
                    .compose(&switch_to_harness_muse_model())
                    .write_text(ESCAPE_PROMPT)
                    .wait_for_text(ESCAPE_PROMPT, 3000)
                    .press_key("Enter")
                    .wait_for_text("Run outside the sandbox?", 30000)
                    .wait_for_text(format!("Reason: {ESCAPE_REASON}"), 5000)
                    .wait_for_stable_frame(500, 10000)
                    .capture_labeled(
                        "harness_sandbox_escape_question",
                        "The session asks before the command leaves the sandbox",
                    )
                    .press_key("Enter")
                    .eventually(
                        Duration::from_secs(30),
                        Duration::from_millis(100),
                        |frame| {
                            let full = Region::full(frame.cols(), frame.rows());

                            assertion::match_text_in_region(frame, RAN_ANSWER, &full)
                        },
                    )
                    .wait_for_stable_frame(500, 10000)
                    .capture_labeled(
                        "harness_sandbox_escape_ran",
                        "The approved command ran outside the sandbox",
                    )
            },
            |frame, report| {
                Box::pin(async move {
                    // Assert
                    let question = report
                        .captures
                        .iter()
                        .find(|capture| capture.label == "harness_sandbox_escape_question")
                        .expect("the question should be captured");
                    let question_text = question.frame_text.as_str();
                    for expected in [
                        "Run outside the sandbox?",
                        ESCAPE_COMMAND,
                        ESCAPE_REASON,
                        RUN_ONCE,
                        "Always run this command outside the sandbox in this session",
                        "Keep it in the sandbox",
                    ] {
                        assert!(question_text.contains(expected), "{question_text}");
                    }
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, RAN_ANSWER, &full);
                })
            },
        )
        .await?;

    // Assert
    let bodies = server
        .received_requests()
        .await
        .unwrap_or_default()
        .iter()
        .map(|request| String::from_utf8_lossy(&request.body).into_owned())
        .collect::<Vec<_>>();
    let result_of = |id: &str| {
        bodies
            .iter()
            .find(|body| {
                offers_escapes(body) && body.contains(&format!(r#""tool_call_id":"{id}""#))
            })
            .cloned()
            .unwrap_or_default()
    };
    let refused = result_of("call-ask");
    assert!(refused.contains("needs the user's approval"), "{refused}");
    let ran = result_of("call-run");
    assert!(ran.contains(r#"\"stdout\":\"outside\""#), "{ran}");

    Ok(())
}
