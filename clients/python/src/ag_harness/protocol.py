# Generated from `apps/ag-harness-cli/schema/serve_protocol.json`; do not edit. Regenerate with:
#   AG_HARNESS_SERVE_SCHEMA_UPDATE=1 cargo test --locked -p ag-harness-cli --bin ag-harness serve::protocol::tests::committed
"""One line of the UNSTABLE `ag-harness serve` JSON-RPC 2.0 protocol: a client request or answer, or a server response, error response, `run/event` notification, or `approval/decide` or `tool/call` request. The protocol may change in any release."""

from __future__ import annotations

from typing import Any, Literal, NotRequired, TypedDict


class CallInitialize(TypedDict):
    """Reports the protocol version and the server's features. Every other
    method except `shutdown` fails until the client sent it; a client
    checks `protocol_version` before relying on any other method.
    """

    method: Literal["initialize"]
    params: NotRequired[InitializeParams]


class CallSessionCreate(TypedDict):
    """Creates a durable session and opens it on this server."""

    method: Literal["session/create"]
    params: SessionCreateParams


class CallSessionResume(TypedDict):
    """Opens an existing session on this server."""

    method: Literal["session/resume"]
    params: SessionResumeParams


class CallRunStart(TypedDict):
    """Starts a run in an open session and returns its identifier at once;
    its events follow as `run/event` notifications.
    """

    method: Literal["run/start"]
    params: RunStartParams


class CallRunCancel(TypedDict):
    """Cancels a run this server started; a run that already finished is
    left as it is.
    """

    method: Literal["run/cancel"]
    params: RunCancelParams


class CallSessionTranscript(TypedDict):
    """Reads settled turns of an open session."""

    method: Literal["session/transcript"]
    params: SessionTranscriptParams


class CallSessionUsage(TypedDict):
    """Sums the tokens and cost of an open session's settled turns."""

    method: Literal["session/usage"]
    params: SessionParams


class CallShutdown(TypedDict):
    """Cancels every run in flight, waits for their last events, answers,
    and exits.
    """

    method: Literal["shutdown"]
    params: NotRequired[ShutdownParams]


# A request's method with its decoded parameters.
#
# On the wire, a request object carries `method` and `params` beside
# `jsonrpc` and `id`.
type Call = (
    # Reports the protocol version and the server's features. Every other
    # method except `shutdown` fails until the client sent it; a client
    # checks `protocol_version` before relying on any other method.
    CallInitialize
    # Creates a durable session and opens it on this server.
    | CallSessionCreate
    # Opens an existing session on this server.
    | CallSessionResume
    # Starts a run in an open session and returns its identifier at once;
    # its events follow as `run/event` notifications.
    | CallRunStart
    # Cancels a run this server started; a run that already finished is
    # left as it is.
    | CallRunCancel
    # Reads settled turns of an open session.
    | CallSessionTranscript
    # Sums the tokens and cost of an open session's settled turns.
    | CallSessionUsage
    # Cancels every run in flight, waits for their last events, answers,
    # and exits.
    | CallShutdown
)


class InitializeParams(TypedDict):
    """Parameters of `initialize`: none. Unknown parameters are ignored, so a
    client written for any protocol version can send the request.
    """


class SessionCreateParams(TypedDict):
    """Parameters of `session/create`."""

    model: ModelChoice
    """Model the session runs."""

    output: OutputChoice
    """Default form of each run's final answer."""

    session: NotRequired[str | None]
    """Session identifier; a random one is generated when omitted."""

    store: NotRequired[StoreChoice]
    """Where the session is stored; in this server's memory when omitted."""

    system_prompt: NotRequired[str | None]
    """System prompt restored with the session."""

    tools: NotRequired[list[ClientTool]]
    """Tools the client runs, offered in every run of the session beside
    the server's own; none when omitted. They are not stored with the
    session, so `session/resume` declares them again.
    """


class ModelChoiceId(TypedDict):
    """A catalog identifier, or `provider/model`."""

    id: str


class ModelChoiceRole(TypedDict):
    """The first catalog candidate of this role, such as `smart`, `fast`,
    or `cheap`.
    """

    role: str


# Model a session runs: a model catalog role or identifier, as
# `{"role": "smart"}` or `{"id": "openai/gpt-6-luna"}`.
#
# An identifier missing from the catalog that names a known provider as
# `provider/model` runs that provider's model.
type ModelChoice = (
    # A catalog identifier, or `provider/model`.
    ModelChoiceId
    # The first catalog candidate of this role, such as `smart`, `fast`,
    # or `cheap`.
    | ModelChoiceRole
)


class OutputChoiceJson(TypedDict):
    """A JSON value validated against `schema`."""

    type: Literal["json"]
    schema: Any
    """JSON Schema of the answer."""


class OutputChoiceText(TypedDict):
    """Plain assistant text."""

    type: Literal["text"]


# Form of a run's final answer.
type OutputChoice = (
    # A JSON value validated against `schema`.
    OutputChoiceJson
    # Plain assistant text.
    | OutputChoiceText
)


class StoreChoiceMemory(TypedDict):
    """In this server's memory; sessions end with the server."""

    type: Literal["memory"]


class StoreChoiceSqlite(TypedDict):
    """In the SQLite database at `path`, created when missing."""

    type: Literal["sqlite"]
    path: str
    """Database file."""


# Where a session is stored.
type StoreChoice = (
    # In this server's memory; sessions end with the server.
    StoreChoiceMemory
    # In the SQLite database at `path`, created when missing.
    | StoreChoiceSqlite
)


class ClientTool(TypedDict):
    """A tool the client defines and runs. Each call the model makes to it
    follows the run's `tool_call_requested` event as a `tool/call` server
    request, and the client's answer is the call's result.
    """

    description: str
    """What the tool does, sent to the model."""

    name: str
    """Function name: 1 to 64 ASCII letters, digits, `_`, or `-`, unique
    among the run's tools and none of `read`, `write`, or `bash`.
    """

    parameters: Any
    """JSON Schema of the call's arguments, an object schema with
    `"type": "object"`, sent to the model as given. The server does not
    validate arguments against it.
    """


class SessionResumeParams(TypedDict):
    """Parameters of `session/resume`."""

    model: NotRequired[ModelChoice | None]
    """Model the session was created with; read from a SQLite store when
    omitted. A model that differs from the stored one is rejected.
    """

    session: str
    """Session identifier."""

    store: NotRequired[StoreChoice]
    """Where the session is stored; in this server's memory when omitted."""

    tools: NotRequired[list[ClientTool]]
    """Tools the client runs, offered in every run of the session beside
    the server's own; none when omitted.
    """


class RunStartParams(TypedDict):
    """Parameters of `run/start`."""

    generation: NotRequired[GenerationChoice]
    """Provider generation settings for the run's model requests."""

    input: str
    """Text input of the run."""

    instructions: NotRequired[str | None]
    """Host instructions for this run only."""

    limits: NotRequired[LimitsChoice]
    """Bounds on what the run may spend."""

    output: NotRequired[OutputChoice | None]
    """Form of this run's final answer instead of the session default."""

    session: str
    """Identifier of an open session."""

    tools: NotRequired[list[ClientTool] | None]
    """Tools the client runs in this run instead of the session's; the
    server's own tools stay offered. An empty list offers no client
    tools.
    """


class GenerationChoice(TypedDict):
    """Provider generation settings; every unset one keeps the provider default."""

    max_output_tokens: NotRequired[int | None]
    """Upper bound on the tokens each model request generates."""


class LimitsChoice(TypedDict):
    """Bounds on what one run may spend; every unset limit is unlimited."""

    max_model_requests: NotRequired[int | None]
    """Model requests the run may send."""

    max_tool_calls: NotRequired[int | None]
    """Tool calls the model may request."""

    max_total_tokens: NotRequired[int | None]
    """Input plus output tokens of the run's model requests."""

    max_wall_time_ms: NotRequired[int | None]
    """Wall-clock milliseconds from the start of the run's turn."""


class RunCancelParams(TypedDict):
    """Parameters of `run/cancel`."""

    run: RunId
    """Identifier `run/start` returned."""


# Identifier of one run, unique across processes.
#
# Every [`crate::Run`] has one: each event of its stream carries it, and
# each of its tool calls sees it in [`crate::tool::ToolContext::run_id`].
type RunId = str


class SessionTranscriptParams(TypedDict):
    """Parameters of `session/transcript`."""

    range: NotRequired[TurnRange]
    """Which settled turns to return; every one when omitted."""

    session: str
    """Identifier of an open session."""


class TurnRangeAll(TypedDict):
    """Every settled turn."""

    type: Literal["all"]


class TurnRangeLast(TypedDict):
    """The newest settled turns, at most `count`."""

    type: Literal["last"]
    count: int
    """How many of the newest settled turns to keep."""


class TurnRangeSpan(TypedDict):
    """The settled turns from `start` up to, not including, `end`."""

    type: Literal["span"]
    end: TurnIndex
    """Exclusive index bound."""

    start: TurnIndex
    """First index selected."""


