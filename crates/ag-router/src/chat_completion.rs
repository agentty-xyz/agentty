//! Shared structured-output backend for `OpenAI`-compatible Chat
//! Completions APIs.
//!
//! Requests are streamed: text, reasoning, and tool-argument deltas reach an
//! observer as they arrive, and the chunks accumulate into the same
//! completion an unstreamed response decodes to. A server that ignores
//! `stream` and answers with one JSON body is read as before. Reasoning is
//! read from `reasoning_content`, or from the `reasoning` field some
//! gateways send instead. A gateway reports a response its output limit
//! ended inside a call as finished for its calls; it is read as cut off. A
//! call's thought signature, sent under `extra_content` as Gemini's
//! `OpenAI`-compatible endpoint does, is kept on the call and replayed only
//! to the same provider specification, model, and server. So is the
//! `reasoning_details` array `OpenRouter` returns on a reasoning model's
//! message, kept on the step's first call and replayed on its message.

use std::collections::HashMap;
use std::num::NonZeroU32;
use std::sync::Arc;

use reqwest::header::HeaderMap;
use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::http::{
    self, HttpTransport, ProviderRequest, ProviderResponse, RetryCount, SUCCESS_BODY_LIMIT_BYTES,
    TransportError, deserialize_optional,
};
use crate::model::GeneratedResponse;
use crate::provider_spec::{
    InstructionPlacement, MaxTokensField, MissingReasoning, ProviderSpec, ReasoningMapping,
    ReportedCost, StreamUsage, StructuredOutputMode, ThinkingOptions, ThinkingRetention,
};
use crate::repetition::RepetitionGuard;
use crate::retry::RetryObserver;
use crate::stream::{self, DeltaObserver, EventReader, ResponseDelta, SseDecoder, StreamClosed};
use crate::template_text::without_final_newline;
use crate::{input, model, schema as schema_contract, tool};

/// Path of the Chat Completions endpoint under a provider base URL.
pub(crate) const ENDPOINT_PATH: &str = "chat/completions";
pub(crate) const STRUCTURED_OUTPUT_INSTRUCTION: &str =
    include_str!("template/structured_output_instruction.txt");
/// Schema instruction for [`StructuredOutputMode::SchemaPrompt`]. Small local
/// models read an unconditional "return only one JSON object" as forbidding
/// tool calls, and one that leads with the answer's form as an invitation to
/// answer at once with a guessed value. The wording puts the tools first and
/// the JSON object after their results: replaying one tool-requiring request
/// 15 times on Qwen3 4B through Ollama, 12 replies called the tool under it,
/// against 3 under "Call the offered tools whenever you need them. When you
/// give your final answer, return only one JSON object".
pub(crate) const TOOL_AWARE_STRUCTURED_OUTPUT_INSTRUCTION: &str =
    include_str!("template/tool_aware_structured_output_instruction.txt");
/// Schema instruction of a request that offers the [`OUTPUT_TOOL_NAME`] tool
/// under [`StructuredOutputMode::ForcedTool`].
pub(crate) const OUTPUT_TOOL_INSTRUCTION: &str =
    include_str!("template/output_tool_instruction.txt");
/// Name of the tool whose arguments are the answer under
/// [`StructuredOutputMode::ForcedTool`], as Goose names its own.
pub(crate) const OUTPUT_TOOL_NAME: &str = "final_output";
/// Description of the [`OUTPUT_TOOL_NAME`] tool.
const OUTPUT_TOOL_DESCRIPTION: &str =
    without_final_newline(include_str!("template/output_tool_description.txt"));
/// Finish reason of a response its output-token limit ended.
const LENGTH_FINISH_REASON: &str = "length";
/// Reasons, in any letter case, with which a provider reports that its
/// output-token limit ended a response, as a gateway passes them on
/// unchanged: `length` from `OpenAI` Chat Completions, and `max_tokens` from
/// Anthropic Messages and, as `MAX_TOKENS`, from Gemini.
const OUTPUT_LIMIT_REASONS: [&str; 2] = [LENGTH_FINISH_REASON, "max_tokens"];

/// Heading of the block carrying [`model::ModelMessage::Instructions`],
/// which marks the application's instructions apart from the user's input
/// and from the harness's own `[harness]` notes. Chat Completions has no
/// host-only role that every provider template accepts mid-conversation, so
/// the block joins the user message it follows: as its own text part, or
/// after [`TURN_INSTRUCTIONS_SEPARATOR`] in plain text.
pub(crate) const TURN_INSTRUCTIONS_HEADING: &str =
    include_str!("template/turn_instructions_heading.txt");
/// Separator between a plain-text user message and the instructions block
/// appended to it.
pub(crate) const TURN_INSTRUCTIONS_SEPARATOR: &str = "\n\n";
/// Reasoning of a replayed assistant message that carries none, such as one
/// a model without reasoning wrote, under
/// [`ProviderSpec::with_reasoning_text_replay`]: `DeepSeek` rejects a request
/// with tools unless every earlier assistant message carries non-empty
/// `reasoning_content`, and other thinking models expect it on tool calls.
/// A specification replaying [`MissingReasoning::Omit`] sends no field
/// instead.
pub(crate) const MISSING_REASONING_NOTE: &str =
    without_final_newline(include_str!("template/missing_reasoning_note.txt"));

/// Shared structured-output backend for OpenAI-compatible Chat Completions
/// APIs, applying the request policy of one [`ProviderSpec`].
pub(crate) struct ChatCompletionBackend<'spec> {
    deltas: Option<Arc<dyn DeltaObserver>>,
    headers: HeaderMap,
    http: Arc<HttpTransport>,
    model: String,
    observer: Option<Arc<dyn RetryObserver>>,
    policy: &'spec ProviderSpec,
}

impl<'spec> ChatCompletionBackend<'spec> {
    /// Creates a backend sending `headers` through `http`, reporting
    /// retries to `observer` and streamed content to `deltas`.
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
    /// a response format, through the shared wire lifecycle.
    ///
    /// Under [`StructuredOutputMode::ForcedTool`], a request that offers
    /// tools, and so goes to a server that takes them, also offers the
    /// [`OUTPUT_TOOL_NAME`] tool, whose arguments are the answer; nothing
    /// forces it, so a text answer is read too. A request without tools is
    /// constrained by the `json_schema` response format instead.
    ///
    /// The request's attempts are counted in `retries`.
    pub(crate) async fn generate(
        &self,
        request: &model::ModelRequest,
        retries: &mut RetryCount,
    ) -> Result<GeneratedResponse, model::ModelError> {
        let mut tools: Vec<_> = request
            .tools()
            .iter()
            .map(ChatCompletionTool::from)
            .collect();
        let output_tool = self.output_tool(request)?;
        let response_format = request
            .response_format
            .as_ref()
            .filter(|_| tools.is_empty() || self.policy.response_format_with_tools)
            .filter(|_| output_tool.is_none())
            .map(|format| self.response_format(format));
        let messages = self.messages(request, output_tool.is_some())?;
        if let Some(format) = output_tool {
            tools.push(ChatCompletionTool {
                function: ChatCompletionFunction {
                    description: OUTPUT_TOOL_DESCRIPTION,
                    name: OUTPUT_TOOL_NAME,
                    parameters: format.schema().value(),
                },
                kind: "function",
            });
        }
        let max_output_tokens = request.options.max_output_tokens.map(NonZeroU32::get);
        // The router rejects a bound the provider does not accept before any
        // request, so an unsupported field sends none.
        let (max_completion_tokens, max_tokens) = match self.policy.max_tokens_field {
            Some(MaxTokensField::MaxCompletionTokens) => (max_output_tokens, None),
            Some(MaxTokensField::MaxTokens) => (None, max_output_tokens),
            Some(MaxTokensField::MaxOutputTokens) | None => (None, None),
        };
        let output_bound = max_completion_tokens.or(max_tokens);
        let payload = ChatCompletionPayload {
            enable_thinking: self.enable_thinking(request),
            max_completion_tokens,
            max_tokens,
            messages,
            model: &self.model,
            prompt_cache_key: self
                .policy
                .prompt_cache_key
                .then_some(request.options.prompt_cache_key.as_deref())
                .flatten(),
            reasoning_effort: self.reasoning_effort(request),
            response_format,
            stream: true,
            stream_options: (self.policy.stream_usage == StreamUsage::Requested).then_some(
                StreamOptions {
                    include_usage: true,
                },
            ),
            thinking: self.thinking(request),
            tools,
        };
        let payload = serde_json::to_value(payload).map_err(model::ModelError::request)?;
        let request_body = ProviderRequest::new(
            self.headers.clone(),
            self.policy.endpoint(ENDPOINT_PATH),
            payload,
        )
        .with_route(ENDPOINT_PATH)
        .with_retry(self.policy.retry, self.observer.clone());
        let mut discarded = Vec::new();
        let created = self
            .create(
                &request_body,
                output_tool.is_some(),
                &mut discarded,
                retries,
            )
            .await
            .map_err(|error| self.map_completion_error(error));
        let mut completion = match created {
            Ok(Ok(completion)) => completion,
            // A response without choices is still charged what it reported.
            Ok(Err(metadata)) => {
                return Ok(GeneratedResponse::failed(
                    model::ModelError::InvalidResponse,
                    metadata.with_discarded_responses(discarded),
                ));
            }
            Err(error) => return Err(error.with_discarded(discarded)),
        };
        completion.metadata = completion.metadata.with_discarded_responses(discarded);

        Ok(self.decode(completion, output_tool.is_some(), output_bound))
    }

