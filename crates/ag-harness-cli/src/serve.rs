//! Unstable JSON-RPC 2.0 protocol that `ag-harness serve` speaks over
//! standard input and output, one JSON message per line.
//!
//! The wire types may change in any release until the protocol is
//! stabilized; `initialize` reports the protocol version, which every
//! incompatible change raises, and
//! `crates/ag-harness-cli/schema/serve_protocol.json`, which
//! `serve --print-schema` prints, describes the current shape.

mod client_request;
mod protocol;
mod server;

pub(crate) use protocol::PROTOCOL_SCHEMA;
pub(crate) use server::{Settings, serve};