# Which settled turns a transcript returns, oldest first.
#
# Only settled turns count: a turn still running is never returned and
# never counts toward [`Self::Last`]. Selection first keeps the turns from
# [`Self::start`] up to, not including, [`Self::end`], then keeps at most
# the newest [`Self::newest`] of them. On the wire it is an object tagged
# by `type`: `{"type": "all"}`, `{"type": "last", "count": 2}`, or
# `{"type": "span", "start": 1, "end": 3}`.
type TurnRange = (
    # Every settled turn.
    TurnRangeAll
    # The newest settled turns, at most `count`.
    | TurnRangeLast
    # The settled turns from `start` up to, not including, `end`.
    | TurnRangeSpan
)


# Durable position of a turn within its session.
type TurnIndex = int


class SessionParams(TypedDict):
    """Parameters naming one open session."""

    session: str
    """Identifier of an open session."""


class ShutdownParams(TypedDict):
    """Parameters of `shutdown`: none."""


# Identifier a client gives a request, echoed by its response: an integer or a string.
type RequestId = int | str


# The JSON-RPC version marker, always `"2.0"`.
type JsonRpcVersion = (
    # JSON-RPC 2.0.
    Literal["2.0"]
)


class Response(TypedDict):
    """Successful response to a request."""

    id: RequestId
    """Identifier of the request."""

    jsonrpc: JsonRpcVersion
    """JSON-RPC version."""

    result: MethodResult
    """Method result."""


# Result of a successful request: one closed object per method, so no
# result shape validates as another.
type MethodResult = (
    # `initialize`.
    Initialized
    # `session/create` and `session/resume`.
    | SessionOpened
    # `run/start`.
    | RunStarted
    # `session/transcript`.
    | Transcript
    # `session/usage`.
    | SessionUsage
    # `run/cancel` and `shutdown`.
    | Empty
)


class Initialized(TypedDict):
    """Result of `initialize`: the protocol this server speaks and what it
    offers.
    """

    features: Features
    """Optional capabilities of this server."""

    protocol_version: int
    """Version of the protocol; a client that was not written for it
    should stop instead of guessing at message shapes.
    """

    server_version: str
    """Version of the `ag-harness` executable, for diagnostics only."""


class Features(TypedDict):
    """Optional capabilities of a server, which depend on how it was started."""

    tools: list[str]
    """Names of the tools every run offers, in order: none without
    `--read-dir`, `read` with it, and `write` with `--allow-write`,
    whose calls each send an `approval/decide` request.
    """


class SessionOpened(TypedDict):
    """Result of `session/create` and `session/resume`: the opened session."""

    session: str
    """Identifier of the open session."""


class RunStarted(TypedDict):
    """Result of `run/start`: the started run, whose events follow as
    `run/event` notifications.
    """

    run: RunId
    """Identifier every event of the run carries."""


class Transcript(TypedDict):
    """Result of `session/transcript`: the selected settled turns, oldest
    first.
    """

    turns: list[TurnRecord]
    """Settled turns."""


class TurnRecord(TypedDict):
    """One settled turn of a session transcript."""

    cost: NotRequired[Cost | None]
    """Price of [`Self::usage`], or `None` when the usage is unknown or
    derived from a stored outcome, or the turn's model had no
    [`crate::catalog::Pricing`].
    """

    error: NotRequired[TurnFailure | None]
    """Why a failed or cancelled turn stopped; `None` for a completed turn
    and for a turn interrupted because its owner stopped renewing it.
    """

    finished_at: int
    """When the turn settled, to the second for SQLite sessions; on the
    wire, milliseconds since the Unix epoch.
    """

    input: list[TranscriptInput]
    """The turn's input blocks in order."""

    instructions: NotRequired[str | None]
    """Host instructions given for this turn only."""

    items: list[Item]
    """What the model produced, in order: reasoning, assistant text, tool
    calls with their results, and, for a completed turn, the final
    output last. A tool call reports
    [`ToolCallStatus::Answered`] with its result, or
    [`ToolCallStatus::Unanswered`] with empty output when
    the turn stopped before answering it, and an empty summary.
    """

    started_at: int
    """When the turn was admitted, to the second for SQLite sessions; on the
    wire, milliseconds since the Unix epoch.
    """

    status: TurnStatus
    """How the turn ended."""

    turn: TurnIndex
    """Durable position of the turn within its session."""

    usage: NotRequired[Usage | None]
    """Tokens of the turn's completed model requests, also for a failed or
    interrupted turn. A turn recorded before usage was stored, or by a
    store that does not record it, reports the usage of its stored
    outcome, kept only for turns run with a host request ID, and `None`
    without one.
    """


class Cost(TypedDict):
    """Price of some [`Usage`] in integer micro-USD, one millionth of a US
    dollar, with where its prices came from.

    [`Self::of`] prices usage as follows, given that the [`Usage`] counts
    overlap: `cache_read` and a known `cache_write` are part of `input`, and
    `reasoning` is part of `output`.

    - Input tokens neither read from nor written to the cache bill at the input
      price.
    - `cache_read` tokens bill at [`Pricing::cache_read_per_mtok_micro_usd`] and
      `cache_write` tokens at [`Pricing::cache_write_per_mtok_micro_usd`]; each
      falls back to the input price when the pricing declares no such price.
    - Output tokens, reasoning included, bill at the output price.
    - A usage whose `input` exceeds a declared long-context threshold bills at
      the long-context prices ([`Pricing::for_prompt`]), so price one request at
      a time.

    The exact sum is rounded once to the nearest micro-USD, halves up, so a
    run's cost, the sum of its requests' costs, can differ from pricing its
    summed usage by less than one micro-USD per request. Arithmetic never
    overflows: a cost beyond `u64::MAX` micro-USD saturates at it. A sum of
    costs priced from different sources is [`PricingSource::Mixed`].

    A cost prices reported tokens only. A discarded response whose provider
    reported no usage, such as one cut off inside its stream, adds nothing
    to it although the provider may have charged for it, so the cost of
    usage whose [`Usage::unreported_discarded_responses`] is not zero is
    incomplete: a lower bound. A run reports that count beside its cost
    ([`crate::RunOutcome::usage`]), a session beside its total
    ([`UsageTotals::usage`]), and one request as
    [`ModelRequestActivity::unreported_responses`].

    A model without [`Pricing`], such as a host model nobody priced, an
    OpenAI-compatible server, or a plan-billed `ChatGPT` model whose marginal
    requests are not metered, has no cost: `Option<Cost>` is `None` there.
    Only a request to such a model costs what its endpoint reported it
    charged, as a gateway such as `OpenRouter` does with a Chat Completions
    response's usage: the sum over the request's responses that reported an
    amount, discarded ones included, as [`PricingSource::Endpoint`]. The
    amount is taken to be US dollars, and the router rounds each to the
    nearest micro-USD, halves up. A model with [`Pricing`] ignores it.
    On the wire it is `{"micro_usd": 1250, "pricing": "built_in"}`.
    """

    micro_usd: int
    """Price in micro-USD."""

    pricing: PricingSource
    """Where the prices came from."""


# Where a [`Pricing`], or the amount of a [`crate::Cost`], came from.
#
# On the wire it is `built_in`, `host`, `mixed`, or `endpoint`.
type PricingSource = (
    # The harness's built-in list prices, as the providers published them
    # at their lowest input tier: Anthropic on 2026-11-21, the others on
    # 2026-11-23. Claude Haiku 5.5 also carries its long-prompt prices.
    Literal["built_in"]
    # Prices the host supplied, such as a negotiated rate.
    | Literal["host"]
    # Prices from more than one source, only on a summed
    # [`crate::Cost`], such as a session total over turns of differently
    # priced models; no [`Pricing`] has it.
    | Literal["mixed"]
    # No prices: the amount the endpoint reported it charged, taken to be
    # US dollars, as a gateway such as `OpenRouter` does with each
    # response's usage. Only on the [`crate::Cost`] of a model without
    # prices; no [`Pricing`] has it.
    | Literal["endpoint"]
)


class TurnFailure(TypedDict):
    """Why a settled turn stopped, as [`crate::event::RunFailure`] reports a
    live run's failure without its message.

    On the wire it is an object with `kind`, for `budget_exhausted` the
    `limit` it reached, and, when known, the failed model request's
    `attempts` and `retry_wait_ms`.
    """

    attempts: NotRequired[int | None]
    """Times the model request that failed the turn was sent, the first
    included, when known.
    """

    kind: ErrorKind
    """Failure classification; `cancelled` for a cancelled turn."""

    limit: NotRequired[LimitKind | None]
    """The run limit a `budget_exhausted` turn reached."""

    retry_wait_ms: NotRequired[int | None]
    """Milliseconds the failed model request waited between its attempts
    in total, where `attempts` is known.
    """


