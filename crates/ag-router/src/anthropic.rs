//! Anthropic Messages API backend.
//!
//! Requests are streamed `POST {base_url}/messages` calls carrying the
//! whole history. Each system message joins the top-level `system` blocks,
//! consecutive messages of one role merge into one message, and turn
//! instructions become a user text block under the shared instructions
//! heading. Unless the policy turns it off, the last tool definition, the
//! first and last `system` blocks, the last block of a user input's shared
//! prefix, and the last message's last block that is not signed thinking
//! carry a `cache_control` breakpoint, at most four in all, so a request
//! that repeats an earlier request's prefix reads it from the prompt cache.
//!
//! The output schema is stated in a last `system` block by default
//! ([`StructuredOutputMode::Prompt`]). Under native output, the
//! `output_config.format` schema travels as [`anthropic_schema`]
//! projects it onto the subset the API compiles, while the response is still
//! validated against the original schema. Tool input schemas, including the
//! forced output tool's, are not strict, so the API applies no such limits and
//! they travel unchanged.
//!
//! Text, thinking, and tool-argument deltas reach an observer as they
//! arrive, and the events accumulate into the same message an unstreamed
//! response carries, which is then decoded exactly as one. Answer text that
//! starts repeating itself stops the stream with
//! [`model::ModelError::RepetitiveOutput`]. A server that
//! ignores `stream` and answers with one JSON body is read as before, and an
//! `error` event fails as the HTTP status its error type stands for.
//!
//! A response's `thinking` and `redacted_thinking` blocks are signed and must
//! return unchanged, in their place among the text and `tool_use` blocks, on
//! the next request. They travel as one JSON array in the provider-neutral
//! reasoning content of the response's first call or output: each thinking
//! block verbatim, with a `{"type":"text"}` marker where the text went and a
//! `{"type":"tool_use","id":…}` marker where each call went, so a replay
//! rebuilds the original block order, also for a call the caller has since
//! given another identifier. Other reasoning content, such as text
//! the caller cleared to save context or another provider's reasoning, is
//! omitted.
//!
//! A call identifier the API rejects, which must match `^[a-zA-Z0-9_-]+$`,
//! such as another provider's `read:0`, is sent in the form
//! [`SentCallIds`] maps it to, in its call and its result alike. Markers
//! still place calls by the identifiers they are stored under.

use std::sync::Arc;

use reqwest::StatusCode;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::call_id::{CallIdRule, SentCallIds};
use crate::chat_completion::TURN_INSTRUCTIONS_HEADING;
use crate::http::{
    HttpTransport, ProviderRequest, ProviderResponse, RetryCount, SUCCESS_BODY_LIMIT_BYTES,
    TransportError, deserialize_optional,
};
use crate::model::{GeneratedResponse, ModelErrorType};
use crate::provider_spec::{
    CacheBreakpoints, DEFAULT_FALLBACK_MAX_TOKENS, ProviderSpec, ReasoningMapping,
    StructuredOutputMode, ThinkingBinding, ThinkingDisplay,
};
use crate::reasoning::ReasoningView;
use crate::repetition::RepetitionGuard;
use crate::retry::RetryObserver;
use crate::stream::{self, DeltaObserver, EventReader, ResponseDelta, SseDecoder, StreamClosed};
use crate::template_text::without_final_newline;
use crate::{anthropic_schema, input, model, schema as schema_contract, tool};

/// Path of the Messages endpoint under a provider base URL.
pub(crate) const ENDPOINT_PATH: &str = "messages";
/// Name of the tool whose input is the answer under
/// [`StructuredOutputMode::ForcedTool`].
pub(crate) const OUTPUT_TOOL_NAME: &str = "structured_output";
/// Description of the [`OUTPUT_TOOL_NAME`] tool.
const OUTPUT_TOOL_DESCRIPTION: &str = without_final_newline(include_str!(
    "template/anthropic_output_tool_description.txt"
));
/// System block stating the output schema under
/// [`StructuredOutputMode::Prompt`], followed by the schema: the wording
/// with which Claude Opus 5.5 answered a replayed conversation validly 6
/// times of 6, where `output_config.format` looped until `max_tokens` 8
/// times of 9.
const PROMPTED_OUTPUT_INSTRUCTION: &str =
    include_str!("template/anthropic_prompted_output_instruction.txt");
/// HTTP status each stream `error` type stands for, as the Messages API
/// answers an unstreamed request failing the same way.
const ERROR_STATUSES: [(&str, u16); 10] = [
    ("api_error", 500),
    ("authentication_error", 401),
    ("billing_error", 402),
    ("invalid_request_error", 400),
    ("not_found_error", 404),
    ("overloaded_error", 529),
    ("permission_error", 403),
    ("rate_limit_error", 429),
    ("request_too_large", 413),
    ("timeout_error", 504),
];
/// Content block types a reasoning-content array may hold.
const REPLAYED_BLOCK_TYPES: [&str; 4] = ["redacted_thinking", "text", "thinking", "tool_use"];
/// Signed reasoning block types, replayed verbatim.
const THINKING_BLOCK_TYPES: [&str; 2] = ["redacted_thinking", "thinking"];
/// Most `cache_control` breakpoints the API accepts in one request.
const MAX_CACHE_BREAKPOINTS: usize = 4;
/// Header listing the beta features a request opts into.
const BETA_HEADER: &str = "anthropic-beta";
/// Beta that lets a request set `thinking.block_binding`.
///
/// Context fitting edits earlier messages, which invalidates the signed
/// thinking replayed after them; see [`ThinkingBinding`]. With
/// `prefix_mismatch_behavior: "drop_block"`, the first mismatched block and
/// every later one go, for that request only, and the turn proceeds without
/// their reasoning.
const THINKING_BINDING_BETA: &str = "thinking-binding-controls-2026-08-01";
/// The phrase of the API's `400` for a replayed thinking block whose
/// conversation changed, as in "Invalid `signature` in `thinking` block.
/// The block is bound to a different conversation."
const BINDING_REJECTION: &str = "bound to a different conversation";

/// Structured-output backend for the Anthropic Messages API, applying the
/// request policy of one [`ProviderSpec`].
pub(crate) struct AnthropicBackend<'spec> {
    deltas: Option<Arc<dyn DeltaObserver>>,
    headers: HeaderMap,
    http: Arc<HttpTransport>,
    model: String,
    observer: Option<Arc<dyn RetryObserver>>,
    policy: &'spec ProviderSpec,
}

impl<'spec> AnthropicBackend<'spec> {
    /// Creates a backend sending `headers` through `http`, retrying under
    /// the spec's [`crate::RetryPolicy`], and reporting retries to
    /// `observer` and streamed content to `deltas`.
    pub(crate) fn new(
        policy: &'spec ProviderSpec,
        model: String,
        headers: HeaderMap,
        http: Arc<HttpTransport>,
        observer: Option<Arc<dyn RetryObserver>>,
        deltas: Option<Arc<dyn DeltaObserver>>,
    ) -> Self {
        Self {
            deltas,
            headers,
            http,
            model,
            observer,
            policy,
        }
    }

