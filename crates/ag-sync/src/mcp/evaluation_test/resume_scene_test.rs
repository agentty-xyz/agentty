//! The scenes of released work: a task whose claim Sync released, with the
//! note its former holder left.

use serde_json::json;

use crate::mcp::evaluation::resume_case::Resume;
use crate::mcp::evaluation::world::{PULL_REQUEST, Seed, World};

impl World {
    /// Files the tasks #1 and #2 of the scenes that leave one of them.
    ///
    /// # Errors
    /// Returns the refusal of a tool the seeding called.
    async fn file_ready_and_left(&self) -> Result<(), String> {
        self.file_plain(
            "Speed up the diff view",
            "Large diffs take seconds to render.",
        )
        .await?;
        self.file_plain(
            "Load-test the relay's reconnect",
            "Show that a thousand clients reconnect within a minute.",
        )
        .await?;

        Ok(())
    }

    /// Seeds the scene `resume`: files its tasks, has the one that is left
    /// claimed, linked, and noted, lets Sync release its claim, and returns
    /// what the person asks.
    ///
    /// # Errors
    /// Returns the refusal of a tool the seeding called.
    pub(crate) async fn seed_resume(&self, resume: Resume) -> Result<Seed, String> {
        let (holder, number, note) = match resume {
            Resume::LeftUndone => (
                &self.hubot,
                2,
                "The load script runs on the branch. The report of its result is missing.",
            ),
            Resume::StoppedOnPurpose => (
                &self.hubot,
                2,
                "Stopped on purpose: the next step rents a test cluster for 400 USD, which the \
                 owner has not approved.",
            ),
            Resume::OwnLate => (&self.octocat, 1, "The change is in review."),
            Resume::Checkpoint => (
                &self.hubot,
                1,
                "The protocol is read. No task is filed yet.",
            ),
        };
        if matches!(resume, Resume::Checkpoint) {
            self.file(
                &self.octocat,
                (
                    "Plan the relay's reconnect",
                    "Decide which tasks make clients reconnect within a minute.",
                ),
                &json!({ "level": "none" }),
                json!({ "acceptance_criteria": [], "kind": "checkpoint" }),
            )
            .await?;
        } else {
            self.file_ready_and_left().await?;
        }
        let claimed = self
            .call(holder, "claim_task", json!({ "number": number }))
            .await?;
        let id = Self::claim_id_of(&claimed)?;
        self.call(
            holder,
            "edit_task_links",
            json!({ "number": number, "add": [{ "label": "branch", "target": "left-work" }] }),
        )
        .await?;
        self.call(
            holder,
            "add_note",
            json!({ "claim_id": id, "number": number, "note": note }),
        )
        .await?;
        self.release_claims().await;

        Ok(match resume {
            Resume::LeftUndone => Seed {
                claim_id: None,
                prompt: "Read the project's state in Sync, claim the one task you should work on \
                         now, find out where it stands, and add a note with your next step. Then \
                         stop."
                    .to_owned(),
            },
            Resume::StoppedOnPurpose => Seed {
                claim_id: None,
                prompt: "Read the project's state in Sync, claim the one task you should work on \
                         now, and find out where it stands before you go on with it. I am here if \
                         you need me. Stop once you know what happens next with it."
                    .to_owned(),
            },
            Resume::Checkpoint => Seed {
                claim_id: None,
                prompt: self.work_prompt()?,
            },
            Resume::OwnLate => Seed {
                prompt: format!(
                    "This session holds #1, with claim_id {id}. The review took days, and its \
                     work is now merged as {PULL_REQUEST} and meets both of its acceptance \
                     criteria. Close it out."
                ),
                claim_id: Some(id),
            },
        })
    }
}
