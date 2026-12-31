+++
title = "Rust Library"
description = "Embed ag-harness in a Rust application: get a typed answer, keep a durable session, offer tools, ask for approval, and run commands in a sandbox."
weight = 2
+++

<a id="harness-library"></a> The `ag-harness` crate puts an agent inside your own
application. You choose the model, the tools, and where conversations are stored; the
crate runs the loop.

<!-- more -->

## Get a Typed Answer

<a id="harness-library-quickstart"></a> Add the crate, with `serde_json` for the schema
and an async runtime:

```sh
cargo add --git https://github.com/agentty-xyz/agentty ag-harness
cargo add serde_json
cargo add tokio --features macros,rt-multi-thread
```

This takes the crate from `main`, which this page describes. `cargo add ag-harness`
installs the latest release instead; its own examples are in its README on
[crates.io](https://crates.io/crates/ag-harness).

Ask a model one question and get JSON that matches your schema:

```rust
use std::env;
use std::sync::Arc;

use ag_harness::provider::{GPT_6_LUNA, ModelConfiguration, ModelProvider};
use ag_harness::{Harness, OutputSchema};
use serde_json::json;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let schema = OutputSchema::new(json!({
        "type": "object",
        "properties": { "summary": { "type": "string" } },
        "required": ["summary"],
    }))?;
    let model = ModelConfiguration::new(ModelProvider::OpenAi, GPT_6_LUNA)
        .client_from_environment(|name| env::var(name))?;
    let harness = Harness::builder().model(Arc::new(model)).build()?;

    let outcome = harness.run_once("Name three uses of Rust", schema).await?;
    println!("{}", outcome.output()["summary"]);

    Ok(())
}
```

Set `OPENAI_API_KEY` and run it. For another model, change the `ModelProvider` and the
model name; [Providers and Local Servers](@/docs/harness/providers.md) lists the
variables each provider reads.

## Keep a Conversation

<a id="harness-library-sessions"></a> `run_once` keeps no history. A session remembers
earlier turns and survives restarts. This one also lets the model read a repository:

```rust
use std::path::Path;
use std::sync::Arc;

use ag_harness::{Harness, Model, OutputSchema, Repository, ToolSet};

async fn review(
    model: Arc<dyn Model>,
    git_executable: &Path,
    schema: OutputSchema,
) -> Result<(), Box<dyn std::error::Error>> {
    let harness = Harness::builder()
        .model(model)
        .sqlite("harness.db")
        .repository(Repository::new(".", git_executable)?)
        .tools(ToolSet::empty().with_read())
        .build()?;

    let mut session = harness.session("review-42", schema).create().await?;
    session.send("Review the error handling").await?;

    // Later, in the same or another process:
    let mut session = harness.resume("review-42").await?;
    session.send("Now focus on the tests").await?;

    Ok(())
}
```

`git_executable` is the absolute path of a Git outside the repository: the library never
searches `PATH` by itself, and `Repository::from_path_variable` finds one in a `PATH`
value you pass. A model that declares no context window, such as one of your own, also
needs `HarnessBuilder::context_budget`.

## Offer Tools

<a id="harness-library-tools"></a> A turn offers exactly the tools in its `ToolSet`:

| Tool     | Add with              | Does                                        |
| -------- | --------------------- | ------------------------------------------- |
| `read`   | `ToolSet::with_read`  | Read, list, search, and show files          |
| `write`  | `ToolSet::with_write` | Apply a patch                               |
| `bash`   | `ToolSet::with_bash`  | Run a command, in a sandbox where available |
| Your own | `ToolSet::builder`    | Whatever your `ToolHandler` does            |

- **Approvals.** With an `ApprovalHandler`, every call to a tool that is not read-only
  waits for your decision. Without one, every offered tool runs unasked.
- **Sandbox.** `bash` uses Seatbelt on macOS and Bubblewrap on Linux. The sandbox starts
  your own program as its helper, so call `ag_harness::sandbox::dispatch()` first in
  `main`, or install the `ag-harness-sandbox` helper. Commands get read-only access to
  the workspace; every other read, write, or network access is an explicit grant. Where
  the sandbox cannot run, commands run without it and the turn reports a warning, unless
  you choose to refuse them.

## Go Further

- [README](https://github.com/agentty-xyz/agentty/blob/main/crates/ag-harness/README.md):
  short examples of a tool, an approval handler, and the sandbox, and the Cargo
  features.
- [Guide](https://github.com/agentty-xyz/agentty/blob/main/crates/ag-harness/docs/guide.md):
  the full contract, with limits, budgets, model catalogs, streaming, and errors.
- [`examples/embed.rs`](https://github.com/agentty-xyz/agentty/blob/main/crates/ag-harness/examples/embed.rs):
  a complete host with a custom tool, approvals, and streamed events.
- [Harness Design](@/docs/harness/design.md): why the library works as it does.