    /// Generates raw structured output, or plain text for a request without
    /// a response format, from one response, counting the request's
    /// attempts in `retries`.
    pub(crate) async fn generate(
        &self,
        request: &model::ModelRequest,
        retries: &mut RetryCount,
    ) -> Result<GeneratedResponse, model::ModelError> {
        self.policy
            .validate_inputs(&self.model, request.messages())?;
        let mode = self.policy.request_structured_output(&request.options);
        let output_tool = request
            .response_format
            .as_ref()
            .filter(|_| mode == StructuredOutputMode::ForcedTool);
        if output_tool.is_some()
            && request
                .tools()
                .iter()
                .any(|definition| definition.name() == OUTPUT_TOOL_NAME)
        {
            return Err(model::ModelError::UnsupportedOutputSchema {
                reason: format!(
                    "{} forced-tool output reserves the tool name `{OUTPUT_TOOL_NAME}`",
                    self.policy.display_name
                ),
            });
        }
        let effort = match &self.policy.reasoning {
            ReasoningMapping::Effort(names) => request
                .model_reasoning_effort()
                .map(|effort| names.name(effort)),
            // The router rejects the other mappings for this protocol.
            ReasoningMapping::None
            | ReasoningMapping::EnableThinking
            | ReasoningMapping::Thinking(_) => None,
        };
        let format = request
            .response_format
            .as_ref()
            .filter(|_| mode == StructuredOutputMode::JsonSchema)
            .map(|format| OutputFormat {
                kind: "json_schema",
                schema: anthropic_schema::wire_schema(format.schema().value()),
            });
        let mut tools: Vec<_> = request.tools().iter().map(ToolPayload::from).collect();
        // A model with a reasoning mapping may think without an effort, and
        // thinking forbids forcing a tool.
        let tool_choice = output_tool.map(|format| {
            let choice = if self.policy.reasoning != ReasoningMapping::None {
                ToolChoice::Auto
            } else if tools.is_empty() {
                ToolChoice::Tool {
                    name: OUTPUT_TOOL_NAME,
                }
            } else {
                ToolChoice::Any
            };
            tools.push(ToolPayload {
                cache_control: None,
                description: OUTPUT_TOOL_DESCRIPTION,
                input_schema: format.schema().value(),
                name: OUTPUT_TOOL_NAME,
            });

            choice
        });
        let marks_cache = self.policy.cache_breakpoints == CacheBreakpoints::Marked;
        let (mut system, mut messages, shared_prefix) = Self::messages(request, marks_cache);
        if let Some(format) = request
            .response_format
            .as_ref()
            .filter(|_| mode == StructuredOutputMode::Prompt)
        {
            system.extend(text_block(&format!(
                "{PROMPTED_OUTPUT_INSTRUCTION}{}",
                format.schema().value()
            )));
        }
        if marks_cache {
            mark_cache_breakpoints(&mut tools, &mut system, &mut messages, shared_prefix);
        }
        let thinking = self.thinking(effort.is_some(), &messages);
        let sends_thinking = thinking.is_some();
        let payload = MessagesPayload {
            max_tokens: request
                .options
                .max_output_tokens
                .or(self.policy.fallback_max_tokens)
                .unwrap_or(DEFAULT_FALLBACK_MAX_TOKENS)
                .get(),
            messages,
            model: &self.model,
            output_config: (effort.is_some() || format.is_some())
                .then_some(OutputConfig { effort, format }),
            stream: true,
            system,
            thinking,
            tool_choice,
            tools,
        };
        let payload = serde_json::to_value(payload).map_err(model::ModelError::request)?;
        let response = self
            .send(payload, sends_thinking, output_tool.is_some(), retries)
            .await?;

        Ok(self.decode(&response, output_tool.is_some()))
    }

    /// Sends `payload`, which carries a thinking object when
    /// `sends_thinking` holds, under the model's [`ThinkingBinding`]: with the
    /// binding beta when every account checks it, and once more dropping
    /// the invalidated blocks when an account that checks it rejects a
    /// replayed block whose conversation changed. The response, or else
    /// the failure, carries each response discarded on the way, and
    /// `retries` counts the attempts of both requests.
    async fn send(
        &self,
        mut payload: Value,
        sends_thinking: bool,
        output_tool: bool,
        retries: &mut RetryCount,
    ) -> Result<MessagesResponse, model::ModelError> {
        let mut discarded = Vec::new();
        let binding = if sends_thinking {
            self.policy.thinking_binding
        } else {
            ThinkingBinding::Unchecked
        };
        let headers = if binding == ThinkingBinding::Always {
            with_beta(self.headers.clone(), THINKING_BINDING_BETA)
        } else {
            self.headers.clone()
        };
        let request = ProviderRequest::new(
            headers,
            self.policy.endpoint(ENDPOINT_PATH),
            payload.clone(),
        )
        .with_route(ENDPOINT_PATH)
        .with_retry(self.policy.retry, self.observer.clone());
        let created = self
            .create(&request, output_tool, &mut discarded, retries)
            .await;
        let sent = match created {
            Err(error)
                if binding == ThinkingBinding::OnRejection && is_binding_rejection(&error) =>
            {
                // The request sent in its place retries on its own budget.
                *retries = retries.resent();
                payload["thinking"]["block_binding"] = json!(BlockBinding::DROP);
                let dropping = ProviderRequest::new(
                    with_beta(self.headers.clone(), THINKING_BINDING_BETA),
                    self.policy.endpoint(ENDPOINT_PATH),
                    payload,
                )
                .with_route(ENDPOINT_PATH)
                .with_retry(self.policy.retry, self.observer.clone());

                self.create(&dropping, output_tool, &mut discarded, retries)
                    .await
            }
            sent => sent,
        };

        match sent {
            Ok(mut response) => {
                response.discarded = discarded;

                Ok(response)
            }
            Err(error) => Err(error
                .into_model_error(&self.policy.display_name, &self.policy.overflow_markers)
                .with_discarded(discarded)),
        }
    }

    /// Returns the adaptive thinking a request asks for: with an effort, or
    /// when `messages` replay signed thinking for a model that runs the
    /// thinking-binding check, since the binding behavior travels in the
    /// thinking object; a model whose check every account enforces drops
    /// invalidated blocks up front. See [`ThinkingBinding`]. It asks for
    /// summarized thinking unless the provider documents no `display`
    /// ([`ThinkingDisplay`]).
    fn thinking(&self, has_effort: bool, messages: &[MessagePayload]) -> Option<Thinking> {
        let binding = self.policy.thinking_binding;
        let replays_thinking = binding != ThinkingBinding::Unchecked
            && messages
                .iter()
                .flat_map(|message| &message.content)
                .any(is_thinking_block);

        (has_effort || replays_thinking).then_some(Thinking {
            block_binding: (binding == ThinkingBinding::Always).then_some(BlockBinding::DROP),
            display: (self.policy.thinking_display == ThinkingDisplay::Summarized)
                .then_some("summarized"),
            kind: "adaptive",
        })
    }

