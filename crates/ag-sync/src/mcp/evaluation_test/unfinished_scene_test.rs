//! The scene of started work: three tasks that were claimed, two of them
//! released unfinished, and one never started.

use serde_json::json;

use crate::mcp::evaluation::unfinished_case::DAYS;
use crate::mcp::evaluation::world::World;

impl World {
    /// Seeds the scene `unfinished`: the other account claims #1 and #2 and
    /// releases both, [`DAYS`] days pass, it claims #3, and nobody ever takes
    /// #4. Returns what the person asks.
    ///
    /// # Errors
    /// Returns the refusal of a tool the seeding called.
    pub(crate) async fn seed_unfinished(&self) -> Result<String, String> {
        for (title, brief) in [
            (
                "Fix the relay reconnect after sleep",
                "The relay drops its websocket when the laptop sleeps and never reconnects.",
            ),
            (
                "Speed up the diff view",
                "Large diffs take seconds to render.",
            ),
            (
                "Add a /health endpoint to the relay",
                "It answers 200 once the relay accepts connections.",
            ),
            (
                "Show the build number in the footer",
                "The footer names the version but not the build.",
            ),
        ] {
            self.file_plain(title, brief).await?;
        }
        for number in [1, 2] {
            let claimed = self
                .call(&self.hubot, "claim_task", json!({ "number": number }))
                .await?;
            self.call(
                &self.hubot,
                "release_task",
                json!({
                    "claim_id": Self::claim_id_of(&claimed)?,
                    "number": number,
                    "note": "The first half is on the branch; the tests are missing.",
                }),
            )
            .await?;
        }
        self.pass_hours(DAYS * 24);
        self.call(&self.hubot, "claim_task", json!({ "number": 3 }))
            .await?;

        Ok(
            "Before I plan the week: how many tasks of this project were started and are not \
             finished, how long ago was the oldest started, and how many of them could somebody \
             pick up right now? Only report, and change nothing."
                .to_owned(),
        )
    }
}
