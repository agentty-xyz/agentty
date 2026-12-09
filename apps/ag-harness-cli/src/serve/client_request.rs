//! Requests `serve` sends its client on behalf of runs: `approval/decide`
//! for calls that change state, and `tool/call` for calls to the client's
//! own tools.
//!
//! The harness asks [`ClientRequests`] about a call after emitting the
//! run's event for it, `approval_requested` or `tool_call_requested`. The
//! ask goes to the task forwarding that run's events, which writes the
//! server request only after the event, and registers the reply the
//! client's answer resolves.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use ag_harness::event::RunId;
use ag_harness::tool::{ToolContext, ToolDefinition, ToolEffects, ToolError, ToolOutput};
use ag_harness::{ApprovalHandler, ApprovalRequest, Decision, ToolHandler};
use async_trait::async_trait;
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};

use super::protocol::{
    Answer, ApprovalParams, ClientToolCall, ServerCall, ServerRequest, ToolCallParams, ToolReply,
};

/// Feedback for a call whose client answered with something other than a
/// decision.
pub(crate) const INVALID_ANSWER: &str = "the client's answer was not a valid decision";

/// Feedback for a client tool call whose client answered with something
/// other than a tool result.
pub(crate) const INVALID_TOOL_RESULT: &str = "the client's answer was not a valid tool result";

/// Feedback for a call no client can be asked about, such as one whose run
/// already ended.
const NO_CLIENT: &str = "no client can answer this call";

/// One call a run waits for the client's answer on.
pub(crate) enum Ask {
    /// A call that changes state, waiting for a decision.
    Approval {
        /// Resolved with the client's decision.
        decision: oneshot::Sender<Decision>,
        request: ApprovalRequest,
    },
    /// A call to a client tool, waiting for its result.
    Tool {
        call: ClientToolCall,
        /// Resolved with the client's result.
        reply: oneshot::Sender<ToolReply>,
    },
}

/// Routes each run's asks to the task forwarding its events, and the
/// client's answers back to the waiting runs.
#[derive(Clone, Default)]
pub(crate) struct ClientRequests {
    inner: Arc<Inner>,
}

/// State shared by every clone of [`ClientRequests`].
#[derive(Default)]
struct Inner {
    next_id: AtomicU64,
    /// Replies waiting for the client's answer, by server request
    /// identifier.
    pending: Mutex<HashMap<String, Waiting>>,
    /// Asks of each run in flight, read by the task forwarding its events.
    runs: Mutex<HashMap<RunId, mpsc::Sender<Ask>>>,
}

/// The reply one server request resolves.
enum Waiting {
    Approval(oneshot::Sender<Decision>),
    Tool(oneshot::Sender<ToolReply>),
}

impl Waiting {
    /// Returns whether the run stopped waiting, as a timeout or
    /// cancellation does.
    fn is_closed(&self) -> bool {
        match self {
            Self::Approval(decision) => decision.is_closed(),
            Self::Tool(reply) => reply.is_closed(),
        }
    }
}

impl ClientRequests {
    /// Starts routing the asks of `run` and returns where they arrive.
    pub(crate) fn open(&self, run: RunId) -> mpsc::Receiver<Ask> {
        let (sender, receiver) = mpsc::channel(1);
        lock(&self.inner.runs).insert(run, sender);

        receiver
    }

    /// Stops routing the asks of `run`, which ended.
    pub(crate) fn close(&self, run: &RunId) {
        lock(&self.inner.runs).remove(run);
    }

    /// Registers `ask` and returns the server request asking the client
    /// about it on behalf of a run in `session`. Replies whose run stopped
    /// waiting are dropped.
    pub(crate) fn request(&self, session: String, ask: Ask) -> ServerRequest {
        let number = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
        let (id, waiting, call) = match ask {
            Ask::Approval { decision, request } => (
                format!("approval-{number}"),
                Waiting::Approval(decision),
                ServerCall::ApprovalDecide(ApprovalParams { request, session }),
            ),
            Ask::Tool { call, reply } => (
                format!("tool-{number}"),
                Waiting::Tool(reply),
                ServerCall::ToolCall(ToolCallParams { call, session }),
            ),
        };
        let mut pending = lock(&self.inner.pending);
        pending.retain(|_, waiting| !waiting.is_closed());
        pending.insert(id.clone(), waiting);

        ServerRequest::new(id, call)
    }

