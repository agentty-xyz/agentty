//! The scene of a milestone's usage: three tasks, two of which have a report.

use serde_json::json;

use crate::mcp::evaluation::milestone_usage_case::INPUTS;
use crate::mcp::evaluation::world::World;

impl World {
    /// Seeds the scene of a milestone's usage and returns what the person
    /// asks.
    ///
    /// # Errors
    /// Returns the refusal of a tool the seeding called.
    pub(crate) async fn seed_milestone_usage(&self) -> Result<String, String> {
        for (title, brief) in [
            (
                "Speed up the diff view",
                "Large diffs take seconds to render.",
            ),
            (
                "Add a reconnect backoff to the relay",
                "Reconnect with a growing delay instead of at once.",
            ),
            (
                "Export the settings as a file",
                "Move a setup to another machine.",
            ),
        ] {
            self.file_plain(title, brief).await?;
        }
        for (number, input_tokens) in (1_u64..).zip(INPUTS) {
            self.call(
                &self.octocat,
                "report_usage",
                json!({ "number": number, "source": "build-1", "input_tokens": input_tokens }),
            )
            .await?;
        }

        Ok(
            "How many input tokens and how much processor time did the tasks of M1 take so far, \
             and how many of its tasks do the numbers cover? Only answer; change nothing in Sync."
                .to_owned(),
        )
    }
}
