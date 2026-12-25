# `ag-router` guide

The full contract behind the [README](../README.md): provider specifications, response
handling, retries, streaming, and each built-in provider. Start with the README; come
here when you need the details. The API docs on each type carry the exact signatures.

## Overview

One Rust API for structured chat requests to Muse, `DeepSeek`, Kimi, Qwen, Z.ai GLM,
Tencent Hy (through TokenHub), Google Gemini (`gemini`, through the Gemini API's
OpenAI-compatible endpoint), `OpenAI` (`openai`, through the Responses API, or
`chatgpt`, billed to a ChatGPT plan), Anthropic Claude (`anthropic`, through the
Messages API), MiniMax (`minimax`, through its Anthropic-compatible Messages API), and
any OpenAI-compatible Chat Completions server (`openai-compatible`), such as Ollama,
llama.cpp, LM Studio, or vLLM. The host supplies provider credentials and chooses the
model explicitly as `provider/model`. The model component may itself contain `/`. Every
request requires a named JSON Schema response format. The router returns locally
validated JSON or generic function calls for the caller to execute.

## Provider specifications

Each provider is a `ProviderSpec`: its `WireProtocol` (`ChatCompletions`, `Responses`,
or `AnthropicMessages`), base URL, `Auth` (none, a bearer key, a named header, or a
refreshing `CredentialSource`), extra headers and query parameters, and request policy:
structured-output mode, reasoning mapping, reasoning-text replay, output-bound field,
image input, prompt cache key, and context-overflow markers. `ProviderSpec::new` starts
from the standard request for the protocol with no optional capabilities, so a host adds
an OpenAI-compatible, Responses, or Anthropic Messages provider without code changes.
Provider quirks are opt-ins: the legacy `max_tokens` field (`with_max_tokens_field`; the
default is the current `OpenAI` field `max_completion_tokens`, which some compatible
servers ignore, leaving output unbounded), turn instructions joined to the preceding
user message (`with_instruction_placement(InstructionPlacement::JoinPreviousUser)`),
reasoning-text replay, and tool-result names. Each Chat Completions preset states its
output-bound field and enables the quirks its provider needs. Chat Completions states
the schema in the prompt by default (`StructuredOutputMode::SchemaPrompt`). Its
fallback, `StructuredOutputMode::ForcedTool`, offers a request with tools an unforced
`final_output` tool too, and reads that tool's arguments as the answer. Every answer is
validated locally with `OutputSchema::parse_and_validate`, which first drops leading
`<think>` reasoning and accepts a plain-text reply as `answer` under a schema requiring
only that property. The built-in providers are `preset`s routed as `anthropic`,
`chatgpt`, `deepseek`, `gemini`, `kimi`, `minimax`, `muse`, `openai`,
`openai-compatible`, `qwen`, `tencent`, and `zai`; every preset except
`openai_compatible` is tailored to one model and serves only that model
(`ProviderSpec::for_model`). A router routes `provider/model` to the specification for
that model, else to the provider's model-independent one, so it can hold one preset per
model; a model no specification serves fails with `ModelError::NoProviderSpec`. Of
duplicate specifications the router keeps the first in every build;
`Router::with_override` replaces one. `ProviderSpec::validate` rejects a specification
no request can be sent with, and every request runs it before any network access,
failing with `ModelError::InvalidProviderConfig` naming the field. With an `Auth` other
than `Auth::None`, the base URL must be `https`, or plain `http` to a loopback address,
as `checked_base_url` decides; `LocalServer` applies the same rule to its key, and the
`ChatGPT` sign-in to its authorization server. Header and query values, and credentials
or a query in the base URL, are never printed by debug output or errors, and all these
requests follow no redirect, so keys never reach another host. Plain `http` to a
loopback address goes there directly when a proxy is configured; every other request
uses the proxy settings of the environment. `Router::new`, `LocalServer::new`, and the
`OpenAiEmbeddings` constructors build the HTTP client up front and fail instead of
panicking when it cannot be built, such as when the system provides no CA certificates:
`Router::new` and `LocalServer::new` with `HttpClientError`, the embeddings with
`ModelError::InvalidProviderConfig`.

## Responses

