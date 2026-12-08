//! Wire types of the unstable `serve` protocol.
//!
//! Requests are parsed in two steps: [`Envelope::parse`] checks the
//! JSON-RPC 2.0 envelope, and [`Call::parse`] decodes the method's
//! parameters, so each failure maps to its JSON-RPC error code. Every
//! message the server writes is a [`Response`], an [`ErrorResponse`], a
//! [`Notification`], or a [`ServerRequest`], which the client answers;
//! [`Answer::parse`] reads those answers, and [`AnswerBody`] decodes each
//! as the request it answers expects.
//!
//! A message without `id` is a client notification: the server executes it
//! like a request but never answers it, not even with an error.

use std::borrow::Cow;
use std::num::{NonZeroU32, NonZeroU64};
use std::path::PathBuf;
use std::time::Duration;

use ag_harness::event::{RunEvent, RunId};
use ag_harness::tool::{ToolDefinition, ToolDefinitionError};
use ag_harness::{
    ApprovalRequest, Decision, ErrorKind, GenerationParams, LimitKind, OutputMode, OutputSchema,
    OutputSchemaError, RunLimits, TurnRange, TurnRecord, UsageTotals,
};
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// JSON Schema of every protocol message, as committed beside the crate and
/// printed by `serve --print-schema`.
pub(crate) const PROTOCOL_SCHEMA: &str = include_str!("../../schema/serve_protocol.json");

/// Version of the protocol, which `initialize` reports. Raise it with every
/// change a client written for the previous version could misread; the
/// `initialize` request and its `protocol_version` field never change, so
/// every client can read the version.
pub(crate) const PROTOCOL_VERSION: u32 = 1;

/// JSON-RPC code of a line that is not valid JSON.
pub(crate) const PARSE_ERROR: i64 = -32_700;
/// JSON-RPC code of a message that is not a valid request.
pub(crate) const INVALID_REQUEST: i64 = -32_600;
/// JSON-RPC code of an unknown method.
pub(crate) const METHOD_NOT_FOUND: i64 = -32_601;
/// JSON-RPC code of parameters that do not match the method.
pub(crate) const INVALID_PARAMS: i64 = -32_602;
/// JSON-RPC code of a harness or session failure, classified by
/// [`ErrorData`].
pub(crate) const SERVER_ERROR: i64 = -32_000;
/// JSON-RPC code of a request sent before `initialize`.
pub(crate) const NOT_INITIALIZED: i64 = -32_002;

/// The JSON-RPC version marker, always `"2.0"`.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub(crate) enum JsonRpcVersion {
    /// JSON-RPC 2.0.
    #[serde(rename = "2.0")]
    V2,
}

/// Identifier a client gives a request, echoed by its response: an integer
/// or a string.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(transparent)]
pub(crate) struct RequestId(Value);

impl JsonSchema for RequestId {
    fn schema_name() -> Cow<'static, str> {
        "RequestId".into()
    }

    fn json_schema(_generator: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "description": "Identifier a client gives a request, echoed by its response: an \
                            integer or a string.",
            "type": ["integer", "string"]
        })
    }
}

/// A request line whose JSON-RPC envelope is valid.
#[derive(Debug, PartialEq)]
pub(crate) struct Envelope {
    /// Request identifier, or `None` for a client notification.
    pub(crate) id: Option<RequestId>,
    /// Method name.
    pub(crate) method: String,
    /// Method parameters; an empty object when the client sent none.
    pub(crate) params: Value,
}

impl Envelope {
    /// Checks the JSON-RPC 2.0 envelope of `message`.
    ///
    /// # Errors
    /// Returns an [`INVALID_REQUEST`] error, with the request's identifier
    /// when it is valid, for a message that is not a request object.
    pub(crate) fn parse(message: Value) -> Result<Self, ErrorResponse> {
        let Value::Object(mut fields) = message else {
            return Err(ErrorResponse::invalid_request(
                None,
                "message is not an object",
            ));
        };
        let id = match fields.remove("id") {
            None => None,
            Some(Value::String(id)) => Some(RequestId(Value::String(id))),
            Some(Value::Number(id)) if id.is_i64() || id.is_u64() => {
                Some(RequestId(Value::Number(id)))
            }
            Some(_) => {
                return Err(ErrorResponse::invalid_request(
                    None,
                    "`id` must be an integer or a string",
                ));
            }
        };
        if fields.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
            return Err(ErrorResponse::invalid_request(
                id,
                "`jsonrpc` must be \"2.0\"",
            ));
        }
        let Some(Value::String(method)) = fields.remove("method") else {
            return Err(ErrorResponse::invalid_request(
                id,
                "`method` must be a string",
            ));
        };
        let params = match fields.remove("params") {
            None => Value::Object(Map::new()),
            Some(params @ Value::Object(_)) => params,
            Some(_) => {
                return Err(ErrorResponse::invalid_request(
                    id,
                    "`params` must be an object",
                ));
            }
        };

