//! The tasks nearest an idea in Sync's embedding space, which a planner run
//! reads before its first turn: the open and the done tasks the project's
//! search ranks closest to the idea's words and meaning.
//!
//! They are context and never a decision: the model still reads the project
//! with its tools, and nothing here orders tasks, names a dependency, or
//! chooses a checkpoint. A project whose search has no embedding model, or a
//! search that fails, gives no neighbors, and the run goes on without them.

use ag_sync_types::idea::Idea;
use serde_json::{Value, json};

use crate::domain::project::ProjectAccess;
use crate::domain::search::{QUERY_MAX_CHARS, Scope};
use crate::planner::tool::cut;
use crate::service::SyncService;

/// How many of the nearest tasks a run reads.
pub const NEIGHBORS: u64 = 10;

/// Bytes of a title the message keeps at most.
const TITLE_BYTES: usize = 200;
/// Bytes of the first line of a brief the message keeps at most.
const BRIEF_BYTES: usize = 200;

/// One task near the idea.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Neighbor {
    /// The first line of the task's brief.
    pub brief_line: String,
    /// Whether the search found its meaning close to the idea's.
    pub close: bool,
    /// The task's milestone number.
    pub milestone: u64,
    /// The task's number.
    pub number: u64,
    /// The task's state, as the tools name it.
    pub state: &'static str,
    /// The task's title.
    pub title: String,
}

impl Neighbor {
    /// Returns the neighbor as the JSON row of the message.
    fn row(&self) -> Value {
        json!({
            "number": self.number,
            "title": cut(&self.title, TITLE_BYTES),
            "state": self.state,
            "milestone": self.milestone,
            "first_line_of_brief": cut(&self.brief_line, BRIEF_BYTES),
            "close_in_meaning": self.close,
        })
    }
}

/// Returns the JSON text of `neighbors`, the nearest first.
pub fn rows(neighbors: &[Neighbor]) -> String {
    Value::Array(neighbors.iter().map(Neighbor::row).collect()).to_string()
}

/// Returns the [`NEIGHBORS`] tasks of the project `access` names that are
/// nearest `idea`, open or closed, nearest first, or none when the search has
/// no embedding model or fails.
pub async fn nearest(service: &SyncService, access: &ProjectAccess, idea: &Idea) -> Vec<Neighbor> {
    let query: String = idea
        .text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(QUERY_MAX_CHARS)
        .collect();
    let Ok(timed) = service
        .search(access, &query, (Scope::All, None, None), Some(NEIGHBORS))
        .await
    else {
        return Vec::new();
    };
    let found = timed.value;
    if found.word_match_only.is_some() {
        return Vec::new();
    }

    found
        .hits
        .into_iter()
        .map(|hit| Neighbor {
            brief_line: hit.brief_line,
            close: hit.close,
            milestone: hit.task.milestone,
            number: hit.task.number,
            state: hit.task.state.as_str(),
            title: hit.task.title,
        })
        .collect()
}

#[cfg(test)]
#[path = "retrieval_test.rs"]
mod tests;
