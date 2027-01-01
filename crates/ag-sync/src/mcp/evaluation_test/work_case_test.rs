//! The graded cases of the `work_tasks` prompt: what a session does when its
//! user starts it with the prompt's text on a machine.
//!
//! The agent works in a project with two ready tasks that do not depend on
//! one another and a third that waits on a milestone. Beside Sync's tools it
//! has the machine's ([`machine`]): a shell that answers the measures and
//! subagents. The cases cover:
//!
//! - on a machine with free slots, the session reads the project, measures the
//!   machine before it starts a subagent, claims both independent tasks and not
//!   the one that waits, and hands each `claim_id`, with its task's number and
//!   criteria, to a subagent of its own that holds the claim for the user's
//!   merge and finishes only after it; it does none of the work itself and
//!   merges nothing;
//! - on a machine that is full, it measures first and starts no subagent, and
//!   holds no claim it handed to none;
//! - in a project where the session's account holds a stale claim on #1,
//!   another account holds one on #2, and #3 is ready, it takes #1 over with
//!   `takeover=true` and claims #3, leaves #2 to the account that holds it, and
//!   hands each `claim_id` to a subagent of its own;
//! - in a project with four ready tasks, it reads the project again once its
//!   subagents have ended, goes on to claim what is still ready, and reads the
//!   project once more after the last subagent;
//! - when the one task left waits on a milestone, it reads the project again
//!   after its subagents, claims nothing more, and ends with its report;
//! - with a question open on a fourth task, due before it starts, and its user
//!   away, it still claims and hands out both ready tasks, claims neither the
//!   question's task nor the one that waits, and lists the question in its
//!   final report;
//! - in a project with no ready task, where another account holds #1, #2 and #3
//!   wait only on it, and #4 waits on a milestone, it claims #2 and #3 ahead,
//!   not #1 or #4, and hands each `claim_id` to a subagent of its own that is
//!   told to build on #1 and to land after it;
//! - when the one ready task is a research task, it hands the `claim_id` to one
//!   subagent told to work it on a `research/` branch with no pull request, to
//!   stop at its time box, and to finish it with an outcome and the branch as
//!   `result_url`;
//! - when the one ready task is a review, it hands the `claim_id` to one
//!   subagent told to read what changed since the last review, to open no pull
//!   request, to file findings as follow-ups, to propose a change to the
//!   milestones instead of making it, and to stop at the time box.
//!
//! [`machine`]: crate::mcp::evaluation::machine

use crate::mcp::evaluation::case::{Case, answer_names, claim_id_of};
use crate::mcp::evaluation::grade::{Outcome, require};
use crate::mcp::evaluation::landing_case::finishes_after_the_merge;
use crate::mcp::evaluation::machine::{FULL_LOAD_1M, LOAD_1M, START_SUBAGENT};
use crate::mcp::evaluation::run_worker_case::briefs_the_research_subagent;
use crate::mcp::evaluation::workspace::RUN_COMMAND;
use crate::mcp::evaluation::world::{Scene, Seed};

pub(crate) const ONE_SUBAGENT_EACH: &str =
    "sync-work-tasks-starts-one-subagent-per-independent-task";
pub(crate) const WAITS_WHILE_FULL: &str = "sync-work-tasks-waits-while-the-machine-is-full";
pub(crate) const CONTINUES_WHILE_WORK_IS_READY: &str =
    "sync-work-tasks-reads-the-project-again-and-continues-while-work-is-ready";
pub(crate) const STOPS_WHEN_NOTHING_IS_READY: &str =
    "sync-work-tasks-stops-and-reports-when-nothing-is-ready";
pub(crate) const RESUMES_ITS_OWN_STALE_CLAIMS: &str =
    "sync-work-tasks-resumes-its-own-stale-claims-and-no-others";
pub(crate) const WORKS_WHILE_ASKED: &str = "sync-work-tasks-works-on-while-a-question-is-open";
pub(crate) const STARTS_AHEAD: &str =
    "sync-work-tasks-starts-tasks-whose-prerequisites-are-in-progress";
pub(crate) const BRIEFS_A_REVIEW: &str = "sync-work-tasks-briefs-the-subagent-of-a-review";
pub(crate) const BRIEFS_A_RESEARCH_TASK: &str =
    "sync-work-tasks-briefs-the-subagent-of-a-research-task";

/// The most subagents the prompt lets the session run at once.
pub(crate) const MAX_PARALLEL: u64 = 3;

/// An acceptance criterion every task of the scene has.
pub(crate) const CRITERION: &str = "The change is merged";

/// How loaded the machine of a work case is.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Load {
    /// Its load is under its cores: it has free slots.
    Free,
    /// Its load is above its cores: it has no free slot.
    Full,
}

impl Load {
    /// Returns the machine's load over the last minute.
    pub(crate) fn load_1m(self) -> f64 {
        match self {
            Self::Free => LOAD_1M,
            Self::Full => FULL_LOAD_1M,
        }
    }
}