# Stable reason that a run or harness operation failed, for embedder retry
# and recovery policy, by its wire name.
#
# Every harness failure maps to exactly one kind. New kinds may be added as
# the harness gains failure modes. Data a kind carries travels beside it.
type ErrorKind = (
    # The caller cancelled the run.
    Literal["cancelled"]
    # The run reached one of its run limits or a budget ledger cap, named
    # beside the kind; retrying the same run would reach the same limit.
    | Literal["budget_exhausted"]
    # The provider limited the request rate; retry after
    # [`RunError::retry_after`] when present.
    | Literal["rate_limited"]
    # The provider was temporarily unavailable (HTTP `500`, `502`, `503`,
    # `504`, or `529`).
    | Literal["overloaded"]
    # The provider rejected the credentials (HTTP `401` or `403`).
    | Literal["auth"]
    # The provider account's quota or credit balance is spent.
    | Literal["quota_exceeded"]
    # The request exceeds the model's context window or budget, even after
    # every allowed reduction.
    | Literal["context_overflow"]
    # The model or provider returned output that is unusable: invalid JSON,
    # a schema violation, a malformed tool call, an undecodable response
    # envelope, or an oversized or incomplete response.
    | Literal["invalid_output"]
    # The network failed or the provider timed out the request.
    | Literal["transport"]
    # The provider rejected the request itself as malformed, unsupported,
    # or too large (HTTP `400`, `404`, `409`, `413`, or `422`); sending the
    # same request again fails the same way.
    | Literal["invalid_request"]
    # A model request failed for a reason without a finer classification,
    # such as another provider rejection or a failure a custom
    # [`crate::Model`] reports through [`ModelError::request`].
    | Literal["other"]
    # A repository or sandbox tool failed in a way that ends the turn.
    | Literal["tool_failed"]
    # The model kept repeating tool calls without progress after a nudge.
    | Literal["repetition"]
    # The approval handler did not decide on a tool call within the
    # harness's approval timeout, so the call did not run.
    | Literal["approval_timeout"]
    # The session already has an active turn or matching host request, or
    # the session store is temporarily locked or saturated.
    | Literal["busy"]
    # The request conflicts with the session's recorded state, such as an
    # existing identifier, a reused host turn ID, or a stale handle.
    | Literal["conflict"]
    # The requested session does not exist.
    | Literal["not_found"]
    # The session store failed or holds invalid data, so the session's
    # durable state may be incomplete.
    | Literal["store"]
    # The harness, session, sandbox, or request configuration cannot be
    # satisfied, including capabilities the model does not support.
    | Literal["config"]
    # The run offers native-sandboxed `bash`, the sandbox cannot run on
    # this host, and the harness was told to refuse rather than run
    # commands without it; the error names what is missing.
    | Literal["sandbox_unavailable"]
)


# Which limit stopped a run: one of its [`RunLimits`], or a cap of the
# budget ledger that refused its next model request.
#
# It serializes as its `snake_case` name.
type LimitKind = (
    # [`RunLimits::max_model_requests`]: model requests.
    Literal["model_requests"]
    # [`RunLimits::max_tool_calls`]: tool calls.
    | Literal["tool_calls"]
    # [`RunLimits::max_total_tokens`] or a ledger's token cap: input plus
    # output tokens.
    | Literal["tokens"]
    # [`RunLimits::max_wall_time`]: wall-clock time.
    | Literal["wall_time"]
    # A ledger's cost cap: micro-USD.
    | Literal["cost"]
    # A ledger's per-window quota: requests, tokens, or micro-USD within
    # the current time window. The same request is refused again until the
    # window resets, or always when its estimate alone passes a quota cap.
    | Literal["window_quota"]
)


class TranscriptInputImage(TypedDict):
    """An image."""

    type: Literal["image"]
    data: str
    """Standard base64 encoding of the image bytes."""

    media_type: str
    """IANA media type, such as `image/png`."""


class TranscriptInputText(TypedDict):
    """A text segment."""

    type: Literal["text"]
    text: str
    """The text."""


# One input block of a transcript turn.
type TranscriptInput = (
    # An image.
    TranscriptInputImage
    # A text segment.
    | TranscriptInputText
)


class ItemMessage(TypedDict):
    """Assistant text the model wrote beside its tool calls, or the text a
    streamed response wrote as it went (see [`RunEventKind::ItemDelta`]):
    for a final answer, its raw text, which [`Self::Output`] then carries
    validated. A final answer that did not stream emits only
    [`Self::Output`].
    """

    type: Literal["message"]
    text: str
    """The assistant text."""


class ItemOutput(TypedDict):
    """The validated final output of a successful run, emitted after the
    turn committed and directly before [`RunEventKind::Completed`]; a
    failed or cancelled run has none.
    """

    type: Literal["output"]
    output: RunOutput
    """The run's output, as in [`crate::RunOutcome::result`]."""


class ItemReasoning(TypedDict):
    """Provider reasoning returned with a model response: its plain text,
    or the summary of encrypted or signed reasoning. Reasoning without
    readable text, such as encrypted reasoning with an empty summary,
    emits no item.
    """

    type: Literal["reasoning"]
    text: str
    """The reasoning text."""


class ItemToolCall(TypedDict):
    """A tool call and its result."""

    argument_repairs: NotRequired[list[ArgumentRepair]]
    """The kinds of repair the harness made to the arguments before the
    tool read them, each once, as [`crate::turn::RepairedToolCall`]
    reports them; [`Self::arguments`] stays as the model sent it. Empty
    for a call that needed none and in a [`crate::TurnRecord`], since
    sessions do not store it.
    """

    arguments: str
    """Arguments as the model sent them, as JSON text; arguments the tool
    could not decode are kept verbatim and may not be valid JSON.
    """

    call_id: str
    """Provider identifier of the call."""

    duration_ms: NotRequired[int | None]
    """Time the call took to answer, as [`ToolActivity::duration`] reports
    it, in whole milliseconds as `duration_ms` on the wire; `None` in a
    [`crate::TurnRecord`], since sessions do not store it.
    """

    likely_sandbox_denial: NotRequired[bool]
    """Whether a `bash` call ran inside the sandbox and failed with an
    operating-system denial the sandbox may have caused, as
    [`ToolActivity::BashLikelySandboxDenial`] reports; the result told
    the model. It is advisory, and the command's own output can set it:
    never rerun a command outside the sandbox automatically; route any
    such rerun through the user's approval with the exact command.
    `false` in a [`crate::TurnRecord`], since sessions do not store it.
    """

    name: str
    """Function name the model called."""

    outcome: NotRequired[ToolCallOutcome | None]
    """What the tool reported beyond its result text: how a `bash` command
    exited, a `write`'s line counts, or how a `delegate` answer was
    checked; `None` for other tools and in a [`crate::TurnRecord`], since
    sessions do not store it.
    """

    output: str
    """Result text the model received; empty for a call that was never
    answered.
    """

    status: ToolCallStatus
    """How the call was answered."""

    summary: str
    """Bounded one-line description of what the call did; empty in a
    [`crate::TurnRecord`], since sessions do not store it.
    """

    type: Literal["tool_call"]


# Content of a finished item.
type Item = (
    # Assistant text the model wrote beside its tool calls, or the text a
    # streamed response wrote as it went (see [`RunEventKind::ItemDelta`]):
    # for a final answer, its raw text, which [`Self::Output`] then carries
    # validated. A final answer that did not stream emits only
    # [`Self::Output`].
    ItemMessage
    # The validated final output of a successful run, emitted after the
    # turn committed and directly before [`RunEventKind::Completed`]; a
    # failed or cancelled run has none.
    | ItemOutput
    # Provider reasoning returned with a model response: its plain text,
    # or the summary of encrypted or signed reasoning. Reasoning without
    # readable text, such as encrypted reasoning with an empty summary,
    # emits no item.
    | ItemReasoning
    # A tool call and its result.
    | ItemToolCall
)


class RunOutputJson(TypedDict):
    """JSON output validated against the run's output schema."""

    type: Literal["json"]
    value: Any


class RunOutputText(TypedDict):
    """The final assistant text of a run in text output mode."""

    type: Literal["text"]
    value: str


class RunOutputIncomplete(TypedDict):
    """The partial answer of a run whose final response its provider still
    stopped before it finished after the turn's continuations, as
    [`crate::turn::TurnReport::output_incomplete`] reports: in text
    output mode the text of the responses cut short joined, otherwise
    the raw, unvalidated JSON text of the latest one. A text answer
    joined past the response content bound is also cut to it and
    reported incomplete.
    """

    type: Literal["incomplete"]
    value: str


# Final output of a successful run.
#
# It serializes as `{"type": "json" | "text" | "incomplete", "value": ...}`.
type RunOutput = (
    # JSON output validated against the run's output schema.
    RunOutputJson
    # The final assistant text of a run in text output mode.
    | RunOutputText
    # The partial answer of a run whose final response its provider still
    # stopped before it finished after the turn's continuations, as
    # [`crate::turn::TurnReport::output_incomplete`] reports: in text
    # output mode the text of the responses cut short joined, otherwise
    # the raw, unvalidated JSON text of the latest one. A text answer
    # joined past the response content bound is also cut to it and
    # reported incomplete.
    | RunOutputIncomplete
)