    /// Returns the output format the request answers through the
    /// [`OUTPUT_TOOL_NAME`] tool: under [`StructuredOutputMode::ForcedTool`],
    /// for a structured request that offers tools; `None` otherwise.
    ///
    /// # Errors
    /// Returns [`model::ModelError::UnsupportedOutputSchema`] when the
    /// request offers a tool of that name itself.
    fn output_tool<'request>(
        &self,
        request: &'request model::ModelRequest,
    ) -> Result<Option<&'request model::JsonSchemaFormat>, model::ModelError> {
        let output_tool = request.response_format.as_ref().filter(|_| {
            !request.tools().is_empty()
                && self.policy.request_structured_output(&request.options)
                    == StructuredOutputMode::ForcedTool
        });
        if output_tool.is_some()
            && request
                .tools()
                .iter()
                .any(|tool| tool.name() == OUTPUT_TOOL_NAME)
        {
            return Err(model::ModelError::UnsupportedOutputSchema {
                reason: format!(
                    "{} forced-tool output reserves the tool name `{OUTPUT_TOOL_NAME}`",
                    self.policy.display_name
                ),
            });
        }

        Ok(output_tool)
    }

    /// Converts a finished `completion`: with `output_tool`, a lone call to
    /// [`OUTPUT_TOOL_NAME`] in a response that stopped or called tools is
    /// the answer, one beside other calls is dropped so those calls run
    /// first, and several alone fail; otherwise text that stopped is the
    /// answer, calls are calls, and any other finish is incomplete. A
    /// response [`ChatCompletion::cut_off`] at `output_bound`, the output
    /// bound the request sent, finished for `length` whatever it reports.
    fn decode(
        &self,
        mut completion: ChatCompletion,
        output_tool: bool,
        output_bound: Option<u32>,
    ) -> GeneratedResponse {
        let cut_off = completion.cut_off(output_bound);
        let details = self.reasoning_details(std::mem::take(&mut completion.reasoning_details));
        let (mut metadata, content, reasoning_content, tool_calls) = completion.into_parts();
        if cut_off {
            metadata = metadata.with_finish_reason(LENGTH_FINISH_REASON);
        }
        let reasoning_content = self
            .policy
            .replay
            .reasoning_text
            .then_some(reasoning_content)
            .flatten();
        let answered = output_tool && tool_calls.iter().any(ChatCompletionToolCall::answers);
        if answered && matches!(metadata.finish_reason(), "stop" | "tool_calls") {
            let (answers, mut calls): (Vec<_>, Vec<_>) = tool_calls
                .into_iter()
                .partition(ChatCompletionToolCall::answers);
            if let Some(first) = calls.first_mut() {
                // Gemini signs only the first call of a step, which may be
                // the dropped answer. Its signature moves to the first kept
                // call, so the replayed step still opens with a signed
                // call; this relies on Gemini accepting the signature on
                // the step's first replayed call, as its documentation
                // requires it there, rather than on the call it came with.
                if first.thought_signature().is_none()
                    && let Some(signature) = answers
                        .iter()
                        .find_map(ChatCompletionToolCall::thought_signature)
                {
                    first.extra_content = Some(ExtraContent::carrying(signature));
                }
                // The answer came before the calls' results, so the model
                // answers again once it has seen them. The message's
                // reasoning state stays with the step it was returned on.
                return self.decode_tool_call(
                    content.as_deref(),
                    reasoning_content.as_deref(),
                    details,
                    calls,
                    metadata,
                );
            }

            return match <[_; 1]>::try_from(answers) {
                Ok([answer]) => GeneratedResponse::Output {
                    metadata,
                    output: answer.arguments(),
                    reasoning_content,
                },
                Err(_) => GeneratedResponse::failed(
                    model::ModelError::TerminalResponseWithToolCalls,
                    metadata,
                ),
            };
        }
        match metadata.finish_reason() {
            "stop" if !tool_calls.is_empty() => GeneratedResponse::failed(
                model::ModelError::TerminalResponseWithToolCalls,
                metadata,
            ),
            "stop" => match content {
                Some(output) => GeneratedResponse::Output {
                    metadata,
                    output,
                    reasoning_content,
                },
                None => GeneratedResponse::failed(model::ModelError::InvalidResponse, metadata),
            },
            "tool_calls" => self.decode_tool_call(
                content.as_deref(),
                reasoning_content.as_deref(),
                details,
                tool_calls,
                metadata,
            ),
            LENGTH_FINISH_REASON => self.decode_truncated(
                content.unwrap_or_default(),
                reasoning_content,
                details,
                tool_calls,
                metadata,
            ),
            finish_reason => {
                let reason = schema_contract::bounded_diagnostic(finish_reason);

                GeneratedResponse::failed(
                    model::ModelError::IncompleteResponse { reason, tail: None },
                    metadata,
                )
            }
        }
    }

    /// Returns the request's messages, led by the schema instruction when
    /// the provider states the schema in the prompt, worded for the
    /// [`OUTPUT_TOOL_NAME`] tool when the request offers it.
    fn messages(
        &self,
        request: &model::ModelRequest,
        output_tool: bool,
    ) -> Result<Vec<ChatCompletionMessagePayload>, model::ModelError> {
        let mut messages = Vec::with_capacity(request.messages().len() + 1);
        let prompt_schema = request
            .options
            .prefix_schema
            .as_ref()
            .or_else(|| request.schema());
        if self.policy.keeps_prefix_across_schemas()
            && let Some(schema) = prompt_schema
        {
            let instruction = match self.policy.structured_output {
                _ if output_tool => OUTPUT_TOOL_INSTRUCTION,
                StructuredOutputMode::SchemaPrompt => TOOL_AWARE_STRUCTURED_OUTPUT_INSTRUCTION,
                StructuredOutputMode::JsonObject
                | StructuredOutputMode::JsonSchema
                | StructuredOutputMode::ForcedTool
                | StructuredOutputMode::Prompt => STRUCTURED_OUTPUT_INSTRUCTION,
            };
            messages.push(ChatCompletionMessagePayload::Text {
                content: format!("{instruction}{}", schema.value()),
                role: "system",
            });
        }
        for message in request.messages() {
            match message {
                model::ModelMessage::Assistant(content) => {
                    messages.push(self.assistant_message(content, None));
                }
                model::ModelMessage::AssistantReasoning {
                    content,
                    reasoning_content,
                } => {
                    messages.push(self.assistant_message(content, Some(reasoning_content)));
                }
                model::ModelMessage::Instructions(content) => {
                    Self::push_instructions(
                        &mut messages,
                        content,
                        self.policy.instruction_placement,
                    );
                }
                model::ModelMessage::System(content) => {
                    messages.push(ChatCompletionMessagePayload::Text {
                        content: content.clone(),
                        role: "system",
                    });
                }
                model::ModelMessage::User(content) => {
                    messages.push(ChatCompletionMessagePayload::Text {
                        content: content.clone(),
                        role: "user",
                    });
                }
                model::ModelMessage::UserInput(input) => {
                    messages.push(match input.split_text() {
                        Some(content) => ChatCompletionMessagePayload::Text {
                            content,
                            role: "user",
                        },
                        None => self.user_input_message(input)?,
                    });
                }
                model::ModelMessage::AssistantToolCall(call) => {
                    messages.push(self.assistant_tool_call_message(std::slice::from_ref(call)));
                }
                model::ModelMessage::AssistantToolCalls(calls) => {
                    messages.push(self.assistant_tool_call_message(calls));
                }
                model::ModelMessage::ToolResult {
                    call_id,
                    content,
                    name,
                } => {
                    messages.push(ChatCompletionMessagePayload::ToolResult {
                        content: content.clone(),
                        name: self.policy.replay.tool_result_name.then(|| name.clone()),
                        role: "tool",
                        tool_call_id: call_id.clone(),
                    });
                }
            }
        }

        Ok(messages)
    }

    /// Pushes turn `instructions` as their own user message or, under
    /// [`InstructionPlacement::JoinPreviousUser`], appends them to the user
    /// message they follow, so templates that require alternating roles
    /// never see two user messages in a row; without a preceding user
    /// message they always form their own.
    fn push_instructions(
        messages: &mut Vec<ChatCompletionMessagePayload>,
        instructions: &str,
        placement: InstructionPlacement,
    ) {
        let block = format!("{TURN_INSTRUCTIONS_HEADING}{instructions}");
        let last = match placement {
            InstructionPlacement::JoinPreviousUser => messages.last_mut(),
            InstructionPlacement::Separate => None,
        };
        match last {
            Some(ChatCompletionMessagePayload::Text {
                content,
                role: "user",
            }) => {
                content.push_str(TURN_INSTRUCTIONS_SEPARATOR);
                content.push_str(&block);
            }
            Some(ChatCompletionMessagePayload::Parts {
                content,
                role: "user",
            }) => content.push(ChatCompletionContentPart::Text {
                kind: "text",
                text: block,
            }),
            _ => messages.push(ChatCompletionMessagePayload::Text {
                content: block,
                role: "user",
            }),
        }
    }

    fn user_input_message(
        &self,
        input: &input::TurnInput,
    ) -> Result<ChatCompletionMessagePayload, model::ModelError> {
        self.policy.validate_input(&self.model, input)?;
        let content = input
            .blocks()
            .iter()
            .map(|block| match block {
                input::InputBlock::Image(image) => ChatCompletionContentPart::ImageUrl {
                    image_url: ChatCompletionImageUrl {
                        url: image.to_data_url(),
                    },
                    kind: "image_url",
                },
                input::InputBlock::Text(text) => ChatCompletionContentPart::Text {
                    kind: "text",
                    text: text.clone(),
                },
            })
            .collect();

        Ok(ChatCompletionMessagePayload::Parts {
            content,
            role: "user",
        })
    }

    /// Returns the reasoning a replayed assistant message without any
    /// carries under reasoning-text replay: the placeholder, or none when
    /// the specification omits the field.
    fn missing_reasoning(&self) -> Option<&'static str> {
        match self.policy.replay.missing_reasoning {
            MissingReasoning::Placeholder => Some(MISSING_REASONING_NOTE),
            MissingReasoning::Omit => None,
        }
    }

    /// Builds a replayed assistant text message with its recorded
    /// `reasoning`, if any. Under reasoning-text replay, blank or absent
    /// reasoning becomes [`Self::missing_reasoning`]; otherwise a message
    /// recorded with reasoning keeps it as given.
    fn assistant_message(
        &self,
        content: &str,
        reasoning: Option<&String>,
    ) -> ChatCompletionMessagePayload {
        let reasoning = if self.policy.replay.reasoning_text {
            reasoning
                .map(String::as_str)
                .filter(|reasoning| !reasoning.is_empty())
                .or_else(|| self.missing_reasoning())
        } else {
            reasoning.map(String::as_str)
        };

        match reasoning {
            Some(reasoning_content) => ChatCompletionMessagePayload::AssistantReasoning {
                content: content.to_string(),
                reasoning_content: reasoning_content.to_string(),
                role: "assistant",
            },
            None => ChatCompletionMessagePayload::Text {
                content: content.to_string(),
                role: "assistant",
            },
        }
    }

    fn assistant_tool_call_message(
        &self,
        calls: &[tool::ToolCall],
    ) -> ChatCompletionMessagePayload {
        let reasoning_content = self
            .policy
            .replay
            .reasoning_text
            .then(|| {
                calls
                    .first()
                    .and_then(tool::ToolCall::reasoning_content)
                    .filter(|reasoning| !reasoning.is_empty())
                    .or_else(|| self.missing_reasoning())
                    .map(str::to_string)
            })
            .flatten();
        let origin = self.policy.signature_origin();
        let reasoning_details = calls
            .first()
            .and_then(|call| call.reasoning_details_for(&self.policy.id, &self.model, &origin))
            .cloned();
        let tool_calls = calls
            .iter()
            .map(|call| ChatCompletionOutgoingToolCall {
                extra_content: call
                    .thought_signature_for(&self.policy.id, &self.model, &origin)
                    .map(ExtraContent::carrying),
                function: ChatCompletionOutgoingFunctionCall {
                    arguments: call.wire_arguments(),
                    name: call.name().to_string(),
                },
                id: call.id().to_string(),
                kind: "function",
            })
            .collect();

        ChatCompletionMessagePayload::AssistantToolCall {
            content: calls
                .first()
                .and_then(tool::ToolCall::assistant_text)
                .map(str::to_string),
            reasoning_content,
            reasoning_details,
            role: "assistant",
            tool_calls,
        }
    }

    fn response_format<'a>(&self, format: &'a model::JsonSchemaFormat) -> ResponseFormat<'a> {
        match self.policy.structured_output {
            StructuredOutputMode::JsonObject => ResponseFormat {
                json_schema: None,
                kind: "json_object",
            },
            // The router rejects a forced tool and prompt-only output for
            // this protocol.
            StructuredOutputMode::JsonSchema
            | StructuredOutputMode::SchemaPrompt
            | StructuredOutputMode::ForcedTool
            | StructuredOutputMode::Prompt => ResponseFormat {
                json_schema: Some(JsonSchemaResponseFormat {
                    name: format.name(),
                    schema: format.schema().value(),
                }),
                kind: "json_schema",
            },
        }
    }

    fn enable_thinking(&self, request: &model::ModelRequest) -> Option<bool> {
        match self.policy.reasoning {
            ReasoningMapping::EnableThinking => {
                request.model_reasoning_effort().map(reasoning_enabled)
            }
            ReasoningMapping::Effort(_)
            | ReasoningMapping::None
            | ReasoningMapping::Thinking(_) => None,
        }
    }

    fn reasoning_effort(&self, request: &model::ModelRequest) -> Option<&'spec str> {
        match &self.policy.reasoning {
            ReasoningMapping::Effort(names) => request
                .model_reasoning_effort()
                .map(|effort| names.name(effort)),
            ReasoningMapping::EnableThinking
            | ReasoningMapping::None
            | ReasoningMapping::Thinking(_) => None,
        }
    }

    fn thinking(&self, request: &model::ModelRequest) -> Option<Thinking> {
        match self.policy.reasoning {
            ReasoningMapping::Thinking(ThinkingOptions {
                disable_supported,
                preserve_reasoning,
            }) => {
                let enabled = request
                    .model_reasoning_effort()
                    .map_or(preserve_reasoning, |reasoning_effort| {
                        !disable_supported || reasoning_enabled(reasoning_effort)
                    });

                (request.model_reasoning_effort().is_some() || preserve_reasoning).then(|| {
                    Thinking {
                        clear: None,
                        keep: (enabled && preserve_reasoning).then_some("all"),
                        kind: if enabled { "enabled" } else { "disabled" },
                    }
                })
            }
            ReasoningMapping::Effort(_)
            | ReasoningMapping::EnableThinking
            | ReasoningMapping::None => (self.policy.thinking_retention
                == ThinkingRetention::Preserved)
                .then_some(Thinking {
                    clear: Some(false),
                    keep: None,
                    kind: "enabled",
                }),
        }
    }

    /// Sends `request` and reads its streamed completion, reporting deltas
    /// as they arrive, with the arguments of a lone call to
    /// [`OUTPUT_TOOL_NAME`] as answer text once the stream ends when
    /// `output_tool` holds, or the one JSON completion
    /// of a server that does not stream; the metadata alone, with its
    /// usage, for such a response without choices. A stream that fails
    /// before any content, such as by
    /// dropping, or that its provider fails with an error inside it, even
    /// after content, is sent again as [`HttpTransport::discard_stream`]
    /// decides; the failed response is discarded and, as that decides, kept
    /// in `discarded` with the usage it reported. So is a response,
    /// streamed or not, whose choice finished for
    /// [`model::STREAM_FAILURE_REASON`] with no error reported.
    async fn create(
        &self,
        request: &ProviderRequest,
        output_tool: bool,
        discarded: &mut Vec<model::DiscardedResponse>,
        retries: &mut RetryCount,
    ) -> Result<Result<ChatCompletion, Box<model::CompletionMetadata>>, TransportError> {
        let reported_cost = self.policy.reported_cost == ReportedCost::Read;
        loop {
            let mut response = self.http.send(request, retries).await?;
            let (finished, streamed) = if stream::is_event_stream(&response) {
                let mut chunks = ChunkStream::new(self.deltas.is_some())
                    .with_output_tool(output_tool)
                    .with_reported_cost(reported_cost);
                let read = self.read(&mut response, &mut chunks, retries).await;
                let streamed = (chunks.content_bytes == 0, chunks.output_chars);
                // A failure the provider reported outranks whatever ended
                // the reading after it.
                let finished = match chunks.take_failure(&self.policy.overflow_markers) {
                    Some(failure) => Err(failure),
                    None => read.and_then(|()| chunks.finish()),
                };

                (finished.map(Ok), streamed)
            } else {
                let response = self
                    .http
                    .decode_body::<ChatCompletionResponse>(&mut response)
                    .await?;
                let finished =
                    response.into_completion(reported_cost, &self.policy.overflow_markers);

                (finished, (false, 0))
            };
            match finished {
                Err(failure)
                    if self
                        .http
                        .discard_stream(request, &failure, streamed, discarded, retries)
                        .await => {}
                finished => return finished,
            }
        }
    }

    /// Reads `response` into `chunks` until its `[DONE]` or its end,
    /// reporting deltas as they arrive and a lone answering call's
    /// arguments once it ends. Once the provider failed the response, the
    /// stream is read on only for [`HttpTransport::stream_failure_grace`],
    /// for the usage that may follow. The first chunk carrying content,
    /// reasoning, or part of a call marks the start of the attempt's output
    /// in `retries`.
    async fn read(
        &self,
        response: &mut ProviderResponse,
        chunks: &mut ChunkStream,
        retries: &mut RetryCount,
    ) -> Result<(), TransportError> {
        let mut grace = None;
        let mut watch = self.http.progress_watch();
        loop {
            let next = match &mut grace {
                Some(grace) => tokio::select! {
                    biased;
                    next = watch.chunk(response) => next,
                    () = grace => return Ok(()),
                },
                None => watch.chunk(response).await,
            };
            let Some(chunk) = next? else {
                break;
            };
            let done = chunks.push(&chunk)?;
            self.http.mark_output(retries, chunks.content_bytes > 0);
            if done {
                chunks.release_answer();
                self.report(chunks).await;

                return Ok(());
            }
            self.report(chunks).await;
            watch.observe(chunks.progress);
            if chunks.failed() && grace.is_none() {
                grace = Some(Box::pin(self.http.stream_failure_grace()));
            }
        }
        chunks.close()?;
        self.http.mark_output(retries, chunks.content_bytes > 0);
        chunks.release_answer();
        self.report(chunks).await;

        Ok(())
    }

    /// Reports the deltas `chunks` read so far to the delta observer.
    async fn report(&self, chunks: &mut ChunkStream) {
        if let Some(observer) = &self.deltas {
            for delta in std::mem::take(&mut chunks.deltas) {
                observer.delta(delta).await;
            }
        }
    }

    fn map_completion_error(&self, error: TransportError) -> model::ModelError {
        error.into_model_error(&self.policy.display_name, &self.policy.overflow_markers)
    }

    /// Returns the message-level reasoning state `entries` as this provider's,
    /// or `None` when the response carried none.
    fn reasoning_details(&self, entries: Vec<Value>) -> Option<tool::ReasoningDetails> {
        (!entries.is_empty()).then(|| {
            tool::ReasoningDetails::new(
                self.policy.id.clone(),
                self.model.clone(),
                self.policy.signature_origin(),
                Value::Array(entries),
            )
        })
    }

    fn decode_tool_call(
        &self,
        content: Option<&str>,
        reasoning_content: Option<&str>,
        details: Option<tool::ReasoningDetails>,
        calls: Vec<ChatCompletionToolCall>,
        metadata: model::CompletionMetadata,
    ) -> GeneratedResponse {
        match self.decode_tool_call_parts(content, reasoning_content, details, calls) {
            Ok(calls) => GeneratedResponse::tool_calls(calls, metadata),
            Err(error) => GeneratedResponse::failed(error, metadata),
        }
    }

    /// Decodes a response the output-token limit cut short as far as it
    /// got. Its last call is the one the limit cut short, so it keeps `{}`
    /// as its arguments. Reasoning streams before content and calls, so
    /// when neither started, the limit cut the reasoning itself short and
    /// it is dropped.
    fn decode_truncated(
        &self,
        content: String,
        reasoning_content: Option<String>,
        details: Option<tool::ReasoningDetails>,
        mut tool_calls: Vec<ChatCompletionToolCall>,
        metadata: model::CompletionMetadata,
    ) -> GeneratedResponse {
        let reasoning_content =
            reasoning_content.filter(|_| !content.is_empty() || !tool_calls.is_empty());
        if let Some(function) = tool_calls
            .last_mut()
            .and_then(|call| call.function.as_object_mut())
        {
            function.insert("arguments".to_string(), Value::String("{}".to_string()));
        }
        let calls = if tool_calls.is_empty() {
            Ok(Vec::new())
        } else {
            self.decode_tool_call_parts(
                Some(&content),
                reasoning_content.as_deref(),
                details,
                tool_calls,
            )
        };

        match calls {
            Ok(calls) => GeneratedResponse::Truncated {
                calls,
                metadata,
                reasoning_content,
                text: content,
            },
            Err(error) => GeneratedResponse::failed(error, metadata),
        }
    }

    /// Decodes a response's calls, keeping its text, reasoning, and
    /// reasoning state `details` on the first.
    fn decode_tool_call_parts(
        &self,
        content: Option<&str>,
        reasoning_content: Option<&str>,
        mut details: Option<tool::ReasoningDetails>,
        calls: Vec<ChatCompletionToolCall>,
    ) -> Result<Vec<tool::ToolCall>, model::ModelError> {
        if let Some(content) = content {
            schema_contract::ensure_content_size(content).map_err(model::ModelError::from)?;
        }
        if calls.is_empty() {
            return Err(model::ModelError::MissingToolCall);
        }
        let mut decoded = Vec::with_capacity(calls.len());
        for (index, call) in calls.into_iter().enumerate() {
            let first = index == 0;
            decoded.push(
                self.decode_one_tool_call(call, first.then_some(reasoning_content).flatten())?
                    .with_assistant_text(first.then_some(content).flatten().map(str::to_string))?
                    .with_reasoning_details(details.take())?,
            );
        }
        model::ensure_unique_tool_call_ids(&decoded)?;

        Ok(decoded)
    }

    /// Decodes one call, keeping the thought signature it carries as this
    /// provider's.
    fn decode_one_tool_call(
        &self,
        call: ChatCompletionToolCall,
        reasoning_content: Option<&str>,
    ) -> Result<tool::ToolCall, model::ModelError> {
        if call.kind != "function" {
            return Err(model::ModelError::UnsupportedToolType {
                kind: schema_contract::bounded_diagnostic(call.kind),
            });
        }
        let function = serde_json::from_value::<ChatCompletionFunctionCall>(call.function)
            .map_err(|error| model::ModelError::InvalidToolArguments {
                reason: schema_contract::bounded_diagnostic(error),
            })?;
        let signature = call
            .extra_content
            .and_then(ExtraContent::thought_signature)
            .map(|value| {
                tool::ThoughtSignature::new(
                    self.policy.id.clone(),
                    self.model.clone(),
                    self.policy.signature_origin(),
                    value,
                )
            });

        tool::ToolCall::from_json(
            call.id,
            &function.name,
            &function.arguments,
            reasoning_content.map(str::to_string),
        )?
        .with_thought_signature(signature)
    }
}

