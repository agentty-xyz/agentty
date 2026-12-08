//! Client request routing unit tests: asks reach their run's forwarder,
//! answers reach the waiting run as decisions or tool results, and calls no
//! client can answer are denied or rejected.

use ag_harness::event::RunId;
use ag_harness::tool::{ToolContext, ToolDefinition, ToolEffects};
use ag_harness::{ApprovalHandler, ApprovalRequest, Decision, RunEventKind, ToolHandler};
use serde_json::{Value, json};
use tokio::sync::oneshot;

use super::{Ask, ClientRequests, INVALID_ANSWER, INVALID_TOOL_RESULT, NO_CLIENT};
use crate::serve::protocol::{Answer, AnswerBody, ClientToolCall, ToolReply};

/// Returns the request of a call by `run`, read from the wire form of an
/// `approval_requested` event, since requests are not constructible here.
fn approval_request(run: Option<&str>) -> ApprovalRequest {
    let kind: RunEventKind = serde_json::from_value(json!({
        "type": "approval_requested",
        "id": 0,
        "request": {
            "arguments": {"path": "a.txt"},
            "call_id": "call-1",
            "effects": "writes",
            "run": run,
            "session": "s",
            "tool": "write"
        }
    }))
    .expect("approval event should decode");
    let RunEventKind::ApprovalRequested { request, .. } = kind else {
        unreachable!("decoded as an approval event");
    };

    request
}

fn run_id(id: &str) -> RunId {
    serde_json::from_value(json!(id)).expect("run identifier should decode")
}

fn no_client() -> Decision {
    Decision::Deny {
        feedback: NO_CLIENT.to_string(),
    }
}

/// Answers server request `id` with `result`.
fn answer(id: &Value, result: Value) -> Answer {
    Answer {
        body: AnswerBody::Result(result),
        id: id.clone(),
    }
}

fn search_tool() -> ToolDefinition {
    ToolDefinition::new(
        "search_docs",
        "Searches the docs.",
        json!({"type": "object"}),
    )
    .expect("definition should be valid")
}

/// Registers a call to `search_docs` by `run-1` and returns its server
/// request's wire form and where the client's reply arrives.
fn tool_ask(requests: &ClientRequests) -> (Value, oneshot::Receiver<ToolReply>) {
    let (reply, replied) = oneshot::channel();
    let ask = Ask::Tool {
        call: ClientToolCall {
            arguments: json!({"query": "limits"}),
            call_id: "call-2".to_string(),
            run: run_id("run-1"),
            tool: "search_docs".to_string(),
        },
        reply,
    };
    let request = serde_json::to_value(requests.request("s".to_string(), ask))
        .expect("request should encode");

    (request, replied)
}

#[tokio::test]
async fn a_call_without_an_open_run_is_denied_or_rejected() {
    // Arrange
    let requests = ClientRequests::default();
    let tool = requests.tool(search_tool());

    // Act
    let outside_a_run = requests.decide(&approval_request(None)).await;
    let unknown_run = requests.decide(&approval_request(Some("gone"))).await;
    let tool_call = tool
        .call(json!({"query": "limits"}), ToolContext::new("call-2"))
        .await
        .expect_err("a call outside a run has no client");

    // Assert
    assert_eq!(outside_a_run, no_client());
    assert_eq!(unknown_run, no_client());
    assert!(tool_call.is_rejected());
    assert!(tool_call.to_string().contains(NO_CLIENT));
    assert_eq!(tool.definition(), search_tool());
    assert_eq!(tool.effects(), ToolEffects::ReadOnly);
}

#[tokio::test]
async fn an_answer_reaches_the_run_waiting_for_it() {
    // Arrange
    let requests = ClientRequests::default();
    let mut asks = requests.open(run_id("run-1"));
    let waiting = {
        let requests = requests.clone();
        tokio::spawn(async move { requests.decide(&approval_request(Some("run-1"))).await })
    };

    // Act
    let ask = asks.recv().await.expect("the run should ask");
    let request = requests.request("s".to_string(), ask);
    let wire = serde_json::to_value(&request).expect("request should encode");
    let unknown = [
        requests.answer(answer(&json!(42), json!({"decision": "allow"}))),
        requests.answer(answer(&json!("approval-9"), json!("not a decision"))),
    ];
    let answered = requests.answer(answer(
        &wire["id"],
        json!({"decision": "allow_with", "arguments": {"path": "b.txt"}}),
    ));
    let decision = waiting.await.expect("decide task");

    // Assert
    assert_eq!(unknown, [Ok(()), Ok(())], "unknown requests are dropped");
    assert_eq!(answered, Ok(()));
    assert_eq!(decision, Decision::AllowWith(json!({"path": "b.txt"})));
    assert_eq!(wire["id"], json!("approval-0"));
    assert_eq!(wire["method"], json!("approval/decide"));
    assert_eq!(wire["params"]["session"], json!("s"));
    assert_eq!(wire["params"]["request"]["call_id"], json!("call-1"));
    assert_eq!(
        wire["params"]["request"]["effects"],
        serde_json::to_value(ToolEffects::Writes).expect("effects encode")
    );
}