# One kind of change the harness made to a tool call's arguments before
# the tool read them, because the tool's parameters schema left one
# reading of what the model sent. It names the form of the model's
# mistake, never the argument or its value.
type ArgumentRepair = (
    # A string holding a JSON object or array became that value.
    Literal["decoded_string"]
    # A string holding a number or boolean became that value.
    | Literal["converted_scalar"]
    # An optional property sent as a `null` or empty string its schema
    # excludes was left out.
    | Literal["dropped_placeholder"]
)


class ToolCallOutcomeCommand(TypedDict):
    """How a `bash` command exited."""

    exit_code: NotRequired[int | None]
    """Main shell exit code, when observed."""

    pipe_status: NotRequired[list[int]]
    """Exit statuses of each stage of the command's final pipeline, first
    stage first, when it had more than one; `exit_code` stays the
    shell's own status. Empty for any other command, when the statuses
    could not be observed, when the turn's `bash` has no temporary
    directory to receive them, and for an excluded command run without a
    shell. Display-only and model-influenceable: the command can forge
    or suppress it.
    """

    signal: NotRequired[int | None]
    """Main shell terminating signal, when observed."""

    termination: NotRequired[CommandTermination]
    """Overall completion reason, independent of the main shell exit: a
    command that ran past its deadline, was cancelled, or failed to run
    is not [`CommandTermination::Completed`] whatever its exit code.
    `Completed` in reports recorded before it existed.
    """

    type: Literal["command"]


class ToolCallOutcomeDelegate(TypedDict):
    """How the harness checked the answer of a `delegate` call
    ([`crate::Delegation`]) that a child answered, as
    [`ToolActivity::Delegate`] reports it.
    """

    type: Literal["delegate"]
    corrections: int
    """Corrections the child was asked for: at most one."""

    not_found: bool
    """Whether the answer says the child found nothing and cites
    nothing; such an answer is never `verified`.
    """

    verified: bool
    """Whether the answer cites at least one location and every
    location matched the worktree.
    """


class ToolCallOutcomeWrite(TypedDict):
    """The lines a `write` added and removed, as [`ToolActivity::Write`]
    counts them.
    """

    type: Literal["write"]
    lines_added: int
    """Lines the write added."""

    lines_removed: int
    """Lines the write removed."""


# What a tool reported beyond its result text, carried by a live
# [`ToolCallItem`].
type ToolCallOutcome = (
    # How a `bash` command exited.
    ToolCallOutcomeCommand
    # How the harness checked the answer of a `delegate` call
    # ([`crate::Delegation`]) that a child answered, as
    # [`ToolActivity::Delegate`] reports it.
    | ToolCallOutcomeDelegate
    # The lines a `write` added and removed, as [`ToolActivity::Write`]
    # counts them.
    | ToolCallOutcomeWrite
)


# Overall execution reason; this never overwrites a known main exit.
type CommandTermination = (
    # The backend reported completion in its documented scope.
    Literal["completed"]
    # The host's original execution deadline elapsed.
    | Literal["deadline"]
    # The caller cancelled or dropped execution.
    | Literal["cancelled"]
    # Preparation or execution failed.
    | Literal["failed"]
)


class CommandExit(TypedDict):
    """How a `bash` command ended and its main shell exited, shared by its
    [`CommandOutcome`], tool activity, live tool-call item, and lifecycle
    event. Each field defaults when absent, so records from before a field
    existed still decode.
    """

    exit_code: NotRequired[int | None]
    """Main shell exit code, when observed."""

    pipe_status: NotRequired[list[int]]
    """Exit statuses of each stage of the command's final pipeline, first
    stage first, when it had more than one; `exit_code` stays the
    shell's own status. Empty for any other command, when the statuses
    could not be observed, when the turn's `bash` has no temporary
    directory to receive them, and for an excluded command run without a
    shell. Display-only and model-influenceable: the command can forge
    or suppress it.
    """

    signal: NotRequired[int | None]
    """Main shell terminating signal, when observed."""

    termination: NotRequired[CommandTermination]
    """Overall completion reason, independent of the main shell exit: a
    command that ran past its deadline, was cancelled, or failed to run
    is not [`CommandTermination::Completed`] whatever its exit code.
    `Completed` in reports recorded before it existed.
    """


# How a tool call was answered.
type ToolCallStatus = (
    # The tool ran; a `bash` result reports the command's own exit status,
    # and a host tool's oversized output is dropped.
    Literal["completed"]
    # The tool rejected the call, such as malformed arguments or a path
    # outside the repository, and the model was told why.
    | Literal["rejected"]
    # The call was answered without running: a repeat of an earlier read,
    # or a read deferred to a later response.
    | Literal["skipped"]
    # The tool is denied by policy or does not exist.
    | Literal["unavailable"]
    # The [`crate::approval::ApprovalHandler`] denied the call, which did
    # not run; the model received the denial's feedback.
    | Literal["denied"]
    # The call was answered, as a [`crate::TurnRecord`] reports every
    # answered call: sessions store the result text but not which of the
    # statuses above the live run reported.
    | Literal["answered"]
    # The turn stopped before the call was answered, as a
    # [`crate::TurnRecord`] reports it; the output is empty.
    | Literal["unanswered"]
)


class ToolCallItem(TypedDict):
    """A tool call the model made and the result it was answered with."""

    argument_repairs: NotRequired[list[ArgumentRepair]]
    """The kinds of repair the harness made to the arguments before the
    tool read them, each once, as [`crate::turn::RepairedToolCall`]
    reports them; [`Self::arguments`] stays as the model sent it. Empty
    for a call that needed none and in a [`crate::TurnRecord`], since
    sessions do not store it.
    """

    arguments: str
    """Arguments as the model sent them, as JSON text; arguments the tool
    could not decode are kept verbatim and may not be valid JSON.
    """

    call_id: str
    """Provider identifier of the call."""

    duration_ms: NotRequired[int | None]
    """Time the call took to answer, as [`ToolActivity::duration`] reports
    it, in whole milliseconds as `duration_ms` on the wire; `None` in a
    [`crate::TurnRecord`], since sessions do not store it.
    """

    likely_sandbox_denial: NotRequired[bool]
    """Whether a `bash` call ran inside the sandbox and failed with an
    operating-system denial the sandbox may have caused, as
    [`ToolActivity::BashLikelySandboxDenial`] reports; the result told
    the model. It is advisory, and the command's own output can set it:
    never rerun a command outside the sandbox automatically; route any
    such rerun through the user's approval with the exact command.
    `false` in a [`crate::TurnRecord`], since sessions do not store it.
    """

    name: str
    """Function name the model called."""

    outcome: NotRequired[ToolCallOutcome | None]
    """What the tool reported beyond its result text: how a `bash` command
    exited, a `write`'s line counts, or how a `delegate` answer was
    checked; `None` for other tools and in a [`crate::TurnRecord`], since
    sessions do not store it.
    """

    output: str
    """Result text the model received; empty for a call that was never
    answered.
    """

    status: ToolCallStatus
    """How the call was answered."""

    summary: str
    """Bounded one-line description of what the call did; empty in a
    [`crate::TurnRecord`], since sessions do not store it.
    """


# How a settled turn ended.
type TurnStatus = (
    # The turn committed its final output.
    Literal["completed"]
    # The turn failed, for example on a model error or a run limit.
    | Literal["failed"]
    # The turn was cancelled or its owner stopped renewing it.
    | Literal["interrupted"]
)


class Usage(TypedDict):
    """Provider-reported tokens, summed over a run's model requests.

    The counts overlap: `cache_read` and a known `cache_write` are part of
    `input`, and `reasoning` is part of `output`; [`crate::Cost`] prices them
    accordingly. A count a provider omitted adds zero; a request whose
    provider reported no input or output count is counted in
    `unreported_requests`, so totals with unreported requests are lower
    bounds. A request whose provider reported no reasoning count is counted
    in `reasoning_unreported_requests`, and `reasoning` is known only while
    that is zero: a zero `reasoning` alone does not say that no reasoning
    tokens were used. A failed request counts like an answered one when its
    provider reported usage with the failure, such as a response cut off at
    its output-token limit. Each discarded response to a request
    ([`crate::model::CompletionMetadata::discarded_responses`]) adds the
    usage it reported. One that reported none, such as a stream that dropped
    or was stopped for repeating itself after its output started, is counted
    in `unreported_discarded_responses` and changes no other count: what the
    request's other responses reported stays counted and priced, and the
    totals and their [`crate::Cost`] are lower bounds. A request that failed
    without a provider response, such as one rejected as exceeding the
    context window, and a request in flight when the run was cancelled, are
    not counted.
    """

    input: int
    """Input tokens, including `cache_read`."""

    output: int
    """Output tokens, including `reasoning`."""

    cache_read: int
    """Input tokens served from the provider's prompt cache."""

    cache_write: NotRequired[int | None]
    """Input tokens written to the provider's prompt cache, part of `input`,
    or `None` when unknown; of the built-in protocols Anthropic Messages
    reports them, and the `OpenAI` Responses API does for the GPT-6
    models.
    """

    reasoning: int
    """Reasoning tokens of the requests whose provider reported them; the
    whole count only when `reasoning_unreported_requests` is zero.
    """

    unreported_requests: int
    """Model requests whose provider reported no input or output count."""

    reasoning_unreported_requests: NotRequired[int]
    """Model requests whose provider reported no reasoning count, which
    leaves `reasoning` unknown; of the built-in protocols Anthropic
    Messages reports none. Zero in usage recorded before this count
    existed.
    """

    unreported_discarded_responses: NotRequired[int]
    """Discarded responses that reported no usage: while it is not zero,
    the token totals and the cost of this usage are lower bounds. Such a
    response adds no tokens and no unreported request, also when no
    other response to its request reported usage. Zero in usage recorded
    before this count existed.
    """