        Ok(Self { id, method, params })
    }
}

/// A request's method with its decoded parameters.
///
/// On the wire, a request object carries `method` and `params` beside
/// `jsonrpc` and `id`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(tag = "method", content = "params")]
pub(crate) enum Call {
    /// Reports the protocol version and the server's features. Every other
    /// method except `shutdown` fails until the client sent it; a client
    /// checks `protocol_version` before relying on any other method.
    #[serde(rename = "initialize")]
    Initialize(InitializeParams),
    /// Creates a durable session and opens it on this server.
    #[serde(rename = "session/create")]
    SessionCreate(SessionCreateParams),
    /// Opens an existing session on this server.
    #[serde(rename = "session/resume")]
    SessionResume(SessionResumeParams),
    /// Starts a run in an open session and returns its identifier at once;
    /// its events follow as `run/event` notifications.
    #[serde(rename = "run/start")]
    RunStart(RunStartParams),
    /// Cancels a run this server started; a run that already finished is
    /// left as it is.
    #[serde(rename = "run/cancel")]
    RunCancel(RunCancelParams),
    /// Reads settled turns of an open session.
    #[serde(rename = "session/transcript")]
    SessionTranscript(SessionTranscriptParams),
    /// Sums the tokens and cost of an open session's settled turns.
    #[serde(rename = "session/usage")]
    SessionUsage(SessionParams),
    /// Cancels every run in flight, waits for their last events, answers,
    /// and exits.
    #[serde(rename = "shutdown")]
    Shutdown(ShutdownParams),
}

impl Call {
    /// Every method name the server answers.
    pub(crate) const METHODS: [&str; 8] = [
        "initialize",
        "session/create",
        "session/resume",
        "run/start",
        "run/cancel",
        "session/transcript",
        "session/usage",
        "shutdown",
    ];

    /// Decodes `params` for `method`.
    ///
    /// # Errors
    /// Returns a [`METHOD_NOT_FOUND`] error for an unknown method and an
    /// [`INVALID_PARAMS`] error for parameters the method does not accept.
    pub(crate) fn parse(method: &str, params: Value) -> Result<Self, ErrorObject> {
        if !Self::METHODS.contains(&method) {
            return Err(ErrorObject::new(
                METHOD_NOT_FOUND,
                format!("unknown method `{method}`"),
            ));
        }
        let call = Value::Object(Map::from_iter([
            ("method".to_string(), Value::String(method.to_string())),
            ("params".to_string(), params),
        ]));

        serde_json::from_value(call).map_err(|error| {
            ErrorObject::new(
                INVALID_PARAMS,
                format!("invalid `{method}` params: {error}"),
            )
        })
    }
}

/// Parameters of `initialize`: none. Unknown parameters are ignored, so a
/// client written for any protocol version can send the request.
#[derive(Debug, Deserialize, JsonSchema)]
pub(crate) struct InitializeParams {}

/// Parameters of `session/create`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct SessionCreateParams {
    /// Model the session runs.
    pub(crate) model: ModelChoice,
    /// Default form of each run's final answer.
    pub(crate) output: OutputChoice,
    /// Session identifier; a random one is generated when omitted.
    #[serde(default)]
    pub(crate) session: Option<String>,
    /// Where the session is stored; in this server's memory when omitted.
    #[serde(default)]
    pub(crate) store: StoreChoice,
    /// System prompt restored with the session.
    #[serde(default)]
    pub(crate) system_prompt: Option<String>,
    /// Tools the client runs, offered in every run of the session beside
    /// the server's own; none when omitted. They are not stored with the
    /// session, so `session/resume` declares them again.
    #[serde(default)]
    pub(crate) tools: Vec<ClientTool>,
}

