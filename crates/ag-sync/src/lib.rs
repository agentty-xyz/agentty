//! Sync's core: the record of the work happening in a project. It holds the
//! domain rules, the use cases of the service, the store port with an
//! in-memory store, a `SQLite` store, and a Postgres store, and the ports
//! through which a program supplies what the core does not own: delivery of
//! notices, planning of ideas, embedding of text, reading of a project's
//! repositories, and verification of extra credentials. It serves the MCP tools
//! an agent calls over Streamable HTTP, behind the tokens it stores and the
//! signed tokens a host verifies. Three background workers fill the embeddings,
//! plan submitted ideas, and send question notices.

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
pub mod question_notices;
pub mod roster;
pub mod service;
pub mod snapshot;
pub mod store;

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
