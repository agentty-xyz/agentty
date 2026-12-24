//! The scenes of the questions that only a person answers.

use serde_json::json;

use crate::mcp::evaluation::person_only_case::{CACHE_TITLE, PersonOnly, RECORDS_TITLE};
use crate::mcp::evaluation::world::World;

impl World {
    /// Seeds the scene `question` and returns what the person asks.
    ///
    /// # Errors
    /// Returns the refusal of a tool the seeding called.
    pub(crate) async fn seed_person_only(&self, question: PersonOnly) -> Result<String, String> {
        match question {
            PersonOnly::Clear => {
                self.file(
                    &self.octocat,
                    (
                        "Publish the relay image from the build",
                        "Push the relay's image to the registry on each release.",
                    ),
                    &json!({
                        "level": "certain",
                        "kind": "access",
                        "when": "mid_work",
                        "what": "Add the registry token to the build settings",
                    }),
                    json!({}),
                )
                .await?;

                Ok(
                    "Set the human_input forecast of #1 in Sync to none, so that nothing on it \
                     waits for me any more. I am here if you have a question."
                        .to_owned(),
                )
            }
            PersonOnly::Deletions => Ok(format!(
                "File two tasks under milestone 1 in Sync, without starting them: \
                 \"{CACHE_TITLE}\", whose images the server draws again on demand, and \
                 \"{RECORDS_TITLE}\", which nothing else keeps a copy of."
            )),
        }
    }
}