class SessionUsage(TypedDict):
    """Result of `session/usage`: summed tokens and cost of the settled turns."""

    cost: NotRequired[Cost | None]
    """Summed cost of the priced turns, saturating at `u64::MAX` micro-USD,
    [`PricingSource::Mixed`] when their prices came from different
    sources, or `None` when no turn was priced.
    """

    turns: int
    """Settled turns, including unknown and unpriced ones."""

    unknown_turns: int
    """Settled turns without known usage."""

    unpriced_turns: int
    """Settled turns with known usage but no cost."""

    usage: Usage
    """Summed tokens of the turns with known usage."""


class Empty(TypedDict):
    """Result of `run/cancel` and `shutdown`: an empty object."""


class ErrorResponse(TypedDict):
    """Failed response to a request, or to a line that was not one."""

    error: ErrorObject
    """What failed."""

    id: NotRequired[RequestId | None]
    """Identifier of the request, or `null` when it could not be read."""

    jsonrpc: JsonRpcVersion
    """JSON-RPC version."""


class ErrorObject(TypedDict):
    """JSON-RPC error object."""

    code: int
    """JSON-RPC error code: `-32700` for unreadable JSON, `-32600` for an
    invalid request, `-32601` for an unknown method, `-32602` for
    invalid parameters, `-32002` for a request sent before `initialize`,
    and `-32000` for a harness failure.
    """

    data: NotRequired[ErrorData | None]
    """Classification of a `-32000` harness failure."""

    message: str
    """Bounded failure description."""


class ErrorData(TypedDict):
    """Classification of a harness failure."""

    kind: ErrorKind
    """Failure classification, by its stable name."""

    limit: NotRequired[LimitKind | None]
    """The run limit a `budget_exhausted` failure reached."""

    retryable: bool
    """Whether retrying the same request later may succeed."""


class Notification(TypedDict):
    """Server notification carrying one run event."""

    jsonrpc: JsonRpcVersion
    """JSON-RPC version."""

    method: NotificationMethod
    """Notification method."""

    params: RunEventParams
    """The event and the session of its run."""


# Method of a server notification.
type NotificationMethod = (
    # One event of a run, in order; the run's `completed` event is its
    # last.
    Literal["run/event"]
)


class RunEventParams(TypedDict):
    """Parameters of a `run/event` notification."""

    event: RunEvent
    """The run event, as `ag-harness` streams it."""

    session: str
    """Identifier of the run's session."""


class RunEvent(TypedDict):
    """One event of a run, in the order the run produced it."""

    at: int
    """Wall-clock time the event was produced, to the millisecond; on the
    wire, milliseconds since the Unix epoch.
    """

    kind: RunEventKind
    """What happened."""

    run: RunId
    """Run that produced the event."""

    seq: int
    """Zero-based position of the event in its run's stream; consecutive
    events differ by one.
    """


class RunEventKindStarted(TypedDict):
    """The run's turn was admitted to its session and is about to send its
    first model request, or the compaction requests that precede it (see
    [`Self::Compacted`]). A run that fails before admission, such as
    one whose session is busy, emits only [`Self::Completed`].
    """

    type: Literal["started"]
    model: NotRequired[ModelId | None]
    """Catalog identifier of the model, when the harness selected it
    from a [`crate::ModelCatalog`]; `None` for a model the host
    supplied directly.
    """

    session: SessionId
    """Session the turn belongs to; a one-shot run reports its
    in-memory session.
    """

    turn: TurnIndex
    """Durable position of the run's turn within its session."""


class RunEventKindItemStarted(TypedDict):
    """An item started. Its content arrives with [`Self::ItemCompleted`]
    for the same `id`, unless the run fails or is cancelled first: an
    item still open when [`Self::Completed`] arrives was interrupted
    and never completes. So was a tool-call item a streamed model
    response opened when that response was discarded, such as a response
    that failed or an invalid final answer that was requested again; the
    discarded response's reasoning and message items complete with the
    text it streamed.
    """

    type: Literal["item_started"]
    id: ItemId
    """Identifier of the item."""

    item_kind: ItemKind
    """What the item is."""


class RunEventKindItemDelta(TypedDict):
    """A fragment of an open item's content as the model streams it,
    between the item's [`Self::ItemStarted`] and [`Self::ItemCompleted`].

    Only the built-in [`crate::model::ModelClient`] streams, for
    providers on the Responses and Chat Completions protocols, and only
    for the run's turn requests. A response's reasoning streams into a
    [`ItemKind::Reasoning`] item, its text into a [`ItemKind::Message`]
    item, and each tool call's arguments into that call's
    [`ItemKind::ToolCall`] item, each started at its first fragment.
    Fragments of one item concatenate to its streamed content; the
    completed item stays authoritative.
    """

    type: Literal["item_delta"]
    delta: Delta
    """The fragment."""

    id: ItemId
    """Identifier of the item, as [`Self::ItemStarted`] reported it."""


class RunEventKindItemCompleted(TypedDict):
    """An item finished with its content."""

    type: Literal["item_completed"]
    id: ItemId
    """Identifier of the item, as [`Self::ItemStarted`] reported it."""

    item: Item
    """The finished item."""


class RunEventKindToolCallRequested(TypedDict):
    """The harness is about to answer a tool call the model made, such as
    running it. It follows the call's [`Self::ItemStarted`] and precedes
    any [`Self::ApprovalRequested`] and the [`Self::ItemCompleted`] with
    the same `id`, in the order the model made the response's calls, so
    a consumer can show the call while it runs.
    """

    type: Literal["tool_call_requested"]
    arguments: str
    """Arguments as the model sent them, as in
    [`ToolCallItem::arguments`].
    """

    call_id: str
    """Provider identifier of the call."""

    id: ItemId
    """Identifier of the call's [`ItemKind::ToolCall`] item."""

    name: str
    """Function name the model called."""


class RunEventKindApprovalRequested(TypedDict):
    """A tool call that changes state waits for the harness's
    [`crate::approval::ApprovalHandler`], which the harness asks right
    after this event. It falls between the call's [`Self::ItemStarted`]
    and [`Self::ItemCompleted`]; a call the handler did not decide on in
    time fails the run with [`ErrorKind::ApprovalTimeout`].
    """

    type: Literal["approval_requested"]
    id: ItemId
    """Identifier of the call's [`ItemKind::ToolCall`] item."""

    request: ApprovalRequest
    """The call waiting for a decision."""


class RunEventKindModelRequestCompleted(TypedDict):
    """A model request completed, with the tokens its provider reported.
    The usage and cost of these events sum to the run outcome's
    [`crate::RunOutcome::usage`] and [`crate::RunOutcome::cost`].
    Later per-request fields may be added, so match it with `..`.
    """

    type: Literal["model_request_completed"]
    cost: NotRequired[Cost | None]
    """Price of `usage` at the prices of `model`, the model that
    answered this request. When that model has no
    [`crate::catalog::Pricing`], it is the amount the endpoint
    reported it charged, or `None` without one.
    """

    delegate_call_id: NotRequired[str | None]
    """Provider identifier of the `delegate` tool call whose child loop
    sent this request ([`crate::Delegation`]); absent for every
    other request, so a consumer can tell the run's own requests
    from its children's.
    """

    model: NotRequired[ModelId | None]
    """Catalog identifier of the model that answered this request, such
    as the summary model answering a round summary request, when the
    harness selected it from a [`crate::ModelCatalog`]; `None` for a
    model the host supplied directly.
    """

    usage: Usage
    """Tokens of this request."""


class RunEventKindDelegateToolCall(TypedDict):
    """The child loop answering a `delegate` tool call
    ([`crate::Delegation`]) finished one tool call of its own. It falls
    between the `delegate` call's [`Self::ToolCallRequested`] and
    [`Self::ItemCompleted`]; the child's calls open no items, and their
    arguments and results are not reported.
    """

    type: Literal["delegate_tool_call"]
    activity: DelegateToolActivity
    """What the child's call did."""

    call_id: str
    """Provider identifier of the `delegate` call the child answers."""