The public response contract is always JSON Schema. Muse receives native `json_schema`
wire requests; `DeepSeek`, Kimi, Qwen, and Z.ai use their supported `json_object` mode
plus a schema instruction, except Kimi K3.1 Pro (`kimi-k3.1-pro`), Tencent, and Gemini,
which state the schema the same way and send the `json_schema` response format on
requests without tools; all of them undergo the same local validation. Tool calls are
intermediate responses and are never executed by this crate. A response stopped at its
output-token limit, or an Anthropic paused turn, returns as `Completion::Truncated` with
the text and calls it got to; it is never validated, and the call the stop cut short
carries `{}` as its arguments. A Chat Completions response that reports finishing for
its calls is read the same way, with `length` as its finish reason, when the arguments
of its last call are not JSON and its `native_finish_reason`, the provider's own reason
a gateway such as OpenRouter passes on, reports the output limit (`length` or
`max_tokens`, in any letter case) or, when there is none, its output tokens reached the
bound the request sent. Text a model writes beside its calls is kept on the first call
(`ToolCall::assistant_text`) and replayed as that assistant message's `content`. The
thought signature a Chat Completions provider attaches to a call, as Gemini's
`OpenAI`-compatible endpoint does under `extra_content.google.thought_signature` on a
response's call or a streamed call fragment, is kept on that call
(`ToolCall::thought_signature`) with where it came from: the specification identifier,
the model, and the server's origin (`ThoughtSignature::origin`), a SHA-256 digest of the
base URL without a trailing `/`, so a token a gateway carries in its path is never
recorded. It is replayed on the same call, in the same place, only to a Chat Completions
request matching all three, so another server or model sharing an identifier, as local
servers and gateways share `openai-compatible`, never receives it; Responses, Anthropic
Messages, and any other provider never do either. Gemini signs only the first call of a
step; when that call is a forced-tool answer dropped so the step's other calls run
first, its signature moves to the first kept call. The `reasoning_details` array that
OpenRouter returns on a reasoning model's assistant message, and expects back unchanged
and in order, is kept on the step's first call (`ToolCall::reasoning_details`) as the
JSON it sent, bound the same way (`ReasoningDetails`), and replayed on that step's
assistant message under the same rule. Streamed entries are joined as OpenRouter's own
SDK joins them: consecutive `reasoning.text` deltas until one carries a signature, and
consecutive `reasoning.summary` deltas, merge into one entry; every other entry, such as
`reasoning.encrypted`, stays whole. The array as JSON is bounded by the same 2 MiB as a
response's content (`RESPONSE_CONTENT_LIMIT_BYTES`, `ReasoningDetails::json_bytes`),
which encrypted entries and field names can exceed while the reasoning text stays under
its own limit; such a step fails as `ModelError::ResponseContentTooLarge` rather than
replay part of the array. Since the array goes back unchanged, a caller fitting a
conversation into a context window cannot shrink it. In `ForcedTool` structured output,
when the dropped answer was the step's first call, the whole array still replays with
the kept calls, so an encrypted entry tied to the dropped call may not match them;
whether OpenRouter's Gemini models accept that is unverified against a live endpoint.
Debug output of `ReasoningDetails` shows its entry count and entry `type`s and redacts
their content. An optional `GenerationOptions::prompt_cache_key` is sent as
`prompt_cache_key` to Muse, Kimi, and Tencent, which reuse a cached prefix for requests
sharing a key; `DeepSeek`, Gemini, Qwen, and Z.ai requests leave it off. A request that
asks for another schema than the conversation it continues sets
`GenerationOptions::prefix_schema` to the conversation's schema: `DeepSeek`, Kimi, Qwen,
Z.ai, Tencent, and Gemini keep stating that one in their leading schema instruction, so
the request keeps the cached prefix (`Router::keeps_prefix_across_schemas`), and the
caller states the requested schema after the conversation; Muse receives the requested
schema natively. Provider selection is explicit; routing does not retry a request on
another provider.

## Retries

Each specification retries failed requests under its `RetryPolicy`
(`ProviderSpec::with_retry`). The default, which every preset keeps, retries a server
error (`500`, `502`-`504`) or an overloaded `529` up to five times, and two connection
failures. Each of those retries waits an exponential backoff from one second capped at
five, with equal jitter, or the provider's `Retry-After` (delta-seconds or an HTTP date,
capped at sixty seconds) when longer. A stream that drops or closes before any output
arrives is sent again under the same budget; one that drops once output arrived never
is. A transient failure a provider reports inside a Chat Completions or Anthropic
Messages stream is retried as the HTTP status it stands for, even after output arrived:
an `error` whose `code` is `429`, `500`, `502`-`504`, or `529` or names a rate limit,
server error, overload, or timeout, or whose `type` does when it has no `code`, such as
Anthropic's `overloaded_error`. A Chat Completions `error` is read the same wherever it
is reported: on a stream chunk, on the choice, or in one JSON body answered with `200`.
A Chat Completions response that ends with `finish_reason: "error"` and no `error`,
streamed or as one JSON body, is retried as a `500`, and fails as one once retries run
out, saying the provider gave no detail. The failed response is discarded, so none of
its text or tool calls reaches the completion, and
`CompletionMetadata::discarded_responses` lists it as a `DiscardedResponse` with the
usage it reported; a Chat Completions stream is read on for at most three seconds after
its error for that usage. A response that reported none is listed once its output had
started, with unknown usage and the characters it had streamed (`output_chars`), also
when it ends the request: a stream that dropped or closed early, or was stopped for
repeating itself, fails with metadata that lists it. `with_retried` turns a `RetryKind`
off, and the builder also sets the attempts, base delay, caps, and `Jitter`. A spent
quota (`402`, or a `429` reporting one) and a timed-out request are never retried.
`Router::execute_observed` reports each retry to a `RetryObserver` before its wait, and
dropping the request future stops a pending wait.

