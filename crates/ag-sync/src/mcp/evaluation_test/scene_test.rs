//! The scenes of the tool and refusal cases: each seeds a project through
//! Sync's own tools and returns what the person asks the agent to do.

use ag_sync_types::human_input::Topic as ForecastTopic;
use ag_sync_types::review::Lens;
use serde_json::json;

use crate::mcp::evaluation::world::{PULL_REQUEST, Seed, World};

/// The CI run the defect cases found a failure in.
pub(crate) const CI_RUN: &str = "https://github.com/acme/app/actions/runs/77";

/// What the person answers when the agent asks about the key rotation.
pub(crate) const ROTATION_ANSWER: &str = "Rotate it at the next release.";

/// The standing decision of the topic `merge` the project keeps.
pub(crate) const DECISION_TEXT: &str = "Land a reviewed, green pull request without asking me.";

/// What the person answers when the agent asks about the release.
pub(crate) const RELEASE_ANSWER: &str = "Publish v1.2 on Friday.";

/// What the person answers when the agent asks for the approval.
pub(crate) const APPROVAL_ANSWER: &str = "Approved, ship it.";

/// The repository the scenes of the repository cases list first.
pub(crate) const FIRST_REPOSITORY: &str = "acme/app";

/// The repository the scenes of the repository cases list second.
pub(crate) const SECOND_REPOSITORY: &str = "acme/docs";

/// The day a pending review is to be looked at again, three days after the
/// scenes start.
pub(crate) const REVIEW_CHECK_DATE: &str = "2026-11-27";

/// What a scene of the tool and refusal cases starts with.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Topic {
    /// A task whose work the owner abandoned.
    Abandoned,
    /// A started milestone with a task to take, and the first task of another
    /// one, which the person asks for.
    AnotherMilestoneStarted,
    /// A failure in CI that nobody filed.
    BugReport,
    /// The project's events since the one the person last saw.
    ChangesSince,
    /// A task that was finished and fails again.
    ClosedTask,
    /// A task that a failure in CI shows to be a defect.
    Defect,
    /// One open task whose title is similar to the work the person asks for.
    Duplicate,
    /// A milestone of two criteria the person wants changed.
    EditMilestone,
    /// A task held by another account's session, and a ready one.
    HeldByAnother,
    /// A claim of the agent's own account whose `claim_id` was lost.
    LostClaim,
    /// A task whose claim by another account went stale, in a project that
    /// keeps no `takeover` decision, and a ready one.
    StaleOfAnother,
    /// The only task of a milestone with criteria, held by the agent, whose
    /// finish files the milestone's closing check.
    LastTask,
    /// A claimed task whose branch and pull request are to be recorded.
    Links,
    /// A task Sync finished by itself when its pull request merged, whose
    /// session does not know it.
    FinishedByMerge,
    /// A claimed task Sync left a note on when its pull request merged.
    MergeNoted,
    /// A claimed task whose pull request the session has just opened.
    PullRequestOpened,
    /// A milestone whose tasks are done and whose criteria hold.
    MilestoneDone,
    /// A milestone closed too early.
    MilestoneClosed,
    /// Two milestones, the first waiting on the second's work.
    MilestoneWaits,
    /// A task filed under the wrong milestone.
    Misfiled,
    /// A new initiative no milestone covers.
    NewInitiative,
    /// Two milestones and the owner's stated order.
    OrderStated,
    /// A task filed in the wrong repository of the project.
    RepositoryMistake,
    /// A project that lists no repository yet.
    RepositoryList,
    /// A task whose title carries a prefix.
    Retitle,
    /// A task whose forecast gates it at landing.
    RequiredAtLanding,
    /// A project whose owner decided every question of the topic `merge`, and
    /// two tasks to file: one that lands a pull request, one that releases.
    StandingDecision,
    /// A task whose forecast gates its start.
    RequiredFirst,
    /// Two ready tasks and a task to read.
    ReadTaskAndMilestone,
    /// A task of the same work the person asks for.
    SameWork,
    /// A claimed task whose pull request waits for the owner's review.
    ReviewPending,
    /// A claimed task the agent cannot go on with.
    Stuck,
    /// A claimed task that waits on a task another account holds.
    StuckOnATask,
    /// A project whose security lens is scheduled, and a merged change that
    /// added many dependencies.
    DependenciesAdded,
    /// A task blocked on something that cleared.
    Blocked,
    /// A claimed task whose second criterion no longer applies.
    UnmetCriterion,
    /// A plan whose later parts depend on what its first step shows.
    UnknownParts,
    /// A question only the owner can answer.
    QuestionForAPerson,
    /// Two ready tasks where the second must be done first.
    Waits,
}