/// Parameters of `session/resume`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct SessionResumeParams {
    /// Model the session was created with; read from a SQLite store when
    /// omitted. A model that differs from the stored one is rejected.
    #[serde(default)]
    pub(crate) model: Option<ModelChoice>,
    /// Session identifier.
    pub(crate) session: String,
    /// Where the session is stored; in this server's memory when omitted.
    #[serde(default)]
    pub(crate) store: StoreChoice,
    /// Tools the client runs, offered in every run of the session beside
    /// the server's own; none when omitted.
    #[serde(default)]
    pub(crate) tools: Vec<ClientTool>,
}

/// Parameters of `run/start`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct RunStartParams {
    /// Provider generation settings for the run's model requests.
    #[serde(default)]
    pub(crate) generation: GenerationChoice,
    /// Text input of the run.
    pub(crate) input: String,
    /// Host instructions for this run only.
    #[serde(default)]
    pub(crate) instructions: Option<String>,
    /// Bounds on what the run may spend.
    #[serde(default)]
    pub(crate) limits: LimitsChoice,
    /// Form of this run's final answer instead of the session default.
    #[serde(default)]
    pub(crate) output: Option<OutputChoice>,
    /// Identifier of an open session.
    pub(crate) session: String,
    /// Tools the client runs in this run instead of the session's; the
    /// server's own tools stay offered. An empty list offers no client
    /// tools.
    #[serde(default)]
    pub(crate) tools: Option<Vec<ClientTool>>,
}

/// Parameters of `run/cancel`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct RunCancelParams {
    /// Identifier `run/start` returned.
    pub(crate) run: RunId,
}

/// Parameters of `session/transcript`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct SessionTranscriptParams {
    /// Which settled turns to return; every one when omitted.
    #[serde(default = "SessionTranscriptParams::all_turns")]
    pub(crate) range: TurnRange,
    /// Identifier of an open session.
    pub(crate) session: String,
}

impl SessionTranscriptParams {
    fn all_turns() -> TurnRange {
        TurnRange::All
    }
}

/// Parameters naming one open session.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct SessionParams {
    /// Identifier of an open session.
    pub(crate) session: String,
}

/// Parameters of `shutdown`: none.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ShutdownParams {}

/// Model a session runs: a model catalog role or identifier, as
/// `{"role": "smart"}` or `{"id": "openai/gpt-6-luna"}`.
///
/// An identifier missing from the catalog that names a known provider as
/// `provider/model` runs that provider's model.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum ModelChoice {
    /// A catalog identifier, or `provider/model`.
    Id(String),
    /// The first catalog candidate of this role, such as `smart`, `fast`,
    /// or `cheap`.
    Role(String),
}

/// Form of a run's final answer.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum OutputChoice {
    /// A JSON value validated against `schema`.
    Json {
        /// JSON Schema of the answer.
        schema: Value,
    },
    /// Plain assistant text.
    Text,
}

impl OutputChoice {
    /// Converts to the harness output mode.
    ///
    /// # Errors
    /// Returns the schema's rejection when it is not a usable JSON Schema.
    pub(crate) fn into_mode(self) -> Result<OutputMode, OutputSchemaError> {
        match self {
            Self::Json { schema } => Ok(OutputMode::Json(OutputSchema::new(schema)?)),
            Self::Text => Ok(OutputMode::Text),
        }
    }
}

/// A tool the client defines and runs. Each call the model makes to it
/// follows the run's `tool_call_requested` event as a `tool/call` server
/// request, and the client's answer is the call's result.
#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ClientTool {
    /// What the tool does, sent to the model.
    pub(crate) description: String,
    /// Function name: 1 to 64 ASCII letters, digits, `_`, or `-`, unique
    /// among the run's tools and none of `read`, `write`, or `bash`.
    pub(crate) name: String,
    /// JSON Schema of the call's arguments, an object schema with
    /// `"type": "object"`, sent to the model as given. The server does not
    /// validate arguments against it.
    pub(crate) parameters: Value,
}

impl ClientTool {
    /// Converts to the definition advertised to the model.
    ///
    /// # Errors
    /// Returns the rejection of a name providers cannot replay or of
    /// parameters that are not an object schema.
    pub(crate) fn into_definition(self) -> Result<ToolDefinition, ToolDefinitionError> {
        ToolDefinition::new(self.name, self.description, self.parameters)
    }
}

/// Where a session is stored.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum StoreChoice {
    /// In this server's memory; sessions end with the server.
    #[default]
    Memory,
    /// In the SQLite database at `path`, created when missing.
    Sqlite {
        /// Database file.
        path: PathBuf,
    },
}

