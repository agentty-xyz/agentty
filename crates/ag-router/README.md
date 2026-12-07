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
    )]);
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

## Learn more

- [Guide](docs/guide.md): provider specifications, structured-output modes, retries and
  rate limits, streaming, and the request each built-in provider sends.
- API docs (`cargo doc -p ag-router --open`): exact contracts for each type.
