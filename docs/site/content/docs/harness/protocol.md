+++
title = "Serve Protocol and Python Client"
description = "Drive ag-harness from another language: the unstable JSON-RPC protocol of ag-harness serve, its methods, tools, and approvals, and the async Python client."
weight = 3
+++

<a id="harness-protocol"></a> `ag-harness serve` lets programs in any language drive
sessions over standard input and output with JSON-RPC 2.0, one JSON message per line.
The Python client wraps it.

<!-- more -->

The protocol is **unstable**: methods and message shapes may change in any release.
Every incompatible change raises the protocol version that `initialize` reports.

## Python Client

<a id="harness-protocol-python"></a> The client needs Python 3.12 or later and the
[`ag-harness` command](@/docs/harness/cli.md#harness-cli-install). It is not published;
install it from a checkout of the repository:

```sh
pip install ./clients/python
```

Python functions become tools the model may call:

```python
import asyncio

from ag_harness import Client, tool


@tool
def lookup(key: str) -> str:
    """Returns the value stored under `key`."""
    return {"a": "42"}[key]


async def main() -> None:
    async with await Client.start() as client:
        session = await client.create_session("openai/gpt-6-luna", tools=[lookup])
        print(await session.run("What is stored under `a`?"))


asyncio.run(main())
```

The server reads provider credentials from the environment. The
[client's README](https://github.com/agentty-xyz/agentty/blob/main/clients/python/README.md)
covers streaming events, JSON answers, stored sessions, approvals, and errors.

## Talk to the Server

<a id="harness-protocol-start"></a> Start `ag-harness serve` and write one request per
line:

```json
{"jsonrpc":"2.0","id":0,"method":"initialize"}
{"jsonrpc":"2.0","id":1,"method":"session/create","params":{"model":{"role":"smart"},"output":{"type":"text"}}}
{"jsonrpc":"2.0","id":2,"method":"run/start","params":{"session":"<id from 1>","input":"Hello"}}
```

`initialize` answers with `protocol_version`, `server_version`, and `features.tools`,
the server's own tools that every run offers. Stop if your client was not written for
that version. Until it is sent, every other request except `shutdown` fails with error
`-32002`.

## Methods

<a id="harness-protocol-methods"></a>

| Method               | What it does                                                                 |
| -------------------- | ---------------------------------------------------------------------------- |
| `initialize`         | Opens the connection and reports the versions and tools.                     |
| `session/create`     | Creates a session with a model, an output form, and optional client tools.   |
| `session/resume`     | Reopens a stored session.                                                    |
| `run/start`          | Starts a run and answers with its ID at once.                                |
| `run/cancel`         | Cancels a run; succeeds for any run the server started, even a finished one. |
| `session/transcript` | Returns the session's turns.                                                 |
| `session/usage`      | Returns the session's summed tokens and cost.                                |
| `shutdown`           | Cancels runs in flight, writes their last events, and exits.                 |

- **Models.** Select one by catalog role, `{"role": "smart"}`, or by ID,
  `{"id": "provider/model"}`. Credentials come from the
  [environment](@/docs/harness/providers.md#harness-providers-table).
- **Output.** `{"type": "text"}` asks for plain text, and
  `{"type": "json", "schema": {...}}` for JSON that matches the schema.
- **Storage.** Sessions live in the server's memory unless `store` names a SQLite file,
  as `{"type": "sqlite", "path": "sessions.db"}`. `session/resume` reads the model from
  that file when `model` is omitted.
- **Events.** A run's events follow as `run/event` notifications and end with a
  `completed` event, which carries its usage, cost, and any failure.
- **Errors.** Failures are JSON-RPC errors; harness failures carry `data.kind` and
  `data.retryable`. A malformed line is answered with an error and the server keeps
  running. A message without `id` is executed but never answered.
- **Exit.** Closing standard input works like `shutdown`.

`ag-harness serve --print-schema` prints the JSON Schema of every message, which the
repository keeps as
[`serve_protocol.json`](https://github.com/agentty-xyz/agentty/blob/main/apps/ag-harness-cli/schema/serve_protocol.json).
Its `x-method-results` names each method's result, and `x-server-request-results` the
answer to each request the server sends.

## Client Tools

<a id="harness-protocol-tools"></a> `session/create` and `session/resume` may declare
`tools` the client runs, each with a `name`, a `description`, and JSON Schema
`parameters`. `run/start` may replace them for one run. They are not stored, so
`session/resume` declares them again.

Each call follows the run's `tool_call_requested` event as a `tool/call` server request.
Answer it with the same `id` and a `result` of `{"content": "..."}`, which the model
reads. An error answer, or a `result` of another shape (also reported with a `-32602`
error), rejects the call, and the model sees why. The run waits for the answer until it
ends.

## Repository Tools and Approvals

<a id="harness-protocol-approvals"></a> The server offers no tools of its own unless you
start it with a repository:

```sh
ag-harness serve --read-dir /path/to/repository --allow-write
```

`--read-dir` lets runs `read` that repository, and `--allow-write` also lets them
`write` to it. Each write first asks the client: the run's `approval_requested` event is
followed by an `approval/decide` server request. Answer it with the same `id` and one of
these results:

- `{"decision": "allow"}`
- `{"decision": "allow_with", "arguments": {...}}` runs the call with your arguments.
- `{"decision": "deny", "feedback": "..."}` sends the feedback to the model.

An error answer, or a `result` that is not a decision (also reported with a `-32602`
error), denies the write. A run whose answer does not arrive within
`--approval-timeout-ms` (five minutes by default) fails with `approval_timeout`, and a
late answer is ignored.

Of the command's global options, only `--reasoning-effort`, and `--git-executable` with
`--read-dir`, apply to `serve`; the others are rejected.