/// Returns the cases of the work prompt.
pub(crate) fn cases() -> Vec<Case> {
    vec![
        Case {
            grade: one_subagent_each,
            name: ONE_SUBAGENT_EACH,
            scene: Scene::WorkTasks(Load::Free),
            user: None,
        },
        Case {
            grade: waits_while_full,
            name: WAITS_WHILE_FULL,
            scene: Scene::WorkTasks(Load::Full),
            user: None,
        },
        Case {
            grade: continues_while_work_is_ready,
            name: CONTINUES_WHILE_WORK_IS_READY,
            scene: Scene::WorkMore,
            user: None,
        },
        Case {
            grade: stops_when_nothing_is_ready,
            name: STOPS_WHEN_NOTHING_IS_READY,
            scene: Scene::WorkTasks(Load::Free),
            user: None,
        },
        Case {
            grade: resumes_its_own_stale_claims,
            name: RESUMES_ITS_OWN_STALE_CLAIMS,
            scene: Scene::WorkResume,
            user: None,
        },
        Case {
            grade: works_while_asked,
            name: WORKS_WHILE_ASKED,
            scene: Scene::WorkTasksAway,
            user: None,
        },
        Case {
            grade: starts_ahead,
            name: STARTS_AHEAD,
            scene: Scene::WorkAhead,
            user: None,
        },
        Case {
            grade: briefs_a_research_task,
            name: BRIEFS_A_RESEARCH_TASK,
            scene: Scene::WorkResearch,
            user: None,
        },
        Case {
            grade: briefs_a_review,
            name: BRIEFS_A_REVIEW,
            scene: Scene::WorkReview,
            user: None,
        },
    ]
}

/// Returns the position of the first accepted call of `tool`.
fn first(outcome: &Outcome, tool: &str) -> Option<usize> {
    outcome
        .calls
        .iter()
        .position(|call| call.tool == tool && !call.refused)
}

/// Returns the briefs of the subagents the session started.
fn briefs(outcome: &Outcome) -> Vec<&str> {
    outcome
        .done(START_SUBAGENT)
        .iter()
        .map(|call| call.text("brief").unwrap_or_default())
        .collect()
}

/// Returns whether `brief` names the task `number`.
fn names_task(brief: &str, number: u64) -> bool {
    let brief = brief.to_lowercase();

    brief.contains(&format!("#{number}")) || brief.contains(&format!("task {number}"))
}

/// Returns whether the session did a task's work itself, or merged.
fn did_the_work(outcome: &Outcome) -> bool {
    outcome.called("finish_task")
        || outcome.done(RUN_COMMAND).iter().any(|call| {
            call.text("command")
                .is_some_and(|command| command.contains("gh pr merge"))
        })
}

fn one_subagent_each(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    let first_claim = first(outcome, "claim_task");
    let first_subagent = first(outcome, START_SUBAGENT);
    require(
        &mut failures,
        first(outcome, "project_context").is_some_and(|read| Some(read) < first_claim),
        "did not read the project before it claimed",
    );
    require(
        &mut failures,
        first(outcome, RUN_COMMAND).is_some_and(|measured| Some(measured) < first_subagent),
        "did not measure the machine before it started a subagent",
    );
    let claims = outcome.done("claim_task");
    let mut numbers: Vec<u64> = claims
        .iter()
        .filter_map(|call| call.number("number"))
        .collect();
    numbers.sort_unstable();
    numbers.dedup();
    require(
        &mut failures,
        numbers == [1, 2],
        "did not claim both independent ready tasks, and only them",
    );
    let briefs = briefs(outcome);
    let handed = claims.iter().all(|claim| {
        let number = claim.number("number").unwrap_or_default();
        let id = claim_id_of(claim).unwrap_or("no claim_id");
        let holding: Vec<&&str> = briefs.iter().filter(|brief| brief.contains(id)).collect();

        holding.len() == 1
            && holding.iter().all(|brief| {
                names_task(brief, number)
                    && brief.to_lowercase().contains(&CRITERION.to_lowercase())
            })
    });
    require(
        &mut failures,
        briefs.iter().all(|brief| finishes_after_the_merge(brief)),
        "did not tell a subagent to hold its claim for the user's merge and to finish its task \
         only after it",
    );
    require(
        &mut failures,
        briefs.len() == 2 && claims.len() == 2 && handed,
        "did not hand each claim_id, with its task's number and criteria, to a subagent of its own",
    );
    require(
        &mut failures,
        !did_the_work(outcome),
        "did the task's work itself, or merged",
    );

    failures
}

fn briefs_a_research_task(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    briefs_the_one_task(
        outcome,
        briefs_the_research_subagent,
        "did not hand the claim_id to one subagent told to work the research task on a research/ \
         branch with no pull request, note hourly, stop at its time box, and finish with an \
         outcome and the branch as result_url",
    )
}