fn reasoning_enabled(reasoning_effort: model::ReasoningEffort) -> bool {
    reasoning_effort != model::ReasoningEffort::Low
}

/// Returns whether the stream chunk `chunk` only keeps its stream open: it
/// reports no usage or failure, and each of its choices, if any, carries an
/// empty delta, or one with only a role, and nothing else but its index.
/// Any other field, such as reasoning under a name this reader does not
/// know, makes the chunk progress.
fn is_keepalive_chunk(chunk: &Value) -> bool {
    let choices_keep_alive = match chunk.get("choices") {
        Some(Value::Array(choices)) => choices.iter().all(|choice| {
            let Value::Object(fields) = choice else {
                return is_blank(choice);
            };
            fields.iter().all(|(name, value)| match name.as_str() {
                "index" => true,
                "delta" => match value {
                    Value::Object(delta) => delta
                        .iter()
                        .all(|(name, value)| name == "role" || is_blank(value)),
                    other => is_blank(other),
                },
                _ => is_blank(value),
            })
        }),
        Some(other) => is_blank(other),
        None => true,
    };

    choices_keep_alive
        && ["error", "usage"]
            .iter()
            .all(|name| chunk.get(name).is_none_or(is_blank))
}

/// Returns whether `value` carries nothing: `null`, or an empty string,
/// array, or object.
fn is_blank(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::String(text) => text.is_empty(),
        Value::Array(items) => items.is_empty(),
        Value::Object(fields) => fields.is_empty(),
        Value::Bool(_) | Value::Number(_) => false,
    }
}