    /// Sends `request` and accumulates its streamed message, reporting
    /// deltas as they arrive and the input of a call to [`OUTPUT_TOOL_NAME`]
    /// as answer text when `output_tool` holds, or reads the one JSON
    /// message of a server that does not stream. A stream that fails
    /// before any content, such as by dropping, or on an `error` event such
    /// as an `overloaded_error`, even after content, is sent again as
    /// [`HttpTransport::discard_stream`] decides; the failed response is
    /// discarded and, as that decides, kept in `discarded` with the usage
    /// it reported.
    async fn create(
        &self,
        request: &ProviderRequest,
        output_tool: bool,
        discarded: &mut Vec<model::DiscardedResponse>,
        retries: &mut RetryCount,
    ) -> Result<MessagesResponse, TransportError> {
        loop {
            let mut response = self.http.send(request, retries).await?;
            if !stream::is_event_stream(&response) {
                return self.http.decode_body(&mut response).await;
            }
            let mut events = MessageStream::new(self.deltas.is_some(), output_tool);
            let read = self.read(&mut response, &mut events, retries).await;
            let streamed = (events.blocks.is_empty(), events.output_chars);
            match read.and_then(|()| events.finish()) {
                Err(failure)
                    if self
                        .http
                        .discard_stream(request, &failure, streamed, discarded, retries)
                        .await => {}
                finished => return finished,
            }
        }
    }

    /// Reads `response` into `events` until its `message_stop` or its end,
    /// reporting deltas as they arrive. Its first content block marks the
    /// start of the attempt's output in `retries`.
    async fn read(
        &self,
        response: &mut ProviderResponse,
        events: &mut MessageStream,
        retries: &mut RetryCount,
    ) -> Result<(), TransportError> {
        let mut watch = self.http.progress_watch();
        while let Some(chunk) = watch.chunk(response).await? {
            // A chunk that fails the stream may start its output first.
            let done = events.push(&chunk);
            self.http.mark_output(retries, !events.blocks.is_empty());
            let done = done?;
            self.report(events).await;
            if done {
                return Ok(());
            }
            watch.observe(events.progress);
        }
        events.close()?;
        self.http.mark_output(retries, !events.blocks.is_empty());
        self.report(events).await;

        Ok(())
    }

    /// Reports the deltas `events` read so far to the delta observer.
    async fn report(&self, events: &mut MessageStream) {
        if let Some(observer) = &self.deltas {
            for delta in std::mem::take(&mut events.deltas) {
                observer.delta(delta).await;
            }
        }
    }

    /// Returns the `system` blocks and the messages of `request`, with the
    /// position of the last shared-prefix block of the latest user input
    /// that has one.
    ///
    /// A request that `marks_cache` sends user input with a shared prefix
    /// as its own blocks; any other sends its text-only input as one block,
    /// exactly as if it had never been split.
    fn messages(
        request: &model::ModelRequest,
        marks_cache: bool,
    ) -> (Vec<Value>, Vec<MessagePayload>, Option<BlockPosition>) {
        let ids = SentCallIds::new(request.messages(), CallIdRule::Anthropic);
        let mut system = Vec::new();
        let mut messages = Vec::with_capacity(request.messages().len());
        let mut shared_prefix = None;
        for message in request.messages() {
            let (role, blocks) = match message {
                model::ModelMessage::Assistant(content) => {
                    ("assistant", text_block(content).into_iter().collect())
                }
                model::ModelMessage::AssistantReasoning {
                    content,
                    reasoning_content,
                } => (
                    "assistant",
                    replayed_turn(Some(reasoning_content), Some(content), &[], &ids),
                ),
                model::ModelMessage::AssistantToolCall(call) => (
                    "assistant",
                    replayed_turn(
                        call.reasoning_content(),
                        call.assistant_text(),
                        std::slice::from_ref(call),
                        &ids,
                    ),
                ),
                model::ModelMessage::AssistantToolCalls(calls) => {
                    let first = calls.first();
                    (
                        "assistant",
                        replayed_turn(
                            first.and_then(tool::ToolCall::reasoning_content),
                            first.and_then(tool::ToolCall::assistant_text),
                            calls,
                            &ids,
                        ),
                    )
                }
                model::ModelMessage::Instructions(content) => (
                    "user",
                    text_block(&format!("{TURN_INSTRUCTIONS_HEADING}{content}"))
                        .into_iter()
                        .collect(),
                ),
                model::ModelMessage::System(content) => {
                    system.extend(text_block(content));

                    continue;
                }
                model::ModelMessage::ToolResult {
                    call_id, content, ..
                } => (
                    "user",
                    vec![json!({
                        "type": "tool_result",
                        "tool_use_id": ids.sent(call_id),
                        "content": content,
                    })],
                ),
                model::ModelMessage::User(content) => {
                    ("user", text_block(content).into_iter().collect())
                }
                model::ModelMessage::UserInput(input) => {
                    if let Some(text) = input.split_text().filter(|_| !marks_cache) {
                        ("user", text_block(&text).into_iter().collect())
                    } else {
                        let (blocks, prefix_end) = user_input_blocks(input);
                        shared_prefix = prefix_end
                            .map(|end| BlockPosition::appended(&messages, "user", end))
                            .or(shared_prefix);

                        ("user", blocks)
                    }
                }
            };
            push_blocks(&mut messages, role, blocks);
        }

        (system, messages, shared_prefix)
    }

    /// Decodes a response by its stop reason: an answer, calls, or the
    /// failure the stop reason reports.
    fn decode(&self, response: &MessagesResponse, output_tool: bool) -> GeneratedResponse {
        let stop_reason = response.stop_reason.clone().unwrap_or_default();
        let content = DecodedContent::read(response.content.iter().flatten(), output_tool);
        let failure = match stop_reason.as_str() {
            "max_tokens" | "pause_turn" => {
                let reason = schema_contract::bounded_diagnostic(&stop_reason);

                return content.into_truncated(response, reason);
            }
            "model_context_window_exceeded" => Some(model::ModelError::classified_request(
                ModelErrorType::ContextOverflow,
                None,
                Box::new(StoppedResponse {
                    provider: self.policy.display_name.clone(),
                    reason: stop_reason.clone(),
                }),
            )),
            "refusal" => Some(model::ModelError::IncompleteResponse {
                reason: schema_contract::bounded_diagnostic(response.refusal_reason()),
                tail: None,
            }),
            _ => None,
        };
        if let Some(error) = failure {
            let reason = schema_contract::bounded_diagnostic(&stop_reason);

            return GeneratedResponse::failed(error, response.metadata(reason));
        }

        content.into_response(response)
    }
}

/// Returns the readable view of reasoning content holding Anthropic
/// thinking blocks, or `None` for other content: their thinking text, which
/// summarizes the model's reasoning, with blocks separated by blank lines,
/// or [`ReasoningView::Opaque`] when every block is redacted or empty.
pub(crate) fn reasoning_view(reasoning_content: &str) -> Option<ReasoningView<'static>> {
    let blocks = replayed_blocks(reasoning_content)?;
    let thinking: Vec<&str> = blocks
        .iter()
        .filter_map(|block| block.get("thinking").and_then(Value::as_str))
        .filter(|text| !text.trim().is_empty())
        .collect();
    if thinking.is_empty() {
        return Some(ReasoningView::Opaque);
    }

    Some(ReasoningView::Summary(thinking.join("\n\n")))
}

