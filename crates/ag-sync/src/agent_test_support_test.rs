//! The model's side of a session: a small agent loop over an
//! OpenAI-compatible Chat Completions endpoint.
//!
//! The loop offers the tools of a session, runs each call the model makes, and
//! sends the answer back until the model answers in text. The graded cases run
//! it against a scripted server, so no model and no key is involved.
//!
//! Only the first request of a session carries the tools. The scripted server
//! has no use for them, and writing and reading the schemas of every tool
//! again on each turn would take most of the time of a graded case.

use std::mem::take;
use std::sync::Arc;

use async_trait::async_trait;
use reqwest::Client;
use serde_json::{Value, json};

/// Model turns one session may take.
const MAX_TURNS: u32 = 30;

/// The name the loop sends as the model's.
const MODEL: &str = "scripted";

/// What a client lists of one tool: its name, its description, and the JSON
/// Schema of its arguments.
#[derive(Clone, Debug)]
pub(crate) struct Definition {
    pub(crate) description: String,
    pub(crate) name: String,
    pub(crate) parameters: Value,
}

impl Definition {
    /// Returns the definition of the tool `name`.
    pub(crate) fn new(name: &str, description: &str, parameters: Value) -> Self {
        Self {
            description: description.to_owned(),
            name: name.to_owned(),
            parameters,
        }
    }
}

/// One tool the model may call.
#[async_trait]
pub(crate) trait ToolHandler: Send + Sync {
    /// Returns what the model reads of the tool.
    fn definition(&self) -> Definition;

    /// Runs one call. A refusal is an `Err`: the model reads its text as the
    /// tool's answer, as it reads any other.
    async fn call(&self, arguments: Value) -> Result<String, String>;
}

/// What a session of the loop ended with.
pub(crate) struct Finished {
    /// The model's final text, or why the session stopped.
    pub(crate) answer: Result<String, String>,
    /// Model requests the session made.
    pub(crate) model_turns: u64,
}

/// Runs sessions against the chat-completions server at one address.
pub(crate) struct Agent {
    base_url: String,
    client: Client,
}

impl Agent {
    /// Returns the agent that calls the server at `base_url`, which ends
    /// before `/chat/completions`.
    ///
    /// # Errors
    /// Returns why the HTTP client cannot be built.
    pub(crate) fn at(base_url: &str) -> Result<Self, String> {
        Ok(Self {
            base_url: base_url.to_owned(),
            client: Client::builder()
                .build()
                .map_err(|error| error.to_string())?,
        })
    }

    /// Runs the session of `instructions`, when there are any, and `input` over
    /// `tools`, asking the model for an answer that matches `schema` when one
    /// is given.
    pub(crate) async fn session(
        &self,
        instructions: Option<&str>,
        input: &str,
        tools: &[Arc<dyn ToolHandler>],
        schema: Option<&Value>,
    ) -> Finished {
        let mut offered: Vec<Value> = tools
            .iter()
            .map(|tool| {
                let definition = tool.definition();

                json!({
                    "type": "function",
                    "function": {
                        "name": definition.name,
                        "description": definition.description,
                        "parameters": definition.parameters,
                    }
                })
            })
            .collect();
        let mut messages: Vec<Value> = instructions
            .map(|text| json!({ "role": "system", "content": text }))
            .into_iter()
            .collect();
        messages.push(json!({ "role": "user", "content": input }));
        let mut turns = 0;
        loop {
            if turns == u64::from(MAX_TURNS) {
                return Finished {
                    answer: Err(format!("the session used its {MAX_TURNS} model turns")),
                    model_turns: turns,
                };
            }
            turns += 1;
            let reply = match self.ask(&messages, &take(&mut offered), schema).await {
                Ok(mut reply) => {
                    reply["role"] = json!("assistant");
                    reply
                }
                Err(error) => {
                    return Finished {
                        answer: Err(error),
                        model_turns: turns,
                    };
                }
            };
            let calls = reply["tool_calls"].as_array().cloned().unwrap_or_default();
            if calls.is_empty() {
                return Finished {
                    answer: Ok(reply["content"].as_str().unwrap_or_default().to_owned()),
                    model_turns: turns,
                };
            }
            messages.push(reply);
            for call in &calls {
                let answer = run(tools, call).await;
                messages.push(json!({
                    "role": "tool",
                    "tool_call_id": call["id"],
                    "content": answer,
                }));
            }
        }
    }

    /// Sends the conversation, with the `tools` it offers when there are any,
    /// and returns the model's message.
    async fn ask(
        &self,
        messages: &[Value],
        tools: &[Value],
        schema: Option<&Value>,
    ) -> Result<Value, String> {
        let mut request = json!({ "model": MODEL, "messages": messages });
        if !tools.is_empty() {
            request["tools"] = json!(tools);
        }
        if let Some(schema) = schema {
            request["response_format"] = json!({
                "type": "json_schema",
                "json_schema": { "name": "answer", "strict": true, "schema": schema }
            });
        }
        let response = self
            .client
            .post(format!("{}/chat/completions", self.base_url))
            .json(&request)
            .send()
            .await
            .map_err(|error| error.to_string())?;
        let status = response.status();
        let body: Value = response.json().await.map_err(|error| error.to_string())?;
        if !status.is_success() {
            return Err(format!(
                "the model answered {status}: {}",
                body["error"]["message"].as_str().unwrap_or_default()
            ));
        }

        match &body["choices"][0]["message"] {
            Value::Null => Err("the model sent no message".to_owned()),
            message => Ok(message.clone()),
        }
    }
}

/// Runs the tool call `call` and returns what the model reads of it.
async fn run(tools: &[Arc<dyn ToolHandler>], call: &Value) -> String {
    let name = call["function"]["name"].as_str().unwrap_or_default();
    let arguments: Value = call["function"]["arguments"]
        .as_str()
        .and_then(|text| serde_json::from_str(text).ok())
        .unwrap_or(Value::Null);
    let Some(tool) = tools.iter().find(|tool| tool.definition().name == name) else {
        return format!("There is no tool named {name}.");
    };

    match tool.call(arguments).await {
        Ok(text) | Err(text) => text,
    }
}