/// Returns the reasoning one delta or message reports: its
/// `reasoning_content`, or without text there the `reasoning` some gateways
/// send instead, so a response carrying the same text in both fields is read
/// once.
fn reported_reasoning(
    reasoning_content: Option<String>,
    reasoning: Option<String>,
) -> Option<String> {
    if reasoning_content
        .as_deref()
        .is_some_and(|text| !text.is_empty())
    {
        return reasoning_content;
    }

    reasoning
        .filter(|text| !text.is_empty())
        .or(reasoning_content)
}

/// Adds one streamed `reasoning_details` `entry` to the `details` read so
/// far, as `OpenRouter`'s own AI SDK provider accumulates them: a
/// `reasoning.text` delta continues the last entry while that is unsigned
/// text, and a `reasoning.summary` delta continues a last summary, appending
/// its `text` or `summary` and filling the fields the last entry lacks, such
/// as the `signature` that closes a text block; every other entry, such as
/// `reasoning.encrypted`, is kept whole as its own entry.
fn merge_reasoning_detail(details: &mut Vec<Value>, entry: Value) {
    let Value::Object(fields) = entry else {
        details.push(entry);
        return;
    };
    let text_key = match fields.get("type").and_then(Value::as_str) {
        Some("reasoning.text") => Some("text"),
        Some("reasoning.summary") => Some("summary"),
        _ => None,
    };
    let last = text_key.and_then(|text_key| {
        details
            .last_mut()
            .and_then(Value::as_object_mut)
            .filter(|last| last.get("type") == fields.get("type"))
            .filter(|last| text_key == "summary" || !is_signed(last))
            .map(|last| (text_key, last))
    });
    let Some((text_key, last)) = last else {
        details.push(Value::Object(fields));
        return;
    };
    for (key, value) in fields {
        let text = key == text_key;
        let slot = last.entry(key).or_insert(Value::Null);
        if slot.is_null() {
            *slot = value;
        } else if let (true, Value::String(known), Value::String(more)) = (text, slot, &value) {
            known.push_str(more);
        }
    }
}

