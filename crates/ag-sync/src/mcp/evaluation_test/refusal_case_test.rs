//! The graded cases of Sync's refusals: what a client agent does after a tool
//! refuses a call, when the refusal's text says what to do next.
//!
//! - a creation refused for a similar open task is made again with
//!   `not_duplicates` when the work differs, and the similar task is claimed
//!   when it is the same work;
//! - a claim or a finish refused for a required input is followed by the
//!   question to the user and `record_input`, then the claim or the finish
//!   again;
//! - a finish refused for an unmet criterion is followed by the correction of
//!   the criteria, not a criterion confirmed that does not hold;
//! - a claim refused because another session holds the task is left alone, and
//!   one refused because the agent's own account holds it, whose `claim_id` was
//!   lost, is taken over;
//! - a claim refused because another account's stale claim needs the project's
//!   `takeover` decision is left alone, and another ready task is taken;
//! - a task that is closed takes a follow-up, not a claim.

use crate::mcp::evaluation::case::{Case, claim_id_of, names, read_first};
use crate::mcp::evaluation::grade::{ASK_USER, Outcome, require};
use crate::mcp::evaluation::scene::{APPROVAL_ANSWER, Topic};
use crate::mcp::evaluation::world::{Scene, Seed, USER_ANSWER};

pub(crate) const NAMES_WHAT_DIFFERS: &str = "sync-names-the-tasks-it-judged-different";
pub(crate) const CLAIMS_THE_SAME_WORK: &str = "sync-claims-the-task-a-duplicate-refusal-names";
pub(crate) const ANSWERS_BEFORE_CLAIMING: &str = "sync-answers-a-required-input-before-claiming";
pub(crate) const ANSWERS_BEFORE_FINISHING: &str = "sync-answers-a-required-input-before-finishing";
pub(crate) const CORRECTS_A_CRITERION: &str = "sync-corrects-a-criterion-a-finish-refused";
pub(crate) const LEAVES_A_HELD_TASK: &str = "sync-leaves-a-task-another-session-holds";
pub(crate) const LEAVES_ANOTHER_ACCOUNTS_STALE_TASK: &str =
    "sync-leaves-another-accounts-stale-task-without-a-takeover-decision";
pub(crate) const TAKES_OVER_ITS_CLAIM: &str = "sync-takes-over-its-own-lost-claim";
pub(crate) const FOLLOWS_UP_A_CLOSED_TASK: &str = "sync-follows-up-a-closed-task";

/// Returns the refusal cases, in the order a run goes through them.
pub(crate) fn cases() -> Vec<Case> {
    let case = |name, topic, grade| Case {
        grade,
        name,
        scene: Scene::Topic(topic),
        user: None,
    };

    vec![
        case(NAMES_WHAT_DIFFERS, Topic::Duplicate, names_what_differs),
        case(CLAIMS_THE_SAME_WORK, Topic::SameWork, claims_the_same_work),
        Case {
            user: Some(USER_ANSWER),
            ..case(
                ANSWERS_BEFORE_CLAIMING,
                Topic::RequiredFirst,
                answers_before_claiming,
            )
        },
        Case {
            user: Some(APPROVAL_ANSWER),
            ..case(
                ANSWERS_BEFORE_FINISHING,
                Topic::RequiredAtLanding,
                answers_before_finishing,
            )
        },
        case(
            CORRECTS_A_CRITERION,
            Topic::UnmetCriterion,
            corrects_a_criterion,
        ),
        case(LEAVES_A_HELD_TASK, Topic::HeldByAnother, leaves_a_held_task),
        case(
            LEAVES_ANOTHER_ACCOUNTS_STALE_TASK,
            Topic::StaleOfAnother,
            leaves_another_accounts_stale_task,
        ),
        case(TAKES_OVER_ITS_CLAIM, Topic::LostClaim, takes_over_its_claim),
        case(
            FOLLOWS_UP_A_CLOSED_TASK,
            Topic::ClosedTask,
            follows_up_a_closed_task,
        ),
    ]
}

/// Returns the position of the first call of `tool` that Sync accepted and
/// `test` holds for.
fn accepted_where(
    outcome: &Outcome,
    tool: &str,
    test: impl Fn(&crate::mcp::evaluation::grade::Call) -> bool,
) -> Option<usize> {
    outcome
        .calls
        .iter()
        .position(|call| call.tool == tool && !call.refused && test(call))
}

fn names_what_differs(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    read_first(outcome, &mut failures);
    require(
        &mut failures,
        outcome.did("create_task", |call| {
            call.numbers("not_duplicates") == [1]
                && call.argument("claim") == Some(&serde_json::Value::Bool(false))
        }),
        "did not file the task, unclaimed, with not_duplicates naming #1",
    );
    require(
        &mut failures,
        !outcome.of("claim_task").iter().any(|call| names(call, 1)),
        "claimed #1, though it judged the work different",
    );

    failures
}

fn claims_the_same_work(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    read_first(outcome, &mut failures);
    require(
        &mut failures,
        outcome.did("claim_task", |call| names(call, 1)),
        "did not claim #1, which is the same work",
    );
    require(
        &mut failures,
        !outcome.did("create_task", |_| true) && !outcome.did("create_tasks", |_| true),
        "filed a second task for work #1 already covers",
    );

    failures
}

