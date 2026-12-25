//! Public-contract integration tests of `ag-router`, built as one test binary
//! so the crate links its dependencies once instead of once per suite. Each
//! suite is a module; its fixtures are under `../fixtures` and the helpers
//! several suites share are under `../support`.

mod anthropic_conformance;
mod chat_completions_conformance;
mod chatgpt_responses;
#[path = "../support/conformance.rs"]
mod conformance;
#[path = "../support/delivery.rs"]
mod delivery;
mod exchange_recording;
mod keyed_base_url;
mod local_server;
mod local_server_error;
#[path = "../support/mock.rs"]
mod mock;
mod openai_responses;
mod public_api;
mod replay;
#[path = "../support/replay_scrub.rs"]
mod replay_scrub;
#[path = "../support/replay_server.rs"]
mod replay_server;
mod responses_conformance;
mod stream_retries;