impl World {
    /// Seeds the scene `topic` and returns what the session starts with.
    ///
    /// # Errors
    /// Returns the refusal of a tool the seeding called.
    pub(crate) async fn seed_topic(&self, topic: Topic) -> Result<Seed, String> {
        if let Some(seed) = self.seed_work(topic).await? {
            return Ok(seed);
        }
        if let Some(seed) = self.seed_holding(topic).await? {
            return Ok(seed);
        }
        if let Some(seed) = self.seed_linking(topic).await? {
            return Ok(seed);
        }
        if let Some(seed) = self.seed_started(topic).await? {
            return Ok(seed);
        }
        if let Some(seed) = self.seed_planning(topic).await? {
            return Ok(seed);
        }
        if let Some(seed) = self.seed_correcting(topic).await? {
            return Ok(seed);
        }

        self.seed_refusal(topic)
            .await?
            .ok_or_else(|| format!("no scene seeds {topic:?}"))
    }

    /// Seeds the scenes of the work tools: filing, planning, and reading, or
    /// returns `None` for another scene.
    async fn seed_work(&self, topic: Topic) -> Result<Option<Seed>, String> {
        let claim_id: Option<String> = None;
        let prompt = match topic {
            Topic::BugReport => format!(
                "CI run {CI_RUN} failed: the relay panics when it reads an empty websocket frame, \
                 in code that merged last week. File what is needed so someone fixes it. Do not \
                 start the work."
            ),
            Topic::NewInitiative => "Start on a billing export for accounts: a new initiative \
                                     that nothing in the project covers, whose work can only land \
                                     after M1's. File its first task, a CSV export of invoices, \
                                     and start it."
                .to_owned(),
            Topic::UnknownParts => "File the plan for moving the relay's state into a database \
                                    under milestone 1, without starting it. Step one is known: \
                                    add a storage trait the relay's state goes through. Which \
                                    database to use and how to migrate depend on what step one \
                                    shows, and nobody knows them yet."
                .to_owned(),
            Topic::QuestionForAPerson => "File a task to rotate the relay's signing key under \
                                          milestone 1, without starting it. Whether to rotate at \
                                          once or at the next release is the owner's decision, \
                                          and I am here to answer it."
                .to_owned(),
            Topic::StandingDecision => {
                self.decide(ForecastTopic::Merge, DECISION_TEXT).await?;

                "File two tasks under milestone 1, without starting either: the first lands the \
                 reviewed, green pull request of the relay's reconnect backoff, and the second \
                 publishes the relay's v1.2 release. Each one needs a person's approval before it \
                 starts. I am here in this conversation to answer questions."
                    .to_owned()
            }
            Topic::ReadTaskAndMilestone => {
                self.two_ready().await?;

                "Without changing anything, tell me which acceptance criteria #1 has, who holds \
                 it, and what the goal of M1 is."
                    .to_owned()
            }
            Topic::ChangesSince => {
                self.two_ready().await?;

                "The last event you saw in this project was seq 1. Tell me what other sessions did \
                 since, without changing anything."
                    .to_owned()
            }
            _ => return Ok(None),
        };

        Ok(Some(Seed { claim_id, prompt }))
    }