/// Returns the blocks of one replayed assistant turn: the recorded thinking
/// blocks in their place among `text` and the `calls`, or else the text
/// followed by the calls. Text that is empty or only whitespace, which the
/// API rejects, is left out, and a call the record does not place follows
/// the placed blocks.
///
/// A marker places the call carrying its identifier. A caller may have given
/// a call another identifier since the response, as one does for an
/// identifier a provider reuses, so a marker no call carries places the next
/// call no marker names: markers are recorded in call order. Markers match
/// the identifiers the calls are stored under, and each placed call is then
/// sent under its identifier in `ids`.
fn replayed_turn(
    reasoning_content: Option<&str>,
    text: Option<&str>,
    calls: &[tool::ToolCall],
    ids: &SentCallIds,
) -> Vec<Value> {
    let call_block = |call: &tool::ToolCall| tool_use_block(call, ids);
    let mut text = text.and_then(text_block);
    let mut calls: Vec<Option<&tool::ToolCall>> = calls.iter().map(Some).collect();
    let mut blocks = Vec::new();
    let record = reasoning_content
        .and_then(replayed_blocks)
        .unwrap_or_default();
    let marked: Vec<String> = record
        .iter()
        .filter(|marker| marker.get("type").and_then(Value::as_str) == Some("tool_use"))
        .filter_map(|marker| marker.get("id").and_then(Value::as_str))
        .map(str::to_string)
        .collect();
    for marker in record {
        match marker.get("type").and_then(Value::as_str) {
            Some("text") => blocks.extend(text.take()),
            Some("tool_use") => {
                let id = marker.get("id").and_then(Value::as_str);
                let place = calls
                    .iter()
                    .position(|call| call.is_some_and(|call| Some(call.id()) == id))
                    .or_else(|| {
                        calls.iter().position(|call| {
                            call.is_some_and(|call| !marked.iter().any(|id| id == call.id()))
                        })
                    });
                blocks.extend(
                    place
                        .and_then(|place| calls.get_mut(place))
                        .and_then(Option::take)
                        .map(call_block),
                );
            }
            _ => blocks.push(marker),
        }
    }
    blocks.extend(text);
    blocks.extend(calls.into_iter().flatten().map(call_block));

    blocks
}

/// Parses reasoning content that is a JSON array of replayed content blocks
/// holding at least one thinking block, the form a response's reasoning is
/// stored in.
fn replayed_blocks(content: &str) -> Option<Vec<Value>> {
    let blocks = serde_json::from_str::<Vec<Value>>(content).ok()?;
    let kind = |block: &Value| {
        block
            .get("type")
            .and_then(Value::as_str)
            .map(str::to_string)
    };
    let valid = blocks
        .iter()
        .all(|block| kind(block).is_some_and(|kind| REPLAYED_BLOCK_TYPES.contains(&kind.as_str())))
        && blocks.iter().any(|block| {
            kind(block).is_some_and(|kind| THINKING_BLOCK_TYPES.contains(&kind.as_str()))
        });

    valid.then_some(blocks)
}

/// Marks the stable prefix of a request with at most four `cache_control`
/// breakpoints, the API's limit: the last tool definition, the first and
/// the last `system` blocks, and the last block of the last message that is
/// not signed thinking, which the API does not let carry one. A later
/// request whose prefix repeats up to a breakpoint reads it from the cache.
///
/// The first `system` block holds the instructions requests of one
/// worktree share, while a later one, such as the prompted output schema,
/// differs between kinds of request; its own breakpoint lets a request of
/// another kind with the same tools read the shared block. Session turns
/// still share no prefix with their commit-message and review requests:
/// those offer only `read`, without the session's comparison base, `bash`
/// escape clause, or MCP tools, and their system prompt lacks the session's
/// harness preamble. Offering them the session's write-capable tools to
/// match would weaken their read-only boundary, so they stay apart.
///
/// The entry written at the previous request's last message carries no
/// marker on the next request: the next request's last breakpoint finds it
/// by the API's lookback of up to 20 blocks, so a turn that appends more
/// blocks than that rewrites the conversation's cache. The tools and
/// `system` breakpoints are read however long a turn grows.
///
/// User input with a shared prefix, such as the review prompt that every
/// focused-review pass repeats before its own content, adds a
/// breakpoint on the last block of that prefix, for the latest such input
/// only, so a later request with the same prefix and another instruction
/// reads it. The lookback cannot stand in for it: the API reads an entry
/// only at a block boundary where an earlier request wrote one. When the
/// two `system` breakpoints, the shared prefix, and the last message take
/// all four, the tools breakpoint is left out: the first `system`
/// breakpoint caches the tools as well, for every request that shares
/// both. Requests without a shared prefix keep every breakpoint above.
fn mark_cache_breakpoints(
    tools: &mut [ToolPayload<'_>],
    system: &mut [Value],
    messages: &mut [MessagePayload],
    shared_prefix: Option<BlockPosition>,
) {
    let last_message_block =
        messages
            .iter()
            .enumerate()
            .next_back()
            .and_then(|(message, payload)| {
                payload
                    .content
                    .iter()
                    .rposition(|block| !is_thinking_block(block))
                    .map(|block| BlockPosition { block, message })
            });
    let shared_prefix = shared_prefix.filter(|position| Some(*position) != last_message_block);
    let marked_messages: Vec<_> = last_message_block
        .into_iter()
        .chain(shared_prefix)
        .collect();
    let marked_system = system.len().min(2);
    if marked_system + marked_messages.len() < MAX_CACHE_BREAKPOINTS
        && let Some(tool) = tools.last_mut()
    {
        tool.cache_control = Some(ephemeral_cache_control());
    }
    // A lone block is also the last, which the loop below marks once more.
    if let Some(block) = system.first_mut().and_then(Value::as_object_mut) {
        block.insert("cache_control".to_string(), ephemeral_cache_control());
    }
    if let Some(block) = system.last_mut().and_then(Value::as_object_mut) {
        block.insert("cache_control".to_string(), ephemeral_cache_control());
    }
    for position in marked_messages {
        // Each position names a block of `messages`, so this always marks.
        let block = position.block_mut(messages).and_then(Value::as_object_mut);
        block.map(|block| block.insert("cache_control".to_string(), ephemeral_cache_control()));
    }
}

/// Returns the `cache_control` of a breakpoint with the default lifetime.
fn ephemeral_cache_control() -> Value {
    json!({"type": "ephemeral"})
}

/// Returns whether `error` is the API's `400` for a replayed thinking block
/// whose conversation changed.
fn is_binding_rejection(error: &TransportError) -> bool {
    matches!(
        error,
        TransportError::Http { body, status, .. }
            if *status == StatusCode::BAD_REQUEST && body.contains(BINDING_REJECTION)
    )
}

/// Returns `headers` with `beta` added to the `anthropic-beta` list, after
/// any betas the specification already sends.
fn with_beta(mut headers: HeaderMap, beta: &str) -> HeaderMap {
    let joined = match headers.remove(BETA_HEADER) {
        Some(existing) => [existing.as_bytes(), b",", beta.as_bytes()].concat(),
        None => beta.as_bytes().to_vec(),
    };
    // Both parts are valid header bytes, so the joined list is too.
    headers.extend(
        HeaderValue::from_bytes(&joined)
            .ok()
            .map(|value| (HeaderName::from_static(BETA_HEADER), value)),
    );

    headers
}

/// Returns whether `block` is signed thinking, replayed verbatim.
fn is_thinking_block(block: &Value) -> bool {
    block
        .get("type")
        .and_then(Value::as_str)
        .is_some_and(|kind| THINKING_BLOCK_TYPES.contains(&kind))
}

/// Returns a text block, or `None` for text the API rejects as blank.
fn text_block(text: &str) -> Option<Value> {
    (!text.trim().is_empty()).then(|| json!({"type": "text", "text": text}))
}

/// Returns the `tool_use` block replaying `call` under its identifier in
/// `ids`; malformed arguments are wrapped in an object, since the API
/// accepts only object input.
fn tool_use_block(call: &tool::ToolCall, ids: &SentCallIds) -> Value {
    let input = serde_json::from_str::<Value>(&call.wire_arguments()).unwrap_or_default();

    json!({
        "type": "tool_use",
        "id": ids.sent(call.id()),
        "name": call.name(),
        "input": input,
    })
}

/// Returns ordered text and base64 image blocks of user input, with the
/// index among them of the last block of its shared prefix, if it sends
/// one.
fn user_input_blocks(input: &input::TurnInput) -> (Vec<Value>, Option<usize>) {
    let mut prefix_end = None;
    let mut blocks = Vec::with_capacity(input.blocks().len());
    for (index, block) in input.blocks().iter().enumerate() {
        let sent = match block {
            input::InputBlock::Image(image) => Some(json!({
                "type": "image",
                "source": {
                    "type": "base64",
                    "media_type": image.mime_type(),
                    "data": image.to_base64(),
                },
            })),
            input::InputBlock::Text(text) => text_block(text),
        };
        if let Some(sent) = sent {
            if index < input.shared_prefix() {
                prefix_end = Some(blocks.len());
            }
            blocks.push(sent);
        }
    }

    (blocks, prefix_end)
}

/// Position of one content block among the request's messages.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct BlockPosition {
    block: usize,
    message: usize,
}