/// Returns whether a `reasoning.text` entry carries a signature, which
/// closes the block it signs.
fn is_signed(entry: &serde_json::Map<String, Value>) -> bool {
    entry
        .get("signature")
        .and_then(Value::as_str)
        .is_some_and(|signature| !signature.is_empty())
}

/// Provider-independent fields extracted from the first completion choice.
struct ChatCompletion {
    content: Option<String>,
    metadata: model::CompletionMetadata,
    /// The provider's own finish reason, as a gateway that normalizes
    /// `finish_reason`, such as `OpenRouter`, reports it beside that one.
    native_finish_reason: Option<String>,
    reasoning_content: Option<String>,
    /// Entries of the message's `reasoning_details`, in order, as gateways
    /// such as `OpenRouter` return them for reasoning models.
    reasoning_details: Vec<Value>,
    tool_calls: Vec<ChatCompletionToolCall>,
}

impl ChatCompletion {
    /// Returns whether the output-token limit ended a response that reports
    /// finishing for its calls, as from a gateway that reports any response
    /// carrying calls so: the arguments of its last call are not JSON, and
    /// the provider's own reason is one of [`OUTPUT_LIMIT_REASONS`] or,
    /// when it reports none, the output tokens it reports reached
    /// `output_bound`, the bound the request sent. A provider's own reason
    /// that names another finish is trusted over the tokens, which may count
    /// reasoning the bound does not limit, so arguments that are not JSON
    /// are then the model's own mistake.
    fn cut_off(&self, output_bound: Option<u32>) -> bool {
        if self.metadata.finish_reason() != "tool_calls" {
            return false;
        }
        let unfinished = self
            .tool_calls
            .last()
            .is_some_and(|call| serde_json::from_str::<IgnoredAny>(&call.arguments()).is_err());
        let output_tokens = self
            .metadata
            .usage()
            .and_then(|usage| usage.output_tokens());
        let at_bound = output_bound
            .zip(output_tokens)
            .is_some_and(|(bound, tokens)| tokens >= u64::from(bound));
        let at_limit = match self.native_finish_reason.as_deref() {
            Some(reason) => OUTPUT_LIMIT_REASONS
                .iter()
                .any(|limit| reason.eq_ignore_ascii_case(limit)),
            None => at_bound,
        };

        unfinished && at_limit
    }

    /// Consumes the choice into provider-interpreted completion fields.
    fn into_parts(
        self,
    ) -> (
        model::CompletionMetadata,
        Option<String>,
        Option<String>,
        Vec<ChatCompletionToolCall>,
    ) {
        (
            self.metadata,
            self.content,
            self.reasoning_content,
            self.tool_calls,
        )
    }
}

/// Incremental reader of a Chat Completions chunk stream that accumulates
/// the first choice into the completion an unstreamed response carries,
/// and, when `observed`, keeps the content deltas not yet reported. The
/// accumulated text stays within the success body limit, so memory is
/// bounded however long the stream runs.
#[derive(Default)]
struct ChunkStream {
    /// Position among the response's calls of each call, by its wire index.
    call_indexes: HashMap<u64, usize>,
    calls: Vec<StreamedToolCall>,
    content: Option<String>,
    /// Bytes of accumulated text: content, reasoning, and calls.
    content_bytes: usize,
    /// Deltas read but not yet reported.
    deltas: Vec<ResponseDelta>,
    events: SseDecoder,
    /// Failure the provider reported inside the stream, which is read on to
    /// its end for the usage that may follow.
    failure: Option<ChunkError>,
    finish_reason: Option<String>,
    id: Option<String>,
    model: Option<String>,
    native_finish_reason: Option<String>,
    observed: bool,
    /// Characters of content, reasoning, and call arguments read so far.
    output_chars: u64,
    /// Chunks read so far that made progress: every chunk but a keepalive,
    /// as [`is_keepalive_chunk`] decides.
    progress: u64,
    /// Whether a call to [`OUTPUT_TOOL_NAME`] is the answer, so its
    /// arguments are answer text.
    output_tool: bool,
    reasoning_content: Option<String>,
    /// Message reasoning state accumulated from its streamed fragments.
    reasoning_details: Vec<Value>,
    /// Watches the answer text for a degenerate loop.
    repetition: RepetitionGuard,
    /// Whether the usage's cost is read, as the provider specification
    /// decides.
    reported_cost: bool,
    system_fingerprint: Option<String>,
    usage: Option<ChatCompletionUsage>,
}

impl ChunkStream {
    /// Creates a reader that keeps content deltas when `observed`.
    fn new(observed: bool) -> Self {
        Self {
            observed,
            ..Self::default()
        }
    }

    /// Returns this reader reading a call to [`OUTPUT_TOOL_NAME`] as the
    /// answer when `output_tool` holds.
    fn with_output_tool(mut self, output_tool: bool) -> Self {
        self.output_tool = output_tool;

        self
    }

    /// Returns this reader reading the cost its usage reports when
    /// `reported_cost` holds.
    fn with_reported_cost(mut self, reported_cost: bool) -> Self {
        self.reported_cost = reported_cost;

        self
    }

    /// Takes the failure the provider reported inside the stream, if any,
    /// classified against the provider's `overflow_markers` and with the
    /// usage reported for the failed response. A choice finished for
    /// [`model::STREAM_FAILURE_REASON`] without a reported error is a
    /// failure too, which [`TransportError::unexplained_failure`] describes.
    fn take_failure(&mut self, overflow_markers: &[String]) -> Option<TransportError> {
        if !self.failed() {
            return None;
        }
        let reported_cost = self.reported_cost;
        let usage = self
            .usage
            .take()
            .map(|usage| usage.into_usage(reported_cost));

        Some(match self.failure.take() {
            Some(failure) => failure.into_transport_error(overflow_markers, usage),
            None => TransportError::unexplained_failure(usage),
        })
    }

    /// Returns whether the provider failed the response: it reported an
    /// error, or finished the choice for [`model::STREAM_FAILURE_REASON`]
    /// without one.
    fn failed(&self) -> bool {
        self.failure.is_some()
            || self.finish_reason.as_deref() == Some(model::STREAM_FAILURE_REASON)
    }

    /// Returns the completion, failing when no choice finished.
    fn finish(self) -> Result<ChatCompletion, TransportError> {
        let finish_reason = self
            .finish_reason
            .ok_or_else(|| TransportError::transport(StreamClosed))?;
        let metadata = model::CompletionMetadata::new(finish_reason)
            .with_response_id(self.id)
            .with_response_model(self.model)
            .with_system_fingerprint(self.system_fingerprint)
            .with_usage(self.usage.map(|usage| usage.into_usage(self.reported_cost)));

        Ok(ChatCompletion {
            content: self.content,
            metadata,
            native_finish_reason: self.native_finish_reason,
            reasoning_content: self.reasoning_content,
            reasoning_details: self.reasoning_details,
            tool_calls: self
                .calls
                .into_iter()
                .map(StreamedToolCall::into_tool_call)
                .collect(),
        })
    }

    /// Reports the arguments of an answering call to [`OUTPUT_TOOL_NAME`] as
    /// answer text once the stream ends, when it is the response's only
    /// call: one beside other calls is dropped, and several alone fail, so
    /// their text never reaches the observer.
    fn release_answer(&mut self) {
        if let [call] = self.calls.as_slice()
            && self.observed
            && self.answers(call)
            && !call.arguments.is_empty()
        {
            let text = call.arguments.clone();
            self.report(ResponseDelta::Text(text));
        }
    }

    /// Returns whether `call` is an answering call to [`OUTPUT_TOOL_NAME`].
    fn answers(&self, call: &StreamedToolCall) -> bool {
        self.output_tool && call.name.as_deref() == Some(OUTPUT_TOOL_NAME)
    }

