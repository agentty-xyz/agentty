# `ag-evaluation`

Support for live prompt evaluations of programs that embed `ag-harness`:

- records of each case repetition, stored as JSON lines, with the SHA-256 fingerprint of
  the text the case covers;
- claim-aware phrase grading and a Markdown comparison of a run against a baseline;
- an inventory check that every instruction a model reads is listed and unchanged;
- a scripted model server, behind the `scripted-model` feature (off by default).

## Scripted model server

Deterministic tests need a model that follows a script. With the `scripted-model`
feature, `ScriptedModel::serve` starts an OpenAI-compatible Chat Completions server on a
loopback port. It answers each `POST /chat/completions` with the next `ScriptedReply`,
repeats the last reply once the script runs out, and keeps every request body for
assertions.

```rust,ignore
use ag_evaluation::scripted_model::{ScriptedModel, ScriptedReply};
use serde_json::json;

let (model, base_url) = ScriptedModel::serve(vec![
    ScriptedReply::tool_call("lookup", &json!({"topic": "ports"}), 120, 0),
    ScriptedReply::answer(&json!({"summary": "ports are open"}), 180, 100),
])
.await?;

// Point the agent at `base_url` with a `ProviderSpec` for
// `WireProtocol::ChatCompletions`, run it, then assert on what it sent.
assert_eq!(model.requests().len(), 2);
```

A reply is a tool call, a JSON or plain-text answer, or an error with an HTTP status,
and `ScriptedReply::after` delays it. `ag-harness` tests run a real agent over the
server end to end, through a tool call and a final answer.

Enable the feature in the tests of the program that uses it:

```toml
[dev-dependencies]
ag-evaluation = { git = "https://github.com/agentty-xyz/agentty", features = ["scripted-model"] }
```
