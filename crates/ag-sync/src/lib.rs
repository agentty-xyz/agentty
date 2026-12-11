//! Sync's core: the record of the work happening in a project. It holds the
//! domain rules, the use cases of the service, the store port with an
//! in-memory store, a `SQLite` store, and a Postgres store, and the ports
//! through which a program supplies what the core does not own: delivery of
//! notices, planning of ideas, embedding of text, and verification of extra
//! credentials. It serves the MCP tools an agent calls over Streamable HTTP,
//! behind the tokens it stores and the signed tokens a host verifies.

pub mod access;
pub mod body;
pub mod clock;
pub mod domain;
pub mod embedding;
pub mod entropy;
pub mod http;
pub mod mcp;
pub mod notice;
pub mod notifier;
pub mod planner;
pub mod service;
pub mod store;

/// A failure the service only logs and reports as internal.
pub type BoxError = Box<dyn std::error::Error + Send + Sync>;
