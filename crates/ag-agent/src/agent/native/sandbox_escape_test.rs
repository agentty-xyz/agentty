use std::collections::BTreeSet;

use ag_harness::tool::ToolEffects;
use ag_harness::{ApprovalHandler, ApprovalRequest, Decision};
use ag_protocol::{AgentResponse, QuestionItem};
use serde_json::json;

use super::{ASK_FEEDBACK, SandboxEscapeApprovals, UNDISPLAYABLE_FEEDBACK};

#[tokio::test]
async fn approved_commands_run_outside_the_sandbox() {
    // Arrange
    let approvals = approvals(&["podman ps"]);

    // Act
    let decision = approvals
        .decide(&request("podman ps", Some("needs the machine")))
        .await;

    // Assert
    assert_eq!(decision, Decision::AllowUnsandboxed);
    assert_eq!(approvals.questions(), Vec::<QuestionItem>::new());
}

#[tokio::test]
async fn unapproved_commands_are_refused_and_asked_once_each() {
    // Arrange
    let approvals = approvals(&["podman ps"]);

    // Act
    let decisions = [
        approvals
            .decide(&request("prek run e2e-container", Some("needs Podman")))
            .await,
        approvals
            .decide(&request("prek run e2e-container", Some("asked again")))
            .await,
        approvals.decide(&request("podman images", None)).await,
    ];

    // Assert
    let refused = Decision::Deny {
        feedback: ASK_FEEDBACK.to_string(),
    };
    assert_eq!(decisions, [refused.clone(), refused.clone(), refused]);
    let questions = approvals
        .questions()
        .into_iter()
        .map(|question| question.text)
        .collect::<Vec<_>>();
    assert_eq!(
        questions,
        [
            "Run outside the sandbox?\nprek run e2e-container\nReason: needs Podman",
            "Run outside the sandbox?\npodman images\nReason: ",
        ]
    );
}

#[tokio::test]
async fn escape_questions_survive_the_question_limit_before_the_models_own() {
    // Arrange
    let approvals = approvals(&[]);
    approvals
        .decide(&request("podman ps", Some("needs the machine")))
        .await;
    let mut response = AgentResponse::plain("Done");
    response.questions = (1..=5)
        .map(|index| QuestionItem::new(format!("Model question {index}")))
        .collect();

    // Act
    approvals.prepend_questions(&mut response.questions);

    // Assert
    let shown = response
        .question_items()
        .into_iter()
        .map(|question| question.text)
        .collect::<Vec<_>>();
    assert_eq!(
        shown,
        [
            "Run outside the sandbox?\npodman ps\nReason: needs the machine",
            "Model question 1",
            "Model question 2",
            "Model question 3",
            "Model question 4",
        ]
    );
}

#[tokio::test]
async fn commands_that_cannot_be_shown_exactly_are_refused_without_a_question() {
    // Arrange
    let approvals = approvals(&[]);

    // Act
    let decision = approvals
        .decide(&request("echo caf\u{e9}", Some("why")))
        .await;

    // Assert
    assert_eq!(
        decision,
        Decision::Deny {
            feedback: UNDISPLAYABLE_FEEDBACK.to_string(),
        }
    );
    assert_eq!(approvals.questions(), Vec::<QuestionItem>::new());
}

#[tokio::test]
async fn calls_that_stay_in_the_sandbox_are_allowed() {
    // Arrange
    let approvals = approvals(&[]);
    let write = serde_json::from_value::<ApprovalRequest>(json!({
        "arguments": {"path": "notes.txt", "content": "x"},
        "call_id": "call-write",
        "effects": "writes",
        "run": null,
        "session": null,
        "tool": "write"
    }))
    .expect("approval request");
    let mut sandboxed = request("cargo test", None);
    sandboxed.effects = ToolEffects::Executes;

    // Act
    let decisions = [
        approvals.decide(&write).await,
        approvals.decide(&sandboxed).await,
    ];

    // Assert
    assert_eq!(decisions, [Decision::Allow, Decision::Allow]);
    assert_eq!(approvals.questions(), Vec::<QuestionItem>::new());
}

fn approvals(approved: &[&str]) -> SandboxEscapeApprovals {
    SandboxEscapeApprovals::new(
        approved
            .iter()
            .map(ToString::to_string)
            .collect::<BTreeSet<_>>(),
    )
}

/// Returns the approval request of a `bash` call asking to run `command`
/// outside the sandbox.
fn request(command: &str, reason: Option<&str>) -> ApprovalRequest {
    serde_json::from_value(json!({
        "arguments": {"command": command},
        "call_id": "call-bash",
        "command": ["/bin/bash", "--noprofile", "--norc", "-c", command],
        "effects": "executes_unsandboxed",
        "reason": reason,
        "run": null,
        "session": null,
        "tool": "bash"
    }))
    .expect("approval request")
}