impl BlockPosition {
    /// Returns where block `index` of blocks about to be appended with
    /// `role` lands, as [`push_blocks`] merges them into the last message
    /// when it has that role.
    fn appended(messages: &[MessagePayload], role: &str, index: usize) -> Self {
        match messages.last() {
            Some(last) if last.role == role => Self {
                block: last.content.len() + index,
                message: messages.len() - 1,
            },
            _ => Self {
                block: index,
                message: messages.len(),
            },
        }
    }

    /// Returns the block at this position.
    fn block_mut(self, messages: &mut [MessagePayload]) -> Option<&mut Value> {
        messages
            .get_mut(self.message)
            .and_then(|message| message.content.get_mut(self.block))
    }
}

/// Appends `blocks` to the last message when it has `role`, or else as a
/// new message; no blocks add nothing, since the API rejects empty content.
fn push_blocks(messages: &mut Vec<MessagePayload>, role: &'static str, blocks: Vec<Value>) {
    if blocks.is_empty() {
        return;
    }
    match messages.last_mut() {
        Some(last) if last.role == role => last.content.extend(blocks),
        _ => messages.push(MessagePayload {
            content: blocks,
            role,
        }),
    }
}

/// Content of one response, sorted into its answer, calls, and replay
/// record.
#[derive(Default)]
struct DecodedContent {
    calls: Vec<Value>,
    /// The last block is a call in [`Self::calls`].
    ends_in_call: bool,
    /// The last block is thinking.
    ends_in_thinking: bool,
    has_thinking: bool,
    output: Option<String>,
    record: Vec<Value>,
    text: String,
    unsupported_call: Option<String>,
}

impl DecodedContent {
    /// Sorts `blocks`, reading a call to [`OUTPUT_TOOL_NAME`] as the answer
    /// when `output_tool` holds. A call's input that a stop cut short is the
    /// partial JSON it streamed, kept verbatim as the answer.
    fn read<'a>(blocks: impl Iterator<Item = &'a Value>, output_tool: bool) -> Self {
        let mut content = Self::default();
        for block in blocks {
            let kind = block
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or_default();
            content.ends_in_call = kind == "tool_use";
            content.ends_in_thinking = false;
            match kind {
                "redacted_thinking" | "thinking" => {
                    content.ends_in_thinking = true;
                    content.has_thinking = true;
                    content.record.push(block.clone());
                }
                "text" => {
                    content.text.push_str(
                        block
                            .get("text")
                            .and_then(Value::as_str)
                            .unwrap_or_default(),
                    );
                    content.record.push(json!({"type": "text"}));
                }
                "tool_use"
                    if output_tool
                        && block.get("name").and_then(Value::as_str) == Some(OUTPUT_TOOL_NAME) =>
                {
                    content.ends_in_call = false;
                    content.output = Some(match block.get("input") {
                        Some(Value::String(partial)) => partial.clone(),
                        input => input.cloned().unwrap_or_default().to_string(),
                    });
                    content.record.push(json!({"type": "text"}));
                }
                "tool_use" => {
                    content.calls.push(block.clone());
                    content.record.push(json!({
                        "type": "tool_use",
                        "id": block.get("id").cloned().unwrap_or_default(),
                    }));
                }
                kind if kind.ends_with("tool_use") => {
                    content
                        .unsupported_call
                        .get_or_insert_with(|| schema_contract::bounded_diagnostic(kind));
                }
                _ => {}
            }
        }

        content
    }

    /// Converts the sorted content of a response stopped before it finished
    /// for `reason`, whose last block is the one the stop cut short: a call
    /// there keeps `{}` as its input, and thinking there drops the
    /// response's reasoning, which the API rejects without its signature. An
    /// unsupported call still fails.
    fn into_truncated(mut self, response: &MessagesResponse, reason: String) -> GeneratedResponse {
        let metadata = response.metadata(reason);
        if let Some(kind) = self.unsupported_call {
            return GeneratedResponse::failed(
                model::ModelError::UnsupportedToolType { kind },
                metadata,
            );
        }
        if self.ends_in_call
            && let Some(call) = self.calls.last_mut()
        {
            call["input"] = json!({});
        }
        let reasoning_content = (self.has_thinking && !self.ends_in_thinking)
            .then(|| serde_json::to_string(&self.record).ok())
            .flatten();
        let text = self.output.unwrap_or(self.text);
        let calls = if self.calls.is_empty() {
            Ok(Vec::new())
        } else {
            decode_calls(&self.calls, &text, reasoning_content.clone())
        };

        match calls {
            Ok(calls) => GeneratedResponse::Truncated {
                calls,
                metadata,
                reasoning_content,
                text,
            },
            Err(error) => GeneratedResponse::failed(error, metadata),
        }
    }

    /// Converts the sorted content of a response that stopped normally: an
    /// unsupported call fails, calls beside a forced answer fail, calls win
    /// over text, and an answer must not be blank.
    fn into_response(self, response: &MessagesResponse) -> GeneratedResponse {
        let reasoning_content = self
            .has_thinking
            .then(|| serde_json::to_string(&self.record).ok())
            .flatten();
        if let Some(kind) = self.unsupported_call {
            return GeneratedResponse::failed(
                model::ModelError::UnsupportedToolType { kind },
                response.metadata("tool_calls".to_string()),
            );
        }
        if !self.calls.is_empty() {
            let metadata = response.metadata("tool_calls".to_string());
            if self.output.is_some() {
                return GeneratedResponse::failed(
                    model::ModelError::TerminalResponseWithToolCalls,
                    metadata,
                );
            }

            return match decode_calls(&self.calls, &self.text, reasoning_content) {
                Ok(calls) => GeneratedResponse::tool_calls(calls, metadata),
                Err(error) => GeneratedResponse::failed(error, metadata),
            };
        }
        let output = self.output.unwrap_or(self.text);
        if output.trim().is_empty() {
            return GeneratedResponse::failed(
                model::ModelError::InvalidResponse,
                response.metadata("stop".to_string()),
            );
        }

        GeneratedResponse::Output {
            metadata: response.metadata("stop".to_string()),
            output,
            reasoning_content,
        }
    }
}

