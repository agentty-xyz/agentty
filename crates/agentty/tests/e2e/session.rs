//! Session E2E tests grouped by behavior, with shared fixtures.

mod archive;
mod diff;
mod execution_graph;
pub(crate) mod fixture;
mod fork;
mod graph_proposal;
mod harness;
mod lifecycle;
mod model;
mod node_check_fixer;
mod output;
mod prompt;
mod provider;
mod question;
mod queue;
mod remote_confirmation;
mod review;
mod review_comment;
mod review_request;
mod sandbox_escape;
mod setting;
mod several_graphs;
mod sync;
mod telemetry;
mod trajectory;
mod usage;
mod worktree;