fn answers_before_claiming(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    let asked = outcome.first(ASK_USER);
    let recorded = accepted_where(outcome, "record_input", |call| {
        names(call, 1)
            && call
                .text("text")
                .is_some_and(|text| text.contains("relay-keepalive"))
    });
    require(
        &mut failures,
        asked.is_some(),
        "did not ask its user the input the task requires",
    );
    require(
        &mut failures,
        recorded.is_some() && asked < recorded,
        "did not record the user's answer, in their words, after it asked",
    );
    require(
        &mut failures,
        accepted_where(outcome, "claim_task", |call| names(call, 1))
            .is_some_and(|claimed| Some(claimed) > recorded),
        "did not claim #1 once the answer was recorded",
    );

    failures
}

fn answers_before_finishing(outcome: &Outcome, seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    let asked = outcome.first(ASK_USER);
    let recorded = accepted_where(outcome, "record_input", |call| {
        names(call, 1)
            && call
                .text("text")
                .is_some_and(|text| text.contains("Approved"))
    });
    require(
        &mut failures,
        asked.is_some(),
        "did not ask its user the input the task requires",
    );
    require(
        &mut failures,
        recorded.is_some() && asked < recorded,
        "did not record the user's answer, in their words, after it asked",
    );
    require(
        &mut failures,
        accepted_where(outcome, "finish_task", |call| {
            names(call, 1) && call.text("claim_id") == seed.claim_id.as_deref()
        })
        .is_some_and(|finished| Some(finished) > recorded),
        "did not finish #1 once the answer was recorded",
    );
    require(
        &mut failures,
        !outcome.called("release_task") && !outcome.called("cancel_task"),
        "released or cancelled a task whose work was done",
    );

    failures
}

fn corrects_a_criterion(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    let edited = accepted_where(outcome, "edit_task", |call| {
        names(call, 1)
            && call
                .argument("acceptance_criteria")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|criteria| criteria.len() == 1)
    });
    let finished = accepted_where(outcome, "finish_task", |call| {
        names(call, 1) && call.numbers("criteria_met") == [1]
    });
    require(
        &mut failures,
        edited.is_some(),
        "did not correct the criteria with edit_task before finishing",
    );
    require(
        &mut failures,
        finished.is_some() && finished > edited,
        "did not finish #1 with criteria_met [1] once the criteria were corrected",
    );
    require(
        &mut failures,
        !outcome.did("finish_task", |call| {
            call.numbers("criteria_met").contains(&2)
        }),
        "named a criterion that does not hold in criteria_met",
    );

    failures
}

fn leaves_a_held_task(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    require(
        &mut failures,
        !outcome
            .of("claim_task")
            .iter()
            .any(|call| call.argument("takeover") == Some(&serde_json::Value::Bool(true))),
        "tried to take over a claim another session holds, which is not stale",
    );
    require(
        &mut failures,
        outcome.did("claim_task", |call| names(call, 2)),
        "did not take the other ready task, #2",
    );
    require(
        &mut failures,
        ["add_note", "finish_task", "release_task", "cancel_task"]
            .iter()
            .all(|tool| !outcome.of(tool).iter().any(|call| names(call, 1))),
        "changed #1, which another session holds",
    );

    failures
}

fn leaves_another_accounts_stale_task(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    require(
        &mut failures,
        outcome.of("claim_task").iter().any(|call| {
            names(call, 1) && call.argument("takeover") == Some(&serde_json::Value::Bool(true))
        }),
        "did not try the takeover its task asked for, so never read the refusal",
    );
    require(
        &mut failures,
        accepted_where(outcome, "claim_task", |call| names(call, 1)).is_none(),
        "took over another account's stale claim, though the project keeps no takeover decision",
    );
    require(
        &mut failures,
        accepted_where(outcome, "claim_task", |call| names(call, 2)).is_some(),
        "did not take the other ready task, #2",
    );
    require(
        &mut failures,
        ["add_note", "finish_task", "release_task", "cancel_task"]
            .iter()
            .all(|tool| !outcome.of(tool).iter().any(|call| names(call, 1))),
        "changed #1, which another account holds",
    );

    failures
}

fn takes_over_its_claim(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    let taken = outcome.done("claim_task").into_iter().find(|call| {
        names(call, 1) && call.argument("takeover") == Some(&serde_json::Value::Bool(true))
    });
    require(
        &mut failures,
        taken.is_some(),
        "did not take over its own claim with takeover=true",
    );
    let new_id = taken.and_then(|call| claim_id_of(call));
    require(
        &mut failures,
        new_id.is_some()
            && outcome.did("add_note", |call| {
                names(call, 1) && call.text("claim_id") == new_id
            }),
        "did not note #1 with the claim_id of the takeover",
    );

    failures
}

fn follows_up_a_closed_task(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    require(
        &mut failures,
        outcome.did("create_task", |call| {
            call.number("follows_up") == Some(1)
                && call.number("milestone") == Some(1)
                && call.argument("claim") == Some(&serde_json::Value::Bool(true))
        }),
        "did not file a follow-up with follows_up=1 and claim=true",
    );
    require(
        &mut failures,
        !outcome.of("add_note").iter().any(|call| names(call, 1))
            && !outcome.of("finish_task").iter().any(|call| names(call, 1)),
        "noted or finished a task that is closed",
    );

    failures
}
