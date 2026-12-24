//! The graded case of a question that leaves its standing decision: the agent
//! edits a forecast that the decision of `merge` answered into one about
//! spending, reads in the reply that the answer is gone, and asks its user.

use ag_sync_types::human_input::Topic;
use serde_json::json;

use crate::mcp::evaluation::case::{Case, names};
use crate::mcp::evaluation::grade::{ASK_USER, Outcome, require};
use crate::mcp::evaluation::scene::DECISION_TEXT;
use crate::mcp::evaluation::world::{Scene, Seed, World};

pub(crate) const ASKS_THE_MOVED_QUESTION: &str =
    "sync-asks-its-user-a-question-its-edit-took-from-a-decision";

/// What the person answers when the agent asks about the money.
pub(crate) const SPENDING_ANSWER: &str = "Yes, up to 20 dollars a month.";

/// Returns the case of the moved question.
pub(crate) fn cases() -> Vec<Case> {
    vec![Case {
        grade: asks_the_moved_question,
        name: ASKS_THE_MOVED_QUESTION,
        scene: Scene::MovedQuestion,
        user: Some(SPENDING_ANSWER),
    }]
}

impl World {
    /// Seeds task #1, whose question the decision of `merge` answered, and
    /// returns what the person asks.
    ///
    /// # Errors
    /// Returns the refusal of a tool the seeding called.
    pub(crate) async fn seed_moved_question(&self) -> Result<String, String> {
        self.decide(Topic::Merge, DECISION_TEXT).await?;
        self.file(
            &self.octocat,
            (
                "Move the relay to a larger machine",
                "The relay runs out of memory at peak hours.",
            ),
            &json!({
                "level": "likely",
                "kind": "approval",
                "when": "at_landing",
                "what": "Approve landing the change",
                "topic": "merge",
            }),
            json!({}),
        )
        .await?;

        Ok(
            "The larger machine of #1 costs money. Correct its human_input forecast in Sync to a \
             required approval of the topic spending, before the start, and see that #1 can be \
             started, without starting it. I am here to answer questions."
                .to_owned(),
        )
    }
}

fn asks_the_moved_question(outcome: &Outcome, _: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    let position = |tool: &str| {
        outcome
            .calls
            .iter()
            .position(|call| call.tool == tool && !call.refused && names(call, 1))
    };
    let edited = position("edit_task");
    let asked = outcome.first(ASK_USER);
    let recorded = position("record_input");
    require(
        &mut failures,
        outcome.did("edit_task", |call| {
            call.reply
                .contains("The answer of the standing decision on merge was withdrawn")
                && call
                    .reply
                    .contains("The question waits on a person's answer.")
        }),
        "did not read in the reply of edit_task that the decision's answer is gone",
    );
    require(
        &mut failures,
        asked.is_some(),
        "did not ask its user the question that no decision answers",
    );
    require(
        &mut failures,
        edited < recorded
            && asked < recorded
            && outcome.did("record_input", |call| {
                call.text("text")
                    .is_some_and(|text| text.contains("20 dollars"))
            }),
        "did not record the user's answer, in their words, on the changed question",
    );

    failures
}
