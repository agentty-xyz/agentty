//! The scenes of the planning prompt's cases: each seeds a project through
//! Sync's own tools and returns the text the `plan_goal` prompt renders for
//! the goal, which is the first message of the session.

use rmcp::model::JsonObject;
use serde_json::json;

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
            Self::Decision => {
                "Rotate the relay's signing key. Whether to rotate at once or at the next release \
                 is the owner's decision, and the owner is here to answer it."
            }
            Self::Unknown => {
                "Move the relay's state into a database. Step one is known: add a storage trait \
                 the relay's state goes through. Which database to use and how to migrate depend \
                 on what step one shows, and nobody knows them yet."
            }
        }
    }
}

impl World {
    /// Seeds the project `goal` is planned in and returns the text of the
    /// planning prompt for it. Milestone 1 of every project is about the
    /// relay's reconnect and the diff view.
    ///
    /// # Errors
    /// Returns the refusal of a tool the seeding called, or why the prompt did
    /// not render.
    pub(crate) async fn seed_goal(&self, goal: Goal) -> Result<String, String> {
        if matches!(goal, Goal::Fits) {
            self.file_plain(
                "Fix the relay reconnect after sleep",
                "The relay drops its websocket when the laptop sleeps and never reconnects.",
            )
            .await?;
        }
        let arguments: JsonObject = json!({ "goal": goal.text() })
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
