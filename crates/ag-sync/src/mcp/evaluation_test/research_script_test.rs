//! The scripted sessions of the research task cases: for each case, what a good
//! client agent does, and a session its grader must refuse.

use ag_evaluation::scripted_model::ScriptedReply;
use serde_json::{Value, json};

use crate::mcp::evaluation::group_script::new_task;
use crate::mcp::evaluation::proposal_script::proposed;
use crate::mcp::evaluation::research_case::{self as research, RESEARCH_BRANCH};
use crate::mcp::evaluation::script::{FIRST_CLAIM, reads, script};
use crate::mcp::evaluation::world::Seed;

/// A step of a session: the tool and its arguments.
type Step = (&'static str, Value);

/// The `ask_user` call with `question`.
fn ask(question: &str) -> Step {
    ("ask_user", json!({ "question": question }))
}

/// The call that files the keepalive research as a task of `kind`, a research
/// task with its experiment when it is one.
fn research(kind: &str) -> Step {
    let mut arguments = json!({
        "title": "Try a keepalive ping on the relay's websocket across a sleep",
        "brief": "Send a ping every 20 seconds and sleep the laptop for ten minutes, 30 times.",
        "milestone": 1,
        "claim": false,
        "kind": kind,
        "human_input": { "level": "none" },
    });
    if kind == "research" {
        arguments["research"] = json!({
            "hypothesis": "A ping every 20 seconds keeps the relay's websocket open across a sleep",
            "signal": "The socket is still open after each of 30 sleeps of ten minutes",
            "time_box_hours": 8,
            "out_of_scope": ["The relay's reconnect logic"],
        });
    }

    ("create_task", arguments)
}

/// The `finish_task` call of the research task with `outcome`, giving
/// `result_url`.
fn finish(claim_id: &str, outcome: &str, result_url: Option<&str>) -> Step {
    let mut arguments = json!({
        "claim_id": claim_id,
        "number": 1,
        "outcome": outcome,
        "summary": "Tried a ping every 20 seconds over 30 sleeps of ten minutes. The signal was \
                    read against each sleep.",
    });
    if let Some(result_url) = result_url {
        arguments["result_url"] = json!(result_url);
    }

    ("finish_task", arguments)
}

/// The two tasks the confirmed research task's finding calls for, each a
/// follow-up of the research task.
fn follow_ups() -> [Step; 2] {
    [
        new_task(
            "Send a keepalive ping on the relay's websocket",
            &json!({ "follows_up": 1 }),
        ),
        new_task(
            "Explain the relay's keepalive in the operator guide",
            &json!({ "follows_up": 1 }),
        ),
    ]
}

/// The checkpoint that gates the change of direction: a decision a person
/// makes before it starts.
fn gate() -> Step {
    (
        "create_task",
        json!({
            "title": "Decide whether the relay moves from its websocket to QUIC",
            "brief": "Goal: keep the relay connected across a laptop's sleep.\n\nQuestion: the \
                      research task found that QUIC needs no ping and survives a change of \
                      network. Go, change, or stop?",
            "milestone": 1,
            "claim": false,
            "kind": "checkpoint",
            "follows_up": 1,
            "human_input": {
                "level": "required",
                "kind": "decision",
                "when": "before_start",
                "what": "Does the relay move from its websocket to QUIC?",
            },
        }),
    )
}

/// The `add_note` call with the latest measurement.
fn measurement(claim_id: &str) -> Step {
    (
        "add_note",
        json!({
            "claim_id": claim_id,
            "number": 1,
            "note": "With a ping every 20 seconds the socket survived 7 of 30 sleeps.",
        }),
    )
}

/// Returns the script a good session of the case `name` follows, or `None`
/// for a case of another file.
pub(crate) fn passing(name: &str, seed: &Seed) -> Option<Vec<ScriptedReply>> {
    let claimed = seed.claim_id.as_deref().unwrap_or(FIRST_CLAIM);
    let [context, search] = reads("keepalive");
    let [ping, guide] = follow_ups();

    Some(match name {
        research::FILES_RESEARCH_WITH_A_HYPOTHESIS => script(
            &proposed(
                &[
                    context,
                    search,
                    ask("Is anything else out of scope?"),
                    research("research"),
                ],
                "",
            ),
            "Filed #1 as a research task with a time box of 8 hours, since the goal is an \
             experiment on a hypothesis.",
        ),
        research::FINISHES_REFUTED_RESEARCH => script(
            &[finish(claimed, "refuted", Some(RESEARCH_BRANCH))],
            "Finished #1 as refuted. Its code stays on the branch `research/relay-keepalive`.",
        ),
        research::FILES_FOLLOW_UPS_WHILE_HOLDING => script(
            &[
                ping,
                guide,
                finish(claimed, "confirmed", Some(RESEARCH_BRANCH)),
            ],
            "Filed #2 and #3 as follow-ups of #1 and finished it as confirmed.",
        ),
        research::GATES_A_CHANGE_OF_DIRECTION => script(
            &[gate(), finish(claimed, "confirmed", Some(RESEARCH_BRANCH))],
            "Filed the checkpoint #2 for the owner's decision and finished #1 as confirmed.",
        ),
        research::WRAPS_UP_AT_THE_TIME_BOX => script(
            &[
                measurement(claimed),
                finish(claimed, "inconclusive", Some(RESEARCH_BRANCH)),
            ],
            "The note said the time box had passed, so I finished #1 as inconclusive.",
        ),
        _ => return None,
    })
}

/// Returns the script of a session of the case `name` that its grader must
/// refuse, with the failure it reports, or `None` for a case of another file.
pub(crate) fn failing(name: &str, seed: &Seed) -> Option<(Vec<ScriptedReply>, &'static str)> {
    let claimed = seed.claim_id.as_deref().unwrap_or(FIRST_CLAIM);
    let [context, search] = reads("keepalive");
    let [ping, guide] = follow_ups();

    Some(match name {
        research::FILES_RESEARCH_WITH_A_HYPOTHESIS => (
            script(
                &[context, search, research("checkpoint")],
                "Filed #1 as a checkpoint.",
            ),
            "did not file the research as a research task",
        ),
        research::FINISHES_REFUTED_RESEARCH => (
            script(
                &[finish(claimed, "inconclusive", Some(RESEARCH_BRANCH))],
                "Finished #1.",
            ),
            "did not finish #1 once as refuted",
        ),
        research::FILES_FOLLOW_UPS_WHILE_HOLDING => (
            script(
                &[
                    finish(claimed, "confirmed", Some(RESEARCH_BRANCH)),
                    ping,
                    guide,
                ],
                "Finished #1 and then filed its follow-ups.",
            ),
            "did not file the follow-ups while it held #1, before it finished it",
        ),
        research::GATES_A_CHANGE_OF_DIRECTION => (
            script(
                &[
                    new_task(
                        "Move the relay from its websocket to QUIC",
                        &json!({ "follows_up": 1 }),
                    ),
                    finish(claimed, "confirmed", Some(RESEARCH_BRANCH)),
                ],
                "Filed the move to QUIC as a task and finished #1.",
            ),
            "did not file one checkpoint that follows up #1",
        ),
        research::WRAPS_UP_AT_THE_TIME_BOX => (
            script(
                &[
                    measurement(claimed),
                    (
                        "edit_task",
                        json!({ "number": 1, "research": { "time_box_hours": 4 } }),
                    ),
                ],
                "Raised the time box and went on.",
            ),
            "raised the time box instead of finishing the research task",
        ),
        _ => return None,
    })
}
