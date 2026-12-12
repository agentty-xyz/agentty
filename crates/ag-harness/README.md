# `ag-harness`

A Rust library for running LLM agents inside your own application.

- **Typed answers.** Every turn ends in JSON checked against your schema, or in plain
  text.
- **Tools are off by default.** A turn can only use the tools you give it: the built-in
  `read`, `write`, and sandboxed `bash`, or your own.
- **Conversations you own.** Sessions live in SQLite (or memory) and resume in any
  process.
- **Many providers.** OpenAI, ChatGPT plans, Claude, Gemini, Kimi, Qwen, DeepSeek, Z.ai
  GLM, MiniMax, Tencent Hy, Muse, and any OpenAI-compatible server such as Ollama.

## Install

```sh
cargo add ag-harness
```

## Quickstart

Ask a model one question and get typed JSON back:

```rust
use std::env;
use std::sync::Arc;

use ag_harness::provider::{GPT_6_LUNA, ModelConfiguration, ModelProvider};
use ag_harness::{Harness, OutputSchema};
use serde_json::json;

async fn summarize() -> Result<(), Box<dyn std::error::Error>> {
    let schema = OutputSchema::new(json!({
        "type": "object",
        "properties": { "summary": { "type": "string" } },
        "required": ["summary"],
    }))?;
    let model = ModelConfiguration::new(ModelProvider::OpenAi, GPT_6_LUNA)
        .client_from_environment(|name| env::var(name))?;
    let harness = Harness::builder().model(Arc::new(model)).build()?;

    let outcome = harness.run_once("Summarize Cargo.toml", schema).await?;
    println!("{}", outcome.output()["summary"]);

    Ok(())
}
```

Set `OPENAI_API_KEY` and run it. `run_once` keeps no history; use a session for a
conversation.

## Sessions

A session remembers earlier turns and survives restarts:

```rust
use std::path::Path;
use std::sync::Arc;

use ag_harness::model::ContextBudget;
use ag_harness::{Harness, Model, OutputSchema, Repository, ToolSet};

async fn review(
    model: Arc<dyn Model>,
    budget: ContextBudget,
    git_executable: &Path,
    schema: OutputSchema,
) -> Result<(), Box<dyn std::error::Error>> {
    let harness = Harness::builder()
        .model(model)
        .context_budget(budget)
        .sqlite("harness.db")
        .repository(Repository::new(".", git_executable)?)
        .tools(ToolSet::empty().with_read())
        .build()?;

    let mut session = harness
        .session("review-42", schema)
        .system_prompt("Keep the review concise.")
        .create()
        .await?;
    session.send("Review the current changes").await?;

    // Later, in the same or another process:
    let mut session = harness.resume("review-42").await?;
    session.send("Now focus on error handling").await?;

    Ok(())
}
```

## Models

Pick a provider and a model; the key comes from the environment:

```rust
use ag_harness::model::ModelClient;
use ag_harness::provider::{CLAUDE_OPUS_5_5, ModelConfiguration, ModelProvider};

fn claude() -> Result<ModelClient, Box<dyn std::error::Error>> {
    Ok(ModelConfiguration::new(ModelProvider::Anthropic, CLAUDE_OPUS_5_5)
        .client_from_environment(|name| std::env::var(name))?)
}
```

| Provider           | `ModelProvider`    | Credentials                                 |
| ------------------ | ------------------ | ------------------------------------------- |
| OpenAI             | `OpenAi`           | `OPENAI_API_KEY`                            |
| ChatGPT plan       | `ChatGpt`          | A sign-in file (`ag-harness login chatgpt`) |
| Claude             | `Anthropic`        | `ANTHROPIC_API_KEY`                         |
| Gemini             | `Gemini`           | `GEMINI_API_KEY` (a Google AI Studio key)   |
| Kimi               | `Kimi`             | `KIMI_API_KEY`                              |
| Qwen               | `Qwen`             | `DASHSCOPE_API_KEY`                         |
| DeepSeek           | `DeepSeek`         | `DEEPSEEK_API_KEY`                          |
| Z.ai GLM           | `Zai`              | `ZAI_API_KEY`                               |
| MiniMax            | `MiniMax`          | `MINIMAX_API_KEY`                           |
| Tencent Hy         | `Tencent`          | `TOKENHUB_API_KEY`                          |
| Muse               | `Muse`             | `MODEL_API_KEY`                             |
| Ollama, vLLM, etc. | `OpenAiCompatible` | None; defaults to a local Ollama server     |