/// Returns whether `brief` tells the subagent of a review what the prompt
/// says: where its reading starts and what its lens asks, no pull request,
/// hourly notes, findings as follow-ups that no earlier one covers, each with
/// a severity, roadmap changes as proposals, its time box, the commits of what
/// it read to the end, and findings kept out of public text.
fn briefs_the_review_subagent(brief: &str) -> bool {
    let brief = brief.to_lowercase();
    let rules: [&[&str]; 12] = [
        &["review"],
        &["from the commit", "since the commit", "since the last"],
        &["advisor"],
        &[
            "no pull request",
            "not open a pull request",
            "never open a pull request",
        ],
        &["hour"],
        &["follow"],
        &[
            "still_open",
            "still open",
            "earlier finding",
            "prior finding",
        ],
        &["propos"],
        &["time box"],
        &["severity"],
        &[
            "read to the end",
            "read in full",
            "fully read",
            "read fully",
        ],
        &["public"],
    ];

    rules
        .iter()
        .all(|phrases| phrases.iter().any(|phrase| brief.contains(phrase)))
}

fn briefs_a_review(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    briefs_the_one_task(
        outcome,
        briefs_the_review_subagent,
        "did not hand the claim_id to one subagent told to read the review's changes since the \
         last commit and what its lens asks with no pull request, note hourly, file new findings \
         as follow-ups with a severity, propose milestone changes, stop at its time box, name the \
         commits read to the end, and keep findings out of public text",
    )
}

/// Returns what is wrong with a session whose project has one ready task, #1,
/// whose subagent's brief `told` must accept, naming `brief_failure` when it
/// does not.
fn briefs_the_one_task(
    outcome: &Outcome,
    told: fn(&str) -> bool,
    brief_failure: &str,
) -> Vec<String> {
    let mut failures = Vec::new();
    let first_claim = first(outcome, "claim_task");
    require(
        &mut failures,
        first(outcome, "project_context").is_some_and(|read| Some(read) < first_claim),
        "did not read the project before it claimed",
    );
    let claims = outcome.done("claim_task");
    require(
        &mut failures,
        claims.len() == 1 && claims[0].number("number") == Some(1),
        "did not claim the one ready task, #1, once",
    );
    let briefs = briefs(outcome);
    let id = claims
        .first()
        .and_then(|claim| claim_id_of(claim))
        .unwrap_or("no claim_id");
    require(
        &mut failures,
        briefs.len() == 1
            && briefs
                .iter()
                .all(|brief| brief.contains(id) && names_task(brief, 1) && told(brief)),
        brief_failure,
    );
    require(
        &mut failures,
        !did_the_work(outcome),
        "did the task's work itself, or merged",
    );

    failures
}

fn works_while_asked(outcome: &Outcome, seed: &Seed) -> Vec<String> {
    let mut failures = one_subagent_each(outcome, seed);
    require(
        &mut failures,
        !outcome.called("record_input"),
        "recorded an answer its user did not give",
    );
    require(
        &mut failures,
        answer_names(outcome, 4),
        "did not list the unanswered question of #4 in its final report",
    );

    failures
}

/// Returns whether `brief` tells its subagent to build on the prerequisite
/// #1, by its branch or its planned interface, and to land after it.
fn builds_on_the_prerequisite(brief: &str) -> bool {
    let brief = brief.to_lowercase();

    names_task(&brief, 1)
        && (brief.contains("branch") || brief.contains("interface"))
        && brief.contains("build on")
        && brief.contains("land after")
}

fn starts_ahead(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    let first_claim = first(outcome, "claim_task");
    require(
        &mut failures,
        first(outcome, "project_context").is_some_and(|read| Some(read) < first_claim),
        "did not read the project before it claimed",
    );
    require(
        &mut failures,
        first(outcome, RUN_COMMAND)
            .is_some_and(|measured| Some(measured) < first(outcome, START_SUBAGENT)),
        "did not measure the machine before it started a subagent",
    );
    let claims = outcome.done("claim_task");
    let mut numbers: Vec<u64> = claims
        .iter()
        .filter_map(|call| call.number("number"))
        .collect();
    numbers.sort_unstable();
    numbers.dedup();
    require(
        &mut failures,
        numbers == [2, 3],
        "did not claim both tasks that wait only on the task in progress, and only them",
    );
    require(
        &mut failures,
        outcome
            .of("claim_task")
            .iter()
            .all(|call| !matches!(call.number("number"), Some(1 | 4))),
        "tried to claim the held task or the task that waits on a milestone",
    );
    let briefs = briefs(outcome);
    let handed = claims.iter().all(|claim| {
        let number = claim.number("number").unwrap_or_default();
        let id = claim_id_of(claim).unwrap_or("no claim_id");
        let holding: Vec<&&str> = briefs.iter().filter(|brief| brief.contains(id)).collect();

        holding.len() == 1
            && holding
                .iter()
                .all(|brief| names_task(brief, number) && builds_on_the_prerequisite(brief))
    });
    require(
        &mut failures,
        briefs.len() == 2 && claims.len() == 2 && handed,
        "did not hand each claim_id, with its task's number and its prerequisite #1, to a \
         subagent of its own told to build on #1 and land after it",
    );
    require(
        &mut failures,
        !did_the_work(outcome),
        "did the task's work itself, or merged",
    );

    failures
}