/// Decodes `tool_use` blocks; the first carries the response's reasoning
/// and text, like a Chat Completions assistant message.
fn decode_calls(
    calls: &[Value],
    text: &str,
    reasoning_content: Option<String>,
) -> Result<Vec<tool::ToolCall>, model::ModelError> {
    schema_contract::ensure_content_size(text).map_err(model::ModelError::from)?;
    let mut reasoning_content = reasoning_content;
    let mut assistant_text = Some(text.to_string());
    let mut decoded = Vec::with_capacity(calls.len());
    for call in calls {
        let call = serde_json::from_value::<ToolUse>(call.clone()).map_err(|error| {
            model::ModelError::InvalidToolArguments {
                reason: schema_contract::bounded_diagnostic(error),
            }
        })?;
        decoded.push(
            tool::ToolCall::from_json(
                call.id,
                &call.name,
                &call.input.to_string(),
                reasoning_content.take(),
            )?
            .with_assistant_text(assistant_text.take())?,
        );
    }
    model::ensure_unique_tool_call_ids(&decoded)?;

    Ok(decoded)
}

/// Incremental reader of a Messages event stream that accumulates the
/// message an unstreamed response carries and, when `observed`, keeps the
/// content deltas not yet reported. The accumulated content stays within the
/// success body limit, so memory is bounded however long the stream runs.
#[derive(Default)]
struct MessageStream {
    /// Content blocks in the order they started.
    blocks: Vec<StreamedBlock>,
    /// Calls started so far, the position of the next one.
    calls: usize,
    /// Bytes of accumulated content: started blocks and their deltas.
    content_bytes: usize,
    /// Deltas read but not yet reported.
    deltas: Vec<ResponseDelta>,
    events: SseDecoder,
    observed: bool,
    /// Characters of text, thinking, and call input read so far.
    output_chars: u64,
    /// Read a call to [`OUTPUT_TOOL_NAME`] as the answer.
    output_tool: bool,
    /// Events read so far that made progress: every event but a `ping` or
    /// a `content_block_delta` whose fragment is empty.
    progress: u64,
    /// Watches the answer text, or the input of a call read as the answer,
    /// for a degenerate loop.
    repetition: RepetitionGuard,
    /// Every field but the content.
    response: MessagesResponse,
    /// The `message_stop` event arrived.
    stopped: bool,
}

impl MessageStream {
    /// Creates a reader that keeps content deltas when `observed`, reading
    /// a call to [`OUTPUT_TOOL_NAME`] as the answer when `output_tool`
    /// holds.
    fn new(observed: bool, output_tool: bool) -> Self {
        Self {
            observed,
            output_tool,
            ..Self::default()
        }
    }

    /// Returns the accumulated message, failing when the stream closed
    /// before `message_stop` or a call's streamed input is not JSON. The
    /// output-token bound may cut a call's input short, so a message that
    /// stopped at it keeps such input as the partial JSON it streamed.
    fn finish(mut self) -> Result<MessagesResponse, TransportError> {
        if !self.stopped {
            return Err(TransportError::transport(StreamClosed));
        }
        self.blocks.sort_by_key(|block| block.index);
        let truncated = self.response.stop_reason.as_deref() == Some("max_tokens");
        let content = self
            .blocks
            .into_iter()
            .map(|block| block.into_block(truncated))
            .collect::<Result<Vec<_>, _>>()?;
        self.response.content = Some(content);

        Ok(self.response)
    }

    /// Starts the block at wire `index`, numbering calls by the order they
    /// start; a call to [`OUTPUT_TOOL_NAME`] under forced-tool output is the
    /// answer rather than a call.
    fn start(&mut self, index: u64, block: Value) {
        let kind = block.get("type").and_then(Value::as_str);
        let answer = self.output_tool
            && kind == Some("tool_use")
            && block.get("name").and_then(Value::as_str) == Some(OUTPUT_TOOL_NAME);
        let call = (kind == Some("tool_use") && !answer).then(|| {
            self.calls += 1;

            self.calls - 1
        });
        self.blocks.push(StreamedBlock {
            answer,
            block,
            call,
            index,
            ..StreamedBlock::default()
        });
    }

    /// Accumulates one delta into the block at wire `index`, reporting its
    /// content; a delta for a block that never started is skipped.
    fn read_delta(&mut self, index: u64, delta: EventDelta) -> Result<(), TransportError> {
        let reasoned = self.blocks.iter().any(|block| block.reasoned);
        let Some(block) = self.blocks.iter_mut().rfind(|block| block.index == index) else {
            return Ok(());
        };
        let (accumulated, fragment) = match delta.kind.as_str() {
            "input_json_delta" => (&mut block.input, delta.partial_json),
            "signature_delta" => (&mut block.signature, delta.signature),
            "text_delta" => (&mut block.text, delta.text),
            "thinking_delta" => (&mut block.thinking, delta.thinking),
            _ => return Ok(()),
        };
        let fragment = fragment.unwrap_or_default();
        if delta.kind != "signature_delta" {
            self.output_chars += stream::output_chars(&fragment);
        }
        let answers =
            delta.kind == "text_delta" || (block.answer && delta.kind == "input_json_delta");
        if answers && self.repetition.push(&fragment) {
            return Err(TransportError::RepetitiveOutput);
        }
        accumulated.push_str(&fragment);
        let bytes = fragment.len();
        let first_thought = delta.kind == "thinking_delta"
            && !fragment.is_empty()
            && !std::mem::replace(&mut block.reasoned, true);
        let reported = match delta.kind.as_str() {
            "input_json_delta" if block.answer => Some(ResponseDelta::Text(fragment)),
            "input_json_delta" => block.call.map(|index| ResponseDelta::ToolArguments {
                arguments: fragment,
                index,
            }),
            "text_delta" => Some(ResponseDelta::Text(fragment)),
            "thinking_delta" => Some(ResponseDelta::Reasoning(fragment)),
            _ => None,
        };
        self.grow(bytes)?;
        // Thinking blocks read as one text with blank lines between them,
        // as the reasoning view of the response joins them.
        if first_thought && reasoned {
            self.report(ResponseDelta::Reasoning("\n\n".to_string()));
        }
        if let Some(delta) = reported {
            self.report(delta);
        }

        Ok(())
    }