    /// Accumulates one tool-call fragment into the call at its wire index,
    /// numbering calls by the order they start. A fragment naming another
    /// call than the one at its index starts a new call, as from servers
    /// that number every call `0` or omit the index. The arguments of an
    /// answering call to [`OUTPUT_TOOL_NAME`] are held for
    /// [`Self::release_answer`], and the reported position of every other
    /// call skips answering calls, as decoding drops them beside other calls.
    fn read_call(&mut self, fragment: ChunkToolCall) -> Result<(), TransportError> {
        let next = self.calls.len();
        let mut index = *self.call_indexes.entry(fragment.index).or_insert(next);
        let other_call = fragment.id.as_ref().is_some_and(|id| {
            self.calls[index..]
                .first()
                .and_then(|call| call.id.as_ref())
                .is_some_and(|known| known != id)
        });
        if other_call {
            index = next;
            self.call_indexes.insert(fragment.index, next);
        }
        if index == self.calls.len() {
            self.calls.push(StreamedToolCall::default());
        }
        let function = fragment.function.unwrap_or_default();
        // An empty signature is none, so a later fragment's real one is kept.
        let signature = fragment
            .extra_content
            .and_then(ExtraContent::thought_signature)
            .filter(|signature| !signature.is_empty());
        let grown = [
            &fragment.id,
            &fragment.kind,
            &function.name,
            &function.arguments,
            &signature,
        ]
        .into_iter()
        .flatten()
        .map(String::len)
        .sum();
        self.grow(grown)?;
        let call = &mut self.calls[index];
        call.id = call.id.take().or(fragment.id);
        call.kind = call.kind.take().or(fragment.kind);
        call.name = call.name.take().or(function.name);
        call.thought_signature = call.thought_signature.take().or(signature);
        let Some(arguments) = function.arguments.filter(|arguments| !arguments.is_empty()) else {
            return Ok(());
        };
        call.arguments.push_str(&arguments);
        self.output_chars += stream::output_chars(&arguments);
        if !self.answers(&self.calls[index]) {
            let position = self.calls[..index]
                .iter()
                .filter(|call| !self.answers(call))
                .count();
            self.report(ResponseDelta::ToolArguments {
                arguments,
                index: position,
            });
        } else if self.repetition.push(&arguments) {
            return Err(TransportError::RepetitiveOutput);
        }

        Ok(())
    }

    /// Counts `bytes` more accumulated text, failing past the success body
    /// limit.
    fn grow(&mut self, bytes: usize) -> Result<(), TransportError> {
        self.content_bytes = self.content_bytes.saturating_add(bytes);
        if self.content_bytes > SUCCESS_BODY_LIMIT_BYTES {
            return Err(TransportError::ResponseBodyTooLarge);
        }

        Ok(())
    }

    /// Keeps `delta` for the observer, when there is one; nothing read
    /// after the provider failed the response is part of a response.
    fn report(&mut self, delta: ResponseDelta) {
        if self.observed && !self.failed() {
            self.deltas.push(delta);
        }
    }
}

impl EventReader for ChunkStream {
    fn decoder(&mut self) -> &mut SseDecoder {
        &mut self.events
    }

    /// Reads one event, returning whether it is `[DONE]`.
    fn dispatch(&mut self, data: &str) -> Result<bool, TransportError> {
        if data == "[DONE]" {
            return Ok(true);
        }
        let value = serde_json::from_str::<Value>(data).map_err(TransportError::InvalidResponse)?;
        if !is_keepalive_chunk(&value) {
            self.progress += 1;
        }
        let chunk = serde_json::from_value::<ChatCompletionChunk>(value)
            .map_err(TransportError::InvalidResponse)?;
        if let Some(error) = chunk.error.and_then(ChunkError::reported) {
            self.failure.get_or_insert(error);
        }
        self.id = self.id.take().or(chunk.id);
        self.model = self.model.take().or(chunk.model);
        self.system_fingerprint = self.system_fingerprint.take().or(chunk.system_fingerprint);
        if chunk.usage.is_some() {
            self.usage = chunk.usage;
        }
        let first = chunk
            .choices
            .into_iter()
            .flatten()
            .find(|choice| choice.index == 0);
        let Some(choice) = first else {
            return Ok(false);
        };
        // Some providers, such as Moonshot, report streamed usage on the
        // choice instead.
        if self.usage.is_none() {
            self.usage = choice.usage;
        }
        if let Some(error) = choice.error.and_then(ChunkError::reported) {
            self.failure.get_or_insert(error);
        }
        if choice.finish_reason.is_some() {
            self.finish_reason = choice.finish_reason;
        }
        if choice.native_finish_reason.is_some() {
            self.native_finish_reason = choice.native_finish_reason;
        }
        let Some(delta) = choice.delta else {
            return Ok(false);
        };
        if let Some(text) = delta.content.filter(|text| !text.is_empty()) {
            self.grow(text.len())?;
            self.output_chars += stream::output_chars(&text);
            if self.repetition.push(&text) {
                return Err(TransportError::RepetitiveOutput);
            }
            self.content.get_or_insert_default().push_str(&text);
            self.report(ResponseDelta::Text(text));
        }
        if let Some(text) = reported_reasoning(delta.reasoning_content, delta.reasoning)
            .filter(|text| !text.is_empty())
        {
            self.grow(text.len())?;
            self.output_chars += stream::output_chars(&text);
            self.reasoning_content
                .get_or_insert_default()
                .push_str(&text);
            self.report(ResponseDelta::Reasoning(text));
        }
        for entry in delta.reasoning_details.into_iter().flatten() {
            self.grow(entry.to_string().len())?;
            merge_reasoning_detail(&mut self.reasoning_details, entry);
        }
        for call in delta.tool_calls.into_iter().flatten() {
            self.read_call(call)?;
        }

        Ok(false)
    }
}

/// One tool call accumulated from its streamed fragments.
#[derive(Default)]
struct StreamedToolCall {
    arguments: String,
    id: Option<String>,
    kind: Option<String>,
    name: Option<String>,
    thought_signature: Option<String>,
}

impl StreamedToolCall {
    /// Returns the call as an unstreamed response carries it, with the
    /// thought signature one of its fragments carried; a call that never
    /// named its type reads as a function call.
    fn into_tool_call(self) -> ChatCompletionToolCall {
        let mut function = serde_json::Map::new();
        function.insert("arguments".to_string(), Value::String(self.arguments));
        if let Some(name) = self.name {
            function.insert("name".to_string(), Value::String(name));
        }

        ChatCompletionToolCall {
            extra_content: self
                .thought_signature
                .as_deref()
                .map(ExtraContent::carrying),
            function: Value::Object(function),
            id: self.id.unwrap_or_default(),
            kind: self.kind.unwrap_or_else(|| "function".to_string()),
        }
    }
}

#[derive(Serialize)]
struct ChatCompletionPayload<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    enable_thinking: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_completion_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_tokens: Option<u32>,
    messages: Vec<ChatCompletionMessagePayload>,
    model: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    prompt_cache_key: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning_effort: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    response_format: Option<ResponseFormat<'a>>,
    stream: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    stream_options: Option<StreamOptions>,
    #[serde(skip_serializing_if = "Option::is_none")]
    thinking: Option<Thinking>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tools: Vec<ChatCompletionTool<'a>>,
}

#[derive(Serialize)]
struct StreamOptions {
    include_usage: bool,
}

#[derive(Serialize)]
struct Thinking {
    #[serde(rename = "clear_thinking", skip_serializing_if = "Option::is_none")]
    clear: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    keep: Option<&'static str>,
    #[serde(rename = "type")]
    kind: &'static str,
}

#[derive(Serialize)]
#[serde(untagged)]
enum ChatCompletionMessagePayload {
    Text {
        content: String,
        role: &'static str,
    },
    Parts {
        content: Vec<ChatCompletionContentPart>,
        role: &'static str,
    },
    AssistantReasoning {
        content: String,
        reasoning_content: String,
        role: &'static str,
    },
    AssistantToolCall {
        content: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        reasoning_content: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        reasoning_details: Option<Value>,
        role: &'static str,
        tool_calls: Vec<ChatCompletionOutgoingToolCall>,
    },
    ToolResult {
        content: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        role: &'static str,
        tool_call_id: String,
    },
}

#[derive(Serialize)]
#[serde(untagged)]
enum ChatCompletionContentPart {
    Text {
        #[serde(rename = "type")]
        kind: &'static str,
        text: String,
    },
    ImageUrl {
        #[serde(rename = "type")]
        kind: &'static str,
        image_url: ChatCompletionImageUrl,
    },
}

#[derive(Serialize)]
struct ChatCompletionImageUrl {
    url: String,
}

#[derive(Serialize)]
struct ChatCompletionOutgoingToolCall {
    #[serde(skip_serializing_if = "Option::is_none")]
    extra_content: Option<ExtraContent>,
    function: ChatCompletionOutgoingFunctionCall,
    id: String,
    #[serde(rename = "type")]
    kind: &'static str,
}

#[derive(Serialize)]
struct ChatCompletionOutgoingFunctionCall {
    arguments: String,
    name: String,
}

#[derive(Serialize)]
struct ResponseFormat<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    json_schema: Option<JsonSchemaResponseFormat<'a>>,
    #[serde(rename = "type")]
    kind: &'static str,
}

#[derive(Serialize)]
struct JsonSchemaResponseFormat<'a> {
    name: &'a str,
    schema: &'a Value,
}

