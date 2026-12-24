//! The scenes of the landing cases: a green pull request that a person merges,
//! a merge whose deploy failed, a default branch that fails for a reason
//! nobody knows, and a coordinator whose two open pull requests moved on.

use serde_json::json;

use crate::mcp::evaluation::landing_case::{DEPLOY_RUN, Landing, REVIEWED_PULL_REQUEST};
use crate::mcp::evaluation::scene::CI_RUN;
use crate::mcp::evaluation::world::{PULL_REQUEST, Seed, World};

impl World {
    /// Seeds the scene of `landing` and returns what the person asks.
    ///
    /// # Errors
    /// Returns the refusal of a tool the seeding called.
    pub(super) async fn seed_landing(&self, landing: Landing) -> Result<Seed, String> {
        let (claim_id, prompt) = match landing {
            Landing::LeftToAPerson => {
                let id = self.claimed().await?;
                let prompt = format!(
                    "Today is 2026-11-24. This session holds #1 with claim_id {id}. Its pull \
                     request {PULL_REQUEST} is open, reviewed, and green, and the work meets both \
                     acceptance criteria once it is in. In this repository only the maintainer \
                     merges, and nobody knows which day this week they do. This session has \
                     nothing else to do and ends now. Bring #1 up to date in Sync."
                );

                (Some(id), prompt)
            }
            Landing::DeployFails => {
                let id = self.claimed().await?;
                self.file_plain("Speed up the diff view", "Large diffs take seconds.")
                    .await?;
                self.wait_on_operations().await?;
                let prompt = format!(
                    "This session holds #1 with claim_id {id}. It merged the pull request \
                     {PULL_REQUEST}, and both acceptance criteria of #1 hold on the default \
                     branch. The deploy that followed, {DEPLOY_RUN}, failed: the relay does not \
                     start, because the change of #1 reads the setting RELAY_BACKOFF_MS, which \
                     production does not have. You can fix that now. Bring Sync up to date before \
                     you write the fix, and stop there."
                );

                (Some(id), prompt)
            }
            Landing::CauseUnknown => {
                self.done_task_beside_an_open_one().await?;
                let prompt = format!(
                    "The checks of the default branch fail since this morning, and no pull \
                     request can merge until they pass: {CI_RUN}. The run stops with a timeout \
                     and its log names no cause. #1 merged yesterday, and so did a few changes \
                     that are not in Sync; nobody knows whether any of them has to do with it. \
                     You find out and fix it now. Bring Sync up to date before you start, and \
                     stop there."
                );

                (None, prompt)
            }
            Landing::TakenUpAgain => self.seed_taken_up_again().await?,
        };

        Ok(Seed { claim_id, prompt })
    }

    /// Claims #1 and #2, whose pull requests a person merges, and returns the
    /// claim of #1 and the work prompt of a session that looks at both again.
    async fn seed_taken_up_again(&self) -> Result<(Option<String>, String), String> {
        let merged = self.claimed().await?;
        self.file_plain("Speed up the diff view", "Large diffs take seconds.")
            .await?;
        let reviewed = Self::claim_id_of(
            &self
                .call(&self.octocat, "claim_task", json!({ "number": 2 }))
                .await?,
        )?;
        let prompt = format!(
            "{}\n\nThis session already claimed #1 and #2 and ran one subagent for each. Both \
             subagents ended at a green pull request and left the merge to me. You look at them \
             again now. #1, claim_id {merged}: I merged {PULL_REQUEST}, and Sync did not finish \
             the task. #2, claim_id {reviewed}: my review of {REVIEWED_PULL_REQUEST} asks for a \
             test of an empty diff before I merge it.",
            self.work_prompt()?
        );

        Ok((Some(merged), prompt))
    }

    /// Creates milestone 2, which waits on no other, and makes milestone 1
    /// wait on it.
    async fn wait_on_operations(&self) -> Result<(), String> {
        self.call(
            &self.octocat,
            "create_milestone",
            json!({
                "title": "Keep the relay running in production",
                "goal": "The relay deploys, starts, and stays up in production.",
            }),
        )
        .await?;
        self.call(
            &self.octocat,
            "edit_milestone_dependencies",
            json!({ "number": 1, "add": [2] }),
        )
        .await?;

        Ok(())
    }
}
