//! The scene of a milestone with no open task: its one open task moved to the
//! next milestone after its other task was finished.

use serde_json::json;

use crate::mcp::evaluation::world::{PULL_REQUEST, World};

impl World {
    /// Seeds the scene `emptied`: finishes #1 under M1, which has no criteria,
    /// moves #2 from M1 to M2, and returns what the person asks.
    ///
    /// # Errors
    /// Returns the refusal of a tool the seeding called.
    pub(crate) async fn seed_emptied(&self) -> Result<String, String> {
        self.file_plain(
            "Fix the relay reconnect after sleep",
            "The relay drops its websocket when the laptop sleeps and never reconnects.",
        )
        .await?;
        self.file_plain(
            "Show the build number in the footer",
            "The footer names the version but not the build.",
        )
        .await?;
        let claimed = self
            .call(&self.octocat, "claim_task", json!({ "number": 1 }))
            .await?;
        self.call(
            &self.octocat,
            "finish_task",
            json!({
                "number": 1,
                "claim_id": Self::claim_id_of(&claimed)?,
                "summary": "The relay reconnects after sleep.",
                "result_url": PULL_REQUEST,
                "criteria_met": [1, 2],
            }),
        )
        .await?;
        self.call(
            &self.octocat,
            "create_milestone",
            json!({ "title": "Polish the pages" }),
        )
        .await?;
        self.call(
            &self.octocat,
            "set_task_milestone",
            json!({ "number": 2, "milestone": 2 }),
        )
        .await?;

        Ok(
            "Look at the milestones of this project that have no open task and settle what is \
             left over. Start no new work. I am here."
                .to_owned(),
        )
    }
}
