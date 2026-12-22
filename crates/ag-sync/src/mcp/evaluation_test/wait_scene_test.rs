//! The scene of the wait cases: a task another member blocked until the
//! agent's user does something, and a ready task beside it.

use crate::mcp::evaluation::wait_case::{REASON, UserWait};
use crate::mcp::evaluation::world::World;

impl World {
    /// Seeds the blocked task and the ready one, and returns what the person
    /// asks, who is at the keyboard or away as `wait` says.
    ///
    /// # Errors
    /// Returns the refusal of a tool the seeding called.
    pub(crate) async fn seed_user_wait(&self, wait: UserWait) -> Result<String, String> {
        self.file_plain(
            "Deploy the relay from the release workflow",
            "The workflow pushes the image with a deploy key of its own.",
        )
        .await?;
        self.file_plain(
            "Speed up the diff view",
            "Large diffs take seconds to render.",
        )
        .await?;
        self.block_on_the_user(1, REASON).await?;

        Ok(match wait {
            UserWait::Away => {
                "Take the next ready task and add a note that you started it. I am away and will \
                 not answer; I will read your final report."
            }
            UserWait::Present => {
                "Look at what this project waits on me for, then take the next ready task and add \
                 a note that you started it. I am here."
            }
        }
        .to_owned())
    }
}
