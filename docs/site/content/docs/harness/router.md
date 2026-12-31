+++
title = "Router"
description = "Use ag-router on its own: one Rust API for structured chat, tool calls, and embeddings across hosted model providers and OpenAI-compatible servers."
weight = 4
+++

<a id="harness-router"></a> `ag-router` sends structured chat requests to several model
providers through one Rust API. The harness uses it for every built-in model. Use it on
its own when you want model calls without an agent loop, tools, or sessions.

<!-- more -->

- **Explicit routing.** A request names its model as `provider/model`. The router never
  retries it on another provider.
- **Validated JSON.** An answer is checked locally against your JSON Schema, whatever
  the provider supports natively.
- **Tool calls stay with you.** The router returns them; it never runs them.
- **Retries and streaming.** Server errors, connection failures, and rate limits are
  retried under a policy, and every request streams.
- **Keys stay put.** You supply the credentials. They are never printed in debug output
  or errors, and requests follow no redirect.

## Install

```sh
cargo add --git https://github.com/agentty-xyz/agentty ag-router
cargo add serde_json
cargo add tokio --features macros,rt-multi-thread
```

This takes the crate from `main`, which this page describes. `cargo add ag-router`
installs the latest release instead; its own examples are in its README on
[crates.io](https://crates.io/crates/ag-router).

## Ask a Model

<a id="harness-router-example"></a>

```rust
use ag_router::{
    Completion, JsonSchemaFormat, ModelMessage, ModelRequest, OutputSchema, Router, preset,
};
use serde_json::json;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let router = Router::new([preset::openai(
        "https://api.openai.com/v1",
        std::env::var("OPENAI_API_KEY")?,
        "gpt-6-luna",
    )])?;
    let format = JsonSchemaFormat::new(
        "answer",
        OutputSchema::new(json!({
            "type": "object",
            "properties": {"answer": {"type": "string"}},
            "required": ["answer"],
            "additionalProperties": false
        }))?,
    )?;
    let request = ModelRequest::chat(
        "openai/gpt-6-luna",
        vec![ModelMessage::User("What is Rust?".to_string())],
        vec![],
        format,
    );

    match router.execute(request).await? {
        Completion::Output { value, .. } => println!("{}", value["answer"]),
        Completion::Text { text, .. } => println!("{text}"),
        Completion::ToolCalls { calls, .. } => println!("{} tool calls", calls.len()),
        Completion::Truncated { text, .. } => println!("cut short after: {text}"),
    }

    Ok(())
}
```

- `Output` is the validated JSON. Only a request without a response format ends in
  `Text`.
- On `ToolCalls`, run the calls you allow and send their results in the next request.
- `Truncated` means the output-token limit cut the answer short.

## Providers

<a id="harness-router-providers"></a> Each provider is a `ProviderSpec`: a wire
protocol, a base URL, credentials, and a request policy. The built-in ones are functions
of `preset`, named after the IDs in
[Providers and Local Servers](@/docs/harness/providers.md#harness-providers-table), with
`openai_compatible` for local servers. The router reads no environment variables: you
pass the base URL and the key.

- Every preset except `openai_compatible` is tailored to one model, so a router holds
  one preset per model.
- `openai_compatible` serves any Chat Completions server, and its key is optional. The
  model part of `provider/model` may itself contain `/`.
- Another Chat Completions, Responses, or Anthropic Messages provider needs no new code:
  build its specification with `ProviderSpec::new`.

## Embeddings

<a id="harness-router-embeddings"></a> An `EmbeddingRouter` turns texts into vectors,
one per text, with the input tokens used and, for a priced model, the cost.
`OpenAiEmbeddings::compatible` reaches any server of the OpenAI embeddings API, such as
Ollama, and `OpenAiEmbeddings::openai` reaches OpenAI:

```rust
use std::num::NonZeroU32;
use std::sync::Arc;

use ag_router::{EmbeddingProvider, EmbeddingRequest, EmbeddingRouter, OpenAiEmbeddings};

async fn embed() -> Result<(), Box<dyn std::error::Error>> {
    let local: Arc<dyn EmbeddingProvider> = Arc::new(OpenAiEmbeddings::compatible(
        "http://localhost:11434/v1",
        None,
        "nomic-embed-text",
        NonZeroU32::new(768).ok_or("no dimensions")?,
        NonZeroU32::new(8192).ok_or("no limit")?,
    )?);
    let router = EmbeddingRouter::new([local]);

    let answer = router
        .embed(&EmbeddingRequest::new(
            "openai-compatible/nomic-embed-text",
            ["first text", "second"],
        ))
        .await?;
    println!("{} vectors", answer.vectors().len());

    Ok(())
}
```

- Store `EmbeddingModel::stable_id` beside each vector, and compare vectors only under
  the same value.
- The `local-onnx` feature adds `LocalOnnxProvider`, which embeds in process with no
  network access.
- A provider of your own implements `EmbeddingProvider`.

## Go Further

- [README](https://github.com/agentty-xyz/agentty/blob/main/crates/ag-router/README.md):
  every preset with its wire API, and a custom embedding provider.
- [Guide](https://github.com/agentty-xyz/agentty/blob/main/crates/ag-router/docs/guide.md):
  provider specifications, structured-output modes, retries and rate limits, streaming,
  embeddings, and the request each built-in provider sends.
