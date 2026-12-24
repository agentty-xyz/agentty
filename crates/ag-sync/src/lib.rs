//! Sync's core: the record of the work happening in a project. It holds the
//! domain rules, the use cases of the service, the store port with an
//! in-memory store, a `SQLite` store, and a Postgres store, and the ports
//! through which a program supplies what the core does not own: delivery of
//! notices, planning of ideas, embedding of text, reading of a project's
//! repositories, and verification of extra credentials. It serves the MCP tools
//! an agent calls over Streamable HTTP, behind the tokens it stores and the
//! signed tokens a host verifies. Background workers fill the embeddings, plan
//! submitted ideas, file due reviews, send question notices and the digests of
//! agents' decisions, act on the blocks whose date passed, and warn of and
//! release abandoned claims.
//!
//! The `test-utils` feature adds `store::test_support`, whose `FailingStore`
//! fails every operation, so a program that embeds the crate can test what it
//! does when its store is down.

pub mod access;
pub mod body;
pub mod clock;
mod decision_digests;
pub mod domain;
pub mod embedding;
pub mod entropy;
mod health;
pub mod http;
pub mod mcp;
pub mod notice;
pub mod notifier;
pub mod planner;
pub mod question_notices;
pub mod review_schedule;
pub mod roster;
pub mod service;
pub mod snapshot;
pub mod store;
pub mod wait_notices;

/// The check of a model or embedding endpoint's base URL, shared with the
/// other programs that call a model through `ag-harness`.
pub use ag_harness::provider::{InvalidBaseUrl, checked_base_url, is_loopback_host};

/// A failure the service only logs and reports as internal.
pub type BoxError = Box<dyn std::error::Error + Send + Sync>;

#[cfg(test)]
#[path = "logging_test_support_test.rs"]
pub(crate) mod logging;

#[cfg(test)]
#[path = "agent_test_support_test.rs"]
pub(crate) mod agent;

#[cfg(test)]
#[path = "live_test_support_test.rs"]
pub(crate) mod live;
