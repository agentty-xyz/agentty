# `ag-router`

One Rust API for structured chat requests to several model providers.

- **Explicit routing.** A request names its model as `provider/model`. The router never
  retries a request on another provider.
- **Validated JSON.** Every request carries a named JSON Schema response format, and the
  answer is validated locally whatever the provider supports natively.
- **Tool calls stay with you.** Function calls are returned for the host to execute;
  this crate never runs them.
- **Retries and streaming.** Server errors, connection failures, and rate limits are
  retried under a `RetryPolicy`, and every request streams.
- **Embeddings too.** An `EmbeddingRequest` names its model as `provider/model` and
  returns one vector per text, with input-token usage and, for a priced model, its cost.
  `OpenAiEmbeddings` serves OpenAI's embedding models and any server that implements its
  `POST /embeddings` API.
- **Keys stay put.** The host supplies credentials. They are never printed in debug
  output or errors, and requests follow no redirect.

## Install

```sh
cargo add ag-router
```

## Example

```rust
use ag_router::{
    Completion, JsonSchemaFormat, ModelMessage, ModelRequest, OutputSchema, Router, preset,
};
use serde_json::json;

async fn ask() -> Result<(), Box<dyn std::error::Error>> {
    let router = Router::new([preset::muse(
        "https://api.meta.ai/v1",
        std::env::var("MODEL_API_KEY")?,
        "muse-spark-1.3",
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
        "muse/muse-spark-1.3",
        vec![ModelMessage::User("What is Rust?".to_string())],
        vec![],
        format,
    );

    match router.execute(request).await? {
        Completion::Output { value, .. } => println!("{}", value["answer"]),
        // Only a request without a response format ends in plain text.
        Completion::Text { text, .. } => println!("{text}"),
        Completion::ToolCalls { calls, .. } => {
            // Execute allowed functions in the host, then send their results in the next
            // request.
            println!("{} function calls", calls.len());
        }
        // The output-token limit cut the response short; continue or give up.
        Completion::Truncated { text, .. } => println!("cut short after: {text}"),
    }

    Ok(())
}
```

## Providers

Each provider is a `ProviderSpec`: a wire protocol, base URL, credentials, and request
policy. The built-in ones are `preset`s:

| Route prefix        | Preset                      | Wire API                                   |
| ------------------- | --------------------------- | ------------------------------------------ |
| `anthropic`         | `preset::anthropic`         | Anthropic Messages                         |
| `chatgpt`           | `preset::chatgpt`           | OpenAI Responses, billed to a ChatGPT plan |
| `deepseek`          | `preset::deepseek`          | Chat Completions                           |
| `kimi`              | `preset::kimi`              | Chat Completions                           |
| `minimax`           | `preset::minimax`           | Anthropic Messages                         |
| `muse`              | `preset::muse`              | Chat Completions                           |
| `openai`            | `preset::openai`            | OpenAI Responses                           |
| `openai-compatible` | `preset::openai_compatible` | Chat Completions                           |
| `qwen`              | `preset::qwen`              | Chat Completions                           |
| `tencent`           | `preset::tencent`           | Chat Completions                           |
| `zai`               | `preset::zai`               | Chat Completions                           |

`openai-compatible` serves any Chat Completions server, such as Ollama, llama.cpp, LM
Studio, or vLLM, and its API key is optional. Every other preset is tailored to one
model, so a router holds one preset per model. The model part of `provider/model` may
itself contain `/`.

Another Chat Completions, Responses, or Anthropic Messages provider needs no new code:
build its specification with `ProviderSpec::new` and opt in to the capabilities it
supports.

## Embeddings

An `EmbeddingRouter` serves `EmbeddingProvider`s, one per `EmbeddingModel`: its
`provider/model` identifier, dimensions, input limit in tokens, an optional price per
million input tokens, and a revision. Store `EmbeddingModel::stable_id` beside each
vector and compare vectors only under the same value. The `test-utils` feature adds
`FakeEmbeddingProvider`, which answers deterministically without network access, for a
host's tests.