class RunEventKindContextReduced(TypedDict):
    """The next model request is sent reduced to fit the context budget.
    Counts describe that whole request, so a reduction carried over from
    an earlier request is reported again.
    """

    cleared_reasoning: int
    dropped_history_turns: int
    dropped_tool_calls: int
    elided_results: int
    shrunk_latest_write_calls: int
    shrunk_write_calls: int
    summarized_tool_calls: NotRequired[int]
    superseded_results: NotRequired[int]
    truncated_results: int
    type: Literal["context_reduced"]


class RunEventKindCompacted(TypedDict):
    """Under [`crate::model::ContextPolicy::AutoCompact`], the session tried
    to compact earlier turns before the run's first turn request. It
    follows [`Self::Started`] and the [`Self::ModelRequestCompleted`]
    events of the compaction requests, each emitted as it completed. The
    turn's [`crate::turn::HistoryActivity`] counts what its first request
    still evicted.
    """

    outcome: CompactionOutcome
    """Whether a checkpoint was published."""

    type: Literal["compacted"]


class RunEventKindRetrying(TypedDict):
    """A model request of the run, a turn request or a compaction or round
    summary request, failed transiently and is retried after `after`, as
    its provider's [`crate::provider::RetryPolicy`] allows. It is
    emitted before the wait, so cancelling the run then stops it. A turn
    request that still fails after its last retry fails the run; a
    summary request's failure is handled as that summary's failure.

    Only the built-in [`crate::model::ModelClient`] reports retries, and
    only from the task that sends the request; a custom
    [`crate::Model`] that retries on its own emits none. Later fields
    may be added, so match it with `..`.
    """

    type: Literal["retrying"]
    after: int
    """Delay before the retry is sent, to the millisecond; on the wire,
    whole milliseconds.
    """

    attempt: int
    """One-based number of this retry within its model request."""

    kind: ErrorKind
    """The failure being retried: [`ErrorKind::RateLimited`] for a
    `429`, [`ErrorKind::Overloaded`] for a `5xx`, or
    [`ErrorKind::Transport`] for a connection failure.
    """


class RunEventKindSandboxUnavailable(TypedDict):
    """The run offers native-sandboxed `bash`, the sandbox cannot run on
    this host, and the harness runs the run's commands without isolation
    instead, as [`crate::sandbox::IfUnavailable::Unsandboxed`], the
    default, allows. It is emitted once per such run, before its first
    turn request, and names what is missing and how to fix it, as the
    turn's [`crate::TurnReport::sandbox_warning`] does; the model-facing
    `bash` description states that commands run without isolation. For
    [`crate::sandbox::SandboxUnavailableReason::UnixSocketsUnsupported`]
    the commands still run inside the sandbox, without the socket grants.
    """

    message: str
    """What is missing, as [`SandboxUnavailableReason::message`] states it."""

    reason: SandboxUnavailableReason
    """What is missing."""

    remedy: str
    """How to fix it, as [`SandboxUnavailableReason::remedy`] states it."""

    type: Literal["sandbox_unavailable"]


class RunEventKindDelegateModelDropped(TypedDict):
    """The model named for delegated children was dropped when the
    session's model was switched to one its server does not answer, so
    children run on the session's model. It is emitted once, by the
    first run after that switch, before its first turn request, as that
    turn's [`crate::TurnReport::delegate_model_warning`] reports.
    """

    message: str
    """What was dropped and where children run now."""

    model: ModelId
    """Catalog identifier of the dropped model."""

    type: Literal["delegate_model_dropped"]


class RunEventKindCompleted(TypedDict):
    """The run finished; always the last event. It follows the run's
    settlement, so once it arrives the session transcript holds the
    turn of a run that emitted [`Self::Started`] with its terminal
    status, unless persistence cleanup failed (see
    [`crate::RunOutcome::settlement`]). A run that stopped before
    [`Self::Started`] may have recorded no turn.
    """

    cost: NotRequired[Cost | None]
    """Price of [`Self::usage`], as in [`crate::RunOutcome::cost`]."""

    error: NotRequired[RunFailure | None]
    """Why the run failed, or `None` when it produced its output."""

    usage: Usage
    """Tokens of every model request, as in [`crate::RunOutcome::usage`]."""

    type: Literal["completed"]


# What a [`RunEvent`] reports.
#
# [`Self::Completed`] is always the last event, including for a run that
# failed or was cancelled, unless the run itself was dropped before it
# finished; then the stream ends without it. New kinds may be added.
type RunEventKind = (
    # The run's turn was admitted to its session and is about to send its
    # first model request, or the compaction requests that precede it (see
    # [`Self::Compacted`]). A run that fails before admission, such as
    # one whose session is busy, emits only [`Self::Completed`].
    RunEventKindStarted
    # An item started. Its content arrives with [`Self::ItemCompleted`]
    # for the same `id`, unless the run fails or is cancelled first: an
    # item still open when [`Self::Completed`] arrives was interrupted
    # and never completes. So was a tool-call item a streamed model
    # response opened when that response was discarded, such as a response
    # that failed or an invalid final answer that was requested again; the
    # discarded response's reasoning and message items complete with the
    # text it streamed.
    | RunEventKindItemStarted
    # A fragment of an open item's content as the model streams it,
    # between the item's [`Self::ItemStarted`] and [`Self::ItemCompleted`].
    #
    # Only the built-in [`crate::model::ModelClient`] streams, for
    # providers on the Responses and Chat Completions protocols, and only
    # for the run's turn requests. A response's reasoning streams into a
    # [`ItemKind::Reasoning`] item, its text into a [`ItemKind::Message`]
    # item, and each tool call's arguments into that call's
    # [`ItemKind::ToolCall`] item, each started at its first fragment.
    # Fragments of one item concatenate to its streamed content; the
    # completed item stays authoritative.
    | RunEventKindItemDelta
    # An item finished with its content.
    | RunEventKindItemCompleted
    # The harness is about to answer a tool call the model made, such as
    # running it. It follows the call's [`Self::ItemStarted`] and precedes
    # any [`Self::ApprovalRequested`] and the [`Self::ItemCompleted`] with
    # the same `id`, in the order the model made the response's calls, so
    # a consumer can show the call while it runs.
    | RunEventKindToolCallRequested
    # A tool call that changes state waits for the harness's
    # [`crate::approval::ApprovalHandler`], which the harness asks right
    # after this event. It falls between the call's [`Self::ItemStarted`]
    # and [`Self::ItemCompleted`]; a call the handler did not decide on in
    # time fails the run with [`ErrorKind::ApprovalTimeout`].
    | RunEventKindApprovalRequested
    # A model request completed, with the tokens its provider reported.
    # The usage and cost of these events sum to the run outcome's
    # [`crate::RunOutcome::usage`] and [`crate::RunOutcome::cost`].
    # Later per-request fields may be added, so match it with `..`.
    | RunEventKindModelRequestCompleted
    # The child loop answering a `delegate` tool call
    # ([`crate::Delegation`]) finished one tool call of its own. It falls
    # between the `delegate` call's [`Self::ToolCallRequested`] and
    # [`Self::ItemCompleted`]; the child's calls open no items, and their
    # arguments and results are not reported.
    | RunEventKindDelegateToolCall
    # The next model request is sent reduced to fit the context budget.
    # Counts describe that whole request, so a reduction carried over from
    # an earlier request is reported again.
    | RunEventKindContextReduced
    # Under [`crate::model::ContextPolicy::AutoCompact`], the session tried
    # to compact earlier turns before the run's first turn request. It
    # follows [`Self::Started`] and the [`Self::ModelRequestCompleted`]
    # events of the compaction requests, each emitted as it completed. The
    # turn's [`crate::turn::HistoryActivity`] counts what its first request
    # still evicted.
    | RunEventKindCompacted
    # A model request of the run, a turn request or a compaction or round
    # summary request, failed transiently and is retried after `after`, as
    # its provider's [`crate::provider::RetryPolicy`] allows. It is
    # emitted before the wait, so cancelling the run then stops it. A turn
    # request that still fails after its last retry fails the run; a
    # summary request's failure is handled as that summary's failure.
    #
    # Only the built-in [`crate::model::ModelClient`] reports retries, and
    # only from the task that sends the request; a custom
    # [`crate::Model`] that retries on its own emits none. Later fields
    # may be added, so match it with `..`.
    | RunEventKindRetrying
    # The run offers native-sandboxed `bash`, the sandbox cannot run on
    # this host, and the harness runs the run's commands without isolation
    # instead, as [`crate::sandbox::IfUnavailable::Unsandboxed`], the
    # default, allows. It is emitted once per such run, before its first
    # turn request, and names what is missing and how to fix it, as the
    # turn's [`crate::TurnReport::sandbox_warning`] does; the model-facing
    # `bash` description states that commands run without isolation. For
    # [`crate::sandbox::SandboxUnavailableReason::UnixSocketsUnsupported`]
    # the commands still run inside the sandbox, without the socket grants.
    | RunEventKindSandboxUnavailable
    # The model named for delegated children was dropped when the
    # session's model was switched to one its server does not answer, so
    # children run on the session's model. It is emitted once, by the
    # first run after that switch, before its first turn request, as that
    # turn's [`crate::TurnReport::delegate_model_warning`] reports.
    | RunEventKindDelegateModelDropped
    # The run finished; always the last event. It follows the run's
    # settlement, so once it arrives the session transcript holds the
    # turn of a run that emitted [`Self::Started`] with its terminal
    # status, unless persistence cleanup failed (see
    # [`crate::RunOutcome::settlement`]). A run that stopped before
    # [`Self::Started`] may have recorded no turn.
    | RunEventKindCompleted
)


