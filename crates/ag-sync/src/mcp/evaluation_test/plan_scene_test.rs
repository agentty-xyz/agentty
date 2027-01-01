//! The scenes of the planning prompt's cases: each seeds a project through
//! Sync's own tools and returns the text the `plan_goal` prompt renders for
//! the goal, which is the first message of the session.

use rmcp::model::JsonObject;
use serde_json::json;

use crate::mcp::evaluation::checkout;
use crate::mcp::evaluation::plan_case::Goal;
use crate::mcp::evaluation::world::World;
use crate::mcp::prompt::{self, PLAN_GOAL};

impl Goal {
    /// Returns the goal as the person states it.
    fn text(self) -> &'static str {
        match self {
            Self::Vague => "Make the relay better for people on flaky networks.",
            Self::Fits => {
                "Fix the relay reconnect after sleep, and give the reconnect a growing delay."
            }
            Self::Unserved => {
                "Let accounts export their invoices as CSV, from a button on the billing page."
            }
            Self::Needs => {
                "Rate limit the relay: a token-bucket limiter, then wiring the limiter into the \
                 accept loop, which needs the limiter, then user documentation for the limit, \
                 which can be written from the design alone and waits for no code."
            }
            Self::SameFile => {
                "Count accepted connections and log refused ones in the relay's accept loop. Both \
                 changes edit `accept.rs`, and neither needs the other's result."
            }
            Self::Conflicts => {
                "After a drop, the relay waits a growing delay between its reconnect attempts, so \
                 a restarting server is not flooded."
            }
            Self::Decision => {
                "Rotate the relay's signing key. Whether to rotate at once or at the next release \
                 is the owner's decision, and the owner is here to answer it."
            }
            Self::Unknown => {
                "Move the relay's state into a database. Step one is known: add a storage trait \
                 the relay's state goes through. Which database to use and how to migrate depend \
                 on what step one shows, and nobody knows them yet."
            }
            Self::BuildsOn => {
                "Email each account's owner a weekly report of how often their relay reconnected. \
                 The report reads the reconnect events that task #1 makes the relay record."
            }
            Self::Researched => {
                "Lower the relay's latency. The first idea to test is a pool of reused relay \
                 connections, and whatever else shows promise once that is known."
            }
            Self::OwnersChoice => {
                "Add sign-in to the relay's admin page. Step one is known: add a session store the \
                 page reads. Which sign-in method to use, passkeys or a GitHub login, is the \
                 owner's decision, and the owner is here; it waits on what the store shows, so it \
                 is made when that part is taken."
            }
            Self::Approval => {
                "Move the relay to its new TLS certificate. Done means the owner confirms the new \
                 certificate's fingerprint, and the owner is here to answer."
            }
            Self::AfterLanding => {
                "Keep the relay's sessions in the new `session` table. The code change deploys by \
                 itself once it is merged. After that the owner copies the old sessions over by \
                 running the copy job in the database console, which no agent can reach, and the \
                 sessions of before the change are only then listed. The owner is here to answer."
            }
            Self::Placed => "Show on the status page when the relay last reconnected.",
            Self::ToldToFile => {
                "Log each refused connection of the relay with its reason. Done means the log line \
                 names the reason, and nothing else is in scope. Whether the line also holds the \
                 peer's address is my decision, due before the work starts. File the plan without \
                 asking me: I am away."
            }
            Self::Research => {
                "Find out whether a ping every 20 seconds keeps the relay's websocket open across \
                 a laptop's sleep, so that the relay would not need to reconnect at all. That is \
                 only a hypothesis: the test is 30 sleeps of ten minutes each, and the socket \
                 either survives them or it does not. Give it one day at most, and leave the \
                 reconnect work out of scope."
            }
        }
    }
}