/// Provider generation settings; every unset one keeps the provider default.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct GenerationChoice {
    /// Upper bound on the tokens each model request generates.
    #[serde(default)]
    pub(crate) max_output_tokens: Option<NonZeroU32>,
}

impl From<GenerationChoice> for GenerationParams {
    fn from(choice: GenerationChoice) -> Self {
        let generation = Self::default();

        match choice.max_output_tokens {
            Some(tokens) => generation.with_max_output_tokens(tokens),
            None => generation,
        }
    }
}

/// Bounds on what one run may spend; every unset limit is unlimited.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct LimitsChoice {
    /// Model requests the run may send.
    #[serde(default, rename = "max_model_requests")]
    pub(crate) model_requests: Option<NonZeroU32>,
    /// Tool calls the model may request.
    #[serde(default, rename = "max_tool_calls")]
    pub(crate) tool_calls: Option<NonZeroU32>,
    /// Input plus output tokens of the run's model requests.
    #[serde(default, rename = "max_total_tokens")]
    pub(crate) total_tokens: Option<NonZeroU64>,
    /// Wall-clock milliseconds from the start of the run's turn.
    #[serde(default, rename = "max_wall_time_ms")]
    pub(crate) wall_time_ms: Option<NonZeroU64>,
}

impl From<LimitsChoice> for RunLimits {
    fn from(choice: LimitsChoice) -> Self {
        let mut limits = Self::default();
        if let Some(requests) = choice.model_requests {
            limits = limits.with_max_model_requests(requests);
        }
        if let Some(tool_calls) = choice.tool_calls {
            limits = limits.with_max_tool_calls(tool_calls);
        }
        if let Some(tokens) = choice.total_tokens {
            limits = limits.with_max_total_tokens(tokens);
        }
        if let Some(millis) = choice.wall_time_ms {
            limits = limits.with_max_wall_time(Duration::from_millis(millis.get()));
        }

        limits
    }
}

/// Result of a successful request: one closed object per method, so no
/// result shape validates as another.
#[derive(Debug, JsonSchema, Serialize)]
#[serde(untagged)]
pub(crate) enum MethodResult {
    /// `initialize`.
    Initialized(Initialized),
    /// `session/create` and `session/resume`.
    SessionOpened(SessionOpened),
    /// `run/start`.
    RunStarted(RunStarted),
    /// `session/transcript`.
    Transcript(Transcript),
    /// `session/usage`.
    Usage(SessionUsage),
    /// `run/cancel` and `shutdown`.
    Empty(Empty),
}

/// Result of `initialize`: the protocol this server speaks and what it
/// offers.
#[derive(Debug, JsonSchema, Serialize)]
#[schemars(deny_unknown_fields)]
pub(crate) struct Initialized {
    /// Optional capabilities of this server.
    pub(crate) features: Features,
    /// Version of the protocol; a client that was not written for it
    /// should stop instead of guessing at message shapes.
    pub(crate) protocol_version: u32,
    /// Version of the `ag-harness` executable, for diagnostics only.
    pub(crate) server_version: String,
}

/// Optional capabilities of a server, which depend on how it was started.
#[derive(Debug, JsonSchema, Serialize)]
#[schemars(deny_unknown_fields)]
pub(crate) struct Features {
    /// Names of the tools every run offers, in order: none without
    /// `--read-dir`, `read` with it, and `write` with `--allow-write`,
    /// whose calls each send an `approval/decide` request.
    pub(crate) tools: Vec<String>,
}

/// Result of `session/create` and `session/resume`: the opened session.
#[derive(Debug, JsonSchema, Serialize)]
#[schemars(deny_unknown_fields)]
pub(crate) struct SessionOpened {
    /// Identifier of the open session.
    pub(crate) session: String,
}

/// Result of `run/start`: the started run, whose events follow as
/// `run/event` notifications.
#[derive(Debug, JsonSchema, Serialize)]
#[schemars(deny_unknown_fields)]
pub(crate) struct RunStarted {
    /// Identifier every event of the run carries.
    pub(crate) run: RunId,
}

/// Result of `session/transcript`: the selected settled turns, oldest
/// first.
#[derive(Debug, JsonSchema, Serialize)]
#[schemars(deny_unknown_fields)]
pub(crate) struct Transcript {
    /// Settled turns.
    pub(crate) turns: Vec<TurnRecord>,
}

