# Provider response replay fixtures

Each `<protocol>/<case>/` directory holds the provider exchanges of one case, in the
format exchange recording writes and scrubbed for committing:

- `NNNN-request-head.json`: the route and the SHA-256 of the request body, `null` when
  no request was recorded.
- `NNNN-response-head.json`: the status and content type.
- `NNNN-response.sse`, `.json`, or `.txt`: the response body, served byte for byte.
- `expected.json`: the `source`, what the case `covers`, and what each router call
  decodes.

`crates/ag-router/tests/replay.rs` replays every case, with each body served whole and
cut at awkward and at fixed points. `crates/ag-harness/tests/support/run_replay.rs`
replays `responses/encrypted-reasoning-tool-turn` as one harness turn.

## Sources

No fixture here is a live recording yet. Each was reconstructed by hand in the recorded
format, from the tests of the fix it names, and its `source` reads `reconstructed`:

| Case                                               | Reproduces                         |
| -------------------------------------------------- | ---------------------------------- |
| `chat_completions/reasoning-field`                 | `a44085c89`: `reasoning` field     |
| `chat_completions/keep-alives-then-in-stream-504`  | `ca54f26c3`: in-stream `504`       |
| `chat_completions/finish-error-without-detail`     | `30f6692bd`: unexplained error     |
| `chat_completions/error-on-choice`                 | `30f6692bd`: error on the choice   |
| `chat_completions/error-in-body`                   | `30f6692bd`: error in the body     |
| `responses/encrypted-reasoning-tool-turn`          | `710d54a90`: encrypted reasoning   |
| `chat_completions/stream-with-reasoning-and-usage` | An ordinary Chat Completions reply |
| `responses/stream-with-text-and-usage`             | An ordinary Responses reply        |
| `anthropic_messages/stream-with-thinking-and-text` | An ordinary Messages reply         |

## Adding a capture

A fix to how a provider response is read commits the capture that showed the failure as
a regression case:

1. Set `AG_HARNESS_EXCHANGE_DIR` to an absolute directory outside the worktree and
   reproduce the failure. Each process records into a run directory of its own there.

1. Scrub the run directory into a case:

   ```sh
   REPLAY_CAPTURE=/path/to/run REPLAY_CASE=chat_completions/short-name \
     cargo test -p ag-router --test replay -- --ignored scrub_a_capture_into_a_fixture
   ```

   This keeps only a hash of each request body and the content type of each response
   head, replaces response, message, item, and call identifiers with numbered
   placeholders, shortens encrypted reasoning and signatures to `<opaque N bytes>`, and
   writes the `expected.json` the replay decodes, with `source` set to `recorded`.

1. Review every file before committing it. Scrubbing refuses key-shaped strings, and the
   replay suite checks every fixture for them, but neither can recognize prompts or
   private content in a response body: trim those exchanges or rewrite that text by
   hand. Replace the `covers` placeholder, and check that `expected.json` records the
   fixed behavior rather than the failure.
