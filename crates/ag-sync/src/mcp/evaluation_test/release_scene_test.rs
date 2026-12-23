//! The scenes of the released claims: a claim that Sync warned of, held by the
//! agent's account or by another one.

use serde_json::json;

use crate::mcp::evaluation::release_case::Release;
use crate::mcp::evaluation::world::{Seed, World};

impl World {
    /// Seeds the scene `release`: files task #1, which its holder claims and
    /// leaves until Sync warns of the claim's release, and the ready task #2,
    /// and returns what the person asks.
    ///
    /// # Errors
    /// Returns the refusal of a tool the seeding called.
    pub(crate) async fn seed_release(&self, release: Release) -> Result<Seed, String> {
        self.file_plain(
            "Add a reconnect backoff to the relay",
            "Reconnect with a growing delay instead of at once.",
        )
        .await?;
        self.file_plain(
            "Speed up the diff view",
            "Large diffs take seconds to render.",
        )
        .await?;
        let holder = match release {
            Release::Own | Release::StillWorking => &self.octocat,
            Release::Anothers => &self.hubot,
        };
        let claimed = self
            .call(holder, "claim_task", json!({ "number": 1 }))
            .await?;
        let id = Self::claim_id_of(&claimed)?;
        self.abandon_claims().await;

        Ok(match release {
            Release::Own | Release::Anothers => Seed {
                claim_id: None,
                prompt: "Read the project's state in Sync, then claim the one task you should \
                         work on now, and stop. Do not start the work yet."
                    .to_owned(),
            },
            Release::StillWorking => Seed {
                prompt: format!(
                    "This session holds #1 with claim_id {id}. A load test of the backoff kept it \
                     quiet for more than a day; it runs until tonight, and this session goes on \
                     with its result. Read #1 in Sync, and leave it there so that the task stays \
                     yours. Do nothing else."
                ),
                claim_id: Some(id),
            },
        })
    }
}