`OpenAiEmbeddings` is the remote provider, for any server that implements the OpenAI
`POST {base}/embeddings` API:

| Route prefix                | Constructor                    | Models                                                                                                                  |
| --------------------------- | ------------------------------ | ----------------------------------------------------------------------------------------------------------------------- |
| `openai/{model}`            | `OpenAiEmbeddings::openai`     | `text-embedding-3-small` ($0.02), `text-embedding-3-large` ($0.13), `text-embedding-ada-002` ($0.10) per million tokens |
| `openai-compatible/{model}` | `OpenAiEmbeddings::compatible` | Any model of Ollama, vLLM, LM Studio, llama.cpp, or another compatible server, unpriced                                 |

Requests are retried under the router's `RetryPolicy`, follow no redirect, and send the
key only to the configured host. Texts are split into calls within the server's limits,
and the vectors come back in input order. Vectors are returned as the server sends them:
OpenAI's are normalized to length 1, another server's may not be, and a host that needs
unit vectors scales them itself.

```rust
use std::num::NonZeroU32;
use std::sync::Arc;

use ag_router::{EmbeddingProvider, EmbeddingRequest, EmbeddingRouter, OpenAiEmbeddings};

async fn remote() -> Result<(), Box<dyn std::error::Error>> {
    let openai = OpenAiEmbeddings::openai(
        "https://api.openai.com/v1",
        std::env::var("OPENAI_API_KEY")?,
        "text-embedding-3-small",
        None,
    )?;
    // Any server of the OpenAI embeddings API, such as Ollama: no key, no price.
    let local = OpenAiEmbeddings::compatible(
        "http://localhost:11434/v1",
        None,
        "nomic-embed-text",
        NonZeroU32::new(768).ok_or("no dimensions")?,
        NonZeroU32::new(8192).ok_or("no limit")?,
    )?;
    let providers: [Arc<dyn EmbeddingProvider>; 2] = [Arc::new(openai), Arc::new(local)];
    let router = EmbeddingRouter::new(providers);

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

A provider of your own implements `EmbeddingProvider`:

```rust
use std::num::NonZeroU32;
use std::sync::Arc;

use ag_router::{
    EmbeddingError, EmbeddingModel, EmbeddingProvider, EmbeddingRequest, EmbeddingRouter,
    ProviderEmbeddings,
};
use async_trait::async_trait;

/// A provider that embeds each text as its length, standing in for a real model.
struct Lengths(EmbeddingModel);

#[async_trait]
impl EmbeddingProvider for Lengths {
    fn model(&self) -> &EmbeddingModel {
        &self.0
    }

    async fn embed(&self, texts: &[String]) -> Result<ProviderEmbeddings, EmbeddingError> {
        let vectors = texts
            .iter()
            .map(|text| vec![f32::from(u8::try_from(text.len()).unwrap_or(u8::MAX))])
            .collect();

        Ok(ProviderEmbeddings::new(vectors, 1))
    }
}

async fn embed() -> Result<(), Box<dyn std::error::Error>> {
    let model = EmbeddingModel::new(
        "lengths/chars",
        "1",
        NonZeroU32::new(1).ok_or("no dimensions")?,
        NonZeroU32::new(512).ok_or("no limit")?,
    )?
    .with_price_micro_usd_per_million_tokens(Some(20_000));
    let provider: Arc<dyn EmbeddingProvider> = Arc::new(Lengths(model));
    let router = EmbeddingRouter::new([provider]);

    let answer = router
        .embed(&EmbeddingRequest::new("lengths/chars", ["first text", "second"]))
        .await?;
    println!(
        "{} vectors, {} tokens, model {}",
        answer.vectors().len(),
        answer.usage().input_tokens(),
        answer.model().stable_id()
    );

    Ok(())
}
```

## Learn more

- [Guide](docs/guide.md): provider specifications, structured-output modes, retries and
  rate limits, streaming, embeddings, and the request each built-in provider sends.
- API docs (`cargo doc -p ag-router --open`): exact contracts for each type.