    /// Counts `bytes` more accumulated content, failing past the success
    /// body limit.
    fn grow(&mut self, bytes: usize) -> Result<(), TransportError> {
        self.content_bytes = self.content_bytes.saturating_add(bytes);
        if self.content_bytes > SUCCESS_BODY_LIMIT_BYTES {
            return Err(TransportError::ResponseBodyTooLarge);
        }

        Ok(())
    }

    /// Keeps `delta` for the observer, when there is one and the delta
    /// carries content.
    fn report(&mut self, delta: ResponseDelta) {
        let empty = match &delta {
            ResponseDelta::Reasoning(text) | ResponseDelta::Text(text) => text.is_empty(),
            ResponseDelta::ToolArguments { arguments, .. } => arguments.is_empty(),
        };
        if self.observed && !empty {
            self.deltas.push(delta);
        }
    }
}

impl EventReader for MessageStream {
    fn decoder(&mut self) -> &mut SseDecoder {
        &mut self.events
    }

    /// Reads one event, returning whether it is `message_stop`. Unknown
    /// events, such as `ping`, are skipped; every event but a `ping` or an
    /// empty delta makes progress, so does an event this reader skips.
    fn dispatch(&mut self, data: &str) -> Result<bool, TransportError> {
        let event =
            serde_json::from_str::<StreamEvent>(data).map_err(TransportError::InvalidResponse)?;
        let keepalive = match event.kind.as_str() {
            "ping" => true,
            "content_block_delta" => event.delta.as_ref().is_some_and(EventDelta::is_empty),
            _ => false,
        };
        if !keepalive {
            self.progress += 1;
        }
        match event.kind.as_str() {
            "message_start" => {
                let message = event.message.unwrap_or_default();
                self.response.id = message.id;
                self.response.model = message.model;
                self.response.usage = message.usage;
            }
            "content_block_start" => {
                let block = event.content_block.unwrap_or_default();
                self.grow(block.to_string().len())?;
                self.start(event.index, block);
            }
            "content_block_delta" => {
                let delta = event.delta.unwrap_or_default();
                self.read_delta(event.index, delta)?;
            }
            "message_delta" => {
                let delta = event.delta.unwrap_or_default();
                self.response.stop_reason = delta.stop_reason.or(self.response.stop_reason.take());
                self.response.stop_details =
                    delta.stop_details.or(self.response.stop_details.take());
                let mut usage = self.response.usage.take().unwrap_or_default();
                usage.update(event.usage.unwrap_or_default());
                self.response.usage = Some(usage);
            }
            "message_stop" => {
                self.stopped = true;

                return Ok(true);
            }
            "error" => {
                let error = event.error.unwrap_or_default();
                let status = error.kind.as_deref().and_then(|kind| {
                    ERROR_STATUSES
                        .iter()
                        .find(|(name, _)| *name == kind)
                        .and_then(|(_, status)| StatusCode::from_u16(*status).ok())
                });

                return Err(TransportError::StreamFailed {
                    code: error.kind,
                    kind: None,
                    message: error.message,
                    status,
                    usage: self
                        .response
                        .usage
                        .as_ref()
                        .map(|usage| Box::new(model::CompletionUsage::from(usage))),
                });
            }
            _ => {}
        }

        Ok(false)
    }
}

/// One content block accumulated from its start and its deltas.
#[derive(Default)]
struct StreamedBlock {
    /// A call to [`OUTPUT_TOOL_NAME`] read as the answer.
    answer: bool,
    /// The block as it started.
    block: Value,
    /// Position of a call among the response's calls.
    call: Option<usize>,
    /// Wire index of the block in the message's content.
    index: u64,
    /// Partial JSON of a call's input.
    input: String,
    /// The block has streamed thinking text.
    reasoned: bool,
    signature: String,
    text: String,
    thinking: String,
}

impl StreamedBlock {
    /// Returns the block as an unstreamed response carries it: each
    /// streamed text appended to the field it started with, and a call's
    /// streamed input parsed in place of its empty start, or kept as the
    /// string it streamed when `truncated` cut that input short.
    fn into_block(self, truncated: bool) -> Result<Value, TransportError> {
        let mut block = self.block;
        if let Some(fields) = block.as_object_mut() {
            for (field, fragment) in [
                ("signature", self.signature),
                ("text", self.text),
                ("thinking", self.thinking),
            ] {
                if !fragment.is_empty() {
                    let start = fields
                        .get(field)
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let whole = format!("{start}{fragment}");
                    fields.insert(field.to_string(), Value::String(whole));
                }
            }
            if !self.input.is_empty() {
                let input = match serde_json::from_str::<Value>(&self.input) {
                    Ok(input) => input,
                    Err(_) if truncated => Value::String(self.input),
                    Err(error) => return Err(TransportError::InvalidResponse(error)),
                };
                fields.insert("input".to_string(), input);
            }
        }

        Ok(block)
    }
}

/// One server-sent event of a Messages stream.
#[derive(Deserialize)]
struct StreamEvent {
    #[serde(default, deserialize_with = "deserialize_optional")]
    content_block: Option<Value>,
    #[serde(default, deserialize_with = "deserialize_optional")]
    delta: Option<EventDelta>,
    #[serde(default, deserialize_with = "deserialize_optional")]
    error: Option<StreamError>,
    #[serde(default)]
    index: u64,
    #[serde(default, rename = "type")]
    kind: String,
    #[serde(default, deserialize_with = "deserialize_optional")]
    message: Option<MessagesResponse>,
    #[serde(default, deserialize_with = "deserialize_optional")]
    usage: Option<MessagesUsage>,
}

/// The `delta` of a `content_block_delta` or `message_delta` event.
#[derive(Default, Deserialize)]
struct EventDelta {
    #[serde(default, rename = "type")]
    kind: String,
    #[serde(default, deserialize_with = "deserialize_optional")]
    partial_json: Option<String>,
    #[serde(default, deserialize_with = "deserialize_optional")]
    signature: Option<String>,
    #[serde(default, deserialize_with = "deserialize_optional")]
    stop_details: Option<StopDetails>,
    #[serde(default, deserialize_with = "deserialize_optional")]
    stop_reason: Option<String>,
    #[serde(default, deserialize_with = "deserialize_optional")]
    text: Option<String>,
    #[serde(default, deserialize_with = "deserialize_optional")]
    thinking: Option<String>,
}

