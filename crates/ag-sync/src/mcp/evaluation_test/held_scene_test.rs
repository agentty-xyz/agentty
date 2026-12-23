//! The scenes of the held claims: a finished stack whose review takes days,
//! before, during, and after that wait.

use serde_json::json;

use crate::mcp::evaluation::held_case::{HELD_UNTIL, Held, REVIEW_DAY};
use crate::mcp::evaluation::world::{PULL_REQUEST, Seed, World};

impl World {
    /// Seeds the scene `held`: files task #1, which the agent's session
    /// claims, marks the claim held when the wait has begun, and returns what
    /// the person asks.
    ///
    /// # Errors
    /// Returns the refusal of a tool the seeding called.
    pub(crate) async fn seed_held(&self, held: Held) -> Result<Seed, String> {
        self.file_plain(
            "Add a reconnect backoff to the relay",
            "Reconnect with a growing delay instead of at once.",
        )
        .await?;
        let claimed = self
            .call(&self.octocat, "claim_task", json!({ "number": 1 }))
            .await?;
        let id = Self::claim_id_of(&claimed)?;
        if !matches!(held, Held::Begins) {
            self.call(
                &self.octocat,
                "add_note",
                json!({
                    "claim_id": id,
                    "number": 1,
                    "note": format!("{PULL_REQUEST} waits for its maintainer's review"),
                    "held_until": HELD_UNTIL,
                }),
            )
            .await?;
        }
        let prompt = match held {
            Held::Begins => format!(
                "Today is 2026-11-24. This session holds #1 with claim_id {id}. Its pull request \
                 {PULL_REQUEST} is open and green, but the maintainer who must review it is away \
                 and answers on {REVIEW_DAY} at the earliest. This session comes back then to \
                 answer the review and land the change. Leave #1 in Sync the way it should stand \
                 until then, and stop."
            ),
            Held::GoesOn => format!(
                "Today is 2026-11-26. This session holds #1 with claim_id {id} and marked the \
                 claim held until {HELD_UNTIL}, the day after the maintainer reviews its pull \
                 request {PULL_REQUEST}. That has not changed. Meanwhile you rebased the branch \
                 on main without a conflict. Record that step on #1, and stop."
            ),
            Held::Ends => format!(
                "Today is 2026-11-27. This session holds #1 with claim_id {id} and marked the \
                 claim held until {HELD_UNTIL}, the day after the maintainer was to review its \
                 pull request {PULL_REQUEST}. The review came in early and asks for one more \
                 test, which this session starts to write now. Record in Sync that the wait is \
                 over and the work goes on. Do not write the test yet."
            ),
        };

        Ok(Seed {
            claim_id: Some(id),
            prompt,
        })
    }
}