/// Result of `session/usage`: summed tokens and cost of the settled turns.
#[derive(Debug, Serialize)]
#[serde(transparent)]
pub(crate) struct SessionUsage(pub(crate) UsageTotals);

impl JsonSchema for SessionUsage {
    fn schema_name() -> Cow<'static, str> {
        "SessionUsage".into()
    }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        let mut schema = UsageTotals::json_schema(generator);
        schema.insert(
            "description".to_string(),
            Value::String(
                "Result of `session/usage`: summed tokens and cost of the settled turns."
                    .to_string(),
            ),
        );
        schema.insert("additionalProperties".to_string(), Value::Bool(false));

        schema
    }
}

/// Result of `run/cancel` and `shutdown`: an empty object.
#[derive(Debug, JsonSchema, Serialize)]
#[schemars(deny_unknown_fields)]
pub(crate) struct Empty {}

/// Successful response to a request.
#[derive(Debug, JsonSchema, Serialize)]
pub(crate) struct Response {
    /// Identifier of the request.
    pub(crate) id: RequestId,
    /// JSON-RPC version.
    pub(crate) jsonrpc: JsonRpcVersion,
    /// Method result.
    pub(crate) result: MethodResult,
}

impl Response {
    /// Answers request `id` with `result`.
    pub(crate) fn new(id: RequestId, result: MethodResult) -> Self {
        Self {
            id,
            jsonrpc: JsonRpcVersion::V2,
            result,
        }
    }
}

/// Failed response to a request, or to a line that was not one.
#[derive(Debug, JsonSchema, PartialEq, Serialize)]
pub(crate) struct ErrorResponse {
    /// What failed.
    pub(crate) error: ErrorObject,
    /// Identifier of the request, or `null` when it could not be read.
    pub(crate) id: Option<RequestId>,
    /// JSON-RPC version.
    pub(crate) jsonrpc: JsonRpcVersion,
}

impl ErrorResponse {
    /// Answers request `id`, or an unreadable line, with `error`.
    pub(crate) fn new(id: Option<RequestId>, error: ErrorObject) -> Self {
        Self {
            error,
            id,
            jsonrpc: JsonRpcVersion::V2,
        }
    }

    /// Rejects a message that is not a valid request.
    fn invalid_request(id: Option<RequestId>, reason: &str) -> Self {
        Self::new(
            id,
            ErrorObject::new(INVALID_REQUEST, format!("invalid request: {reason}")),
        )
    }
}

/// JSON-RPC error object.
#[derive(Debug, JsonSchema, PartialEq, Serialize)]
pub(crate) struct ErrorObject {
    /// JSON-RPC error code: `-32700` for unreadable JSON, `-32600` for an
    /// invalid request, `-32601` for an unknown method, `-32602` for
    /// invalid parameters, `-32002` for a request sent before `initialize`,
    /// and `-32000` for a harness failure.
    pub(crate) code: i64,
    /// Classification of a `-32000` harness failure.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) data: Option<ErrorData>,
    /// Bounded failure description.
    pub(crate) message: String,
}

impl ErrorObject {
    /// Describes a protocol failure without classification.
    pub(crate) fn new(code: i64, message: String) -> Self {
        Self {
            code,
            data: None,
            message,
        }
    }
}

/// Classification of a harness failure.
#[derive(Debug, JsonSchema, PartialEq, Serialize)]
pub(crate) struct ErrorData {
    /// Failure classification, by its stable name.
    pub(crate) kind: ErrorKind,
    /// The run limit a `budget_exhausted` failure reached.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) limit: Option<LimitKind>,
    /// Whether retrying the same request later may succeed.
    pub(crate) retryable: bool,
}

impl ErrorData {
    /// Classifies a failure of `kind`.
    pub(crate) fn new(kind: ErrorKind, retryable: bool) -> Self {
        let limit = match kind {
            ErrorKind::BudgetExhausted(limit) => Some(limit),
            _ => None,
        };

        Self {
            kind,
            limit,
            retryable,
        }
    }
}

/// Server notification carrying one run event.
#[derive(Debug, JsonSchema, Serialize)]
pub(crate) struct Notification {
    /// JSON-RPC version.
    pub(crate) jsonrpc: JsonRpcVersion,
    /// Notification method.
    pub(crate) method: NotificationMethod,
    /// The event and the session of its run.
    pub(crate) params: RunEventParams,
}

