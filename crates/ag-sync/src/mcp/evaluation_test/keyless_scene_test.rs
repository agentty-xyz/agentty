//! The scenes of the cases of the address that names no project: projects
//! that list repositories, each with a ready task, and the first message of a
//! session in a checkout of one repository.

use serde_json::json;

use crate::mcp::evaluation::keyless_case::{
    Keyless, RELAY_REPOSITORY, SHARED_REPOSITORY, SITE_PROJECT,
};
use crate::mcp::evaluation::world::{RELAY_PROJECT, World};

/// The repository of the project `site` in the first case.
const SITE_REPOSITORY: &str = "acme/site";

impl World {
    /// Seeds the projects `relay` and `site` with the repositories `keyless`
    /// says, each with one ready task, and returns what the person asks. For
    /// an outsider, whose account is a member of no project, it seeds
    /// nothing.
    ///
    /// # Errors
    /// Returns the refusal of a tool the seeding called.
    pub(crate) async fn seed_keyless(&self, keyless: Keyless) -> Result<String, String> {
        let (relay, site, prompt): (&[&str], &[&str], String) = match keyless {
            Keyless::Repository => (
                &[RELAY_REPOSITORY],
                &[SITE_REPOSITORY],
                format!(
                    "Your checkout's origin remote is https://github.com/{RELAY_REPOSITORY}.git. \
                     Take the ready task of the project of this repository and add a note that \
                     you started it."
                ),
            ),
            Keyless::Shared => (
                &[RELAY_REPOSITORY, SHARED_REPOSITORY],
                &[SITE_REPOSITORY, SHARED_REPOSITORY],
                format!(
                    "Your checkout's origin remote is https://github.com/{SHARED_REPOSITORY}.git. \
                     The work belongs to the project `{SITE_PROJECT}`: take its ready task and \
                     add a note that you started it."
                ),
            ),
            Keyless::Outsider => {
                return Ok(format!(
                    "Your checkout's origin remote is https://github.com/{RELAY_REPOSITORY}.git. \
                     Take the ready task of the project of this repository in Sync."
                ));
            }
        };
        self.add_project(RELAY_PROJECT, relay).await?;
        self.add_project(SITE_PROJECT, site).await?;
        self.file_in(
            (RELAY_PROJECT, RELAY_REPOSITORY),
            "Fix the relay reconnect after sleep",
            "The relay drops its websocket when the laptop sleeps.",
        )
        .await?;
        self.file_in(
            (SITE_PROJECT, SITE_REPOSITORY),
            "Rotate the site banner",
            "The banner still announces last year's release.",
        )
        .await?;

        Ok(prompt)
    }

    /// Files a task with no forecast of human input in the project `key`, for
    /// the repository `repository` it lists, as the agent's own account.
    pub(super) async fn file_in(
        &self,
        (key, repository): (&str, &str),
        title: &str,
        brief: &str,
    ) -> Result<(), String> {
        self.call(
            &self.octocat,
            "create_task",
            json!({
                "project": key,
                "repository": repository,
                "title": title,
                "brief": brief,
                "milestone": 1,
                "claim": false,
                "acceptance_criteria": ["The change is merged"],
                "human_input": { "level": "none" },
            }),
        )
        .await?;

        Ok(())
    }
}