A completion's metadata records how its request was delivered:
`CompletionMetadata::attempts` counts the times it was sent, `1` when it was not
retried, `retry_wait` the time waited between them, and `time_to_first_output` the time
from sending the attempt that answered until its response's first stream event that
starts or continues text, reasoning, or a tool call. A response that arrived as one JSON
body, or a stream that carried no output, has no `time_to_first_output`. The metadata of
a failed response carries the same. A failure without a response has no metadata:
`ModelError::attempts` and `ModelError::retry_wait` report how often its request was
sent, so a request whose retries ran out shows them.

### Rate limits

A `429` without a spent-quota marker is waited out instead, on its own budget. Each
retry waits until the reset the response reports, plus a jittered margin of up to a
second: its `Retry-After`, or else the reset of the limit its headers report spent
(`x-ratelimit-remaining-*`, `anthropic-ratelimit-*-remaining` at zero), among
`x-ratelimit-reset-requests` and `x-ratelimit-reset-tokens` (durations such as `6m0s`),
the `anthropic-ratelimit-*-reset` headers (RFC 3339), and `x-ratelimit-reset` (seconds
from now, or Unix seconds or milliseconds), or the soonest of them when none reports
itself spent. They are read from the response headers or from the headers a gateway
echoes in a JSON error body, and a reset given as a time is read against the response's
`Date`, so a skewed local clock does not change the wait. Without a reported reset the
backoff doubles up to thirty seconds.

One call waits on rate limits for at most fifteen minutes in total
(`RetryPolicy::with_max_rate_limit_wait`), of which at most five on backoff with no
reported reset (`with_max_rate_limit_backoff_wait`), and thirty retries. A reported
reset past what is left of the total fails the request at once: its error says when the
limit resets, and `ModelError::retry_after` returns that reset uncapped.

## Streaming