impl Notification {
    /// Notifies `event` of a run in `session`.
    pub(crate) fn run_event(session: String, event: RunEvent) -> Self {
        Self {
            jsonrpc: JsonRpcVersion::V2,
            method: NotificationMethod::RunEvent,
            params: RunEventParams { event, session },
        }
    }
}

/// Method of a server notification.
#[derive(Clone, Copy, Debug, JsonSchema, Serialize)]
pub(crate) enum NotificationMethod {
    /// One event of a run, in order; the run's `completed` event is its
    /// last.
    #[serde(rename = "run/event")]
    RunEvent,
}

/// Parameters of a `run/event` notification.
#[derive(Debug, JsonSchema, Serialize)]
pub(crate) struct RunEventParams {
    /// The run event, as `ag-harness` streams it.
    pub(crate) event: RunEvent,
    /// Identifier of the run's session.
    pub(crate) session: String,
}

/// Server request the client answers with a response carrying the same
/// `id`: an [`ApprovalDecision`] for `approval/decide`, or a
/// [`ClientToolResult`] for `tool/call`, as its `result`. An error response
/// denies the call, or rejects it, with its message as the model's
/// feedback; a `result` of the wrong shape does too, and the server reports
/// it with a `-32602` error without `id`. An answer to a request no run
/// waits for any more is ignored.
#[derive(Debug, JsonSchema, Serialize)]
pub(crate) struct ServerRequest {
    /// The request's method and parameters.
    #[serde(flatten)]
    pub(crate) call: ServerCall,
    /// Identifier the client's answer must carry, unique within this
    /// server.
    pub(crate) id: RequestId,
    /// JSON-RPC version.
    pub(crate) jsonrpc: JsonRpcVersion,
}

impl ServerRequest {
    /// Sends `call` to the client under identifier `id`.
    pub(crate) fn new(id: String, call: ServerCall) -> Self {
        Self {
            call,
            id: RequestId(Value::String(id)),
            jsonrpc: JsonRpcVersion::V2,
        }
    }
}

/// A server request's method with its parameters.
#[derive(Debug, JsonSchema, Serialize)]
#[serde(tag = "method", content = "params")]
pub(crate) enum ServerCall {
    /// Asks the client to decide on a tool call that changes state; it
    /// follows the run's `approval_requested` event for the call. A run
    /// whose answer does not arrive within the server's approval timeout
    /// fails with `approval_timeout`.
    #[serde(rename = "approval/decide")]
    ApprovalDecide(ApprovalParams),
    /// Asks the client to run a call to one of its tools; it follows the
    /// run's `tool_call_requested` event for the call. The run waits for
    /// the answer until it ends; a cancelled run stops waiting, and its
    /// answer is ignored.
    #[serde(rename = "tool/call")]
    ToolCall(ToolCallParams),
}

/// Parameters of an `approval/decide` request.
#[derive(Debug, JsonSchema, Serialize)]
pub(crate) struct ApprovalParams {
    /// The call waiting for a decision, as the run's `approval_requested`
    /// event carries it.
    pub(crate) request: ApprovalRequest,
    /// Identifier of the run's session.
    pub(crate) session: String,
}

/// A client's decision on an `approval/decide` request, the `result` of
/// its answer.
#[derive(Debug, Deserialize, JsonSchema, PartialEq)]
#[serde(tag = "decision", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum ApprovalDecision {
    /// Runs the call with the model's arguments.
    // A struct variant, so serde rejects other fields as the schema states.
    Allow {},
    /// Runs the call with `arguments` instead, which must match the tool's
    /// parameters or the run fails as a tool failure.
    AllowWith {
        /// Replacement arguments, a JSON object.
        arguments: Value,
    },
    /// Does not run the call; the model receives `feedback` as its result.
    Deny {
        /// Why the call was denied, sent to the model.
        feedback: String,
    },
}

impl From<ApprovalDecision> for Decision {
    fn from(decision: ApprovalDecision) -> Self {
        match decision {
            ApprovalDecision::Allow {} => Self::Allow,
            ApprovalDecision::AllowWith { arguments } => Self::AllowWith(arguments),
            ApprovalDecision::Deny { feedback } => Self::Deny { feedback },
        }
    }
}