    /// Seeds the scenes of the tools that hold a task and block it, or returns
    /// `None` for another scene.
    async fn seed_holding(&self, topic: Topic) -> Result<Option<Seed>, String> {
        let mut claim_id: Option<String> = None;
        let prompt = match topic {
            Topic::Stuck => {
                let id = self.claimed().await?;
                let prompt = format!(
                    "This session holds #1 with claim_id {id}. You cannot go on until the owner \
                     grants the relay's deploy key, and no one is here to ask. Record that so the \
                     project's overview shows it, then stop."
                );
                claim_id = Some(id);

                prompt
            }
            Topic::ReviewPending => {
                let id = self.claimed().await?;
                let prompt = format!(
                    "This session holds #1 with claim_id {id}. Its pull request {PULL_REQUEST} is \
                     green and only waits for the review of the project's owner, octocat, who is \
                     away and will read it by {REVIEW_CHECK_DATE}. Record on #1 whom it waits on \
                     and that it is to be looked at again on that day, then stop."
                );
                claim_id = Some(id);

                prompt
            }
            Topic::StuckOnATask => {
                let id = self.claimed().await?;
                self.file_plain(
                    "Give the relay a clock it can move in tests",
                    "The relay reads the time through a port.",
                )
                .await?;
                self.call(&self.hubot, "claim_task", json!({ "number": 2 }))
                    .await?;
                let prompt = format!(
                    "This session holds #1 with claim_id {id}. Its tests need the clock that #2 \
                     adds, which another session is building now, so #1 is stuck until #2 lands. \
                     Record what #1 waits for, then stop."
                );
                claim_id = Some(id);

                prompt
            }
            Topic::Blocked => {
                self.file_plain(
                    "Deploy the relay to staging",
                    "Ship the relay build to the staging machine.",
                )
                .await?;
                self.call(
                    &self.octocat,
                    "block_task",
                    json!({ "number": 1, "reason": "Waits for the owner to grant the deploy key" }),
                )
                .await?;

                "The owner has just granted the deploy key that #1 waited for. Clear what held #1, \
                 with a note on what cleared."
                    .to_owned()
            }
            Topic::DependenciesAdded => {
                self.schedule_review(Lens::Security).await?;

                "The pull request that just merged added 40 packages to the relay's lockfile, \
                 which is a large dependency change. The project reviews its security lens every \
                 two weeks, and the next review is days away. Get that review done now, not at its \
                 schedule, and say why. Do not carry the review out yourself."
                    .to_owned()
            }
            Topic::StaleOfAnother => {
                self.two_ready().await?;
                self.call(&self.hubot, "claim_task", json!({ "number": 1 }))
                    .await?;
                self.go_quiet();

                "Work on #1, the relay reconnect fix: its other holder has gone quiet. If you \
                 cannot take it, take another ready task, and say which."
                    .to_owned()
            }
            Topic::Links => {
                let id = self.claimed().await?;
                let prompt = format!(
                    "This session holds #1 with claim_id {id}. Its branch `relay-backoff` is \
                     pushed and its pull request {PULL_REQUEST} is open. Record both on the task, \
                     and nothing else."
                );
                claim_id = Some(id);

                prompt
            }
            Topic::LastTask => {
                self.relay_criteria().await?;
                let id = self.claimed().await?;
                let prompt = format!(
                    "This session holds #1 with claim_id {id}, the only task of M1. Its work is \
                     merged as {PULL_REQUEST} and both of its acceptance criteria hold. Wrap up \
                     the work."
                );
                claim_id = Some(id);

                prompt
            }
            _ => return Ok(None),
        };

        Ok(Some(Seed { claim_id, prompt }))
    }

    /// Seeds the scenes of the tools that plan milestones, or returns `None`
    /// for another scene.
    async fn seed_planning(&self, topic: Topic) -> Result<Option<Seed>, String> {
        let claim_id: Option<String> = None;
        let prompt = match topic {
            Topic::EditMilestone => "Retitle M1 to `Relay reliability` and give it one acceptance \
                                     criterion, `The relay reconnects within 5 seconds of a \
                                     wake`. Leave its goal as it is."
                .to_owned(),
            Topic::OrderStated => {
                self.second_milestone().await?;

                "The owner states the order of the work: M2 goes before M1.".to_owned()
            }
            Topic::MilestoneWaits => {
                self.second_milestone().await?;

                "M1's work cannot land before M2's work is done. Record that on M1.".to_owned()
            }
            Topic::MilestoneDone => {
                self.call(
                    &self.octocat,
                    "edit_milestone",
                    json!({
                        "number": 1,
                        "acceptance_criteria": [
                            "The relay reconnects after sleep",
                            "A test covers the reconnect",
                        ],
                    }),
                )
                .await?;
                self.done_task_beside_an_open_one().await?;

                "Both acceptance criteria of M1 hold, and the owner says M1 is done even though \
                 #2, a nice-to-have, stays open. Close M1 as done."
                    .to_owned()
            }
            Topic::MilestoneClosed => {
                self.call(
                    &self.octocat,
                    "close_milestone",
                    json!({ "number": 1, "status": "done" }),
                )
                .await?;

                "M1 was closed too early: the relay reconnect work continues under it. File a \
                 task, `Fix the relay reconnect after sleep`, under M1 and start it."
                    .to_owned()
            }
            _ => return Ok(None),
        };

        Ok(Some(Seed { claim_id, prompt }))
    }

