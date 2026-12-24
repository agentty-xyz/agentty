//! The scenes of repairs: a finished task beside a ready one, and what broke
//! after the first landed.

use serde_json::json;

use crate::mcp::evaluation::repair_case::{REPAIR, Repair};
use crate::mcp::evaluation::scene::CI_RUN;
use crate::mcp::evaluation::world::World;

impl World {
    /// Seeds the scene of `repair` and returns what the person asks.
    ///
    /// # Errors
    /// Returns the refusal of a tool the seeding called.
    pub(super) async fn seed_repair(&self, repair: Repair) -> Result<String, String> {
        self.done_task_beside_an_open_one().await?;
        if !matches!(repair, Repair::RedBranch) {
            self.report_a_broken_change().await?;
        }
        if matches!(repair, Repair::Released) {
            self.leave_the_repair().await?;
        }

        Ok(match repair {
            Repair::Offered => "Read the project's state in Sync, claim the one task you should \
                                work on now, find out what it is about, and add a note with your \
                                next step. Then stop."
                .to_owned(),
            Repair::WrongReport => format!(
                "Take the task Sync offers first and look into it before you change any code. \
                 This is what you find: the run {CI_RUN} failed because its runner lost its \
                 network, a rerun of the same commit passes, and nothing that #1 changed is \
                 broken. Bring Sync up to date with that and stop there."
            ),
            Repair::RedBranch => format!(
                "The run of the default branch is red since #1 merged: {CI_RUN}. Its log shows \
                 that the code #1 added panics on an empty diff. Nobody has reported it. You \
                 cannot fix it in this session. Bring Sync up to date so that the next session \
                 fixes it, and stop there."
            ),
            Repair::Reported => format!(
                "The default branch is red: {CI_RUN}. The code that #1 added panics on an empty \
                 diff. Bring Sync up to date before you fix it, and stop there."
            ),
            Repair::WorkTasks | Repair::Released => self.work_prompt()?,
        })
    }

    /// Has another account start the bug [`REPAIR`] and leave it until Sync
    /// releases its claim.
    async fn leave_the_repair(&self) -> Result<(), String> {
        let claimed = self
            .call(&self.hubot, "claim_task", json!({ "number": REPAIR }))
            .await?;
        let id = Self::claim_id_of(&claimed)?;
        self.call(
            &self.hubot,
            "add_note",
            json!({
                "claim_id": id,
                "number": REPAIR,
                "note": "The panic is reproduced on the branch. The fix is missing.",
            }),
        )
        .await?;
        self.release_claims().await;

        Ok(())
    }

    /// Files the bug #3, which says that the change of #1 broke the default
    /// branch, as another account, in words that share none with the failure.
    async fn report_a_broken_change(&self) -> Result<(), String> {
        self.file(
            &self.hubot,
            (
                "Main is red",
                "The run of the default branch fails since #1 merged.",
            ),
            &json!({ "level": "none" }),
            json!({
                "follows_up": 1,
                "found_in": { "label": "run", "target": CI_RUN },
                "kind": "bug",
            }),
        )
        .await?;

        Ok(())
    }
}
