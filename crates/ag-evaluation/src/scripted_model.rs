//! A scripted OpenAI-compatible Chat Completions server, so a test can run a
//! real `ag-harness` agent over a model that follows a script.
//!
//! This is test support behind the `scripted-model` feature, which is off by
//! default. [`ScriptedModel::serve`] listens on a loopback port, answers
//! each `POST /chat/completions` with the next [`ScriptedReply`], and keeps
//! every request body for [`ScriptedModel::requests`]. The server never
//! panics: a poisoned lock is read through, and an empty script is answered
//! with a `500` error that the agent under test reports.

use std::collections::VecDeque;
use std::future::IntoFuture;
use std::io;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use serde_json::{Value, json};
use tokio::net::TcpListener;

/// Output tokens a scripted tool call reports.
const TOOL_CALL_COMPLETION_TOKENS: u64 = 40;
/// Output tokens a scripted final answer reports.
const ANSWER_COMPLETION_TOKENS: u64 = 300;

/// One scripted answer of a [`ScriptedModel`].
#[derive(Clone, Debug)]
pub struct ScriptedReply {
    /// The response body.
    pub body: Value,
    /// How long the server waits before it answers.
    pub delay: Duration,
    /// The HTTP status of the response.
    pub status: u16,
}

impl ScriptedReply {
    /// A `200` chat completion that calls `tool` with `arguments`, reporting
    /// `prompt_tokens` input tokens, `cached_tokens` of them cached, and 40
    /// output tokens. The call's id comes from `tool` and `prompt_tokens`, so
    /// give two scripted calls of one tool different `prompt_tokens`.
    pub fn tool_call(
        tool: &str,
        arguments: &Value,
        prompt_tokens: u64,
        cached_tokens: u64,
    ) -> Self {
        Self::ok(json!({
            "choices": [{
                "finish_reason": "tool_calls",
                "message": {
                    "content": null,
                    "tool_calls": [{
                        "id": format!("call_{tool}_{prompt_tokens}"),
                        "type": "function",
                        "function": { "name": tool, "arguments": arguments.to_string() }
                    }]
                }
            }],
            "usage": Self::usage(prompt_tokens, cached_tokens, TOOL_CALL_COMPLETION_TOKENS)
        }))
    }

    /// A `200` chat completion whose final answer is `output`, a JSON value
    /// sent as its text, reporting `prompt_tokens` input tokens,
    /// `cached_tokens` of them cached, and 300 output tokens.
    pub fn answer(output: &Value, prompt_tokens: u64, cached_tokens: u64) -> Self {
        Self::text(&output.to_string(), prompt_tokens, cached_tokens)
    }

    /// A `200` chat completion whose final answer is the plain `text`, with
    /// the usage of [`Self::answer`].
    pub fn text(text: &str, prompt_tokens: u64, cached_tokens: u64) -> Self {
        Self::ok(json!({
            "choices": [{
                "finish_reason": "stop",
                "message": { "content": text }
            }],
            "usage": Self::usage(prompt_tokens, cached_tokens, ANSWER_COMPLETION_TOKENS)
        }))
    }

    /// An error answer with HTTP `status` and `message`.
    pub fn error(status: u16, message: &str) -> Self {
        Self {
            body: json!({
                "error": { "message": message, "type": "invalid_request_error" }
            }),
            delay: Duration::ZERO,
            status,
        }
    }

    /// This answer, sent after `delay`.
    #[must_use]
    pub fn after(mut self, delay: Duration) -> Self {
        self.delay = delay;

        self
    }

    fn usage(prompt_tokens: u64, cached_tokens: u64, completion_tokens: u64) -> Value {
        json!({
            "prompt_tokens": prompt_tokens,
            "completion_tokens": completion_tokens,
            "total_tokens": prompt_tokens + completion_tokens,
            "prompt_tokens_details": { "cached_tokens": cached_tokens }
        })
    }

    fn ok(body: Value) -> Self {
        Self {
            body,
            delay: Duration::ZERO,
            status: 200,
        }
    }
}

/// An OpenAI-compatible Chat Completions server that answers with scripted
/// replies in order, repeating the last one, and keeps every request body.
///
/// The server runs on the Tokio runtime that called [`Self::serve`] and stops
/// with it, so a test needs no shutdown step.
#[derive(Debug)]
pub struct ScriptedModel {
    state: Mutex<Script>,
}

/// The script left to play and the requests received so far.
#[derive(Debug)]
struct Script {
    replies: VecDeque<ScriptedReply>,
    requests: Vec<Value>,
}

impl ScriptedModel {
    /// Serves `replies` on a loopback port and returns the server with its
    /// base URL, which ends before `/chat/completions`.
    ///
    /// # Errors
    /// Returns why the loopback port could not be bound.
    pub async fn serve(replies: Vec<ScriptedReply>) -> io::Result<(Arc<Self>, String)> {
        let model = Arc::new(Self {
            state: Mutex::new(Script {
                replies: replies.into(),
                requests: Vec::new(),
            }),
        });
        let app = Router::new()
            .route("/chat/completions", post(Self::chat_completion))
            .with_state(Arc::clone(&model));
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        // The server runs until the test ends; its error has no reader.
        tokio::spawn(axum::serve(listener, app).into_future());

        Ok((model, format!("http://{address}")))
    }

    /// Returns every request body the server has received, in order.
    pub fn requests(&self) -> Vec<Value> {
        locked(&self.state).requests.clone()
    }

    async fn chat_completion(State(model): State<Arc<Self>>, Json(body): Json<Value>) -> Response {
        // One lock records the request and takes its reply, so concurrent
        // requests keep their order in both.
        let reply = {
            let mut state = locked(&model.state);
            state.requests.push(body);
            if state.replies.len() > 1 {
                state.replies.pop_front()
            } else {
                state.replies.front().cloned()
            }
        }
        .unwrap_or_else(|| ScriptedReply::error(500, "no scripted reply"));
        tokio::time::sleep(reply.delay).await;
        let status =
            StatusCode::from_u16(reply.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);

        (status, Json(reply.body)).into_response()
    }
}

/// Locks `mutex`, reading through a lock a failed test poisoned.
fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
#[path = "scripted_model_test.rs"]
mod tests;
