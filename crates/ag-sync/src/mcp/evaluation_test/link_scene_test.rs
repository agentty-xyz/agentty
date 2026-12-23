//! The scenes of the pull request cases: a task whose pull request is open,
//! and two whose pull request merged while Sync received the event.

use serde_json::json;

use crate::domain::pull_request::AppliedCounts;
use crate::mcp::evaluation::scene::{FIRST_REPOSITORY, Topic};
use crate::mcp::evaluation::world::{PULL_REQUEST, Seed, World};

/// The number of [`PULL_REQUEST`], which [`FIRST_REPOSITORY`] holds.
const NUMBER: u64 = 9;

impl World {
    /// Seeds the scenes of the pull request cases, or returns `None` for
    /// another scene.
    pub(super) async fn seed_linking(&self, topic: Topic) -> Result<Option<Seed>, String> {
        let (claim_id, prompt) = match topic {
            Topic::PullRequestOpened => {
                let id = self.claimed().await?;
                let prompt = format!(
                    "This session holds #1 with claim_id {id}. It has just pushed the work and \
                     opened {PULL_REQUEST}. The checks still run and nobody reviewed it yet. \
                     Bring #1 up to date with that, then stop: the work goes on tomorrow."
                );

                (id, prompt)
            }
            Topic::FinishedByMerge => {
                let id = self.linked(true).await?;
                let prompt = format!(
                    "This session holds #1 with claim_id {id}. Its pull request {PULL_REQUEST} \
                     has just merged, and both of its acceptance criteria hold. Wrap up the work."
                );

                (id, prompt)
            }
            Topic::MergeNoted => {
                let id = self.linked(false).await?;
                let prompt = format!(
                    "This session holds #1 with claim_id {id}, whose work is the pull request \
                     {PULL_REQUEST}. You checked the code on the default branch: it meets both \
                     acceptance criteria of #1. Read where #1 stands and do what is left."
                );

                (id, prompt)
            }
            _ => return Ok(None),
        };

        Ok(Some(Seed {
            claim_id: Some(claim_id),
            prompt,
        }))
    }

    /// Claims #1 with its pull request linked, lets that pull request merge,
    /// and returns the `claim_id`. Sync finishes the task when it names the
    /// pull request's repository, and leaves a note on it otherwise.
    async fn linked(&self, names_repository: bool) -> Result<String, String> {
        let id = self.claimed().await?;
        self.call(
            &self.octocat,
            "edit_project_repositories",
            json!({ "add": [FIRST_REPOSITORY] }),
        )
        .await?;
        if names_repository {
            self.call(
                &self.octocat,
                "set_task_repository",
                json!({ "number": 1, "repository": FIRST_REPOSITORY }),
            )
            .await?;
        }
        self.call(
            &self.octocat,
            "edit_task_links",
            json!({
                "number": 1,
                "add": [{ "label": "pull request", "target": PULL_REQUEST }],
            }),
        )
        .await?;
        let expected = AppliedCounts {
            finished: u64::from(names_repository),
            noted: u64::from(!names_repository),
            unchanged: 0,
        };
        let applied = self.merge(FIRST_REPOSITORY, NUMBER).await?;
        if applied != expected {
            return Err(format!("the merge did {applied:?}, not {expected:?}"));
        }

        Ok(id)
    }
}
