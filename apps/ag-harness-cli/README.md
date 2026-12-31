# Agentty Harness (`ag-harness`)

Chat with models through a repository-aware, durable terminal harness.

## Install

Each Agentty release ships a prebuilt `ag-harness` binary for macOS and Linux:

```sh
brew install agentty-xyz/tap/ag-harness-cli
```

or

```sh
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/agentty-xyz/agentty/releases/latest/download/ag-harness-cli-installer.sh | sh
```

Releases do not publish the CLI to crates.io, where `ag-harness-cli` is an old version.
From a checkout, replace `ag-harness` in the examples with
`cargo run --locked -p ag-harness-cli --`.

## Get started

```sh
export MODEL_API_KEY="your-key"
ag-harness run muse-spark-1.3
```

This starts an interactive chat with read-only access to the current directory.

## Documentation

- [Command-Line Chat](https://agentty.xyz/docs/harness/cli/): sessions, chat commands,
  defaults, cost, and tracing.
- [Providers and Local Servers](https://agentty.xyz/docs/harness/providers/): keys,
  endpoints, the ChatGPT plan sign-in, and local models.
- [Serve Protocol and Python Client](https://agentty.xyz/docs/harness/protocol/): the
  unstable `ag-harness serve` protocol for other languages. Its message schema is
  [`schema/serve_protocol.json`](schema/serve_protocol.json).
- [`ag-harness` library](../../crates/ag-harness/README.md): the same harness inside a
  Rust application.