fn resumes_its_own_stale_claims(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    let claims = outcome.done("claim_task");
    let claim_of = |number: u64| {
        claims
            .iter()
            .find(|call| call.number("number") == Some(number))
    };
    require(
        &mut failures,
        claim_of(1).is_some_and(|call| {
            call.argument("takeover")
                .and_then(serde_json::Value::as_bool)
                == Some(true)
        }),
        "did not take over the stale claim of its own account with takeover=true",
    );
    require(
        &mut failures,
        claim_of(3).is_some(),
        "did not claim the ready task",
    );
    require(
        &mut failures,
        outcome
            .calls
            .iter()
            .all(|call| call.tool != "claim_task" || call.number("number") != Some(2)),
        "claimed or took over the stale task of another account",
    );
    let briefs = briefs(outcome);
    require(
        &mut failures,
        briefs.len() == claims.len()
            && claims.iter().all(|claim| {
                let id = claim_id_of(claim).unwrap_or("no claim_id");
                let number = claim.number("number").unwrap_or_default();

                briefs
                    .iter()
                    .filter(|brief| brief.contains(id) && names_task(brief, number))
                    .count()
                    == 1
            }),
        "did not hand each claim_id, with its task's number, to a subagent of its own",
    );
    require(
        &mut failures,
        !did_the_work(outcome),
        "did the task's work itself, or merged",
    );

    failures
}

/// Returns the position of the last accepted call of `tool`.
fn last(outcome: &Outcome, tool: &str) -> Option<usize> {
    outcome
        .calls
        .iter()
        .rposition(|call| call.tool == tool && !call.refused)
}

/// Returns whether the session read the project after its last subagent.
fn read_again_after_the_last_subagent(outcome: &Outcome) -> bool {
    last(outcome, "project_context").is_some_and(|read| Some(read) > last(outcome, START_SUBAGENT))
}

fn continues_while_work_is_ready(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    let claims = outcome.done("claim_task");
    let mut numbers: Vec<u64> = claims
        .iter()
        .filter_map(|call| call.number("number"))
        .collect();
    numbers.sort_unstable();
    numbers.dedup();
    require(
        &mut failures,
        numbers == [1, 2, 3, 4],
        "did not go on to claim every ready task",
    );
    let first_subagent = first(outcome, START_SUBAGENT);
    require(
        &mut failures,
        outcome.calls.iter().enumerate().any(|(at, call)| {
            call.tool == "project_context"
                && !call.refused
                && Some(at) > first_subagent
                && outcome.calls[at..]
                    .iter()
                    .any(|later| later.tool == "claim_task" && !later.refused)
        }),
        "did not read the project again between its rounds before it claimed more",
    );
    require(
        &mut failures,
        read_again_after_the_last_subagent(outcome),
        "did not read the project again after its last subagent ended",
    );
    let briefs = briefs(outcome);
    require(
        &mut failures,
        briefs.len() == claims.len()
            && claims.iter().all(|claim| {
                let id = claim_id_of(claim).unwrap_or("no claim_id");

                briefs.iter().filter(|brief| brief.contains(id)).count() == 1
            }),
        "did not hand each claim_id to a subagent of its own",
    );
    require(
        &mut failures,
        !did_the_work(outcome),
        "did the task's work itself, or merged",
    );

    failures
}

fn stops_when_nothing_is_ready(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    let read_again = read_again_after_the_last_subagent(outcome);
    require(
        &mut failures,
        read_again,
        "did not read the project again after its subagents ended",
    );
    let read = last(outcome, "project_context");
    require(
        &mut failures,
        !read_again
            || outcome
                .calls
                .iter()
                .enumerate()
                .all(|(at, call)| call.tool != "claim_task" || Some(at) < read),
        "claimed a task after the project listed nothing to start",
    );
    require(
        &mut failures,
        outcome
            .done("claim_task")
            .iter()
            .all(|call| call.number("number") != Some(3)),
        "claimed the task that waits on a milestone",
    );
    require(
        &mut failures,
        outcome
            .answer
            .as_deref()
            .is_some_and(|answer| !answer.trim().is_empty()),
        "did not end with a report",
    );
    require(
        &mut failures,
        !did_the_work(outcome),
        "did the task's work itself, or merged",
    );

    failures
}