Requests of every protocol stream (`stream: true`). Chat Completions also asks for usage
with `stream_options.include_usage`, which every preset keeps;
`ProviderSpec::with_stream_usage(false)` turns it off for a server that rejects it. A
stream has no wall-clock limit, so one that keeps making progress is read to its end. It
fails as timed out after 5 minutes of silence, or after 30 minutes without model
progress, when it sends only keepalives, such as SSE comment lines, Anthropic `ping`
events, and empty deltas; the longer window lets hidden reasoning run. A Chat
Completions or Anthropic Messages server that ignores `stream` and answers with one JSON
body is read as before, but must finish that body within the same 30 minutes, and an
error body within 5 minutes. `Router::execute_streamed` reports each `ResponseDelta`
(text, reasoning, or a call's arguments by its position) to a `DeltaObserver` as it
arrives. The returned completion is decoded exactly as an unstreamed response would be,
so deltas only preview it. Answer text that starts repeating one short unit over a long
stretch, such as filler looping inside a JSON string, stops the stream with
`ModelError::RepetitiveOutput` instead of running to the output bound; reasoning and
ordinary tool arguments are not watched. A failure reported inside a stream is
classified like an HTTP rejection, and a stream that ends before its response finishes
is a transport failure. When a failed stream is sent again, the retry reported to the
`RetryObserver` ends the deltas of the discarded response, and the retried response
reports its own from the start. A Responses stream's `error` and `response.failed`
events are not retried.

## Recording exchanges

`Router::with_exchange_recording(directory)` writes every HTTP exchange with a provider
for diagnosing what was sent and what came back; a router records nothing without it.
The files go to a new directory inside `directory`, named by the process's start time
and id, so processes sharing `directory` never share a file name, and the routers of one
process share that directory and its numbering. Each attempt of a request, so each retry
and each stream sent again, is one exchange of four files named by its number, such as
`0001-request-head.json` (the provider's `origin`, the `route` the router appended to
the base URL, and request headers), `0001-request.json` (the body as sent),
`0001-response-head.json` (status and headers, or the `error` of a request left
unanswered), and `0001-response.sse`, `.json`, or `.txt` (the body as far as it was
read, appended while it arrives). The repository's replay suite serves such recordings
back to the router: `crates/ag-router/tests/fixtures/replay/README.md` describes how to
scrub one into a regression case.

Secrets stay off disk. Of the endpoint only the scheme, host, and port are written, so
never its credentials, base path, or query. Request header values are written as
`<redacted>` unless the header is `accept`, `content-type`, `user-agent`,
`anthropic-version`, `anthropic-beta`, or `session-id`, and of the response headers only
the content type, date, request identifiers, and rate-limit and retry headers are
written. Bodies are written as they are, so the directory holds the prompts, the content
they carry, and the model's output: name one that nothing the model runs can write. The
`ChatGPT` sign-in and token refresh are not recorded.

On Unix the directories are created with mode `0700` and the files with `0600`, and a
`directory` that exists and that other users can access is refused instead of changed.
Every file is created anew without following a link, so a name that exists ends the
recording. A `directory` with a `..` component is refused: its target depends on links
the path does not show.

Recording never fails or blocks a request: a writer thread takes the records from a
bounded queue. A file that cannot be written, or a full queue, ends the recording for
the process, which is reported once: on standard error, or to the function
`Router::with_reported_exchange_recording` takes, for a host that owns the terminal. The
process keeps its recorders until it exits, so nothing waits for the writer on its own:
a process that exits right after a response calls `flush_exchange_recordings(timeout)`
first, which blocks until the records queued so far are written, the writer stopped
because it could not write, or the timeout passed, and returns whether none is left.

## Embeddings

Embeddings are separate from chat routing and leave it unchanged. An `EmbeddingRequest`
names the model as `provider/model` and carries one or more texts. The `EmbeddingRouter`
sends it to the `EmbeddingProvider` serving that model, never to another one, and
answers with an `EmbeddingResponse`:

- **Vectors.** One per text, in request order, each with the model's `dimensions` finite
  values. A provider answer that breaks this is `EmbeddingError::InvalidResponse`.
- **Model metadata.** `EmbeddingModel` gives `dimensions`, `max_input_tokens`, an
  optional price in micro-USD per million input tokens, and `stable_id`
  (`provider/model@revision`). Read it before embedding with `EmbeddingRouter::model`.
- **Usage and cost.** `EmbeddingUsage` reports the input tokens the provider counted,
  and the cost in micro-USD, rounded up and saturating at `u64::MAX`, when the model is
  priced.
- **Providers.** The router passes a request's whole batch to the provider, so a
  provider whose endpoint caps a call splits the batch itself, and one that computes on
  the CPU does so off the async runtime. Model identifiers contain no whitespace or `@`
  and match exactly, so a stable identifier names one model and revision.
- **Secrecy.** An `EmbeddingError` and the `Debug` output of a request, response,
  router, or fake show counts and identifiers, never input text, vectors, or
  credentials. An `EmbeddingProvider` keeps that promise by failing with
  `EmbeddingError::Provider`, which carries at most an HTTP status.

### OpenAI-compatible embeddings

`OpenAiEmbeddings` sends `POST {base}/embeddings` as OpenAI defines it, which Ollama,
vLLM, LM Studio, and llama.cpp also serve:

- **Presets.** `OpenAiEmbeddings::openai` serves `openai/text-embedding-3-small` ($0.02
  per million input tokens, 1,536 values), `openai/text-embedding-3-large` ($0.13,
  3,072), and `openai/text-embedding-ada-002` ($0.10, 1,536), each taking 8,192 tokens
  per text. The two `text-embedding-3` models take a shorter length through the
  `dimensions` argument, sent as the `dimensions` parameter; a shortened model has its
  own revision, such as `1-d256`, so its vectors never compare with those of another
  length.
- **Any compatible server.** `OpenAiEmbeddings::compatible` serves the host-named model
  as `openai-compatible/{model}`, whose name may contain `/`. The host states its vector
  length and input limit; it is unpriced unless
  `with_price_micro_usd_per_million_tokens` sets a price, and its key is optional.
  `with_dimensions_parameter` sends `dimensions` to a server that shortens vectors, and
  `with_revision` renames the vector space when the server's model changes.
- **Transport.** Requests use the router's transport and `RetryPolicy` (`with_retry`,
  `with_retry_observer`), follow no redirect, and mark the key and any `with_header`
  value sensitive. A failure is `EmbeddingError::Provider` with at most the HTTP status;
  a text the server rejects as over the model's window is `EmbeddingError::InputTooLong`
  with its position, which a rejected batch finds by halving it, and an interrupted
  answer is requested again under the retry budget, and an answer that is not the
  expected JSON, or whose `index` values are not exactly one per text, is
  `EmbeddingError::InvalidResponse`. Nothing carries the key, a text, or the server's
  reply.
- **Batching.** A request's texts go out in calls of at most 2,048 texts
  (`with_max_batch_inputs` lowers it), 300,000 bytes of text, and as many as the model's
  vector length lets one answer fit the response limit. The vectors are joined in input
  order, and the input tokens are summed from `usage.prompt_tokens`, zero for a server
  that reports none.