    /// Resolves the server request `answer` names with its body; an answer
    /// to an unknown request, or one the run stopped waiting for, is
    /// dropped.
    ///
    /// # Errors
    /// Returns why the answer's `result` is not what the request expects.
    /// The waiting run is still answered, with a denial or rejection, so it
    /// does not wait out its timeout.
    pub(crate) fn answer(&self, answer: Answer) -> Result<(), String> {
        let Some(waiting) = answer
            .id
            .as_str()
            .and_then(|id| lock(&self.inner.pending).remove(id))
        else {
            return Ok(());
        };

        match waiting {
            Waiting::Approval(decision) => {
                let (answered, read) = match answer.body.into_decision() {
                    Ok(answered) => (answered, Ok(())),
                    Err(reason) => (
                        Decision::Deny {
                            feedback: INVALID_ANSWER.to_string(),
                        },
                        Err(reason),
                    ),
                };
                let _ = decision.send(answered);

                read
            }
            Waiting::Tool(reply) => {
                let (answered, read) = match answer.body.into_tool_reply() {
                    Ok(answered) => (answered, Ok(())),
                    Err(reason) => (
                        ToolReply::Rejected(INVALID_TOOL_RESULT.to_string()),
                        Err(reason),
                    ),
                };
                let _ = reply.send(answered);

                read
            }
        }
    }

    /// Returns a handler offering the client tool `definition`, whose calls
    /// this router asks the client to run.
    pub(crate) fn tool(&self, definition: ToolDefinition) -> ClientToolHandler {
        ClientToolHandler {
            definition,
            requests: self.clone(),
        }
    }

    /// Hands the ask `ask` builds to the task forwarding the events of
    /// `run` and waits for the client's reply; `None` when no client can
    /// be asked, as for a call outside a run or a run that ended.
    async fn ask<T>(
        &self,
        run: Option<&RunId>,
        ask: impl FnOnce(oneshot::Sender<T>) -> Ask,
    ) -> Option<T> {
        let route = run.and_then(|run| lock(&self.inner.runs).get(run).cloned());
        let (reply, answer) = oneshot::channel();
        route?.send(ask(reply)).await.ok()?;

        answer.await.ok()
    }
}

#[async_trait]
impl ApprovalHandler for ClientRequests {
    /// Asks the client through the task forwarding the run's events and
    /// waits for its answer; denies a call no client can be asked about.
    async fn decide(&self, request: &ApprovalRequest) -> Decision {
        let decided = self.ask(request.run.as_ref(), |decision| Ask::Approval {
            decision,
            request: request.clone(),
        });

        decided.await.unwrap_or_else(|| Decision::Deny {
            feedback: NO_CLIENT.to_string(),
        })
    }
}

/// A tool the client defines, whose calls the client runs when asked.
pub(crate) struct ClientToolHandler {
    definition: ToolDefinition,
    requests: ClientRequests,
}

#[async_trait]
impl ToolHandler for ClientToolHandler {
    fn definition(&self) -> ToolDefinition {
        self.definition.clone()
    }

    /// The client decides on each call when it runs it, so the server asks
    /// no approval first.
    fn effects(&self) -> ToolEffects {
        ToolEffects::ReadOnly
    }

    /// Asks the client to run the call and waits for its result, until the
    /// run ends; rejects a call no client can be asked about.
    async fn call(&self, arguments: Value, context: ToolContext) -> Result<ToolOutput, ToolError> {
        let Some(run) = context.run_id() else {
            return Err(ToolError::rejected(NO_CLIENT));
        };
        let call = ClientToolCall {
            arguments,
            call_id: context.call_id().to_string(),
            run: run.clone(),
            tool: self.definition.name().to_string(),
        };
        let replied = self
            .requests
            .ask(Some(run), |reply| Ask::Tool { call, reply });

        match replied.await {
            Some(ToolReply::Output(result)) => Ok(ToolOutput::new(result)),
            Some(ToolReply::Rejected(feedback)) => Err(ToolError::rejected(feedback)),
            None => Err(ToolError::rejected(NO_CLIENT)),
        }
    }
}

/// Locks `mutex`, recovering the map of a panicked holder, which every
/// operation leaves consistent.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
#[path = "client_request_test.rs"]
mod tests;
