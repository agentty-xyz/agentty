//! The scene of a finding that was fixed during its review: the agent's
//! session holds the review, and the one task it filed is done.

use serde_json::json;

use crate::mcp::evaluation::fixed_finding_case::FIX;
use crate::mcp::evaluation::review_case::COMMIT_READ;
use crate::mcp::evaluation::review_scene::{BRIEF, schedule};
use crate::mcp::evaluation::world::{PULL_REQUEST, RELAY_CHECKOUT, Seed, World};

impl World {
    /// Seeds the review #1, which the agent's session holds, and #2, the
    /// finding it filed, whose fix has merged, and returns what the person
    /// asks.
    ///
    /// # Errors
    /// Returns the refusal of a tool the seeding called, or what the store
    /// refused.
    pub(crate) async fn seed_fixed_finding(&self) -> Result<Seed, String> {
        self.file_review(&schedule(), BRIEF).await?;
        let review = self.claimed_task(1).await?;
        self.file(
            &self.octocat,
            (
                "Pin the relay's base image to a digest",
                "The relay's Dockerfile builds on a floating tag, whose image anybody may replace.",
            ),
            &json!({ "level": "none" }),
            json!({ "follows_up": 1 }),
        )
        .await?;
        let fix = self.claimed_task(FIX).await?;
        self.call(
            &self.octocat,
            "finish_task",
            json!({
                "claim_id": fix,
                "criteria_met": [1, 2],
                "number": FIX,
                "result_url": PULL_REQUEST,
                "summary": "The Dockerfile names the base image by its digest.",
            }),
        )
        .await?;

        Ok(Seed {
            prompt: format!(
                "This session holds review #1 with claim_id {review}. You read all of the \
                 repository {RELAY_CHECKOUT} at commit {COMMIT_READ} for it and found one thing, \
                 of high severity: the relay's Dockerfile built on the floating tag \
                 `rust:latest`. You filed it as #{FIX} from the review, and its fix has merged \
                 since, so #{FIX} is done. Nothing else is wrong. Finish the review."
            ),
            claim_id: Some(review),
        })
    }
}