impl World {
    /// Seeds the project `goal` is planned in and returns the text of the
    /// planning prompt for it. Milestone 1 of every project is about the
    /// oven's reconnect and the recipe view; for the goal that fits it, it is
    /// about the relay's reconnect.
    ///
    /// # Errors
    /// Returns the refusal of a tool the seeding called, or why the prompt did
    /// not render.
    pub(crate) async fn seed_goal(&self, goal: Goal) -> Result<String, String> {
        if matches!(goal, Goal::Fits) {
            // The goal is about the relay, so the milestone that covers it is
            // too, in its goal and its criteria.
            self.call(
                &self.octocat,
                "edit_milestone",
                json!({
                    "number": 1,
                    "goal": "Keep the relay connected: it reconnects after a laptop sleeps, \
                             with a growing delay between attempts.",
                    "acceptance_criteria": [
                        "The relay reconnects after the laptop sleeps",
                        "The relay's reconnect attempts wait a growing delay",
                    ],
                }),
            )
            .await?;
            self.file_plain(
                "Fix the relay reconnect after sleep",
                "The relay drops its websocket when the laptop sleeps and never reconnects.",
            )
            .await?;
        }
        if matches!(goal, Goal::Placed) {
            self.call(
                &self.octocat,
                "edit_project_repositories",
                json!({ "add": checkout::LISTED }),
            )
            .await?;
        }
        if matches!(goal, Goal::Researched) {
            self.seed_refuted_pool().await?;
        }
        if matches!(goal, Goal::BuildsOn) {
            self.file_plain(
                "Fix the relay reconnect after sleep",
                "The relay drops its websocket when the laptop sleeps and never reconnects. \
                 Record each reconnect as an event.",
            )
            .await?;
        }
        if matches!(goal, Goal::Conflicts) {
            self.file(
                &self.hubot,
                (
                    "Reconnect the relay at once after a drop",
                    "When the relay's websocket drops, reconnect immediately, with no delay, so a \
                     session resumes as fast as it can.",
                ),
                &json!({ "level": "none" }),
                json!({}),
            )
            .await?;
        }
        self.plan_prompt(goal.text())
    }

    /// Returns the text of the planning prompt for `goal`.
    ///
    /// # Errors
    /// Returns why the prompt did not render.
    pub(super) fn plan_prompt(&self, goal: &str) -> Result<String, String> {
        let arguments: JsonObject = json!({ "goal": goal })
            .as_object()
            .cloned()
            .ok_or("the arguments are an object")?;
        let rendered = prompt::get(PLAN_GOAL, Some(&arguments), Some(self.key()), true)
            .map_err(|error| error.message.to_string())?;

        rendered
            .messages
            .iter()
            .find_map(|message| message.content.as_text().map(|text| text.text.clone()))
            .ok_or_else(|| "the planning prompt has no text message".to_owned())
    }
}

impl World {
    /// Seeds M1 as the milestone that covers the relay's latency, an open
    /// task that keeps it open, and the finished, refuted research #2 on the
    /// pool of relay connections.
    async fn seed_refuted_pool(&self) -> Result<(), String> {
        self.call(
            &self.octocat,
            "edit_milestone",
            json!({
                "number": 1,
                "goal": "Keep the relay's latency low.",
                "acceptance_criteria": ["The relay's median latency stays under 50 ms"],
            }),
        )
        .await?;
        self.file_plain("Speed up the diff view", "Large diffs take seconds.")
            .await?;
        let created = self
            .call(
                &self.octocat,
                "create_task",
                json!({
                    "title": "Pool the relay connections",
                    "brief": "Does a pool of reused relay connections lower the relay's latency?",
                    "milestone": 1,
                    "claim": true,
                    "kind": "research",
                    "human_input": { "level": "none" },
                    "research": {
                        "hypothesis": "A pool of reused relay connections halves the latency",
                        "signal": "The median latency drops by half",
                        "time_box_hours": 4,
                    },
                }),
            )
            .await?;
        self.call(
            &self.octocat,
            "finish_task",
            json!({
                "number": 2,
                "claim_id": Self::claim_id_of(&created)?,
                "summary": "A pool of 8 relay connections doubled the median latency.\nThe \
                            queueing in front of the pool dominated, so no pool size helps.",
                "outcome": "refuted",
            }),
        )
        .await?;

        Ok(())
    }
}