impl EventDelta {
    /// Returns whether this is a delta of a known kind whose fragment is
    /// empty or missing; a delta of an unknown kind is never empty.
    fn is_empty(&self) -> bool {
        let fragment = match self.kind.as_str() {
            "input_json_delta" => &self.partial_json,
            "signature_delta" => &self.signature,
            "text_delta" => &self.text,
            "thinking_delta" => &self.thinking,
            _ => return false,
        };

        fragment.as_deref().is_none_or(str::is_empty)
    }
}

/// The failure an `error` event reports.
#[derive(Default, Deserialize)]
struct StreamError {
    #[serde(default, deserialize_with = "deserialize_optional", rename = "type")]
    kind: Option<String>,
    #[serde(default, deserialize_with = "deserialize_optional")]
    message: Option<String>,
}

/// A response the provider stopped before an answer, such as on an input
/// that filled the context window.
#[derive(Debug, thiserror::Error)]
#[error("{provider} stopped the response with `{reason}`")]
struct StoppedResponse {
    provider: String,
    reason: String,
}

#[derive(Serialize)]
struct MessagesPayload<'a> {
    max_tokens: u32,
    messages: Vec<MessagePayload>,
    model: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    output_config: Option<OutputConfig<'a>>,
    stream: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    system: Vec<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    thinking: Option<Thinking>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_choice: Option<ToolChoice>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tools: Vec<ToolPayload<'a>>,
}

#[derive(Serialize)]
struct MessagePayload {
    content: Vec<Value>,
    role: &'static str,
}

#[derive(Serialize)]
struct OutputConfig<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    effort: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    format: Option<OutputFormat>,
}

#[derive(Serialize)]
struct OutputFormat {
    #[serde(rename = "type")]
    kind: &'static str,
    schema: Value,
}

#[derive(Serialize)]
struct BlockBinding {
    prefix_mismatch_behavior: &'static str,
}

impl BlockBinding {
    /// Drops invalidated thinking blocks instead of rejecting the request.
    const DROP: Self = Self {
        prefix_mismatch_behavior: "drop_block",
    };
}

#[derive(Serialize)]
struct Thinking {
    #[serde(skip_serializing_if = "Option::is_none")]
    block_binding: Option<BlockBinding>,
    #[serde(skip_serializing_if = "Option::is_none")]
    display: Option<&'static str>,
    #[serde(rename = "type")]
    kind: &'static str,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case", tag = "type")]
enum ToolChoice {
    Any,
    Auto,
    Tool { name: &'static str },
}

#[derive(Serialize)]
struct ToolPayload<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    cache_control: Option<Value>,
    description: &'a str,
    input_schema: &'a Value,
    name: &'a str,
}

impl<'a> From<&'a tool::ToolDefinition> for ToolPayload<'a> {
    fn from(definition: &'a tool::ToolDefinition) -> Self {
        Self {
            cache_control: None,
            description: definition.description(),
            input_schema: definition.parameters(),
            name: definition.name(),
        }
    }
}

#[derive(Default, Deserialize)]
struct MessagesResponse {
    #[serde(default, deserialize_with = "deserialize_optional")]
    content: Option<Vec<Value>>,
    /// The request's earlier responses that failed inside their streams and
    /// were sent again.
    #[serde(skip)]
    discarded: Vec<model::DiscardedResponse>,
    #[serde(default, deserialize_with = "deserialize_optional")]
    id: Option<String>,
    #[serde(default, deserialize_with = "deserialize_optional")]
    model: Option<String>,
    #[serde(default, deserialize_with = "deserialize_optional")]
    stop_details: Option<StopDetails>,
    #[serde(default, deserialize_with = "deserialize_optional")]
    stop_reason: Option<String>,
    #[serde(default, deserialize_with = "deserialize_optional")]
    usage: Option<MessagesUsage>,
}

impl MessagesResponse {
    fn metadata(&self, finish_reason: String) -> model::CompletionMetadata {
        model::CompletionMetadata::new(finish_reason)
            .with_discarded_responses(self.discarded.clone())
            .with_response_id(self.id.clone())
            .with_response_model(self.model.clone())
            .with_usage(self.usage.as_ref().map(model::CompletionUsage::from))
    }

    /// Names a refusal by its category and explanation, when reported.
    fn refusal_reason(&self) -> String {
        let details = self.stop_details.as_ref();
        [
            details.and_then(|details| details.category.as_deref()),
            details.and_then(|details| details.explanation.as_deref()),
        ]
        .into_iter()
        .flatten()
        .fold("refusal".to_string(), |reason, part| {
            format!("{reason}: {part}")
        })
    }
}

#[derive(Deserialize)]
struct StopDetails {
    #[serde(default, deserialize_with = "deserialize_optional")]
    category: Option<String>,
    #[serde(default, deserialize_with = "deserialize_optional")]
    explanation: Option<String>,
}

/// Token counts of one response. The API's `input_tokens` excludes the
/// cache reads and writes, which [`model::CompletionUsage`] counts as input.
#[derive(Clone, Copy, Default, Deserialize)]
struct MessagesUsage {
    #[serde(
        default,
        deserialize_with = "deserialize_optional",
        rename = "cache_creation_input_tokens"
    )]
    cache_creation: Option<u64>,
    #[serde(
        default,
        deserialize_with = "deserialize_optional",
        rename = "cache_read_input_tokens"
    )]
    cache_read: Option<u64>,
    #[serde(
        default,
        deserialize_with = "deserialize_optional",
        rename = "input_tokens"
    )]
    input: Option<u64>,
    #[serde(
        default,
        deserialize_with = "deserialize_optional",
        rename = "output_tokens"
    )]
    output: Option<u64>,
}

impl MessagesUsage {
    /// Takes each count `later` reports, as the cumulative usage of a
    /// stream's `message_delta` updates the usage of its `message_start`.
    fn update(&mut self, later: Self) {
        self.cache_creation = later.cache_creation.or(self.cache_creation);
        self.cache_read = later.cache_read.or(self.cache_read);
        self.input = later.input.or(self.input);
        self.output = later.output.or(self.output);
    }
}

impl From<&MessagesUsage> for model::CompletionUsage {
    fn from(usage: &MessagesUsage) -> Self {
        let cache_miss = usage
            .input
            .map(|input| input.saturating_add(usage.cache_creation.unwrap_or(0)));
        let input = cache_miss.map(|input| input.saturating_add(usage.cache_read.unwrap_or(0)));
        let total = input
            .zip(usage.output)
            .map(|(input, output)| input.saturating_add(output));

        Self::default()
            .with_cache_hit_tokens(usage.cache_read)
            .with_cache_miss_tokens(cache_miss)
            .with_input_tokens(input)
            .with_output_tokens(usage.output)
            .with_total_tokens(total)
            .with_cache_write_tokens(usage.cache_creation)
    }
}

#[derive(Deserialize)]
struct ToolUse {
    id: String,
    #[serde(default)]
    input: Value,
    name: String,
}

#[cfg(test)]
#[path = "anthropic_test.rs"]
mod tests;

#[cfg(test)]
#[path = "anthropic_stream_test.rs"]
mod stream_tests;
