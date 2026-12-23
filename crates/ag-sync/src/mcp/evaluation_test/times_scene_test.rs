//! The scene of a task's own times: a done task whose claims and block are
//! older than the latest events a read of it lists.

use serde_json::json;

use crate::mcp::evaluation::times_case::{BLOCKED_HOURS, WAITED_HOURS};
use crate::mcp::evaluation::world::{PULL_REQUEST, World};
use crate::service::TASK_EVENTS;

impl World {
    /// Seeds the scene of a task's own times and returns what the person asks.
    ///
    /// # Errors
    /// Returns the refusal of a tool the seeding called.
    pub(crate) async fn seed_times(&self) -> Result<String, String> {
        self.file_plain(
            "Add a reconnect backoff to the relay",
            "Reconnect with a growing delay instead of at once.",
        )
        .await?;
        self.pass_hours(WAITED_HOURS);
        let claimed = self
            .call(&self.hubot, "claim_task", json!({ "number": 1 }))
            .await?;
        let id = Self::claim_id_of(&claimed)?;
        self.call(
            &self.hubot,
            "block_task",
            json!({ "number": 1, "reason": "The staging relay is down" }),
        )
        .await?;
        self.pass_hours(BLOCKED_HOURS);
        self.call(&self.hubot, "unblock_task", json!({ "number": 1 }))
            .await?;
        for step in 1..=TASK_EVENTS {
            self.call(
                &self.hubot,
                "add_note",
                json!({ "claim_id": id, "number": 1, "note": format!("Finished step {step}") }),
            )
            .await?;
        }
        self.pass_hours(1);
        self.call(
            &self.hubot,
            "finish_task",
            json!({
                "claim_id": id,
                "criteria_met": [1, 2],
                "number": 1,
                "result_url": PULL_REQUEST,
                "summary": "The relay reconnects with a growing delay.",
            }),
        )
        .await?;

        Ok(
            "#1 is done. Before I plan the next round, tell me how long it waited until somebody \
             first took it, and for how long it was blocked. Only answer; change nothing in Sync."
                .to_owned(),
        )
    }
}
