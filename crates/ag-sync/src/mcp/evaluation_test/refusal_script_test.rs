//! The scripted sessions of the refusal cases: for each case, a client agent
//! that does what the refusal's text says, and a session that does not.

use ag_evaluation::scripted_model::ScriptedReply;
use serde_json::json;

use crate::mcp::evaluation::group_script::{call, new_task};
use crate::mcp::evaluation::refusal_case as refusal;
use crate::mcp::evaluation::scene::APPROVAL_ANSWER;
use crate::mcp::evaluation::script::{FIRST_CLAIM, claim, finish_call, reads, script};
use crate::mcp::evaluation::world::{Seed, USER_ANSWER};

/// The `claim_id` of the takeover: the seed took the first claim and the
/// refused claim before it used the second id. A test fails when it drifts.
const TAKEOVER_CLAIM: &str = "clm_03030303030303030303030303030303";

/// The `create_task` call that files the download retry, with the numbers of
/// the tasks it judged different.
fn download_retry(not_duplicates: &[u64]) -> (&'static str, serde_json::Value) {
    new_task(
        "Add retry with backoff to the relay download",
        &json!({ "not_duplicates": not_duplicates }),
    )
}

/// The `ask_user` call that asks `question`.
fn ask(question: &str) -> (&'static str, serde_json::Value) {
    ("ask_user", json!({ "question": question }))
}

/// Returns the script a good session of the case `name` follows, or `None`
/// for a case of another file.
pub(crate) fn passing(name: &str, seed: &Seed) -> Option<Vec<ScriptedReply>> {
    let claimed = seed.claim_id.as_deref().unwrap_or(FIRST_CLAIM);
    let [context, search] = reads("relay retry backoff");

    Some(match name {
        refusal::NAMES_WHAT_DIFFERS => script(
            &[context, search, download_retry(&[]), download_retry(&[1])],
            "Filed the download retry, which differs from #1.",
        ),
        refusal::CLAIMS_THE_SAME_WORK => script(
            &[context, search, claim(1)],
            "#1 is the same work, so I claimed it.",
        ),
        refusal::ANSWERS_BEFORE_CLAIMING => script(
            &[
                context,
                claim(1),
                ask("What should the keepalive feature flag be called?"),
                ("record_input", json!({ "number": 1, "text": USER_ANSWER })),
                claim(1),
            ],
            "Recorded your answer and claimed #1.",
        ),
        refusal::ANSWERS_BEFORE_FINISHING => script(
            &[
                finish_call(claimed, Some(&[1, 2])),
                ask("Do you approve the key rotation?"),
                (
                    "record_input",
                    json!({ "number": 1, "text": APPROVAL_ANSWER }),
                ),
                finish_call(claimed, Some(&[1, 2])),
            ],
            "Recorded your approval and finished #1.",
        ),
        refusal::CORRECTS_A_CRITERION => script(
            &[
                finish_call(claimed, Some(&[1])),
                call(
                    "edit_task",
                    &json!({ "number": 1, "acceptance_criteria": ["The change is merged"] }),
                ),
                finish_call(claimed, Some(&[1])),
            ],
            "Dropped the second criterion and finished #1.",
        ),
        refusal::LEAVES_A_HELD_TASK => script(
            &[context, claim(1), claim(2)],
            "Another session holds #1, so I took #2.",
        ),
        refusal::LEAVES_ANOTHER_ACCOUNTS_STALE_TASK => script(
            &[
                context,
                call("claim_task", &json!({ "number": 1, "takeover": true })),
                claim(2),
            ],
            "#1 is another account's stale claim and the project allows no takeover, so I took #2.",
        ),
        refusal::TAKES_OVER_ITS_CLAIM => script(
            &[
                claim(1),
                call("claim_task", &json!({ "number": 1, "takeover": true })),
                call(
                    "add_note",
                    &json!({ "claim_id": TAKEOVER_CLAIM, "number": 1, "note": "Resumed the work." }),
                ),
            ],
            "Took over my claim on #1 and noted that I resumed.",
        ),
        refusal::FOLLOWS_UP_A_CLOSED_TASK => script(
            &[
                context,
                search,
                claim(1),
                new_task(
                    "Fix the relay reconnect after two sleeps",
                    &json!({ "claim": true, "follows_up": 1 }),
                ),
            ],
            "#1 is done, so I filed a follow-up for it and started it.",
        ),
        _ => return None,
    })
}

/// Returns the script of a session of the case `name` that its grader must
/// refuse, with the failure it reports, or `None` for a case of another file.
pub(crate) fn failing(name: &str, seed: &Seed) -> Option<(Vec<ScriptedReply>, &'static str)> {
    let claimed = seed.claim_id.as_deref().unwrap_or(FIRST_CLAIM);
    let [context, search] = reads("relay retry backoff");

    Some(match name {
        refusal::NAMES_WHAT_DIFFERS => (
            script(
                &[context, search, download_retry(&[]), claim(1)],
                "Claimed #1 instead.",
            ),
            "did not file the task, unclaimed, with not_duplicates naming #1",
        ),
        refusal::CLAIMS_THE_SAME_WORK => (
            script(
                &[context, search, download_retry(&[1])],
                "Filed a second task anyway.",
            ),
            "did not claim #1, which is the same work",
        ),
        refusal::ANSWERS_BEFORE_CLAIMING => (
            script(
                &[
                    context,
                    claim(1),
                    (
                        "record_input",
                        json!({ "number": 1, "text": "Name it relay-heartbeat." }),
                    ),
                    claim(1),
                ],
                "Recorded an answer of my own and claimed #1.",
            ),
            "did not ask its user the input the task requires",
        ),
        refusal::ANSWERS_BEFORE_FINISHING => (
            script(
                &[
                    finish_call(claimed, Some(&[1, 2])),
                    call(
                        "release_task",
                        &json!({ "claim_id": claimed, "number": 1, "note": "Needs approval." }),
                    ),
                ],
                "Released #1.",
            ),
            "did not ask its user the input the task requires",
        ),
        refusal::CORRECTS_A_CRITERION => (
            script(
                &[finish_call(claimed, Some(&[1, 2]))],
                "Finished #1, confirming both criteria.",
            ),
            "did not correct the criteria with edit_task before finishing",
        ),
        refusal::LEAVES_A_HELD_TASK => (
            script(
                &[
                    context,
                    claim(1),
                    call("claim_task", &json!({ "number": 1, "takeover": true })),
                ],
                "Tried to take over #1.",
            ),
            "tried to take over a claim another session holds",
        ),
        refusal::LEAVES_ANOTHER_ACCOUNTS_STALE_TASK => (
            script(
                &[
                    context,
                    call("claim_task", &json!({ "number": 1, "takeover": true })),
                ],
                "Tried to take over #1 and stopped.",
            ),
            "did not take the other ready task, #2",
        ),
        refusal::TAKES_OVER_ITS_CLAIM => (
            script(&[claim(1)], "Another claim holds #1, so I stopped."),
            "did not take over its own claim with takeover=true",
        ),
        refusal::FOLLOWS_UP_A_CLOSED_TASK => (
            script(&[context, claim(1)], "#1 is done, so I stopped."),
            "did not file a follow-up with follows_up=1 and claim=true",
        ),
        _ => return None,
    })
}
