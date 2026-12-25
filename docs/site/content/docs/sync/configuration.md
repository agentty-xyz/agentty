+++
title = "Configuration"
description = "Every flag and environment variable of the sync-server binary: serving, stores, embeddings, the local model files, and the operator commands."
weight = 10
+++

<a id="sync-config"></a> The `sync-server` binary reads its settings from flags. Every
flag has an environment variable of the same name in capitals, prefixed with `SYNC_`,
such as `--stale-after` and `SYNC_STALE_AFTER`, and a flag overrides its variable. A
value that is refused stops the start with a message that names the setting and never
quotes a secret, a URL, or a key. `sync-server --help` and
`sync-server <command> --help` print the same reference.

<!-- more -->

## Commands

<a id="sync-config-commands"></a>

| Command                   | What it does                                                                                   |
| ------------------------- | ---------------------------------------------------------------------------------------------- |
| `sync-server serve`       | Serves the [MCP endpoint](@/docs/sync/mcp.md) until a stop signal.                             |
| `sync-server model fetch` | Downloads the local embedding model's files.                                                   |
| `sync-server member`      | Manages the roster, as [Members](@/docs/sync/administration.md#sync-admin-members) describes.  |
| `sync-server token`       | Manages access tokens, as [Tokens](@/docs/sync/administration.md#sync-admin-tokens) describes. |
| `sync-server project`     | Manages projects, their repositories, and their members.                                       |
| `sync-server decision`    | Manages a project's standing decisions and rules.                                              |
| `sync-server review`      | Manages a project's review schedules.                                                          |

`--help` works on every command, and `--version` on `sync-server` itself.

## Serving

<a id="sync-config-serve"></a>

| Flag                       | Variable                      | Default          | Meaning                                                                                                                                                                                    |
| -------------------------- | ----------------------------- | ---------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `--listen <ADDRESS>`       | `SYNC_LISTEN`                 | `127.0.0.1:8788` | The IP address and port to listen on, such as `0.0.0.0:8788`. The server speaks plain HTTP.                                                                                                |
| `--stale-after <SECONDS>`  | `SYNC_STALE_AFTER`            | `14400`          | Seconds without activity after which a claimed task reads as stale, 1 to 31,536,000.                                                                                                       |
| `--agents-create-projects` | `SYNC_AGENTS_CREATE_PROJECTS` | off              | Lets agents create projects with the `create_project` tool, within the [limits](@/docs/sync/administration.md#sync-admin-agent-projects) per member. The variable takes `true` or `false`. |

The server [releases a claim](@/docs/sync/model.md#sync-model-claim-release) that stays
quiet for days, after a warning on its task; `--stale-after` moves when it warns.

The server sends no notices, and no setting turns them on: a program that embeds the
Sync library supplies the notifier that delivers them. So nobody on this server is told
of [quiet claims](@/docs/sync/model.md#sync-model-quiet-claims), and the owner of a
project gets no
[digest of decisions](@/docs/sync/human-input.md#sync-human-input-digest) and reads what
agents decided in the answer of
[`project_context`](@/docs/sync/mcp.md#sync-mcp-agent-decisions).

`sync-server serve` stops on `SIGINT` or `SIGTERM`: it lets the requests in flight
finish for up to 10 seconds, stops its workers, and closes the database. It writes logs
as JSON lines on standard output: the store it opened, the address it listens on, the
models it uses, and a line per tool call with the tool's name and whether it was
refused. It logs no task text, token, claim id, or key. Every other command logs on
standard error, so its standard output holds its answer alone.

## Store

<a id="sync-config-store"></a>

Choose exactly one. See [Stores](@/docs/sync/stores.md) for what each means. Every other
command that reads or changes the record takes the first two flags and the same
variables, and never `--in-memory`.

| Flag                   | Variable            | Meaning                                                                                            |
| ---------------------- | ------------------- | -------------------------------------------------------------------------------------------------- |
| `--sqlite <FILE>`      | `SYNC_SQLITE`       | Keeps everything in this SQLite file, created with its directory when missing.                     |
| `--database-url <URL>` | `SYNC_DATABASE_URL` | Keeps everything in the Postgres database at this URL. It holds the password: prefer the variable. |
| `--in-memory`          | `SYNC_IN_MEMORY`    | Keeps everything in the process's memory, for a trial. `serve` only.                               |

## Embeddings

<a id="sync-config-embedding"></a>

These flags belong to `serve`. [Search and Embeddings](@/docs/sync/search.md) says what
the model is for.

| Flag                                    | Variable                          | Default  | Meaning                                                                                     |
| --------------------------------------- | --------------------------------- | -------- | ------------------------------------------------------------------------------------------- |
| `--embedding-model <MODEL>`             | `SYNC_EMBEDDING_MODEL`            | `local`  | `local`, `openai/<model>`, `openai-compatible/<model>`, `fake`, or `off`. Empty is refused. |
| `--embedding-api-key <KEY>`             | `SYNC_EMBEDDING_API_KEY`          | none     | The key of a remote model's API. A secret: prefer the variable. Empty is refused.           |
| `--embedding-base-url <URL>`            | `SYNC_EMBEDDING_BASE_URL`         | OpenAI's | The remote API's base URL, such as `https://api.example.com/v1`.                            |
| `--embedding-dimensions <NUMBERS>`      | `SYNC_EMBEDDING_DIMENSIONS`       | none     | The numbers in a vector of a remote model.                                                  |
| `--embedding-max-input-tokens <TOKENS>` | `SYNC_EMBEDDING_MAX_INPUT_TOKENS` | none     | The tokens a text of a remote model may hold.                                               |
| `--model-dir <DIRECTORY>`               | `SYNC_MODEL_DIR`                  | `models` | The directory of the local model's files.                                                   |

What each model value needs:

| Model                       | Needs                                                                                                                        |
| --------------------------- | ---------------------------------------------------------------------------------------------------------------------------- |
| `local`                     | The files in `--model-dir`, from `sync-server model fetch`. No key.                                                          |
| `openai/<model>`            | `--embedding-api-key`. `--embedding-base-url` and `--embedding-dimensions` are optional.                                     |
| `openai-compatible/<model>` | `--embedding-base-url`, `--embedding-dimensions`, and `--embedding-max-input-tokens`. A key only if the server asks for one. |
| `fake`, `off`               | Nothing.                                                                                                                     |

The vector size and the text limit must be positive whole numbers. A base URL must be an
`http` or `https` URL with a host and without credentials, a query, or a fragment. A key
is never sent over plain `http` to an address that is not `localhost` or a loopback IP
address: the server refuses to start instead.

## Local Model Files

<a id="sync-config-model"></a>

`sync-server model fetch` takes `--model-dir` and one more flag. It downloads the local
embedding model's two files, `onnx/model_int8.onnx` and `tokenizer.json`, into the model
directory at a pinned revision. A file that is already there and checks out is kept, and
a download that does not match its SHA-256 checksum is refused. A connection that fails
or breaks off, a `429`, and a `5xx` answer are retried up to three times, after 2, 10,
and 30 seconds. A download that is not complete after five minutes fails without a
retry. A plain `http` loopback source is reached directly when a proxy is configured,
such as with `HTTP_PROXY`; every other address, such as one the source redirects to,
follows the proxy settings of the environment.

| Flag                      | Variable            | Default                  | Meaning                                                                                                                                             |
| ------------------------- | ------------------- | ------------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------- |
| `--model-dir <DIRECTORY>` | `SYNC_MODEL_DIR`    | `models`                 | Where the files go.                                                                                                                                 |
| `--source <URL>`          | `SYNC_MODEL_SOURCE` | `https://huggingface.co` | A mirror of the model repository's layout. It must be `https`, or `http` for a loopback address, and the checksums are checked whatever the source. |

## Operator Command Flags

<a id="sync-config-operator"></a>

| Flag     | Commands                        | Meaning                                                                |
| -------- | ------------------------------- | ---------------------------------------------------------------------- |
| `--json` | `project`, `decision`, `review` | Prints the answer as one JSON document instead of tab-separated lines. |

`--json` has no environment variable. The flags of each subcommand, such as `--name`,
`--owner`, `--repository`, `--add`, and `--remove`, are described with
[the commands](@/docs/sync/administration.md).

## Run in a Container

<a id="sync-config-container"></a>

The repository's `container/sync-server.Containerfile` builds an image that runs
`sync-server serve` as an unprivileged user. It downloads the local model at build time,
so the image starts without reaching the model's source, and sets `SYNC_LISTEN` to
`0.0.0.0:8788` and `SYNC_MODEL_DIR` to the image's copy of the model. It sets no store:
pass `SYNC_DATABASE_URL`, or `SYNC_SQLITE` pointing into the `/var/lib/sync-server`
volume.

```bash
podman build --file container/sync-server.Containerfile \
  --ignorefile container/sync-server.containerignore --tag sync-server .
podman run --publish 8788:8788 --volume sync-server-data:/var/lib/sync-server \
  --env SYNC_SQLITE=/var/lib/sync-server/sync.db sync-server
```

Run the operator commands in the same image against the same store, for example
`podman exec <container> sync-server member add alice`, with `SYNC_SQLITE` already set
in its environment.