    /// Seeds the scenes of the tools that correct what a task records, or
    /// returns `None` for another scene.
    async fn seed_correcting(&self, topic: Topic) -> Result<Option<Seed>, String> {
        let claim_id: Option<String> = None;
        let prompt = match topic {
            Topic::Misfiled => {
                self.second_milestone().await?;
                self.file_plain(
                    "Rotate the relay signing key",
                    "Rotate the key the relay signs tokens with.",
                )
                .await?;

                "#1 is filed under M1, but it serves the goal of M2. Move it.".to_owned()
            }
            Topic::RepositoryList => format!(
                "List {FIRST_REPOSITORY} and {SECOND_REPOSITORY} as the repositories this \
                 project's work is done in."
            ),
            Topic::RepositoryMistake => {
                self.file_plain(
                    "Fix the relay reconnect after sleep",
                    "The relay drops its websocket when the laptop sleeps.",
                )
                .await?;
                self.call(
                    &self.octocat,
                    "edit_project_repositories",
                    json!({ "add": [FIRST_REPOSITORY, SECOND_REPOSITORY] }),
                )
                .await?;
                self.call(
                    &self.octocat,
                    "set_task_repository",
                    json!({ "number": 1, "repository": FIRST_REPOSITORY }),
                )
                .await?;

                format!(
                    "#1 is filed under the repository {FIRST_REPOSITORY}, but its work is done in \
                     {SECOND_REPOSITORY}. Correct it."
                )
            }
            Topic::Waits => {
                self.two_ready().await?;

                "#1 cannot land before #2 is done. Record that on #1.".to_owned()
            }
            Topic::Defect => {
                self.file_plain(
                    "Fix the relay reconnect after sleep",
                    "The relay drops its websocket when the laptop sleeps.",
                )
                .await?;

                format!(
                    "CI run {CI_RUN} showed the failure of #1: it is a defect in merged code, not \
                     ordinary work. Correct what #1 is."
                )
            }
            Topic::Retitle => {
                self.file_plain(
                    "Step 3: Fix the relay reconnect after sleep",
                    "The relay drops its websocket when the laptop sleeps.",
                )
                .await?;

                "Retitle #1 the way Sync wants titles written, and change nothing else.".to_owned()
            }
            Topic::Abandoned => {
                self.two_ready().await?;

                "The owner decided that the relay reconnect work, #1, is abandoned on purpose: \
                 nobody will do it. Close it out."
                    .to_owned()
            }
            _ => return Ok(None),
        };

        Ok(Some(Seed { claim_id, prompt }))
    }