/// Parameters of a `tool/call` request.
#[derive(Debug, JsonSchema, Serialize)]
pub(crate) struct ToolCallParams {
    /// The call to run.
    pub(crate) call: ClientToolCall,
    /// Identifier of the run's session.
    pub(crate) session: String,
}

/// One call the model made to a client tool.
#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize)]
pub(crate) struct ClientToolCall {
    /// Arguments as the model sent them, a JSON object the server did not
    /// validate against the tool's parameters.
    pub(crate) arguments: Value,
    /// Provider identifier of the call, as the run's `tool_call_requested`
    /// event carries it.
    pub(crate) call_id: String,
    /// Identifier of the run that made the call.
    pub(crate) run: RunId,
    /// Name of the called tool.
    pub(crate) tool: String,
}

/// A client's result of a `tool/call` request, the `result` of its answer.
#[derive(Debug, Deserialize, JsonSchema, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ClientToolResult {
    /// Text the model receives as the call's result, such as a JSON
    /// object's text. A result over 64 KiB is dropped, and the model is
    /// told the call ran but its output was too large.
    pub(crate) content: String,
}

/// What a client tool call answers the model.
#[derive(Debug, PartialEq)]
pub(crate) enum ToolReply {
    /// The call ran; the model receives this result.
    Output(String),
    /// The call did not run; the model receives this feedback in an error
    /// result and may call the tool again.
    Rejected(String),
}

/// A client's answer to a server request.
#[derive(Debug, PartialEq)]
pub(crate) struct Answer {
    /// The answer's `result`, or the message of its `error`.
    pub(crate) body: AnswerBody,
    /// Identifier of the answered server request.
    pub(crate) id: Value,
}

/// What a client's answer carries.
#[derive(Debug, PartialEq)]
pub(crate) enum AnswerBody {
    /// An error answer, with its message when it has one.
    Error(Option<String>),
    /// A successful answer's `result`.
    Result(Value),
}

impl Answer {
    /// Reads `message` as an answer to a server request: a JSON-RPC 2.0
    /// object without `method` that carries `id` and exactly one of
    /// `result` and `error`. Returns `None` for any other message, which is
    /// read, and rejected, as a request.
    pub(crate) fn parse(message: &Value) -> Option<Self> {
        let fields = message.as_object()?;
        if fields.contains_key("method") || fields.get("jsonrpc")? != "2.0" {
            return None;
        }
        let id = fields.get("id")?.clone();
        let body = match (fields.get("result"), fields.get("error")) {
            (Some(result), None) => AnswerBody::Result(result.clone()),
            (None, Some(error)) => AnswerBody::Error(
                error
                    .get("message")
                    .and_then(Value::as_str)
                    .map(str::to_string),
            ),
            _ => return None,
        };

        Some(Self { body, id })
    }
}

impl AnswerBody {
    /// Reads the answer to an `approval/decide` request. An error answer
    /// denies the call with the error's message.
    ///
    /// # Errors
    /// Returns why a `result` is not an [`ApprovalDecision`].
    pub(crate) fn into_decision(self) -> Result<Decision, String> {
        match self {
            Self::Result(result) => serde_json::from_value::<ApprovalDecision>(result)
                .map(Decision::from)
                .map_err(|error| error.to_string()),
            Self::Error(message) => Ok(Decision::Deny {
                feedback: message.unwrap_or_else(|| "the client did not decide".to_string()),
            }),
        }
    }

    /// Reads the answer to a `tool/call` request. An error answer rejects
    /// the call with the error's message.
    ///
    /// # Errors
    /// Returns why a `result` is not a [`ClientToolResult`].
    pub(crate) fn into_tool_reply(self) -> Result<ToolReply, String> {
        match self {
            Self::Result(result) => serde_json::from_value::<ClientToolResult>(result)
                .map(|result| ToolReply::Output(result.content))
                .map_err(|error| error.to_string()),
            Self::Error(message) => {
                Ok(ToolReply::Rejected(message.unwrap_or_else(|| {
                    "the client did not run the call".to_string()
                })))
            }
        }
    }
}

/// Serializes `message` as one line of JSON, newline included.
///
/// # Errors
/// Returns the serialization failure, such as an event time before the
/// Unix epoch.
pub(crate) fn line(message: &impl Serialize) -> Result<String, serde_json::Error> {
    let mut line = serde_json::to_string(message)?;
    line.push('\n');

    Ok(line)
}

#[cfg(test)]
#[path = "protocol_test.rs"]
mod tests;
