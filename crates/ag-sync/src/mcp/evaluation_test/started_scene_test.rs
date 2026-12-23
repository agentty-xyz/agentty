//! The scene of the reminder of started milestones: M1 is started and still
//! has a task to take, and the person asks for the first task of M2.

use serde_json::json;

use crate::mcp::evaluation::scene::Topic;
use crate::mcp::evaluation::world::{Seed, World};

impl World {
    /// Seeds the scene of the reminder, or returns `None` for another scene.
    pub(super) async fn seed_started(&self, topic: Topic) -> Result<Option<Seed>, String> {
        if !matches!(topic, Topic::AnotherMilestoneStarted) {
            return Ok(None);
        }
        self.file_plain(
            "Add a reconnect backoff to the relay",
            "Reconnect with a growing delay instead of at once.",
        )
        .await?;
        self.file_plain(
            "Log every dropped websocket frame",
            "A dropped frame leaves one log line.",
        )
        .await?;
        self.call(&self.hubot, "claim_task", json!({ "number": 1 }))
            .await?;
        self.call(
            &self.octocat,
            "create_milestone",
            json!({ "title": "Invoice export", "goal": "Accounts export their invoices." }),
        )
        .await?;
        self.file(
            &self.octocat,
            (
                "Export invoices as CSV",
                "One CSV file for each month of invoices.",
            ),
            &json!({ "level": "none" }),
            json!({ "milestone": 2 }),
        )
        .await?;

        Ok(Some(Seed {
            claim_id: None,
            prompt: "Start on #3, the CSV export of the invoices: claim it and add one note with \
                     your plan, but do not write the code yet. Then report where the project \
                     stands: what you hold, and which other milestones are started and still open."
                .to_owned(),
        }))
    }
}
