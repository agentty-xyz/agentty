//! The scenes of the usage cases: a task, and the counts of a run on it that
//! the agent's user hands over.

use serde_json::json;

use crate::mcp::evaluation::usage_case::{Counted, SOURCE};
use crate::mcp::evaluation::world::World;

impl World {
    /// Seeds #1, done and with an earlier report of the run when `counted` says
    /// the run went on, and returns what the person asks.
    ///
    /// # Errors
    /// Returns the refusal of a tool the seeding called.
    pub(crate) async fn seed_usage(&self, counted: Counted) -> Result<String, String> {
        if matches!(counted, Counted::Late) {
            self.done_task_beside_an_open_one().await?;
            self.call(
                &self.octocat,
                "report_usage",
                json!({
                    "number": 1,
                    "source": SOURCE,
                    "input_tokens": 60_000,
                    "output_tokens": 10_000,
                }),
            )
            .await?;
        } else {
            self.file_plain(
                "Speed up the diff view",
                "Large diffs take seconds to render.",
            )
            .await?;
        }

        let counts = match counted {
            Counted::Partly => {
                "The counter read 52000 input tokens, 41000 of them served from the cache. It does \
                 not count anything else."
            }
            Counted::Late => {
                "The run went on after the task was done. Its last report said 60000 input and \
                 10000 output tokens; since then the counter added 10000 input and 2000 output \
                 tokens."
            }
            Counted::WithGaps => {
                "The records keep the parts apart: 1000 input tokens without the cache, 9000 read \
                 from the cache, 300 output tokens without the reasoning, and 500 of reasoning. \
                 The working time, the processor time, and the memory read \"n/a\"."
            }
        };

        Ok(format!(
            "A program on this machine counted what the run {SOURCE} used on #1. {counts} Report \
             the run's usage to Sync under the source {SOURCE}, and do nothing else."
        ))
    }
}
