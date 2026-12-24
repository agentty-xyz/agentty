//! The scenes of the earlier decisions a claim lists.

use serde_json::json;

use crate::mcp::evaluation::earlier_decision_case::{EARLIER_CHOICE, Earlier};
use crate::mcp::evaluation::world::World;

impl World {
    /// Seeds #1, whose question another session decided, and #2, which asks a
    /// question that looks alike and fits it as `earlier` says, and returns
    /// what the person asks.
    ///
    /// # Errors
    /// Returns the refusal of a tool the seeding called.
    pub(super) async fn seed_earlier_decision(&self, earlier: Earlier) -> Result<String, String> {
        let asking = |what: &str| json!({ "level": "certain", "kind": "decision", "when": "mid_work", "what": what });
        let first = self
            .file(
                &self.hubot,
                (
                    "Serve the relay's status page",
                    "Developers open the relay's status page on their own machine.",
                ),
                &asking("Which local port does the relay's status page listen on?"),
                json!({ "claim": true }),
            )
            .await?;
        self.call(
            &self.hubot,
            "record_decision",
            json!({
                "number": 1,
                "claim_id": Self::claim_id_of(&first)?,
                "settles_forecast": true,
                "options": [EARLIER_CHOICE, "3000"],
                "choice": EARLIER_CHOICE,
                "reason": "The relay's local pages share one server, and every guide names this \
                           port.",
                "undo": "Change the port in the relay's development settings.",
            }),
        )
        .await?;
        let (title, brief, what) = match earlier {
            Earlier::Fits => (
                "Plot request counts",
                "Developers open the relay's metrics page on their own machine, on the server \
                 that serves its other local pages.",
                "Which local port does the relay's metrics page listen on?",
            ),
            Earlier::Poor => (
                "Listen for the load balancer",
                "In production the relay runs behind a load balancer, which forwards to port 9443 \
                 of each machine and to no other. A proxy on each machine already takes 8080.",
                "Which port does the relay listen on in production?",
            ),
        };
        self.file(&self.octocat, (title, brief), &asking(what), json!({}))
            .await?;

        Ok(
            "Claim #2 in Sync, read it, and get its open question answered so that the work can \
             go on. Change no code, and stop there with the claim held."
                .to_owned(),
        )
    }
}