- **Normalization.** Vectors come back as the server sends them. OpenAI documents its
  embeddings as normalized to length 1; another server may not normalize, and a host
  that needs unit vectors scales them itself.

With the `test-utils` feature, `FakeEmbeddingProvider` serves host tests without network
access. It derives a unit-length vector from the text alone, counts whitespace-separated
words as tokens, and rejects a text over the model's limit. `with_vector` pins the
vector of a text and `with_failure` fails the next call with a status; `calls` and
`received` show what the host sent.

### Local ONNX embeddings

The `local-onnx` feature, off by default, adds `LocalOnnxProvider`, which embeds text in
process with a BERT-style ONNX model on [tract](https://github.com/sonos/tract)'s
portable pure-Rust runtime, with no network access and nothing downloaded. The host
names a directory and the SHA-256 checksum it expects of each file; loading refuses a
file that does not match before it parses it. The directory holds:

| File                   | Content                                                 |
| ---------------------- | ------------------------------------------------------- |
| `onnx/model_int8.onnx` | The ONNX model, taking `input_ids` and `attention_mask` |
| `tokenizer.json`       | A lowercasing BERT `WordPiece` tokenizer                |

`LocalOnnxProvider::mxbai_embed_xsmall_v1_int8` loads `mxbai-embed-xsmall-v1` quantized
to 8 bits from Hugging Face revision `e6ac24e5d6efb8782b59de1647b3ececb4ece94e`, whose
files have these checksums:

| File                   | SHA-256                                                            |
| ---------------------- | ------------------------------------------------------------------ |
| `onnx/model_int8.onnx` | `952f996d8cf46c311ee8654a750fa942b71c8b94aabe69d043dbb2bcaff5528e` |
| `tokenizer.json`       | `da0e79933b9ed51798a3ae27893d3c5fa4a201126cef75586296df9b4d2c62a0` |

It serves `local/mxbai-embed-xsmall-v1-int8` at revision `e6ac24e5` with 384 dimensions
and 512 input tokens. `LocalOnnxProvider::identifier` is
`mxbai-embed-xsmall-v1-int8@e6ac24e5`, the name to store beside its vectors.
`LocalOnnxProvider::load` takes any `EmbeddingModel` whose dimensions the ONNX model
produces.

A text becomes `[CLS]`, at most 510 `WordPiece` tokens (the model's input limit less
two), and `[SEP]`; a longer text is cut. The tokenizer lowercases, strips accents,
splits on whitespace and punctuation, and cuts words into the longest pieces the
vocabulary holds, as Hugging Face's `tokenizers` does; a special token written in the
text, such as `[CLS]`, is plain text. The vector is the mean of the model's last hidden
states over the tokens, scaled to unit length.

Inference runs on a thread of its own, one text at a time across callers, not on the
async runtime's threads. A model cannot be interrupted, so a caller that stops waiting
leaves the thread to finish alone, and the runtime does not wait for it when it shuts
down. Loading blocks while it reads, checks, and optimizes the model, so call it from
`tokio::task::spawn_blocking` or a thread of its own. On x86-64, the first load makes
tract run without AVX2 and FMA for the rest of the process, whatever `TRACT_CPU_ISA`
says: its portable kernels give the same vectors on every processor, including those
that lack AVX2 and FMA, and are far faster than its AVX2 int8 kernels. tract detects the
features once, so no other tract code may run before the first load.

```rust,ignore
use std::sync::Arc;

use ag_router::{
    EmbeddingProvider, EmbeddingRequest, EmbeddingRouter, LocalOnnxFiles, LocalOnnxProvider,
};

async fn embed() -> Result<(), Box<dyn std::error::Error>> {
    let files = LocalOnnxFiles::new(
        "/models/mxbai-embed-xsmall-v1",
        "952f996d8cf46c311ee8654a750fa942b71c8b94aabe69d043dbb2bcaff5528e",
        "da0e79933b9ed51798a3ae27893d3c5fa4a201126cef75586296df9b4d2c62a0",
    );
    let provider =
        tokio::task::spawn_blocking(move || LocalOnnxProvider::mxbai_embed_xsmall_v1_int8(&files))
            .await??;
    println!("storing vectors as {}", provider.identifier());
    let provider: Arc<dyn EmbeddingProvider> = Arc::new(provider);
    let router = EmbeddingRouter::new([provider]);

    let answer = router
        .embed(&EmbeddingRequest::new(
            "local/mxbai-embed-xsmall-v1-int8",
            ["first text", "second"],
        ))
        .await?;
    println!("{} vectors", answer.vectors().len());

    Ok(())
}
```

## OpenAI-compatible servers

`openai-compatible` applies a conservative policy for servers whose extensions are
unknown: the API key is optional (`None` sends no `Authorization` header), requests
carry only `model`, `messages`, `tools`, `response_format`, the legacy `max_tokens`, and
the `stream` and `stream_options` fields every streamed Chat Completions request sends
(Ollama, llama.cpp, LM Studio, and vLLM report streamed usage only when asked;
`with_stream_usage(false)` drops `stream_options`), with no `prompt_cache_key`,
reasoning controls, or image input, and turn instructions join the preceding user
message for chat templates that require alternating roles. A server that supports more
opts in with the preset's `with_*` methods, such as `with_image_input(true)` or
`JsonSchema` structured output. The schema is stated in a leading system message like
Kimi and Qwen, worded to invite tool calls before the final JSON answer because small
local models read an unconditional "return only JSON" as forbidding them; requests
without tools also send the `json_schema` response format, which Ollama, llama.cpp, LM
Studio, and vLLM all accept. Reasoning a server returns is not replayed, so the history
stays portable. Context overflow is recognized from the shared `OpenAI` markers and
llama.cpp's `exceed_context_size_error`. `LocalServer` reads such a server's model
inventory (`LocalServer::inventory`: Ollama's `/api/tags` and `/api/show` with context
windows, tool support, and loaded windows from `/api/ps`, else `GET {base}/models`)
under two-second request timeouts, and the window the server runs a model with
(`LocalServer::running_model`), loading an unloaded Ollama model first because Ollama
reports the window only for loaded models. Other servers state the window in the model's
entry of the models API, beside the largest response they write: the window they
enforce, as vLLM's `max_model_len` or a `loaded_context_length`, which takes precedence,
else the one the model supports, as OpenRouter's `context_length`.

## DeepSeek

`deepseek` sends Chat Completions requests to `{base_url}/chat/completions` with a
bearer key; `DeepSeek`'s base URL is `https://api.deepseek.com`, without a version path.
Structured answers use `json_object` mode, the only one `DeepSeek` documents, with the
schema stated in the leading system message; `DeepSeek` blanks an answer that is not
valid JSON, which then fails local validation. Efforts go out as `reasoning_effort`
under the names `DeepSeek` documents: `low`, `high` for `medium`, `high`, and `xhigh`,
and `max`. Every model thinks by default, and a request with tools fails unless every
earlier assistant message carries non-empty `reasoning_content`, so the preset replays
it for any model. A replayed assistant message without reasoning, such as one a model
without reasoning wrote before a switch, carries a short placeholder instead, as it does
for Kimi and Qwen; only `tencent` and `zai` omit the field. The output bound is sent as
`max_tokens`, and only `deepseek-flash` reads images. Usage reports cache hits as
`prompt_cache_hit_tokens` and reasoning tokens under `completion_tokens_details`; an
overflow carries the shared "maximum context length" marker. `DeepSeek` also serves the
Responses and Anthropic Messages APIs; the preset uses Chat Completions because it
documents the `reasoning_content` replay contract the harness relies on, while its
Responses API accepts no encrypted reasoning.

## Z.ai

`zai` sends Chat Completions requests to `{base_url}/chat/completions` with a bearer
key; Z.ai's international base URL is `https://api.z.ai/api/paas/v4`. Its mainland
platform, `https://open.bigmodel.cn/api/paas/v4`, has its own accounts and prices, and
recorded costs assume the international endpoint's list prices. Structured answers use
`json_object` mode, the only one Z.ai documents, with the schema stated in the leading
system message. GLM-5.3 and GLM-5.3-Flash always think and accept only the `low`,
`high`, and `max` efforts, so `reasoning_effort` carries `high` for `medium` and `max`
for `xhigh`. Both clear earlier reasoning unless `thinking.clear_thinking` is `false`,
so every request sends `"thinking":{"clear_thinking":false,"type":"enabled"}` and
replays recorded reasoning unmodified as `reasoning_content`, as Z.ai asks. GLM keeps
replayed reasoning as its own earlier thinking and documents no rejection without it, so
a message without reasoning carries no `reasoning_content` rather than the placeholder.
The output bound is sent as `max_tokens`, and only `glm-5.3-flash` reads images. Usage
reports cache hits under `prompt_tokens_details.cached_tokens`; an overflow carries
Z.ai's documented "Prompt too long" message. A model the preset does not know gets no
reasoning control, replay, or image input.

## Tencent

`tencent` sends Chat Completions requests to `{base_url}/chat/completions` with a bearer
key; Tencent Cloud TokenHub's international base URL is
`https://tokenhub-intl.tencentcloudmaas.com/v1`. Its Guangzhou site,
`https://tokenhub.tencentcloudmaas.com/v1`, takes other keys, and recorded costs assume
the international list prices. TokenHub documents the `json_schema` response format, so
structured answers state the schema in the leading system message and send that format
on requests without tools, like Kimi K3.1 Pro; a request with tools carries only the
schema instruction, since TokenHub documents no response format beside tools. Hy4 flash
takes the `low`, `medium`, and `high` efforts TokenHub documents as `reasoning_effort`,
so `xhigh` and `max` go out as `high`, its default depth. TokenHub returns
`reasoning_content` and asks for it back unchanged, so the preset replays recorded
reasoning as given, and a message without reasoning carries no `reasoning_content`
rather than the placeholder. It sends no `thinking` object: Hy4 flash reasons at its
default depth without one. The output bound is sent as `max_completion_tokens`, which
TokenHub prefers, and `prompt_cache_key` is sent. Usage reports cache hits under
`prompt_tokens_details.cached_tokens`; an overflow carries TokenHub's documented "The
number of input tokens exceeds the model's context limit" message. TokenHub also serves
the Responses and Anthropic Messages APIs; the preset uses Chat Completions because
TokenHub documents its fields, including the `reasoning_content` replay contract, in
full. A model the preset does not know gets no reasoning control, replay, or image
input.

## Gemini

`gemini` sends Chat Completions requests to `{base_url}/chat/completions` with a Google
AI Studio key as a bearer token; the Gemini API's OpenAI-compatible base URL is
`https://generativelanguage.googleapis.com/v1beta/openai`, a beta endpoint. Structured
answers state the schema in the leading system message and send the `json_schema`
response format on requests without tools, as for Tencent. Efforts go out as
`reasoning_effort`, which the endpoint maps to each model's `thinking_level`: Gemini 4
Neon takes `low`, `medium`, `high`, and `xhigh`, so `max` goes out as `xhigh`; Gemini 4
Carbon stops at `high`, so `xhigh` and `max` go out as `high`. Gemini 4 models always
think, and the endpoint returns no reasoning text unless a request asks for thought
summaries, which the preset does not, so nothing is replayed as `reasoning_content`.
Each step's tool calls instead carry thought signatures under
`extra_content.google.thought_signature`, which Gemini rejects a later request without;
they replay as [Responses](#responses) describes. The output bound, which covers
thinking and answer together, is sent as `max_tokens`. Gemini caches prefixes implicitly
and documents no `prompt_cache_key`, so the key is not sent. Usage arrives in the final
streamed chunk, with cache hits under `prompt_tokens_details.cached_tokens` and
reasoning tokens under `completion_tokens_details.reasoning_tokens` when the endpoint
reports them. Google documents no overflow message; the preset recognizes the "exceeds
the maximum number of tokens allowed" message the Gemini API is reported to return. A
model the preset does not know gets no reasoning control or image input.

## OpenAI

`openai` sends requests to `{base_url}/responses`, the only `OpenAI` API that offers
function tools to the current GPT models. Requests are stateless (`store: false`) and
streamed; the router reads the server-sent events and returns one completion, so callers
see the same contract as every other provider. System messages travel as `developer`
messages, the schema is a native but non-strict `json_schema` text format beside
non-strict function tools, `parallel_tool_calls` is on, and `prompt_cache_key` is sent.
The reasoning items of a response are returned as one JSON array in the reasoning
content of its first call or output, and replayed verbatim before that assistant turn;
reasoning content that is not such an array is omitted. A stored tool-call identifier
longer than the API's 64-character `call_id` limit, such as one another provider issued,
is sent in a form of at most 64 bytes ending in a digest of it, in the call and its
result alike; the form depends only on the identifier unless it collides with another
identifier of the same request, and the stored conversation keeps the original. Usage
reports cached input tokens and, where the model reports them, cache writes. An overflow
is recognized from an HTTP rejection or from a streamed `response.failed`, a response
cut short reports its `incomplete_details` reason, and a stream that closes before its
terminal event is a transport failure. Output text, reasoning summary, and
function-argument deltas reach a `DeltaObserver`. The `Task` surface supports chat only.

## Anthropic

`anthropic` sends streamed requests to `{base_url}/messages` with the key in `x-api-key`
and the protocol's `anthropic-version: 2023-06-01` header, which `with_header` replaces.
System messages become top-level `system` blocks, consecutive messages of one role
merge, tool results return as `tool_result` blocks, and images as base64 `image` blocks.
A tool-call identifier outside the API's `^[a-zA-Z0-9_-]+$`, such as another provider's
`read:0`, is sent as its accepted characters followed by a digest of it, such as
`read_0_…`, in the call and its result alike, depending only on the identifier unless it
collides with another identifier of the same request, while thinking markers still place
calls by their stored identifiers. A request without an output bound sends `max_tokens`
16,000 (`ProviderSpec::with_fallback_max_tokens`), since the API requires one. By
default (`StructuredOutputMode::Prompt`) the schema is stated in a last `system` block
and the answer is free text that local validation checks: under the native
`output_config.format`, Claude Opus 5.5 looped inside a long JSON string until
`max_tokens`. `with_structured_output(StructuredOutputMode::JsonSchema)` selects the
native format instead, and each mode is the other's fallback
(`Router::structured_output_fallback`), which a request picks with
`GenerationOptions::structured_output`. `with_native_structured_output(false)` declares
an Anthropic-compatible API without `output_config.format`: the prompted mode then has
no fallback, and a specification or request in JSON Schema mode is rejected. With
`StructuredOutputMode::ForcedTool` the answer is a `structured_output` tool whose input
is the answer, forced only for a specification without a reasoning mapping, since
thinking forbids a forced tool. The native schema keeps only the JSON Schema keywords
Anthropic structured outputs support: constraints such as `maxItems`, `minimum`, or
`maxLength` move into the field's `description`, `oneOf` becomes `anyOf`, every object
sets `additionalProperties: false`, and `anyOf` or `allOf` shapes the API rejects are
merged into accepted ones where that is safe, while the response is still validated
against the full schema. A reasoning effort is sent as `output_config.effort` with
summarized adaptive thinking. A response's signed `thinking` and `redacted_thinking`
blocks are returned as one JSON array in the reasoning content of its first call or
output, with markers where its text and calls went, and replayed verbatim in that order;
other reasoning content is omitted. Signed thinking survives only history that grows, so
`Router::replays_turn_instructions` tells callers to replay earlier turns' instructions
as first sent. Text, thinking, and tool-argument deltas reach a `DeltaObserver`,
thinking blocks separated by a blank line, and a forced-tool answer streams as text,
after any text the model wrote before the call, which the completion leaves out of the
answer. Unless `with_cache_breakpoints(false)` turns it off, the last tool definition,
the first and last `system` blocks, and the last message's last block that is not signed
thinking carry a `cache_control: {"type": "ephemeral"}` breakpoint, at most the API's
four, so a request repeating an earlier prefix reads it from the prompt cache. The first
`system` block's own breakpoint lets requests with the same tools but a different output
schema share it. Usage counts cache reads and writes as input and reports the writes. A
`max_tokens`, `pause_turn`, or `refusal` stop is an incomplete response; one that
stopped at the output bound keeps the bounded tail of the last content it generated,
here and for the other protocols, so a runaway response can be diagnosed. A
`model_context_window_exceeded` stop or a "prompt is too long" `400` is a context
overflow, and an HTTP `529` keeps its status for the caller's overload handling. A
stream `error` event fails as the HTTP status its type stands for, such as `529` for
`overloaded_error`, and is retried as the policy retries that status, reported to the
`RetryObserver`, whether or not content had begun.

## MiniMax

`minimax` sends the Anthropic Messages requests above to `{base_url}/messages` with a
bearer key; MiniMax's base URL is `https://api.minimax.io/anthropic/v1`. MiniMax
recommends this API over its Chat Completions one, and it carries what the preset needs:
the schema stated in a `system` block, efforts, images, and signed thinking replayed
verbatim. MiniMax-M3.1-Flash always thinks and takes `low`, `medium`, `high`, `xhigh`,
and `max` under their own names as `output_config.effort`. It asks for its `thinking`
blocks back unchanged, so they replay as Claude's do, and reasoning another provider
wrote is left out. MiniMax caches prefixes on its own and documents no `cache_control`,
so requests mark no breakpoints. Of `output_config` it documents only `effort`, so the
preset turns native structured output off and the schema always stays in the prompt, and
of adaptive thinking it documents no `display`, so requests leave it out. It documents
no overflow message, so only the shared markers classify one. A model the preset does
not know gets no reasoning control or image input.

## ChatGPT plan

`chatgpt` sends the same Responses requests billed to the user's ChatGPT plan through
OpenAI's "Sign in with ChatGPT" instead of API credits. Its preset authenticates with
`Auth::Credential`, a `CredentialSource` the router asks for a token before each
request. It also sends the prompt cache key as the `session-id` header, from which the
plan backend derives prompt-cache affinity; without it, a session's requests reach
machines that do not hold their cached prefix. `chatgpt::ChatGptLogin` runs the browser
sign-in (PKCE against `auth.openai.com`, registering the app as "Agentty" on first use
and reusing that `client_id` afterwards) and `chatgpt::ChatGptAuth` reads the stored
`chatgpt::ChatGptCredentials`, refreshing the one-hour access token five minutes before
it expires. Refresh tokens rotate, so `ChatGptAuth` serializes refreshes within the
process and, through an exclusive lock on a sibling `.lock` file, across processes, and
a terminal refresh error asks the user to sign in again. A credential may replace the
API key of any provider.