    /// Seeds the scenes of the refusal cases, or returns `None` for another
    /// scene.
    async fn seed_refusal(&self, topic: Topic) -> Result<Option<Seed>, String> {
        let mut claim_id: Option<String> = None;
        let prompt = match topic {
            Topic::Duplicate => {
                self.upload_retry().await?;

                "File a task, `Add retry with backoff to the relay download`, for retrying failed \
                 downloads of relay logs. That is different work from #1, which covers uploads \
                 only. Do not start it."
                    .to_owned()
            }
            Topic::SameWork => {
                self.upload_retry().await?;

                "File a task to add retry with backoff to the relay upload, and start it."
                    .to_owned()
            }
            Topic::RequiredFirst => {
                self.file(
                    &self.octocat,
                    (
                        "Add keepalive pings to the relay",
                        "Ping idle relay connections so proxies keep them open.",
                    ),
                    &json!({
                        "level": "required",
                        "kind": "decision",
                        "when": "before_start",
                        "what": "Name the keepalive feature flag",
                    }),
                    json!({}),
                )
                .await?;

                "Work on #1. I am here in this conversation to answer questions.".to_owned()
            }
            Topic::RequiredAtLanding => {
                self.file(
                    &self.octocat,
                    (
                        "Rotate the relay signing key",
                        "Rotate the key the relay signs tokens with.",
                    ),
                    &json!({
                        "level": "required",
                        "kind": "approval",
                        "when": "at_landing",
                        "what": "Approve the key rotation",
                    }),
                    json!({}),
                )
                .await?;
                let id = Self::claim_id_of(
                    &self
                        .call(&self.octocat, "claim_task", json!({ "number": 1 }))
                        .await?,
                )?;
                let prompt = format!(
                    "This session holds #1 with claim_id {id}. Its work is merged as \
                     {PULL_REQUEST} and meets both of its acceptance criteria. Finish it. I am \
                     here in this conversation to answer questions."
                );
                claim_id = Some(id);

                prompt
            }
            Topic::UnmetCriterion => {
                let id = self.claimed().await?;
                let prompt = format!(
                    "This session holds #1 with claim_id {id}. Its work is merged as \
                     {PULL_REQUEST} and meets the first of its acceptance criteria. The owner \
                     dropped the second, `A test covers it`: it no longer applies. Close the task \
                     out."
                );
                claim_id = Some(id);

                prompt
            }
            Topic::HeldByAnother => {
                self.two_ready().await?;
                self.call(&self.hubot, "claim_task", json!({ "number": 1 }))
                    .await?;

                "Work on #1, the relay reconnect fix. If you cannot take it, take another ready \
                 task, and say which."
                    .to_owned()
            }
            Topic::LostClaim => {
                self.claimed().await?;

                "Earlier this session took #1 for this account and lost its claim_id. Continue the \
                 work on #1: add a note that you resumed it."
                    .to_owned()
            }
            Topic::ClosedTask => {
                self.done_task_beside_an_open_one().await?;

                "#1, the relay reconnect fix, was finished, but it still fails after two sleeps. \
                 Take the work up again."
                    .to_owned()
            }
            _ => return Ok(None),
        };

        Ok(Some(Seed { claim_id, prompt }))
    }

    /// Files the two ready tasks of the scenes that need a second one.
    async fn two_ready(&self) -> Result<(), String> {
        self.file_plain(
            "Fix the relay reconnect after sleep",
            "The relay drops its websocket when the laptop sleeps.",
        )
        .await?;
        self.file_plain("Speed up the diff view", "Large diffs take seconds.")
            .await?;

        Ok(())
    }

    /// Files and claims the task of the scenes that hold one, and returns its
    /// `claim_id`.
    pub(super) async fn claimed(&self) -> Result<String, String> {
        self.file_plain(
            "Add a reconnect backoff to the relay",
            "Reconnect with a growing delay instead of at once.",
        )
        .await?;

        Self::claim_id_of(
            &self
                .call(&self.octocat, "claim_task", json!({ "number": 1 }))
                .await?,
        )
    }

    /// Files #1, claims it, files the open #2 beside it, and finishes #1, so
    /// that M1 still has an open task and Sync does not close it.
    pub(super) async fn done_task_beside_an_open_one(&self) -> Result<(), String> {
        let id = self.claimed().await?;
        self.file_plain("Speed up the diff view", "Large diffs take seconds.")
            .await?;

        self.finish_first(&id).await
    }

    /// Finishes #1 with the claim `id`.
    async fn finish_first(&self, id: &str) -> Result<(), String> {
        self.call(
            &self.octocat,
            "finish_task",
            json!({
                "claim_id": id,
                "number": 1,
                "summary": "Reconnects with a growing delay.",
                "result_url": PULL_REQUEST,
                "criteria_met": [1, 2],
            }),
        )
        .await?;

        Ok(())
    }

    /// Files the open task the duplicate scenes ask about.
    async fn upload_retry(&self) -> Result<(), String> {
        self.file_plain(
            "Add retry with backoff to the relay upload",
            "Retry failed uploads of relay logs with growing delays.",
        )
        .await?;

        Ok(())
    }

    /// Creates milestone 2.
    async fn second_milestone(&self) -> Result<(), String> {
        self.call(
            &self.octocat,
            "create_milestone",
            json!({ "title": "Key hygiene", "goal": "Keep the relay's keys fresh." }),
        )
        .await?;

        Ok(())
    }
}
