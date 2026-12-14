//! Agentty Vision's review core: one read-only review of a pull request by a
//! model, from the first message to the Markdown body a program posts.
//!
//! - [`prompt`] renders the first message: the instructions, the guide files of
//!   the head commit, and the pull request's title, description, and diff
//!   fenced as untrusted data.
//! - [`tool`] holds the three read-only tools over the head commit's files.
//! - [`agent`] runs the review on a caller's model through `ag-harness`, under
//!   the caller's limits, and classifies a failed run.
//! - [`model`] parses a `provider/model` choice and builds the agent for it
//!   with the key and base URL the program passes.
//! - [`render`] turns the typed answer into a review body in which every string
//!   the model wrote is inert.
//! - [`report`] holds what a program says about a review: what it read, why it
//!   failed, and why a pull request gets none.
//! - [`github`] reads the pull request and posts its review through GitHub's
//!   REST API with the program's token.
//!
//! The crate keeps no state and chooses nothing a program decides: it reads
//! no environment, names no model provider, and holds no store, queue, quota,
//! or identity of its own. The program passes the model, the limits, its own
//! name, an optional data-use notice, and the token and API URL of GitHub.

pub mod agent;
pub mod github;
pub mod model;
pub mod prompt;
pub mod render;
pub mod report;
pub mod tool;

/// An error the crate passes on without classifying it.
pub type BoxError = Box<dyn std::error::Error + Send + Sync>;

#[cfg(test)]
#[path = "test_support_test.rs"]
mod test_support;

#[cfg(test)]
#[path = "evaluation_test.rs"]
mod evaluation;
