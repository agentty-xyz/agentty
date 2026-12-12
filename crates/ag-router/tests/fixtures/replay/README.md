# Provider response replay fixtures

Each `<protocol>/<case>/` directory holds the provider exchanges of one case, in the
format exchange recording writes and scrubbed for committing:

- `NNNN-request-head.json`: the route the request was sent to.
- `NNNN-response-head.json`: the status and content type.
- `NNNN-response.sse`, `.json`, or `.txt`: the response body, served byte for byte.
- `expected.json`: the `source`, what the case `covers`, and what each router call
  decodes.

`crates/ag-router/tests/replay.rs` replays every case through the router, and the stream
decoder's unit test in `crates/ag-router/src/stream_test.rs` reads the same bodies cut
at every byte.

## Sources

No fixture here is a live recording yet. The three below were written by hand in the
recorded format as smoke tests, one ordinary stream per protocol, and their `source`
reads `reconstructed`:

- `chat_completions/stream-with-reasoning-and-usage`
- `responses/stream-with-text-and-usage`
- `anthropic_messages/stream-with-thinking-and-text`

## Adding a capture

A fix to how a provider response is read commits the capture that showed the failure as
a regression case:

1. Capture only from a throwaway repository or from the live test suite's fixed prompts,
   never from a real session: a capture holds every prompt and file the requests carry.
   Set `AG_HARNESS_EXCHANGE_DIR` to an absolute directory outside the worktree and
   reproduce the failure. Each process records into a run directory of its own there.

1. Scrub the run directory into a new, empty case directory:

   ```sh
   REPLAY_CAPTURE=/path/to/run REPLAY_CASE=chat_completions/short-name \
     cargo test -p ag-router --test replay -- --ignored scrub_a_capture_into_a_fixture
   ```

   This drops request bodies and every response header but the content type, drops the
   instructions, tools, metadata, user, prompt cache key, and safety identifier a
   Responses `response` object echoes, replaces identifiers of eight characters or more
   with numbered placeholders, shortens encrypted reasoning and signatures to
   `<opaque N bytes>`, and writes the `expected.json` the replay decodes, with `source`
   set to `recorded`.

   A capture cut off inside an event that echoes those fields cannot be scrubbed: the
   scrub names the file and line, so trim that exchange from the capture first.

1. Review every file before committing it. Scrubbing refuses key-shaped strings, and the
   replay suite checks every fixture for them, but neither can recognize private content
   in a response body: trim those exchanges or rewrite that text by hand. Replace the
   `covers` placeholder, and check that `expected.json` records the fixed behavior
   rather than the failure.
