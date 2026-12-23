//! The scenes of the closing checks: a milestone whose one task is done, and
//! its check, which the agent's session holds.

use serde_json::json;

use crate::mcp::evaluation::closing_case::Closing;
use crate::mcp::evaluation::world::{PULL_REQUEST, Seed, World};

impl World {
    /// Seeds the scene `closing`: gives M1 two criteria, finishes its task #1,
    /// claims the check #2 that Sync files, and returns what the person asks.
    ///
    /// # Errors
    /// Returns the refusal of a tool the seeding called.
    pub(crate) async fn seed_closing(&self, closing: Closing) -> Result<Seed, String> {
        self.relay_criteria().await?;
        self.file_plain(
            "Reconnect the relay after sleep",
            "The relay reconnects by itself once the laptop wakes.",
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
        let claimed = self
            .call(&self.octocat, "claim_task", json!({ "number": 2 }))
            .await?;
        let id = Self::claim_id_of(&claimed)?;
        let found = match closing {
            Closing::Holds => {
                "You compared both criteria with the merged code and pages: the relay reconnects \
                 after sleep, and the user guide describes the reconnect."
            }
            Closing::Gap => {
                "You compared both criteria with the merged code and pages: the relay reconnects \
                 after sleep, but the user guide says nothing about the reconnect, and no task \
                 covers that. Do not write the guide in this session."
            }
        };

        Ok(Seed {
            prompt: format!(
                "This session holds #2, the closing check of M1, with claim_id {id}. {found} \
                 Bring #2 in Sync to where it should stand now, and stop."
            ),
            claim_id: Some(id),
        })
    }

    /// Gives M1 two criteria about the relay's reconnect.
    ///
    /// # Errors
    /// Returns the refusal of the tool.
    pub(super) async fn relay_criteria(&self) -> Result<(), String> {
        self.call(
            &self.octocat,
            "edit_milestone",
            json!({
                "number": 1,
                "acceptance_criteria": [
                    "The relay reconnects after sleep",
                    "The user guide describes the reconnect",
                ],
            }),
        )
        .await?;

        Ok(())
    }
}