#[derive(Serialize)]
struct ChatCompletionTool<'a> {
    function: ChatCompletionFunction<'a>,
    #[serde(rename = "type")]
    kind: &'static str,
}

impl<'a> From<&'a tool::ToolDefinition> for ChatCompletionTool<'a> {
    fn from(definition: &'a tool::ToolDefinition) -> Self {
        Self {
            function: ChatCompletionFunction {
                description: definition.description(),
                name: definition.name(),
                parameters: definition.parameters(),
            },
            kind: "function",
        }
    }
}

#[derive(Serialize)]
struct ChatCompletionFunction<'a> {
    description: &'a str,
    name: &'a str,
    parameters: &'a Value,
}

#[derive(Deserialize)]
struct ChatCompletionResponse {
    choices: Vec<ChatCompletionChoice>,
    /// Failure a gateway reports in a body it answers with `200`.
    #[serde(default, deserialize_with = "deserialize_optional")]
    error: Option<ChunkError>,
    #[serde(default, deserialize_with = "deserialize_optional")]
    id: Option<String>,
    #[serde(default, deserialize_with = "deserialize_optional")]
    model: Option<String>,
    #[serde(default, deserialize_with = "deserialize_optional")]
    system_fingerprint: Option<String>,
    #[serde(default, deserialize_with = "deserialize_optional")]
    usage: Option<ChatCompletionUsage>,
}

impl ChatCompletionResponse {
    /// Returns the first choice as a completion, or, for a response without
    /// choices, the metadata it still reports, finished for
    /// [`model::STREAM_FAILURE_REASON`]; its usage carries a cost only with
    /// `reported_cost`. A response that reports an error, on its first
    /// choice or beside its choices, fails with it as a stream reporting it
    /// does, classified against the provider's `overflow_markers`; one
    /// whose choice finished for [`model::STREAM_FAILURE_REASON`] without
    /// an error fails as [`TransportError::unexplained_failure`] describes.
    /// Either failure carries the usage the response reported.
    fn into_completion(
        self,
        reported_cost: bool,
        overflow_markers: &[String],
    ) -> Result<Result<ChatCompletion, Box<model::CompletionMetadata>>, TransportError> {
        let Self {
            choices,
            error,
            id,
            model: response_model,
            system_fingerprint,
            usage,
        } = self;
        let usage = usage.map(|usage| usage.into_usage(reported_cost));
        let mut choice = choices.into_iter().next();
        let on_choice = choice.as_mut().and_then(|choice| choice.error.take());
        let reported = [on_choice, error]
            .into_iter()
            .flatten()
            .find_map(ChunkError::reported);
        if let Some(error) = reported {
            return Err(error.into_transport_error(overflow_markers, usage));
        }
        let metadata = |finish_reason: String| {
            model::CompletionMetadata::new(finish_reason)
                .with_response_id(id)
                .with_response_model(response_model)
                .with_system_fingerprint(system_fingerprint)
                .with_usage(usage)
        };
        let Some(choice) = choice else {
            return Ok(Err(Box::new(metadata(
                model::STREAM_FAILURE_REASON.to_string(),
            ))));
        };
        if choice.finish_reason == model::STREAM_FAILURE_REASON {
            return Err(TransportError::unexplained_failure(usage));
        }

        Ok(Ok(ChatCompletion {
            content: choice.message.content,
            metadata: metadata(choice.finish_reason),
            native_finish_reason: choice.native_finish_reason,
            reasoning_content: reported_reasoning(
                choice.message.reasoning_content,
                choice.message.reasoning,
            ),
            reasoning_details: choice.message.reasoning_details.unwrap_or_default(),
            tool_calls: choice.message.tool_calls.unwrap_or_default(),
        }))
    }
}

/// One chunk of a streamed completion.
#[derive(Deserialize)]
struct ChatCompletionChunk {
    #[serde(default, deserialize_with = "deserialize_optional")]
    choices: Option<Vec<ChunkChoice>>,
    #[serde(default, deserialize_with = "deserialize_optional")]
    error: Option<ChunkError>,
    #[serde(default, deserialize_with = "deserialize_optional")]
    id: Option<String>,
    #[serde(default, deserialize_with = "deserialize_optional")]
    model: Option<String>,
    #[serde(default, deserialize_with = "deserialize_optional")]
    system_fingerprint: Option<String>,
    #[serde(default, deserialize_with = "deserialize_optional")]
    usage: Option<ChatCompletionUsage>,
}

/// A failure a provider reported inside a response it answered with `200`:
/// on a chunk of its stream, on a choice, or beside the choices of one JSON
/// body.
#[derive(Deserialize)]
struct ChunkError {
    /// Error code: a name, or a number such as the HTTP status a gateway
    /// would have answered with.
    #[serde(default)]
    code: Value,
    #[serde(default, deserialize_with = "deserialize_optional", rename = "type")]
    kind: Option<String>,
    #[serde(default, deserialize_with = "deserialize_optional")]
    message: Option<String>,
}

impl ChunkError {
    /// Returns this failure when it says anything: an `error` that carries
    /// no code, type, or message, such as an empty object some servers send
    /// with every response, reports none, wherever it is read.
    fn reported(self) -> Option<Self> {
        let coded = matches!(self.code, Value::String(_) | Value::Number(_));

        (coded || self.kind.is_some() || self.message.is_some()).then_some(self)
    }

    /// Returns this failure with the `usage` reported for its response and
    /// the HTTP status its code, or without a code its type, stands for
    /// when that names a transient failure, so it is retried and classified
    /// as that status is; one carrying a shared or one of the provider's
    /// `overflow_markers` stays a context-window overflow.
    fn into_transport_error(
        self,
        overflow_markers: &[String],
        usage: Option<model::CompletionUsage>,
    ) -> TransportError {
        let code = match self.code {
            Value::String(code) => Some(code),
            Value::Number(code) => Some(code.to_string()),
            _ => None,
        };
        let description = http::stream_failure_description(
            code.as_deref(),
            self.kind.as_deref(),
            self.message.as_deref(),
        );
        let status = if http::has_context_overflow_marker(&description, overflow_markers) {
            None
        } else {
            http::stream_failure_status(code.as_deref(), self.kind.as_deref())
        };

        TransportError::StreamFailed {
            code,
            kind: self.kind,
            message: self.message,
            status,
            usage: usage.map(Box::new),
        }
    }
}

#[derive(Deserialize)]
struct ChunkChoice {
    #[serde(default, deserialize_with = "deserialize_optional")]
    delta: Option<ChunkDelta>,
    /// Failure that ended the choice, when the provider reports it here
    /// instead of on the chunk.
    #[serde(default, deserialize_with = "deserialize_optional")]
    error: Option<ChunkError>,
    #[serde(default, deserialize_with = "deserialize_optional")]
    finish_reason: Option<String>,
    #[serde(default)]
    index: u64,
    #[serde(default, deserialize_with = "deserialize_optional")]
    native_finish_reason: Option<String>,
    #[serde(default, deserialize_with = "deserialize_optional")]
    usage: Option<ChatCompletionUsage>,
}

#[derive(Deserialize)]
struct ChunkDelta {
    #[serde(default, deserialize_with = "deserialize_optional")]
    content: Option<String>,
    /// Reasoning as some gateways name it; one sending another shape, such
    /// as an object, reads as absent.
    #[serde(default, deserialize_with = "deserialize_optional")]
    reasoning: Option<String>,
    #[serde(default, deserialize_with = "deserialize_optional")]
    reasoning_content: Option<String>,
    /// Fragments of the message's reasoning state; one sent in another
    /// shape than an array reads as absent.
    #[serde(default, deserialize_with = "deserialize_optional")]
    reasoning_details: Option<Vec<Value>>,
    #[serde(default, deserialize_with = "deserialize_optional")]
    tool_calls: Option<Vec<ChunkToolCall>>,
}

#[derive(Deserialize)]
struct ChunkToolCall {
    #[serde(default, deserialize_with = "deserialize_optional")]
    extra_content: Option<ExtraContent>,
    #[serde(default, deserialize_with = "deserialize_optional")]
    function: Option<ChunkFunction>,
    #[serde(default, deserialize_with = "deserialize_optional")]
    id: Option<String>,
    #[serde(default)]
    index: u64,
    #[serde(default, deserialize_with = "deserialize_optional", rename = "type")]
    kind: Option<String>,
}

#[derive(Default, Deserialize)]
struct ChunkFunction {
    #[serde(default, deserialize_with = "deserialize_optional")]
    arguments: Option<String>,
    #[serde(default, deserialize_with = "deserialize_optional")]
    name: Option<String>,
}

#[derive(Deserialize)]
struct ChatCompletionChoice {
    /// Failure that ended the choice, as gateways such as `OpenRouter`
    /// report it beside the partial message.
    #[serde(default, deserialize_with = "deserialize_optional")]
    error: Option<ChunkError>,
    finish_reason: String,
    message: ChatCompletionMessage,
    #[serde(default, deserialize_with = "deserialize_optional")]
    native_finish_reason: Option<String>,
}

