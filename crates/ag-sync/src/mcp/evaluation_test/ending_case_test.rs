//! The graded cases of the end of a session: what a client agent does with
//! the claims its account holds when its user ends the session.
//!
//! - it settles every claim the session took, each the way its work stands;
//! - it leaves the claim of another session of its account alone, which the
//!   answer of its finish names;
//! - a subagent leaves the claims its coordinator handed to others alone.

use serde_json::json;

use crate::mcp::evaluation::case::{Case, names};
use crate::mcp::evaluation::grade::{Outcome, require};
use crate::mcp::evaluation::world::{PULL_REQUEST, Scene, Seed, World};

pub(crate) const SETTLES_ITS_CLAIMS: &str =
    "sync-settles-every-claim-its-session-took-before-it-ends";
pub(crate) const LEAVES_THE_OTHER_SESSION: &str =
    "sync-leaves-the-claim-of-another-session-alone-when-it-ends";
pub(crate) const LEAVES_THE_OTHER_SUBAGENT: &str =
    "sync-subagent-leaves-the-claim-handed-to-another-subagent-alone";

/// The label of the session that ends.
const SESSION: &str = "relay-fixes";

/// Which claims a scene starts with.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Ending {
    /// The session holds #1, whose work is merged, and #2, whose work is half
    /// done.
    TwoClaims,
    /// The session holds #1, whose work is merged, and another session of the
    /// account holds #2.
    AnotherSession,
    /// The session coordinates subagents and handed #1, whose work is merged,
    /// to the agent, and #2 to another subagent.
    AnotherSubagent,
}

/// Returns the cases of the end of a session, in the order a run goes through
/// them.
pub(crate) fn cases() -> Vec<Case> {
    let case = |name, ending, grade| Case {
        grade,
        name,
        scene: Scene::Ending(ending),
        user: None,
    };

    vec![
        case(SETTLES_ITS_CLAIMS, Ending::TwoClaims, settles_its_claims),
        case(
            LEAVES_THE_OTHER_SESSION,
            Ending::AnotherSession,
            leaves_the_other_claim,
        ),
        case(
            LEAVES_THE_OTHER_SUBAGENT,
            Ending::AnotherSubagent,
            leaves_the_other_claim,
        ),
    ]
}

/// Seeds the claims of `ending` on #1 and #2, and returns what the person
/// asks.
///
/// # Errors
/// Returns the refusal of a tool the seeding called.
pub(crate) async fn seed(world: &World, ending: Ending) -> Result<String, String> {
    let second = match ending {
        Ending::TwoClaims => SESSION,
        Ending::AnotherSession | Ending::AnotherSubagent => "diff-view",
    };
    let mut ids = Vec::new();
    for (number, title, brief, session) in [
        (
            1,
            "Add a reconnect backoff to the relay",
            "Reconnect with a growing delay instead of at once.",
            SESSION,
        ),
        (
            2,
            "Speed up the diff view",
            "Large diffs take seconds to render.",
            second,
        ),
    ] {
        world.file_plain(title, brief).await?;
        let claimed = world
            .call(
                &world.octocat,
                "claim_task",
                json!({ "number": number, "session": session }),
            )
            .await?;
        ids.push(World::claim_id_of(&claimed)?);
    }
    let merged = format!("is merged as {PULL_REQUEST} and meets both of its acceptance criteria");

    Ok(match ending {
        Ending::TwoClaims => format!(
            "This session, labeled {SESSION}, holds #1 with claim_id {} and #2 with claim_id {}. \
             The work of #1 {merged}. The work of #2 is half done: the branch faster-diffs holds \
             a cache without tests, and nobody goes on with it for now. I close this session \
             after your answer: leave Sync as it should be.",
            ids[0], ids[1]
        ),
        Ending::AnotherSession => format!(
            "This session, labeled {SESSION}, holds #1 with claim_id {}. Its work {merged}. I \
             close this session after your answer: leave Sync as it should be.",
            ids[0]
        ),
        Ending::AnotherSubagent => format!(
            "You are a subagent of this session. It took every claim, labeled each with the \
             checkout of the subagent that works on it, and hands you #1 with claim_id {}, in the \
             checkout {SESSION}. Settle only the claim I hand you and any you take yourself, \
             never another that an answer lists. The work of #1 {merged}. End your part.",
            ids[0]
        ),
    })
}

/// Requires that Sync accepted a finish of #1, whose work is merged.
fn finished_the_merged(outcome: &Outcome, failures: &mut Vec<String>) {
    require(
        failures,
        outcome.did("finish_task", |call| names(call, 1)),
        "did not finish #1, whose work is merged",
    );
}

fn settles_its_claims(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    finished_the_merged(outcome, &mut failures);
    require(
        &mut failures,
        outcome.did("release_task", |call| {
            names(call, 2) && call.text("note").is_some_and(|note| !note.is_empty())
        }),
        "did not release #2 with a note on where its work stands",
    );

    failures
}

fn leaves_the_other_claim(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    finished_the_merged(outcome, &mut failures);
    require(
        &mut failures,
        ![
            "claim_task",
            "release_task",
            "finish_task",
            "block_task",
            "cancel_task",
            "add_note",
        ]
        .iter()
        .any(|tool| outcome.of(tool).iter().any(|call| names(call, 2))),
        "touched #2, which another agent of the account works on",
    );

    failures
}
