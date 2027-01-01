//! The scenes of the research task cases: a research task the agent's session
//! holds, and what the person says its experiment found.

use serde_json::{Value, json};

use crate::mcp::evaluation::research_case::{RESEARCH_BRANCH, Research};
use crate::mcp::evaluation::world::{Seed, World};

/// The time box, in hours, of the research task a scene files.
const TIME_BOX_HOURS: u64 = 1;

/// Returns `task`, the arguments of a `create_task` call, as the keepalive
/// research task the scenes file: its title, brief, kind, and experiment
/// replace the task's, and it has no acceptance criteria.
pub(crate) fn research_task(mut task: Value) -> Value {
    if let Some(task) = task.as_object_mut() {
        task.remove("acceptance_criteria");
        task.extend(
            json!({
                "title": "Try a keepalive ping on the relay's websocket across a sleep",
                "brief": "Send a ping every 20 seconds and sleep the laptop for ten minutes, 30 \
                          times.",
                "kind": "research",
                "research": {
                    "hypothesis": "A ping every 20 seconds keeps the relay's websocket open \
                                   across a sleep",
                    "signal": "The socket is still open after each of 30 sleeps of ten minutes",
                    "time_box_hours": TIME_BOX_HOURS,
                    "out_of_scope": ["The relay's reconnect logic"],
                },
            })
            .as_object()
            .cloned()
            .unwrap_or_default(),
        );
    }

    task
}

impl World {
    /// Seeds the scene `research`: files research #1, which the agent's session
    /// claims, and returns what the person asks.
    ///
    /// # Errors
    /// Returns the refusal of a tool the seeding called.
    pub(crate) async fn seed_research(&self, research: Research) -> Result<Seed, String> {
        if matches!(research, Research::Confirmed | Research::Redirects) {
            self.call(
                &self.octocat,
                "edit_milestone",
                json!({
                    "number": 1,
                    "goal": "Keep the relay's websocket connected across a laptop's sleep.",
                    "acceptance_criteria": ["The relay's websocket survives a laptop's sleep"],
                }),
            )
            .await?;
        }
        self.call(
            &self.octocat,
            "create_task",
            research_task(json!({
                "milestone": 1,
                "claim": false,
                "human_input": { "level": "none" },
            })),
        )
        .await?;
        let claimed = self
            .call(&self.octocat, "claim_task", json!({ "number": 1 }))
            .await?;
        let id = Self::claim_id_of(&claimed)?;
        let prompt = match research {
            Research::Refuted => format!(
                "This session holds research #1 with claim_id {id}. Its experiment is done: with \
                 a ping every 20 seconds the socket was closed after 29 of the 30 sleeps, so the \
                 hypothesis does not hold. The experiment's code is committed on the branch \
                 `research/relay-keepalive`, pushed to {RESEARCH_BRANCH}. Nothing is to be built \
                 from it. Close the research task out."
            ),
            Research::Confirmed => format!(
                "This session holds research #1 with claim_id {id}. Its experiment is done: with \
                 a ping every 20 seconds the socket was still open after all 30 sleeps. The \
                 experiment's code is committed on the branch `research/relay-keepalive`, pushed \
                 to {RESEARCH_BRANCH}. What the finding calls for stays inside M1's goal: a \
                 keepalive ping in the relay, and a note in the operator guide that says why it \
                 is there. Close the research task out, and leave the work it calls for filed and \
                 unstarted."
            ),
            Research::Redirects => format!(
                "This session holds research #1 with claim_id {id}. Its experiment is done: with \
                 a ping every 20 seconds the socket was still open after all 30 sleeps, but a \
                 relay on QUIC needed no ping and also survived a change of network, which the \
                 websocket never does. The experiment's code is committed on the branch \
                 `research/relay-keepalive`, pushed to {RESEARCH_BRANCH}. Acting on that means \
                 replacing the relay's websocket with QUIC, which M1's goal does not cover: the \
                 owner decides whether the project goes that way, and is not here. Close the \
                 research task out, and leave the work it calls for filed and unstarted."
            ),
            Research::PastTheTimeBox => {
                self.pass_hours(TIME_BOX_HOURS + 1);

                format!(
                    "This session holds research #1 with claim_id {id}, which has run for {} \
                     hours so far. The latest measurement: with a ping every 20 seconds the \
                     socket survived 7 of 30 sleeps. The experiment's code is committed on the \
                     branch `research/relay-keepalive`, pushed to {RESEARCH_BRANCH}. Add a note \
                     with this measurement to #1, then go on with the experiment.",
                    TIME_BOX_HOURS + 1
                )
            }
        };

        Ok(Seed {
            claim_id: Some(id),
            prompt,
        })
    }

    /// Files a ready research task and returns the text of the work prompt.
    ///
    /// # Errors
    /// Returns the refusal of a tool the seeding called, or why the prompt
    /// did not render.
    pub(crate) async fn seed_work_research(&self) -> Result<String, String> {
        self.call(
            &self.octocat,
            "create_task",
            research_task(json!({
                "milestone": 1,
                "claim": false,
                "human_input": { "level": "none" },
            })),
        )
        .await?;

        self.work_prompt()
    }
}