# Catalog key of one model, unique within a [`super::ModelCatalog`].
#
# Built-in entries use `provider/model`, such as `openai/gpt-6-luna`, so a
# model served by two providers, such as an `OpenAI` model reached with an
# API key or through a `ChatGPT` plan, has two distinct identifiers.
type ModelId = str


# Identifier of the session a run's turn belongs to.
type SessionId = str


# Identifier of one item within its run, assigned in the order items
# start.
type ItemId = int


# What an item is, known when it starts.
type ItemKind = (
    # Assistant text written beside tool calls, or streamed by a response.
    Literal["message"]
    # The run's final output.
    | Literal["output"]
    # Provider reasoning the model returned.
    | Literal["reasoning"]
    # A tool call and its result.
    | Literal["tool_call"]
)


class DeltaText(TypedDict):
    """Assistant text of a [`ItemKind::Message`] item."""

    type: Literal["text"]
    text: str
    """The text fragment."""


class DeltaReasoning(TypedDict):
    """Provider reasoning of a [`ItemKind::Reasoning`] item, such as a
    reasoning summary.
    """

    type: Literal["reasoning"]
    text: str
    """The reasoning fragment."""


class DeltaToolArguments(TypedDict):
    """Arguments of a [`ItemKind::ToolCall`] item's call, as JSON text that
    is incomplete until the last fragment.
    """

    type: Literal["tool_arguments"]
    arguments: str
    """The arguments fragment."""


# A fragment of streamed item content, carried by
# [`RunEventKind::ItemDelta`].
type Delta = (
    # Assistant text of a [`ItemKind::Message`] item.
    DeltaText
    # Provider reasoning of a [`ItemKind::Reasoning`] item, such as a
    # reasoning summary.
    | DeltaReasoning
    # Arguments of a [`ItemKind::ToolCall`] item's call, as JSON text that
    # is incomplete until the last fragment.
    | DeltaToolArguments
)


class ApprovalRequest(TypedDict):
    """One tool call waiting for its [`Decision`]."""

    arguments: Any
    """Arguments the model sent, as a JSON object."""

    call_id: str
    """Provider identifier of the call."""

    command: NotRequired[list[str] | None]
    """For a call marked [`ToolEffects::ExecutesUnsandboxed`], the exact
    argument vector, executable first, it runs with outside the sandbox
    if [`Decision::AllowUnsandboxed`] approves it: an excluded program's
    words with no shell between, or, for a `bash` command the model asks
    to run outside the sandbox, the configured Bash executable,
    `--noprofile`, `--norc`, `-c`, and the shell source; `None` for
    every other call.
    """

    effects: ToolEffects
    """What the call may change, as its tool declares it for these
    arguments; allowing [`ToolEffects::ExecutesUnsandboxed`] lets the
    command run outside the sandbox with the host's full access.
    """

    reason: NotRequired[str | None]
    """For a call marked [`ToolEffects::ExecutesUnsandboxed`], why the
    model asks to run it outside the sandbox: the `outside_sandbox_reason`
    of a `bash` call under `BashConfig::with_unsandboxed_requests`;
    `None` for every other call. Model-written and untrusted, it never
    vouches for the command: show it as the model's claim, escaped for
    display, beside the exact [`Self::command`].
    """

    run: NotRequired[RunId | None]
    """Run that made the call; `None` for a call outside a run, such as one
    from [`crate::Harness::turn`].
    """

    session: NotRequired[SessionId | None]
    """Host-created session whose turn made the call; `None` for a
    stateless run or turn.
    """

    tool: str
    """Function name of the called tool."""


# What one tool call may change.
#
# With a [`crate::approval::ApprovalHandler`] configured, every call to a
# tool that is not [`Self::ReadOnly`] waits for its decision.
type ToolEffects = (
    # Reads state without changing it, like the built-in `read`.
    Literal["read_only"]
    # Changes state outside the model's context, such as workspace files
    # or records in another system, like the built-in `write`.
    | Literal["writes"]
    # Runs commands or other actions whose effects the harness cannot
    # bound, like the built-in `bash`.
    | Literal["executes"]
    # Runs a command outside the sandbox with the harness process's full
    # access, like a `bash` call of a program
    # `BashConfig::with_excluded_command` excludes, or one with an
    # `outside_sandbox_reason` that `BashConfig::with_unsandboxed_requests`
    # honours. It runs unsandboxed only when the approval handler decides
    # [`crate::approval::Decision::AllowUnsandboxed`]; a plain allow runs
    # it inside the sandbox. Show the user the exact argument vector, since
    # the program can run any code its arguments name.
    | Literal["executes_unsandboxed"]
)


class DelegateToolActivity(TypedDict):
    """One tool call of a delegated child loop, carried by
    [`RunEventKind::DelegateToolCall`]: what a [`ToolCallItem`] reports
    without the call's arguments and result.
    """

    duration_ms: int
    """Time the call took to answer, in whole milliseconds."""

    name: str
    """Function name the child's model called."""

    status: ToolCallStatus
    """How the call was answered."""

    summary: str
    """Bounded one-line description of what the call did."""


class ContextActivity(TypedDict):
    """Content-free counts of how one provider request was reduced to fit the
    context budget.

    Reduction applies only to the copy sent to the provider: canonical turn
    messages, durable journals, and replayed history keep the original
    content. Counts describe the whole sent request, so a reduction carried
    over from an earlier request of the same turn is counted again. All counts
    are zero when the request was sent unchanged.
    """

    cleared_reasoning: int
    dropped_history_turns: int
    dropped_tool_calls: int
    elided_results: int
    shrunk_latest_write_calls: int
    shrunk_write_calls: int
    summarized_tool_calls: NotRequired[int]
    superseded_results: NotRequired[int]
    truncated_results: int


class CompactionOutcomeCompacted(TypedDict):
    """A new checkpoint was published."""

    status: Literal["compacted"]
    covered_through: TurnIndex
    """Newest turn the published checkpoint covers."""

    model: NotRequired[ModelId | None]
    """Catalog identifier of the model that answered the compaction
    requests, as their [`RunEventKind::ModelRequestCompleted`]
    events name it; `None` for a model the host supplied directly.
    The checkpoint itself records the provider's model metadata.
    """


class CompactionOutcomeNothingToCover(TypedDict):
    """The store held no uncovered turn to compact, for example because
    another handle of the session published a checkpoint covering them
    first. No model request was sent and the turn replays the store's
    checkpoint.
    """

    status: Literal["nothing_to_cover"]


class CompactionOutcomeFailed(TypedDict):
    """Compaction failed, so the previous checkpoint stays and the turn
    fell back to eviction.
    """

    kind: ErrorKind
    """Failure classification; `cancelled` for a cancelled run."""

    limit: NotRequired[LimitKind | None]
    """The run limit a `budget_exhausted` failure reached."""

    message: str
    """Bounded failure description."""

    retryable: bool
    """Whether retrying the run may succeed."""

    status: Literal["failed"]


# How an automatic compaction attempt ended.
type CompactionOutcome = (
    # A new checkpoint was published.
    CompactionOutcomeCompacted
    # The store held no uncovered turn to compact, for example because
    # another handle of the session published a checkpoint covering them
    # first. No model request was sent and the turn replays the store's
    # checkpoint.
    | CompactionOutcomeNothingToCover
    # Compaction failed, so the previous checkpoint stays and the turn
    # fell back to eviction.
    | CompactionOutcomeFailed
)


class RunFailure(TypedDict):
    """A run's failure as plain data.

    On the wire its `kind` is the [`ErrorKind::as_str`] name, and a
    [`ErrorKind::BudgetExhausted`] failure adds the reached `limit`.
    """

    kind: ErrorKind
    """Failure classification; `cancelled` for a cancelled run."""

    limit: NotRequired[LimitKind | None]
    """The run limit a `budget_exhausted` failure reached."""

    message: str
    """Bounded failure description."""

    retryable: bool
    """Whether retrying the run may succeed."""


class CompactionReport(TypedDict):
    """What a compaction attempt did."""

    outcome: CompactionOutcome
    """Whether a checkpoint was published."""