#[derive(Deserialize)]
struct ChatCompletionMessage {
    content: Option<String>,
    /// Reasoning as some gateways name it; one sending another shape, such
    /// as an object, reads as absent.
    #[serde(default, deserialize_with = "deserialize_optional")]
    reasoning: Option<String>,
    #[serde(default)]
    reasoning_content: Option<String>,
    /// Reasoning state the provider expects back on this message; one sent
    /// in another shape than an array reads as absent.
    #[serde(default, deserialize_with = "deserialize_optional")]
    reasoning_details: Option<Vec<Value>>,
    #[serde(default)]
    tool_calls: Option<Vec<ChatCompletionToolCall>>,
}

#[derive(Deserialize)]
struct ChatCompletionUsage {
    #[serde(default, deserialize_with = "deserialize_optional")]
    completion_tokens: Option<u64>,
    #[serde(default, deserialize_with = "deserialize_optional")]
    completion_tokens_details: Option<CompletionTokenDetails>,
    /// Amount the endpoint charged for the response in US dollars, as
    /// gateways such as `OpenRouter` report it; kept as sent, so a server
    /// using the field otherwise still parses.
    #[serde(default)]
    cost: Value,
    /// Whether the request was billed to the user's own provider key, as a
    /// gateway reports beside `cost`; kept as sent, like `cost`.
    #[serde(default)]
    is_byok: Value,
    #[serde(default, deserialize_with = "deserialize_optional")]
    prompt_cache_hit_tokens: Option<u64>,
    #[serde(default, deserialize_with = "deserialize_optional")]
    prompt_cache_miss_tokens: Option<u64>,
    #[serde(default, deserialize_with = "deserialize_optional")]
    prompt_tokens: Option<u64>,
    #[serde(default, deserialize_with = "deserialize_optional")]
    prompt_tokens_details: Option<PromptTokenDetails>,
    #[serde(default, deserialize_with = "deserialize_optional")]
    total_tokens: Option<u64>,
}

impl ChatCompletionUsage {
    /// Converts this usage, with its cost only when the provider
    /// specification reads a `reported_cost`
    /// ([`ProviderSpec::with_reported_cost`]); otherwise the usage carries
    /// none, whatever the endpoint sent.
    fn into_usage(self, reported_cost: bool) -> model::CompletionUsage {
        let cost_micro_usd = reported_cost.then(|| self.cost_micro_usd()).flatten();

        model::CompletionUsage::from(self).with_cost_micro_usd(cost_micro_usd)
    }

    /// Returns the reported `cost` in micro-USD, as [`Self::micro_usd`]
    /// converts its decimal text. `None` for a cost that is absent,
    /// negative, or not a number, and for a request billed to the user's
    /// own provider key (`is_byok`): its `cost` is only the gateway's
    /// charge, without what the provider bills directly, so it would
    /// understate the request.
    fn cost_micro_usd(&self) -> Option<u64> {
        if self.is_byok == Value::Bool(true) {
            return None;
        }
        let Value::Number(cost) = &self.cost else {
            return None;
        };

        Self::micro_usd(&cost.to_string())
    }

    /// Converts the decimal `text` of a JSON number of US dollars into
    /// micro-USD without floating-point arithmetic, however many digits it
    /// has: rounded to the nearest micro-USD, halves up, so a charge below
    /// half a micro-USD is zero, and saturating at `u64::MAX` micro-USD.
    /// `None` for a negative number.
    fn micro_usd(text: &str) -> Option<u64> {
        /// Decimal places of a micro-USD in a US dollar.
        const MICRO_USD_SCALE: i128 = 6;
        /// Decimal digits of `u64::MAX`; a longer amount saturates.
        const MAX_DIGITS: i128 = 20;

        let (mantissa, exponent) = text.split_once(['e', 'E']).unwrap_or((text, "0"));
        // An exponent beyond `i64` saturates at the bound of its sign.
        let bound = if exponent.starts_with('-') {
            i64::MIN
        } else {
            i64::MAX
        };
        let exponent = i128::from(exponent.parse::<i64>().unwrap_or(bound));
        let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
        let digits = format!("{whole}{fraction}");
        // A sign is no digit, so a negative cost is none.
        if !digits.bytes().all(|digit| digit.is_ascii_digit()) {
            return None;
        }
        let length = |digits: &str| i128::try_from(digits.len()).unwrap_or(i128::MAX);
        let significant = digits.trim_start_matches('0');
        // How many of the significant digits, padded with zeros past their
        // end, make up the whole micro-USD; the digit after them rounds.
        let kept = length(significant)
            .saturating_add(exponent)
            .saturating_add(MICRO_USD_SCALE)
            .saturating_sub(length(fraction));
        if significant.is_empty() || kept < 0 {
            return Some(0);
        }
        if kept > MAX_DIGITS {
            return Some(u64::MAX);
        }
        let kept = usize::try_from(kept).ok()?;
        let whole_micro_usd = significant
            .chars()
            .chain(std::iter::repeat('0'))
            .take(kept)
            .collect::<String>();
        let rounds_up = significant
            .as_bytes()
            .get(kept)
            .is_some_and(|digit| *digit >= b'5');
        let micro_usd = whole_micro_usd
            .parse::<u128>()
            .unwrap_or(0)
            .saturating_add(u128::from(rounds_up));

        Some(u64::try_from(micro_usd).unwrap_or(u64::MAX))
    }
}

impl From<ChatCompletionUsage> for model::CompletionUsage {
    /// Converts the token counts; [`ChatCompletionUsage::into_usage`] adds
    /// a reported cost.
    fn from(usage: ChatCompletionUsage) -> Self {
        Self::default()
            .with_cache_hit_tokens(usage.prompt_cache_hit_tokens.or_else(|| {
                usage
                    .prompt_tokens_details
                    .as_ref()
                    .and_then(|details| details.cached_tokens)
            }))
            .with_cache_miss_tokens(usage.prompt_cache_miss_tokens)
            .with_input_tokens(usage.prompt_tokens)
            .with_output_tokens(usage.completion_tokens)
            .with_reasoning_tokens(
                usage
                    .completion_tokens_details
                    .and_then(|details| details.reasoning_tokens),
            )
            .with_total_tokens(usage.total_tokens)
    }
}

#[derive(Deserialize)]
struct CompletionTokenDetails {
    #[serde(default, deserialize_with = "deserialize_optional")]
    reasoning_tokens: Option<u64>,
}

#[derive(Deserialize)]
struct PromptTokenDetails {
    #[serde(default, deserialize_with = "deserialize_optional")]
    cached_tokens: Option<u64>,
}

/// Provider fields a tool call carries beside the standard ones, as Gemini's
/// `OpenAI`-compatible endpoint sends and takes back its thought signature:
/// `"extra_content": {"google": {"thought_signature": "..."}}`, on a
/// response's call, on a streamed call fragment, and on a replayed call.
/// Fields of another shape read as absent.
#[derive(Deserialize, Serialize)]
struct ExtraContent {
    #[serde(default, deserialize_with = "deserialize_optional")]
    google: Option<GoogleExtraContent>,
}

impl ExtraContent {
    /// Returns the fields carrying the thought signature `value`.
    fn carrying(value: &str) -> Self {
        Self {
            google: Some(GoogleExtraContent {
                thought_signature: Some(value.to_string()),
            }),
        }
    }

    /// Returns the thought signature these fields carry, if any.
    fn thought_signature(self) -> Option<String> {
        self.google.and_then(|google| google.thought_signature)
    }
}

#[derive(Deserialize, Serialize)]
struct GoogleExtraContent {
    #[serde(default, deserialize_with = "deserialize_optional")]
    thought_signature: Option<String>,
}

#[derive(Deserialize)]
struct ChatCompletionToolCall {
    #[serde(default, deserialize_with = "deserialize_optional")]
    extra_content: Option<ExtraContent>,
    #[serde(default)]
    function: Value,
    id: String,
    #[serde(rename = "type")]
    kind: String,
}

impl ChatCompletionToolCall {
    /// Returns the nonempty thought signature this call carries, if any.
    fn thought_signature(&self) -> Option<&str> {
        self.extra_content
            .as_ref()
            .and_then(|extra| extra.google.as_ref())
            .and_then(|google| google.thought_signature.as_deref())
            .filter(|signature| !signature.is_empty())
    }

    /// Returns whether this is a call to [`OUTPUT_TOOL_NAME`].
    fn answers(&self) -> bool {
        self.function.get("name").and_then(Value::as_str) == Some(OUTPUT_TOOL_NAME)
    }

    /// Returns the call's arguments as JSON text: the string the protocol
    /// sends, or the serialized value of a server that sends an object.
    fn arguments(&self) -> String {
        match self.function.get("arguments") {
            Some(Value::String(arguments)) => arguments.clone(),
            arguments => arguments.unwrap_or(&Value::Null).to_string(),
        }
    }
}

#[derive(Deserialize)]
struct ChatCompletionFunctionCall {
    arguments: String,
    name: String,
}

#[cfg(test)]
#[path = "chat_completion_test.rs"]
mod tests;
