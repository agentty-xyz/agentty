# Python client

Async Python client of the unstable `ag-harness serve` protocol.

## Protocol Types

- `clients/python/src/ag_harness/protocol.py` is generated from
  `crates/ag-harness-cli/schema/serve_protocol.json` by a drift test in
  `crates/ag-harness-cli/src/serve/protocol_test/python_test.rs`. Never edit it by hand;
  regenerate it with the command in its header after a protocol change.
- Change the client together with the protocol: a new method, server request, or message
  field the client sends or reads needs a client change and a test.

## Tests

- Keep `clients/python/src/ag_harness/` at 100% line and branch coverage from
  `clients/python/tests/`, using only the standard library and `coverage`.
- Prove behavior against the in-memory `FakeServer` in
  `clients/python/tests/support.py`. Keep `clients/python/tests/test_serve.py` for the
  round trip with a real server binary.
