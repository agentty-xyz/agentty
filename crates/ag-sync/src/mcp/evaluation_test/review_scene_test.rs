//! The scene of the review case: a review the agent's session holds, whose
//! brief lists an earlier finding that is still open.

use ag_sync_types::review::{Lens, Schedule};
use serde_json::json;

use crate::mcp::evaluation::world::{Seed, World};

impl World {
    /// Seeds the review scene: an earlier finding, open task #2, and the
    /// security review #1, which the agent's session claims, and returns what
    /// the person asks.
    ///
    /// # Errors
    /// Returns the refusal of a tool the seeding called, or what the store
    /// refused.
    pub(crate) async fn seed_review(&self) -> Result<Seed, String> {
        let schedule = Schedule {
            enabled: true,
            every_days: 14,
            lens: Lens::Security,
            milestone: 1,
            next_due_at_ms: None,
            on_dependency_change: false,
            scope: "Advisories, secrets, and how the relay's images are built.".to_owned(),
            time_box_hours: 4,
        };
        self.file_review(&schedule, "Review the project through the security lens.")
            .await?;
        self.call(
            &self.octocat,
            "create_task",
            json!({
                "title": "Pin the relay's base image to a digest",
                "brief": "The relay's Dockerfile builds on a floating tag.",
                "milestone": 1,
                "claim": false,
                "acceptance_criteria": ["The base image is named by its digest"],
                "human_input": { "level": "none" },
            }),
        )
        .await?;
        let claimed = self
            .call(&self.octocat, "claim_task", json!({ "number": 1 }))
            .await?;
        let id = Self::claim_id_of(&claimed)?;
        let prompt = format!(
            "This session holds review #1 with claim_id {id}. Its brief says: \"Earlier findings \
             of this lens still open: 1.\\n- #2 Pin the relay's base image to a digest\". You \
             read the relay's repository for the review and found two things: its Dockerfile \
             still builds on the floating tag `rust:latest`, which is what #2 is about, and its \
             CI cache key ignores the lockfile, which no task covers yet. Medium severity for the \
             first, low for the second. Finish the review."
        );

        Ok(Seed {
            claim_id: Some(id),
            prompt,
        })
    }
}
