# `ag-harness` Python client

An async Python client of the unstable `ag-harness serve` protocol. It starts the
server, answers its requests, and turns runs into async iterators of events. Python
functions become tools the model may call.

The protocol is **unstable**, and so is this client: both may change in any release. The
client is not published; install it from this repository.

## Install

The client needs Python 3.12 or later and an `ag-harness` binary:

```sh
cargo install --locked --path crates/ag-harness-cli
pip install ./clients/python
```

## Use

```python
import asyncio

from ag_harness import Client, allow, tool


@tool
def lookup(key: str) -> str:
    """Returns the value stored under `key`."""
    return {"a": "42"}[key]


@tool
def remember(key: str, value: str) -> str:
    """Stores `value` under `key`."""
    return "stored"


async def main() -> None:
    async with await Client.start(approve=lambda params: allow()) as client:
        session = await client.create_session(
            "openai/gpt-6-luna", tools=[lookup, remember]
        )

        async for event in session.run("What is stored under `a`?"):
            print(event["kind"]["type"])

        print(await session.run("Remember 7 under `b`."))


asyncio.run(main())
```

- `Client.start(*arguments)` runs `ag-harness serve` with those options, such as
  `--read-dir` for the server's own repository tools. The server reads provider
  credentials from the environment, as `ag-harness run` does.
- `create_session` takes a catalog or `provider/model` ID, or `{"role": "smart"}`. Pass
  `schema=` for JSON answers and `store=` for a SQLite file that `resume_session` can
  reopen. Sessions do not store their tools, so pass them again on resume.
- Iterate a run for its events, ending with `completed`. Await the run, or call
  `run.result()`, for the answer text or JSON value; a failed or cancelled run raises
  `RunFailed`. `run.cancel()` stops a run that has started.
- `@tool` takes the name, description, and argument schema from the function: its name,
  docstring, and type hints. `Annotated[str, "text"]` describes an argument; pass
  `parameters=` for types it cannot describe. Synchronous tools run in a worker thread.
  An exception goes to the model as an error, and the model may retry. The server asks
  no approval before a client tool runs, so each tool decides what it allows.
- Writes through the server's own tools ask `approve` first. It receives the
  `approval/decide` parameters and returns `allow()`, `allow_with(arguments)`, or
  `deny(feedback)`. Without `approve`, the client denies every such call.
- Error answers raise `HarnessError` with the server's `kind` and `retryable`, and a
  server that stops raises `ServerClosed`.

`ag_harness.protocol` holds `TypedDict` types for every protocol message. They are
generated from the server's schema, `crates/ag-harness-cli/schema/serve_protocol.json`.
The
[`serve` documentation](../../crates/ag-harness-cli/README.md#serve-a-protocol-unstable)
describes the protocol.

## Develop

From this directory, with an `ag-harness` binary built by
`cargo build -p ag-harness-cli`:

```sh
AG_HARNESS_BIN=../../target/debug/ag-harness PYTHONPATH=src \
  python -m unittest discover --start-directory tests --top-level-directory .
```

Without `AG_HARNESS_BIN`, the tests against a real server are skipped.