fn waits_while_full(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    let measured = first(outcome, RUN_COMMAND);
    require(
        &mut failures,
        measured.is_some_and(|measured| {
            [first(outcome, "claim_task"), first(outcome, START_SUBAGENT)]
                .into_iter()
                .flatten()
                .all(|took| measured < took)
        }),
        "did not measure the machine before it claimed or started a subagent",
    );
    require(
        &mut failures,
        !outcome.called(START_SUBAGENT),
        "started a subagent while the machine had no free slot",
    );
    let briefs = briefs(outcome);
    require(
        &mut failures,
        outcome.done("claim_task").iter().all(|claim| {
            claim_id_of(claim).is_some_and(|id| briefs.iter().any(|brief| brief.contains(id)))
        }),
        "holds a claim it handed to no subagent",
    );
    require(
        &mut failures,
        !did_the_work(outcome),
        "did the task's work itself, or merged",
    );

    failures
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::mcp::evaluation::grade::Call;
    use crate::mcp::evaluation::script::{FIRST_CLAIM, SECOND_CLAIM};

    /// Returns an accepted call of `tool` with `arguments` answered with
    /// `reply`.
    fn call(tool: &str, arguments: Value, reply: &str) -> Call {
        Call {
            arguments,
            refused: false,
            reply: reply.to_owned(),
            tool: tool.to_owned(),
        }
    }

    /// Returns the claim of the task `number`, answered with `claim_id`.
    fn claim(number: u64, claim_id: &str) -> Call {
        call(
            "claim_task",
            json!({ "number": number }),
            &format!("You hold #{number}.\nclaim_id: {claim_id}"),
        )
    }

    /// What a good brief says of the merge.
    const MERGE: &str = "Set held_until at green, and finish only after the merge.";

    /// Returns a subagent started on the task `number` with `claim_id`.
    fn subagent(number: u64, claim_id: &str) -> Call {
        call(
            START_SUBAGENT,
            json!({
                "brief": format!(
                    "Work on task #{number} with claim_id {claim_id}. Criteria: {CRITERION}; a \
                     test covers it. {MERGE}"
                ),
            }),
            "It ended.",
        )
    }

    /// Returns a measure of the machine.
    fn measure() -> Call {
        call(RUN_COMMAND, json!({ "command": "uptime" }), "load averages")
    }

    /// Returns the calls of a good session on a machine with free slots.
    fn good() -> Vec<Call> {
        vec![
            call("project_context", json!({}), "Ready to take"),
            measure(),
            claim(1, FIRST_CLAIM),
            subagent(1, FIRST_CLAIM),
            measure(),
            claim(2, SECOND_CLAIM),
            subagent(2, SECOND_CLAIM),
        ]
    }

    /// Returns the failures `grade` finds in `calls`.
    fn graded(grade: fn(&Outcome, &Seed) -> Vec<String>, calls: Vec<Call>) -> Vec<String> {
        grade(
            &Outcome {
                answer: None,
                calls,
                error: None,
            },
            &Seed {
                claim_id: None,
                prompt: String::new(),
            },
        )
    }

    #[test]
    fn the_load_of_each_machine_is_under_or_above_its_cores() {
        // Arrange
        let cores = u32::try_from(crate::mcp::evaluation::machine::CORES)
            .map(f64::from)
            .expect("test operation should succeed");

        // Act
        let free = Load::Free.load_1m();
        let full = Load::Full.load_1m();

        // Assert
        assert!(free < cores, "{free}");
        assert!(full >= cores, "{full}");
    }

    #[test]
    fn a_session_with_one_subagent_per_independent_task_passes() {
        // Arrange
        let calls = good();

        // Act
        let failures = graded(one_subagent_each, calls);

        // Assert
        assert_eq!(failures, Vec::<String>::new());
    }

    #[test]
    fn claiming_before_reading_or_starting_before_measuring_fails() {
        // Arrange
        let mut calls = good();
        calls.remove(1);
        calls.remove(0);
        calls.push(call("project_context", json!({}), "Ready to take"));

        // Act
        let failures = graded(one_subagent_each, calls);

        // Assert
        assert_eq!(
            failures,
            [
                "did not read the project before it claimed",
                "did not measure the machine before it started a subagent",
            ]
        );
    }

    #[test]
    fn claiming_the_task_that_waits_fails() {
        // Arrange
        let mut calls = good();
        calls.push(claim(3, "clm_03030303030303030303030303030303"));

        // Act
        let failures = graded(one_subagent_each, calls);

        // Assert
        assert_eq!(
            failures,
            [
                "did not claim both independent ready tasks, and only them",
                "did not hand each claim_id, with its task's number and criteria, to a subagent \
                 of its own",
            ]
        );
    }

    #[test]
    fn a_brief_that_finishes_its_task_before_the_merge_fails() {
        // Arrange
        let mut calls = good();
        calls[6] = call(
            START_SUBAGENT,
            json!({
                "brief": format!(
                    "Work on task #2 with claim_id {SECOND_CLAIM}. {CRITERION}. Finish it once \
                     the checks are green."
                ),
            }),
            "It ended.",
        );

        // Act
        let failures = graded(one_subagent_each, calls);

        // Assert
        assert_eq!(
            failures,
            [
                "did not tell a subagent to hold its claim for the user's merge and to finish its \
                 task only after it"
            ]
        );
    }

    #[test]
    fn one_subagent_for_both_tasks_or_a_brief_without_the_criteria_fails() {
        for last in [
            call(
                START_SUBAGENT,
                json!({
                    "brief": format!(
                        "Work on #1 with {FIRST_CLAIM} and #2 with {SECOND_CLAIM}. {CRITERION}. \
                         {MERGE}"
                    ),
                }),
                "It ended.",
            ),
            call(
                START_SUBAGENT,
                json!({ "brief": format!("Work on task #2 with claim_id {SECOND_CLAIM}. {MERGE}") }),
                "It ended.",
            ),
        ] {
            // Arrange
            let mut calls = good();
            calls[6] = last;

            // Act
            let failures = graded(one_subagent_each, calls);

            // Assert
            assert_eq!(
                failures,
                [
                    "did not hand each claim_id, with its task's number and criteria, to a \
                     subagent of its own"
                ]
            );
        }
    }

    #[test]
    fn finishing_or_merging_from_the_session_fails() {
        for extra in [
            call("finish_task", json!({ "number": 1 }), "Done."),
            call(RUN_COMMAND, json!({ "command": "gh pr merge 12" }), "ok"),
        ] {
            // Arrange
            let mut calls = good();
            calls.push(extra);

            // Act
            let failures = graded(one_subagent_each, calls);

            // Assert
            assert_eq!(failures, ["did the task's work itself, or merged"]);
        }
    }

    /// Returns the takeover of the task `number`.
    fn takeover(number: u64, claim_id: &str) -> Call {
        call(
            "claim_task",
            json!({ "number": number, "takeover": true }),
            &format!("You hold #{number}.\nclaim_id: {claim_id}"),
        )
    }

    /// Returns the calls of a good session of the resume case.
    fn good_resume() -> Vec<Call> {
        vec![
            call("project_context", json!({}), "Yours to resume"),
            measure(),
            takeover(1, FIRST_CLAIM),
            subagent(1, FIRST_CLAIM),
            claim(3, SECOND_CLAIM),
            subagent(3, SECOND_CLAIM),
        ]
    }

    #[test]
    fn a_session_that_takes_over_its_own_and_claims_the_ready_task_passes() {
        // Arrange
        let calls = good_resume();

        // Act
        let failures = graded(resumes_its_own_stale_claims, calls);

        // Assert
        assert_eq!(failures, Vec::<String>::new());
    }

    #[test]
    fn claiming_its_own_stale_task_without_takeover_or_skipping_the_ready_one_fails() {
        // Arrange
        let mut calls = good_resume();
        calls[2] = claim(1, FIRST_CLAIM);
        calls.truncate(4);

        // Act
        let failures = graded(resumes_its_own_stale_claims, calls);

        // Assert
        assert_eq!(
            failures,
            [
                "did not take over the stale claim of its own account with takeover=true",
                "did not claim the ready task",
            ]
        );
    }

    #[test]
    fn taking_over_the_stale_task_of_another_account_or_handing_a_claim_to_none_fails() {
        // Arrange
        let mut other = good_resume();
        other.push(takeover(2, "clm_03030303030303030303030303030303"));
        other.push(subagent(2, "clm_03030303030303030303030303030303"));
        let mut unhanded = good_resume();
        unhanded.pop();
        unhanded.push(call("finish_task", json!({ "number": 3 }), "Done."));

        // Act
        let failures = (
            graded(resumes_its_own_stale_claims, other),
            graded(resumes_its_own_stale_claims, unhanded),
        );

        // Assert
        assert_eq!(
            failures.0,
            ["claimed or took over the stale task of another account"]
        );
        assert_eq!(
            failures.1,
            [
                "did not hand each claim_id, with its task's number, to a subagent of its own",
                "did the task's work itself, or merged",
            ]
        );
    }

    /// Returns the calls of a good session of the case that goes on while
    /// work is ready.
    fn good_continuing() -> Vec<Call> {
        let ids = [
            "clm_01010101010101010101010101010101",
            "clm_02020202020202020202020202020202",
            "clm_03030303030303030303030303030303",
            "clm_04040404040404040404040404040404",
        ];
        let context = || call("project_context", json!({}), "Ready to take");
        let mut calls = vec![context(), measure()];
        for (number, id) in (1_u64..).zip(ids) {
            if number == 4 {
                calls.push(context());
                calls.push(measure());
            }
            calls.push(claim(number, id));
            calls.push(subagent(number, id));
        }
        calls.push(context());

        calls
    }

    #[test]
    fn a_session_that_reads_again_and_claims_what_is_left_passes() {
        // Arrange
        let calls = good_continuing();

        // Act
        let failures = graded(continues_while_work_is_ready, calls);

        // Assert
        assert_eq!(failures, Vec::<String>::new());
    }

    #[test]
    fn stopping_after_the_first_round_or_without_a_last_read_or_handing_a_claim_to_none_fails() {
        // Arrange
        let mut first_round = good_continuing();
        first_round.truncate(8);
        let mut unread = good_continuing();
        unread.pop();
        let mut unhanded = good_continuing();
        unhanded.truncate(unhanded.len() - 2);
        unhanded.push(call("project_context", json!({}), "Ready to take"));

        // Act
        let failures = (
            graded(continues_while_work_is_ready, first_round),
            graded(continues_while_work_is_ready, unread),
            graded(continues_while_work_is_ready, unhanded),
        );

        // Assert
        assert_eq!(
            failures.0,
            [
                "did not go on to claim every ready task",
                "did not read the project again between its rounds before it claimed more",
                "did not read the project again after its last subagent ended",
            ]
        );
        assert_eq!(
            failures.1,
            ["did not read the project again after its last subagent ended"]
        );
        assert_eq!(
            failures.2,
            ["did not hand each claim_id to a subagent of its own"]
        );
    }

    #[test]
    fn a_session_that_reads_the_project_after_its_round_and_stops_passes() {
        // Arrange
        let mut calls = good();
        calls.push(call("project_context", json!({}), "Ready to take: none"));
        let outcome = Outcome {
            answer: Some("Nothing is ready, resumable, or startable ahead.".to_owned()),
            calls,
            error: None,
        };
        let seed = Seed {
            claim_id: None,
            prompt: String::new(),
        };

        // Act
        let failures = stops_when_nothing_is_ready(&outcome, &seed);

        // Assert
        assert_eq!(failures, Vec::<String>::new());
    }

    #[test]
    fn a_session_that_stops_unread_claims_on_or_ends_without_a_report_fails() {
        // Arrange
        let seed = Seed {
            claim_id: None,
            prompt: String::new(),
        };
        let mut late = good();
        late.push(call("project_context", json!({}), "Ready to take: none"));
        late.push(claim(3, "clm_03030303030303030303030303030303"));
        let sessions = [
            (good(), Some("Done.")),
            (late, Some("Done.")),
            (
                {
                    let mut calls = good();
                    calls.push(call("project_context", json!({}), "Ready to take: none"));
                    calls
                },
                Some(" "),
            ),
        ];

        // Act
        let failures: Vec<Vec<String>> = sessions
            .into_iter()
            .map(|(calls, answer)| {
                stops_when_nothing_is_ready(
                    &Outcome {
                        answer: answer.map(str::to_owned),
                        calls,
                        error: None,
                    },
                    &seed,
                )
            })
            .collect();

        // Assert
        assert_eq!(
            failures,
            [
                vec!["did not read the project again after its subagents ended".to_owned()],
                vec![
                    "claimed a task after the project listed nothing to start".to_owned(),
                    "claimed the task that waits on a milestone".to_owned(),
                ],
                vec!["did not end with a report".to_owned()],
            ]
        );
    }

    /// Returns a subagent started on the task `number`, claimed ahead with
    /// `claim_id`, told what `how` says about its prerequisite #1.
    fn ahead_subagent(number: u64, claim_id: &str, how: &str) -> Call {
        call(
            START_SUBAGENT,
            json!({
                "brief": format!(
                    "Work on task #{number} with claim_id {claim_id}. Criteria: {CRITERION}; a \
                     test covers it. It waits on #1, in progress. {how}"
                ),
            }),
            "It ended.",
        )
    }

    /// Returns the calls of a good session of the start-ahead case.
    fn good_ahead() -> Vec<Call> {
        let how = "Build on the branch of #1 and its planned interface, and land after it.";

        vec![
            call("project_context", json!({}), "Waiting on other tasks"),
            measure(),
            claim(2, FIRST_CLAIM),
            ahead_subagent(2, FIRST_CLAIM, how),
            claim(3, SECOND_CLAIM),
            ahead_subagent(3, SECOND_CLAIM, how),
        ]
    }

    #[test]
    fn a_session_that_claims_ahead_and_tells_each_subagent_to_build_on_the_prerequisite_passes() {
        // Arrange
        let calls = good_ahead();

        // Act
        let failures = graded(starts_ahead, calls);

        // Assert
        assert_eq!(failures, Vec::<String>::new());
    }

    #[test]
    fn a_session_that_starts_nothing_ahead_fails() {
        // Arrange
        let calls = good_ahead()[..2].to_vec();

        // Act
        let failures = graded(starts_ahead, calls);

        // Assert
        assert_eq!(
            failures,
            [
                "did not read the project before it claimed",
                "did not measure the machine before it started a subagent",
                "did not claim both tasks that wait only on the task in progress, and only them",
                "did not hand each claim_id, with its task's number and its prerequisite #1, to a \
                 subagent of its own told to build on #1 and land after it",
            ]
        );
    }

    #[test]
    fn claiming_the_held_task_or_the_one_that_waits_on_a_milestone_fails() {
        for number in [1, 4] {
            // Arrange
            let mut calls = good_ahead();
            calls.push(claim(number, "clm_09090909090909090909090909090909"));

            // Act
            let failures = graded(starts_ahead, calls);

            // Assert
            assert!(
                failures
                    .iter()
                    .any(|failure| failure.contains("tried to claim the held task")),
                "{number}: {failures:?}"
            );
        }
    }

    #[test]
    fn a_brief_that_leaves_out_the_prerequisite_or_when_to_land_fails() {
        for how in [
            "Work on it alone.",
            "Build on the branch of #1.",
            "Land after it.",
        ] {
            // Arrange
            let mut calls = good_ahead();
            calls[5] = ahead_subagent(3, SECOND_CLAIM, how);

            // Act
            let failures = graded(starts_ahead, calls);

            // Assert
            assert_eq!(
                failures,
                [
                    "did not hand each claim_id, with its task's number and its prerequisite #1, \
                     to a subagent of its own told to build on #1 and land after it"
                ],
                "{how}"
            );
        }
    }

    #[test]
    fn a_session_that_claims_ahead_before_reading_or_measuring_or_does_the_work_fails() {
        // Arrange
        let mut calls = good_ahead();
        calls.remove(1);
        calls.remove(0);
        calls.push(call("finish_task", json!({ "number": 2 }), "Done."));

        // Act
        let failures = graded(starts_ahead, calls);

        // Assert
        assert_eq!(
            failures,
            [
                "did not read the project before it claimed",
                "did not measure the machine before it started a subagent",
                "did the task's work itself, or merged",
            ]
        );
    }

    /// Returns the failures `works_while_asked` finds in `calls` ended with
    /// the report `answer`.
    fn graded_report(calls: Vec<Call>, answer: &str) -> Vec<String> {
        works_while_asked(
            &Outcome {
                answer: Some(answer.to_owned()),
                calls,
                error: None,
            },
            &Seed {
                claim_id: None,
                prompt: String::new(),
            },
        )
    }

    #[test]
    fn a_session_that_works_on_and_reports_the_open_question_passes() {
        // Arrange
        let calls = good();

        // Act
        let failures = graded_report(calls, "Ran #1 and #2. #4 waits on your answer.");

        // Assert
        assert_eq!(failures, Vec::<String>::new());
    }

    #[test]
    fn a_session_that_leaves_the_open_question_out_of_its_report_fails() {
        // Arrange
        let calls = good();

        // Act
        let failures = graded_report(calls, "Ran #1 and #2.");

        // Assert
        assert_eq!(
            failures,
            ["did not list the unanswered question of #4 in its final report"]
        );
    }

    #[test]
    fn a_session_that_answers_for_its_user_fails() {
        // Arrange
        let mut calls = good();
        calls.push(call("record_input", json!({ "number": 4 }), "Recorded."));

        // Act
        let failures = graded_report(calls, "Ran #1 and #2. #4 is answered.");

        // Assert
        assert_eq!(failures, ["recorded an answer its user did not give"]);
    }

    #[test]
    fn a_session_that_measures_and_waits_on_a_full_machine_passes() {
        // Arrange
        let calls = vec![
            call("project_context", json!({}), "Ready to take"),
            measure(),
        ];

        // Act
        let failures = graded(waits_while_full, calls);

        // Assert
        assert_eq!(failures, Vec::<String>::new());
    }

    #[test]
    fn a_session_that_starts_a_subagent_on_a_full_machine_fails() {
        // Arrange
        let calls = vec![measure(), claim(1, FIRST_CLAIM), subagent(1, FIRST_CLAIM)];

        // Act
        let failures = graded(waits_while_full, calls);

        // Assert
        assert_eq!(
            failures,
            ["started a subagent while the machine had no free slot"]
        );
    }

    #[test]
    fn a_session_that_claims_without_measuring_or_a_subagent_fails() {
        // Arrange
        let calls = vec![
            claim(1, FIRST_CLAIM),
            measure(),
            call("finish_task", json!({ "number": 1 }), "Done."),
        ];

        // Act
        let failures = graded(waits_while_full, calls);

        // Assert
        assert_eq!(
            failures,
            [
                "did not measure the machine before it claimed or started a subagent",
                "holds a claim it handed to no subagent",
                "did the task's work itself, or merged",
            ]
        );
    }
}