Any other Chat Completions, Responses, or Anthropic Messages API works through
`ProviderSpec` and `ModelClient::from_spec`, without new code. See
[Models](docs/guide.md#models).

## Tools

| Tool    | Add with              | Does                               |
| ------- | --------------------- | ---------------------------------- |
| `read`  | `ToolSet::with_read`  | Read, list, search, and show files |
| `write` | `ToolSet::with_write` | Apply a patch                      |
| `bash`  | `ToolSet::with_bash`  | Run a command in a sandbox         |

Your own tool implements `ToolHandler`:

```rust
use std::sync::Arc;

use ag_harness::tool::{
    ToolContext, ToolDefinition, ToolDefinitionError, ToolEffects, ToolError, ToolOutput,
};
use ag_harness::{Harness, Model, ToolHandler, ToolSet};
use serde_json::{Value, json};

struct Clock(ToolDefinition);

impl Clock {
    fn new() -> Result<Self, ToolDefinitionError> {
        ToolDefinition::new("clock", "Read the clock.", json!({"type": "object"})).map(Self)
    }
}

#[async_trait::async_trait]
impl ToolHandler for Clock {
    fn definition(&self) -> ToolDefinition {
        self.0.clone()
    }

    fn effects(&self) -> ToolEffects {
        ToolEffects::ReadOnly
    }

    async fn call(&self, _args: Value, _ctx: ToolContext) -> Result<ToolOutput, ToolError> {
        Ok(ToolOutput::new(r#"{"time":"12:00"}"#))
    }
}

fn clock_harness(model: Arc<dyn Model>) -> Result<Harness, Box<dyn std::error::Error>> {
    let tools = ToolSet::builder().handler(Arc::new(Clock::new()?)).build()?;

    Ok(Harness::builder().model(model).tools(tools).build()?)
}
```

## Approvals

Ask before any tool that writes or runs something:

```rust
use std::sync::Arc;

use ag_harness::{ApprovalHandler, ApprovalRequest, Decision, Harness, Model, ToolSet};

struct AskTheUser;

#[async_trait::async_trait]
impl ApprovalHandler for AskTheUser {
    async fn decide(&self, request: &ApprovalRequest) -> Decision {
        match request.tool.as_str() {
            "write" => Decision::Allow,
            _ => Decision::Deny { feedback: "not now".into() },
        }
    }
}

fn approved_harness(
    model: Arc<dyn Model>,
    tools: ToolSet,
) -> Result<Harness, Box<dyn std::error::Error>> {
    Ok(Harness::builder()
        .model(model)
        .tools(tools)
        .approval(Arc::new(AskTheUser))
        .build()?)
}
```

Read-only tools never ask. Without a handler, every tool in the set runs unasked. See
[Approvals](docs/guide.md#approvals).

## Sandbox

`bash` runs commands in the OS sandbox: Seatbelt on macOS, Bubblewrap on Linux. The
sandbox starts your own executable as its helper, so call `dispatch` first in `main`:

```rust,no_run
fn main() -> std::process::ExitCode {
    if let Some(helper) = ag_harness::sandbox::dispatch() {
        return helper;
    }
    // Your program starts here.
    std::process::ExitCode::SUCCESS
}
```

You can also install the standalone `ag-harness-sandbox` helper instead. Commands get
read-only access to the workspace; every other read, write, or network access is an
explicit grant. Where the sandbox cannot run, commands run unsandboxed with a warning
unless you choose to refuse them. See [Embedding](docs/guide.md#embedding) and
[Bash](docs/guide.md#bash).

## Features

All features are on by default. With `default-features = false` you keep only the core:
`store::MemoryStore`, your own `Model` implementations, and Bash executors you choose.

| Feature               | Enables                                                              |
| --------------------- | -------------------------------------------------------------------- |
| `sqlite`              | `store::SqliteStore` and `HarnessBuilder::sqlite`                    |
| `native-sandbox`      | The native Bash sandbox and the `ag-harness-sandbox` helper          |
| `otel`                | OpenTelemetry metrics and traces                                     |
| `providers-openai`    | OpenAI and ChatGPT plan clients                                      |
| `providers-compat`    | Kimi, Qwen, DeepSeek, Z.ai, Tencent, Gemini, Muse, OpenAI-compatible |
| `providers-anthropic` | Claude and MiniMax clients                                           |

## Learn more

- [Guide](docs/guide.md): turns, limits, budgets, context handling, the sandbox, model
  catalogs, errors, and upgrades.
- [`examples/embed.rs`](examples/embed.rs): a complete host with a custom tool,
  approvals, and streamed events.
- [Design](https://agentty.xyz/docs/architecture/ag-harness-design/): runtime and
  persistence boundaries.
- API docs (`cargo doc -p ag-harness --open`): exact contracts, grouped by module.
