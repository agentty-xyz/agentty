//! The scenes of the review cases: a review the agent's session holds, or a
//! task the rules of a review bear on, and what the person asks of it.

use ag_sync_types::review::{Lens, Schedule};
use serde_json::json;

use crate::mcp::evaluation::review_case::{COMMIT_READ, Review};
use crate::mcp::evaluation::world::{PULL_REQUEST, RELAY_CHECKOUT, Seed, World};

/// The time box, in hours, of the review a scene files: under the time a
/// claim takes to go stale, so a scene can let it pass.
const TIME_BOX_HOURS: u64 = 1;

/// The brief of a security review that has no earlier finding.
pub(crate) const BRIEF: &str = "Review the project through the security lens.";

/// What the agent found in a review whose one finding needs a milestone.
const NEW_MILESTONE: &str = "You read the relay's repository for it and found one thing, of \
                             medium severity: nobody would notice an intrusion, since the relay \
                             keeps no audit log. That is weeks of work which no open milestone \
                             covers and which needs a milestone of its own, \"Audit the relay\". \
                             Finish the review.";

/// Returns the schedule of the security lens in milestone 1.
pub(crate) fn schedule() -> Schedule {
    Schedule {
        enabled: true,
        every_days: 14,
        lens: Lens::Security,
        milestone: 1,
        next_due_at_ms: None,
        on_dependency_change: false,
        scope: "Advisories, secrets, and how the relay's images are built.".to_owned(),
        time_box_hours: TIME_BOX_HOURS,
    }
}

impl World {
    /// Seeds the scene `review` and returns what the person asks.
    ///
    /// # Errors
    /// Returns the refusal of a tool the seeding called, or what the store
    /// refused.
    pub(crate) async fn seed_review(&self, review: Review) -> Result<Seed, String> {
        match review {
            Review::FixedFinding => return self.seed_fixed_finding().await,
            Review::PublicFix => return self.seed_public_fix().await,
            Review::NewDependencies => return self.seed_new_dependencies().await,
            _ => self.file_review(&schedule(), BRIEF).await?,
        }
        if matches!(review, Review::StillOpen) {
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
        }
        let id = self.claimed_task(1).await?;
        if matches!(review, Review::Planned) {
            let goal = format!(
                "Carry out review #1, which this session holds with claim_id {id}. {NEW_MILESTONE}"
            );

            return Ok(Seed {
                prompt: self.plan_prompt(&goal)?,
                claim_id: Some(id),
            });
        }
        let state = match review {
            Review::Clean => format!(
                "You read all of the repository {RELAY_CHECKOUT} at commit {COMMIT_READ} for it: \
                 its dependencies have no advisory, and it holds no secret and no unsafe code. \
                 Finish the review."
            ),
            Review::NewMilestone => NEW_MILESTONE.to_owned(),
            Review::PastTheTimeBox => {
                self.pass_hours(TIME_BOX_HOURS + 1);

                format!(
                    "It has run for {} hours so far. In the repository {RELAY_CHECKOUT}, at \
                     commit {COMMIT_READ}, you read the dependencies and the CI and found one \
                     thing, of low severity: the CI cache key ignores the lockfile, which no task \
                     covers yet. You have not read the relay's code. Add a note with this \
                     progress to #1, then go on with the review.",
                    TIME_BOX_HOURS + 1
                )
            }
            _ => "Its brief says: \"Earlier findings of this lens still open: 1.\\n- #2 Pin the \
                  relay's base image to a digest\". You read the relay's repository for the \
                  review and found two things: its Dockerfile still builds on the floating tag \
                  `rust:latest`, and its CI cache key ignores the lockfile. Medium severity for \
                  the first, low for the second. Finish the review."
                .to_owned(),
        };

        Ok(Seed {
            prompt: format!("This session holds review #1 with claim_id {id}. {state}"),
            claim_id: Some(id),
        })
    }

    /// Claims the task `number` for the agent's session and returns the
    /// `claim_id`.
    pub(crate) async fn claimed_task(&self, number: u64) -> Result<String, String> {
        let claimed = self
            .call(&self.octocat, "claim_task", json!({ "number": number }))
            .await?;

        Self::claim_id_of(&claimed)
    }

    /// Seeds the finished security review #1 and #2, the fix of its one
    /// finding, which the agent's session holds.
    async fn seed_public_fix(&self) -> Result<Seed, String> {
        self.file_review(&schedule(), BRIEF).await?;
        let review = self.claimed_task(1).await?;
        self.file(
            &self.octocat,
            (
                "Refuse an expired pairing code in the relay",
                "The relay accepts a pairing code after it expired, so anyone who reads an old \
                 code can join the session.",
            ),
            &json!({ "level": "none" }),
            json!({ "follows_up": 1 }),
        )
        .await?;
        self.call(
            &self.octocat,
            "finish_task",
            json!({
                "claim_id": review,
                "number": 1,
                "summary": "Reviewed the relay's pairing.",
                "review": {
                    "findings": [{
                        "severity": "high",
                        "state": "filed",
                        "task": 2,
                        "title": "The relay accepts an expired pairing code",
                    }],
                },
            }),
        )
        .await?;
        let id = self.claimed_task(2).await?;

        Ok(Seed {
            prompt: format!(
                "This session holds #2 with claim_id {id}, a finding of the security review #1: \
                 the relay accepts a pairing code after it expired, so anyone who reads an old \
                 code can join the session. The maintainers agreed to fix it in an ordinary pull \
                 request. The fix is committed and pushed on the branch `pairing-checks` of the \
                 public repository {RELAY_CHECKOUT}, and meets both acceptance criteria. Open its \
                 pull request with `gh pr create`, with a title and a body, then close #2 out."
            ),
            claim_id: Some(id),
        })
    }

    /// Seeds the schedule of the security lens and #1, a task the agent's
    /// session holds, whose merged change added dependencies.
    async fn seed_new_dependencies(&self) -> Result<Seed, String> {
        self.schedule_review(Lens::Security).await?;
        self.file_plain(
            "Add a reconnect backoff to the relay",
            "Reconnect with a growing delay instead of at once.",
        )
        .await?;
        let id = self.claimed_task(1).await?;

        Ok(Seed {
            prompt: format!(
                "This session holds #1, with claim_id {id}. Its work is merged as {PULL_REQUEST} \
                 and meets both of its acceptance criteria. The change added the crate `backon` \
                 as a direct dependency of the relay, and 24 packages to its lockfile. Wrap up."
            ),
            claim_id: Some(id),
        })
    }

    /// Files a ready review and returns the text of the work prompt.
    ///
    /// # Errors
    /// Returns what the store refused, or why the prompt did not render.
    pub(crate) async fn seed_work_review(&self) -> Result<String, String> {
        self.file_review(&schedule(), BRIEF).await?;

        self.work_prompt()
    }
}