#[tokio::test]
async fn tool_calls_are_asked_and_answered_with_results_or_rejections() {
    // Arrange
    let requests = ClientRequests::default();
    let (answered, answered_reply) = tool_ask(&requests);
    let (errored, errored_reply) = tool_ask(&requests);
    let (invalid, invalid_reply) = tool_ask(&requests);

    // Act
    let output = requests.answer(answer(&answered["id"], json!({"content": "found"})));
    let error = requests.answer(Answer {
        body: AnswerBody::Error(Some("index offline".to_string())),
        id: errored["id"].clone(),
    });
    let rejected = requests.answer(answer(&invalid["id"], json!({"text": "found"})));

    // Assert
    assert_eq!(answered["id"], json!("tool-0"));
    assert_eq!(answered["method"], json!("tool/call"));
    assert_eq!(answered["params"]["session"], json!("s"));
    assert_eq!(
        answered["params"]["call"],
        json!({
            "arguments": {"query": "limits"},
            "call_id": "call-2",
            "run": "run-1",
            "tool": "search_docs"
        })
    );
    assert_eq!(output, Ok(()));
    assert_eq!(error, Ok(()));
    assert!(rejected.is_err_and(|reason| reason.contains("content")));
    assert_eq!(
        answered_reply.await,
        Ok(ToolReply::Output("found".to_string()))
    );
    assert_eq!(
        errored_reply.await,
        Ok(ToolReply::Rejected("index offline".to_string()))
    );
    assert_eq!(
        invalid_reply.await,
        Ok(ToolReply::Rejected(INVALID_TOOL_RESULT.to_string()))
    );
}

#[tokio::test]
async fn an_invalid_decision_denies_the_call_and_reports_why() {
    // Arrange
    let requests = ClientRequests::default();
    let (decision, decided) = oneshot::channel();
    let ask = Ask::Approval {
        decision,
        request: approval_request(Some("run-1")),
    };
    let wire = serde_json::to_value(requests.request("s".to_string(), ask))
        .expect("request should encode");

    // Act
    let read = requests.answer(answer(&wire["id"], json!({"decision": "maybe"})));

    // Assert
    assert!(read.is_err_and(|reason| reason.contains("maybe")));
    assert_eq!(
        decided.await,
        Ok(Decision::Deny {
            feedback: INVALID_ANSWER.to_string()
        })
    );
}

#[tokio::test]
async fn abandoned_replies_are_dropped_and_dropped_asks_deny() {
    // Arrange
    let requests = ClientRequests::default();
    let run = run_id("run-1");
    let mut asks = requests.open(run.clone());
    let waiting = {
        let requests = requests.clone();
        tokio::spawn(async move { requests.decide(&approval_request(Some("run-1"))).await })
    };
    let abandoned = asks.recv().await.expect("the run should ask");
    let abandoned_id = serde_json::to_value(requests.request("s".to_string(), abandoned))
        .expect("request should encode")["id"]
        .clone();
    waiting.abort();
    let _ = waiting.await;
    let (abandoned_tool, abandoned_reply) = tool_ask(&requests);
    drop(abandoned_reply);

    // Act
    let late = {
        let requests = requests.clone();
        tokio::spawn(async move { requests.decide(&approval_request(Some("run-1"))).await })
    };
    let second = asks.recv().await.expect("the run should ask again");
    // A later request sweeps the replies their runs abandoned.
    let second_id = serde_json::to_value(requests.request("s".to_string(), second))
        .expect("request should encode")["id"]
        .clone();
    let pending: Vec<String> = requests
        .inner
        .pending
        .lock()
        .expect("pending lock")
        .keys()
        .cloned()
        .collect();
    let abandoned_answers = [
        requests.answer(answer(&abandoned_id, json!({"decision": "allow"}))),
        requests.answer(answer(&abandoned_tool["id"], json!({"content": "late"}))),
    ];
    let _ = requests.answer(answer(&second_id, json!({"decision": "allow"})));
    let late = late.await.expect("decide task");
    requests.close(&run);
    let after_close = requests.decide(&approval_request(Some("run-1"))).await;
    let next = {
        let requests = requests.clone();
        tokio::spawn(async move {
            let mut asks = requests.open(run_id("run-2"));
            let request = approval_request(Some("run-2"));
            let decided = requests.decide(&request);
            let (decided, ask) = tokio::join!(decided, async { drop(asks.recv().await) });

            (decided, ask)
        })
    };
    let (dropped_ask, ()) = next.await.expect("decide task");

    // Assert
    assert_eq!(abandoned_id, json!("approval-0"));
    assert_eq!(pending, ["approval-2"], "abandoned replies were swept");
    assert_eq!(abandoned_answers, [Ok(()), Ok(())]);
    assert_eq!(late, Decision::Allow);
    assert_eq!(after_close, no_client());
    assert_eq!(
        dropped_ask,
        no_client(),
        "an ask dropped unregistered denies the call"
    );
}