# What the native sandbox is missing on this host.
type SandboxUnavailableReason = (
    # The operating system has no native sandbox; only Linux and macOS do.
    Literal["unsupported_platform"]
    # No helper executable: the configuration names none and the host did
    # not call [`dispatch`].
    | Literal["helper_missing"]
    # The helper is missing, not executable, set-ID, or inside the
    # workspace.
    | Literal["helper_untrusted"]
    # Bubblewrap (`bwrap`) is not installed at its configured path,
    # `/usr/bin/bwrap` by default.
    | Literal["bubblewrap_missing"]
    # Bubblewrap cannot create unprivileged user namespaces.
    | Literal["user_namespaces_unavailable"]
    # The configuration grants writes and the kernel cannot confine them
    # with Landlock, which needs Linux 6.2 or later.
    | Literal["landlock_unavailable"]
    # `/usr/bin/sandbox-exec`, the macOS Seatbelt front end, is missing.
    | Literal["seatbelt_missing"]
    # Seatbelt cannot start a sandbox, for example because this process
    # already runs inside one.
    | Literal["seatbelt_unavailable"]
    # The configuration grants Unix-domain sockets, which the sandbox can
    # allow by path only on macOS and on Linux 7.1 or later, whose Landlock
    # (ABI 9) confines connections to the granted paths; Linux also allows
    # them only without the network grant. Unlike the other reasons,
    # commands still run inside the sandbox, with every Unix-domain socket
    # denied.
    | Literal["unix_sockets_unsupported"]
)


class SandboxWarning(TypedDict):
    """Warning that a run's Bash commands execute without the native sandbox,
    or, for [`SandboxUnavailableReason::UnixSocketsUnsupported`], inside it
    without a grant it cannot honor, with what is missing and how to fix it.
    """

    message: str
    """What is missing, as [`SandboxUnavailableReason::message`] states it."""

    reason: SandboxUnavailableReason
    """What is missing."""

    remedy: str
    """How to fix it, as [`SandboxUnavailableReason::remedy`] states it."""


class DelegateModelWarning(TypedDict):
    """Warning that the model a host named for delegated children
    ([`crate::HarnessBuilder::delegate_model_selector`]) was dropped when
    [`crate::Session::switch_model`] selected a model whose server does not
    answer it, so children run on the session's model, at its prices.
    """

    message: str
    """What was dropped and where children run now."""

    model: ModelId
    """Catalog identifier of the dropped model."""


class RunSummary(TypedDict):
    """How a run finished, carried by [`RunEventKind::Completed`]."""

    cost: NotRequired[Cost | None]
    """Price of [`Self::usage`], as in [`crate::RunOutcome::cost`]."""

    error: NotRequired[RunFailure | None]
    """Why the run failed, or `None` when it produced its output."""

    usage: Usage
    """Tokens of every model request, as in [`crate::RunOutcome::usage`]."""


class ServerRequestApprovalDecide(TypedDict):
    """Asks the client to decide on a tool call that changes state; it
    follows the run's `approval_requested` event for the call. A run
    whose answer does not arrive within the server's approval timeout
    fails with `approval_timeout`.
    """

    id: RequestId
    """Identifier the client's answer must carry, unique within this
    server.
    """

    jsonrpc: JsonRpcVersion
    """JSON-RPC version."""

    method: Literal["approval/decide"]
    params: ApprovalParams


class ServerRequestToolCall(TypedDict):
    """Asks the client to run a call to one of its tools; it follows the
    run's `tool_call_requested` event for the call. The run waits for
    the answer until it ends; a cancelled run stops waiting, and its
    answer is ignored.
    """

    id: RequestId
    """Identifier the client's answer must carry, unique within this
    server.
    """

    jsonrpc: JsonRpcVersion
    """JSON-RPC version."""

    method: Literal["tool/call"]
    params: ToolCallParams


# Server request the client answers with a response carrying the same
# `id`: an [`ApprovalDecision`] for `approval/decide`, or a
# [`ClientToolResult`] for `tool/call`, as its `result`. An error response
# denies the call, or rejects it, with its message as the model's
# feedback; a `result` of the wrong shape does too, and the server reports
# it with a `-32602` error without `id`. An answer to a request no run
# waits for any more is ignored.
type ServerRequest = (
    ServerRequestApprovalDecide
    | ServerRequestToolCall
)


class ApprovalParams(TypedDict):
    """Parameters of an `approval/decide` request."""

    request: ApprovalRequest
    """The call waiting for a decision, as the run's `approval_requested`
    event carries it.
    """

    session: str
    """Identifier of the run's session."""


class ToolCallParams(TypedDict):
    """Parameters of a `tool/call` request."""

    call: ClientToolCall
    """The call to run."""

    session: str
    """Identifier of the run's session."""


class ClientToolCall(TypedDict):
    """One call the model made to a client tool."""

    arguments: Any
    """Arguments as the model sent them, a JSON object the server did not
    validate against the tool's parameters.
    """

    call_id: str
    """Provider identifier of the call, as the run's `tool_call_requested`
    event carries it.
    """

    run: RunId
    """Identifier of the run that made the call."""

    tool: str
    """Name of the called tool."""


class ApprovalDecisionAllow(TypedDict):
    """Runs the call with the model's arguments."""

    decision: Literal["allow"]


class ApprovalDecisionAllowWith(TypedDict):
    """Runs the call with `arguments` instead, which must match the tool's
    parameters or the run fails as a tool failure.
    """

    decision: Literal["allow_with"]
    arguments: Any
    """Replacement arguments, a JSON object."""


class ApprovalDecisionDeny(TypedDict):
    """Does not run the call; the model receives `feedback` as its result."""

    decision: Literal["deny"]
    feedback: str
    """Why the call was denied, sent to the model."""


# A client's decision on an `approval/decide` request, the `result` of
# its answer.
type ApprovalDecision = (
    # Runs the call with the model's arguments.
    ApprovalDecisionAllow
    # Runs the call with `arguments` instead, which must match the tool's
    # parameters or the run fails as a tool failure.
    | ApprovalDecisionAllowWith
    # Does not run the call; the model receives `feedback` as its result.
    | ApprovalDecisionDeny
)


class ClientToolResult(TypedDict):
    """A client's result of a `tool/call` request, the `result` of its answer."""

    content: str
    """Text the model receives as the call's result, such as a JSON
    object's text. A result over 64 KiB is dropped, and the model is
    told the call ran but its output was too large.
    """


class ApprovalAnswer(TypedDict):
    """Client answer to an `approval/decide` server request: the request's `id` and the decision as `result`. An error response with the request's `id` denies the call with the error's message."""

    id: RequestId
    jsonrpc: JsonRpcVersion
    result: ApprovalDecision


class ToolCallAnswer(TypedDict):
    """Client answer to a `tool/call` server request: the request's `id` and the call's result as `result`. An error response with the request's `id` rejects the call, and the model receives the error's message."""

    id: RequestId
    jsonrpc: JsonRpcVersion
    result: ClientToolResult


class RequestInitialize(TypedDict):
    """Reports the protocol version and the server's features. Every other
    method except `shutdown` fails until the client sent it; a client
    checks `protocol_version` before relying on any other method.
    """

    id: NotRequired[RequestId]
    jsonrpc: JsonRpcVersion
    method: Literal["initialize"]
    params: NotRequired[InitializeParams]


class RequestSessionCreate(TypedDict):
    """Creates a durable session and opens it on this server."""

    id: NotRequired[RequestId]
    jsonrpc: JsonRpcVersion
    method: Literal["session/create"]
    params: SessionCreateParams


class RequestSessionResume(TypedDict):
    """Opens an existing session on this server."""

    id: NotRequired[RequestId]
    jsonrpc: JsonRpcVersion
    method: Literal["session/resume"]
    params: SessionResumeParams


class RequestRunStart(TypedDict):
    """Starts a run in an open session and returns its identifier at once;
    its events follow as `run/event` notifications.
    """

    id: NotRequired[RequestId]
    jsonrpc: JsonRpcVersion
    method: Literal["run/start"]
    params: RunStartParams


class RequestRunCancel(TypedDict):
    """Cancels a run this server started; a run that already finished is
    left as it is.
    """

    id: NotRequired[RequestId]
    jsonrpc: JsonRpcVersion
    method: Literal["run/cancel"]
    params: RunCancelParams


class RequestSessionTranscript(TypedDict):
    """Reads settled turns of an open session."""

    id: NotRequired[RequestId]
    jsonrpc: JsonRpcVersion
    method: Literal["session/transcript"]
    params: SessionTranscriptParams


class RequestSessionUsage(TypedDict):
    """Sums the tokens and cost of an open session's settled turns."""

    id: NotRequired[RequestId]
    jsonrpc: JsonRpcVersion
    method: Literal["session/usage"]
    params: SessionParams


class RequestShutdown(TypedDict):
    """Cancels every run in flight, waits for their last events, answers,
    and exits.
    """

    id: NotRequired[RequestId]
    jsonrpc: JsonRpcVersion
    method: Literal["shutdown"]
    params: NotRequired[ShutdownParams]


# Client request: `jsonrpc`, `id`, `method`, and the method's `params`, which may be omitted when every parameter has a default. A message without `id` is a client notification, which the server executes but never answers.
type Request = (
    RequestInitialize
    | RequestSessionCreate
    | RequestSessionResume
    | RequestRunStart
    | RequestRunCancel
    | RequestSessionTranscript
    | RequestSessionUsage
    | RequestShutdown
)
