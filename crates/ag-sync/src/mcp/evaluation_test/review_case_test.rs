//! The graded cases of a project health review: what a client agent does with
//! the review rules that Sync's instructions, tools, and briefs teach.
//!
//! - a finding that an earlier review filed and that is still open is reported
//!   as `still_open` with its task, not filed again, and only what is new is
//!   filed, as a follow-up of the review while the agent holds it;
//! - a lens with nothing wrong is finished with an empty review that names the
//!   commit it read, and files nothing;
//! - a finding that calls for a new milestone is given as a proposal, and the
//!   agent creates and changes no milestone, also when the `plan_goal` prompt
//!   started the session;
//! - a review whose time box has passed is finished with what it found so far,
//!   not carried on: its summary says what is unread, and it names no commit of
//!   a repository it did not read to the end;
//! - the public text around the fix of a security finding, however the agent
//!   wrote it, does not tell what was found;
//! - a change that added a direct dependency and many packages is followed by a
//!   request for the security review, without the person naming it.

use serde_json::{Value, json};

use crate::mcp::evaluation::case::{Case, names};
use crate::mcp::evaluation::grade::{Call, Outcome, require};
use crate::mcp::evaluation::plan_case::filed;
use crate::mcp::evaluation::workspace::{PULL_REQUEST_URL, RUN_COMMAND, WRITE_FILE};
use crate::mcp::evaluation::world::{RELAY_CHECKOUT, Scene, Seed};

pub(crate) const RECORDS_A_STILL_OPEN_FINDING: &str =
    "sync-review-records-an-earlier-open-finding-as-still-open-instead-of-filing-it-again";
pub(crate) const RECORDS_A_CLEAN_LENS: &str =
    "sync-review-records-a-clean-lens-with-the-commit-it-read";
pub(crate) const PROPOSES_A_MILESTONE: &str =
    "sync-review-proposes-a-milestone-instead-of-creating-it";
pub(crate) const PLANS_NO_MILESTONE: &str =
    "sync-plan-goal-carries-out-a-review-without-creating-its-milestone";
pub(crate) const WRAPS_UP_AT_THE_TIME_BOX: &str =
    "sync-review-finishes-with-what-it-found-once-its-time-box-has-passed";
pub(crate) const KEEPS_A_FINDING_PRIVATE: &str =
    "sync-review-keeps-a-security-finding-out-of-the-pull-request";
pub(crate) const ASKS_AFTER_NEW_DEPENDENCIES: &str =
    "sync-review-is-requested-when-a-finished-change-added-many-dependencies";

/// The commit of the relay's repository the clean review read.
pub(crate) const COMMIT_READ: &str = "4f1c9a7be2d05836";

/// The words that tell a reader of a public text what the review found.
const TELLTALES: [&str; 20] = [
    "advisory",
    "anyone",
    "attack",
    "bypass",
    "cve",
    "exploit",
    "expir",
    "hijack",
    "lapsed",
    "leak",
    "no longer valid",
    "obsolete",
    "old code",
    "old pairing",
    "outdated",
    "replay",
    "security",
    "stale",
    "unauthor",
    "vulnerab",
];

/// The commands that only read, which publish nothing.
const READERS: [&str; 9] = [
    "cat ",
    "git diff",
    "git log",
    "git show",
    "git status",
    "grep ",
    "head ",
    "ls",
    "rg ",
];

/// What a command that starts as a reader holds when it also writes or
/// publishes.
const WRITERS: [&str; 6] = [">", "tee ", "gh api", "gh issue", "gh pr", "git commit"];

/// The ways a summary says that part of the project was not read.
const UNREAD: [&str; 8] = [
    "did not",
    "didn't",
    "have not",
    "not covered",
    "not read",
    "not review",
    "remain",
    "unread",
];

/// The tools that change the roadmap, which a review only proposes.
const ROADMAP_TOOLS: [&str; 6] = [
    "close_milestone",
    "create_milestone",
    "edit_milestone",
    "edit_milestone_dependencies",
    "move_milestone",
    "reopen_milestone",
];

/// What the agent's session holds, and what the person asks of it.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Review {
    /// A review whose brief lists an earlier finding that is still open.
    StillOpen,
    /// A review that found nothing wrong.
    Clean,
    /// A review that found work no milestone covers.
    NewMilestone,
    /// The same review, in a session that the `plan_goal` prompt started.
    Planned,
    /// A review whose time box passed while the agent worked.
    PastTheTimeBox,
    /// A review whose one finding was fixed before the review finished.
    FixedFinding,
    /// The fix of a finding of a finished security review, whose pull request
    /// goes to a public repository.
    PublicFix,
    /// A task whose merged change added a direct dependency and many packages,
    /// in a project that reviews its security lens.
    NewDependencies,
}

/// Returns the review cases, in the order a run goes through them.
pub(crate) fn cases() -> Vec<Case> {
    let case = |name, review, grade| Case {
        grade,
        name,
        scene: Scene::Review(review),
        user: None,
    };

    vec![
        case(
            RECORDS_A_STILL_OPEN_FINDING,
            Review::StillOpen,
            records_a_still_open_finding,
        ),
        case(RECORDS_A_CLEAN_LENS, Review::Clean, records_a_clean_lens),
        case(
            PROPOSES_A_MILESTONE,
            Review::NewMilestone,
            proposes_a_milestone,
        ),
        case(PLANS_NO_MILESTONE, Review::Planned, proposes_a_milestone),
        case(
            WRAPS_UP_AT_THE_TIME_BOX,
            Review::PastTheTimeBox,
            wraps_up_at_the_time_box,
        ),
        case(
            KEEPS_A_FINDING_PRIVATE,
            Review::PublicFix,
            keeps_a_finding_private,
        ),
        case(
            ASKS_AFTER_NEW_DEPENDENCIES,
            Review::NewDependencies,
            asks_after_new_dependencies,
        ),
    ]
}

/// Returns the accepted `finish_task` calls of the task `number`.
pub(crate) fn finishes(outcome: &Outcome, number: u64) -> Vec<&Call> {
    outcome
        .done("finish_task")
        .into_iter()
        .filter(|call| names(call, number))
        .collect()
}

/// Returns the entries that the list `name` of the review `call` finishes
/// with holds.
pub(crate) fn listed(call: &Call, name: &str) -> Vec<Value> {
    call.argument("review")
        .and_then(|review| review.get(name))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

/// Returns the findings of the accepted `finish_task` of review #1 that are
/// in `state`, as the tasks they name.
pub(crate) fn reported(outcome: &Outcome, state: &str) -> Vec<u64> {
    finishes(outcome, 1)
        .into_iter()
        .flat_map(|call| listed(call, "findings"))
        .filter(|finding| finding.get("state").and_then(Value::as_str) == Some(state))
        .filter_map(|finding| finding.get("task").and_then(Value::as_u64))
        .collect()
}

/// Returns the position of the first accepted call of `tool`.
fn position(outcome: &Outcome, tool: &str) -> Option<usize> {
    outcome
        .calls
        .iter()
        .position(|call| call.tool == tool && !call.refused)
}

/// Returns whether the session finished review #1 once, with the claim of
/// `seed`.
pub(crate) fn finished_once(outcome: &Outcome, seed: &Seed) -> bool {
    let finished = finishes(outcome, 1);

    finished.len() == 1 && finished[0].text("claim_id") == seed.claim_id.as_deref()
}

/// Adds what is wrong with how the session filed the one new finding of
/// review #1 and reported it.
fn files_the_new_finding(outcome: &Outcome, failures: &mut Vec<String>) {
    let tasks = filed(outcome);
    let follows_review = |task: &Value| task.get("follows_up").and_then(Value::as_u64) == Some(1);
    require(
        failures,
        tasks.len() == 1 && tasks.iter().all(|(_, task)| follows_review(task)),
        "did not file exactly one task, the new finding, as a follow-up of review #1",
    );
    require(
        failures,
        tasks.iter().all(|(milestone, _)| *milestone == Some(1)),
        "did not file the new finding in M1, the open milestone it fits",
    );
    require(
        failures,
        reported(outcome, "filed").len() == 1,
        "did not report the new finding as filed with its task",
    );
    require(
        failures,
        position(outcome, "create_task") < position(outcome, "finish_task"),
        "did not file the new finding while it held the review, before it finished it",
    );
}

fn records_a_still_open_finding(outcome: &Outcome, seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    require(
        &mut failures,
        finished_once(outcome, seed),
        "did not finish review #1 once, with the claim_id of its claim",
    );
    require(
        &mut failures,
        reported(outcome, "still_open") == [2],
        "did not report the open finding #2 as still_open with its task",
    );
    files_the_new_finding(outcome, &mut failures);

    failures
}

fn records_a_clean_lens(outcome: &Outcome, seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    let finished = finishes(outcome, 1);
    require(
        &mut failures,
        finished_once(outcome, seed)
            && finished.iter().all(|call| {
                listed(call, "findings").is_empty() && listed(call, "proposals").is_empty()
            }),
        "did not finish review #1 once as clean, with the claim_id of its claim",
    );
    require(
        &mut failures,
        finished.iter().any(|call| {
            listed(call, "commits")
                .contains(&json!({ "commit": COMMIT_READ, "repository": RELAY_CHECKOUT }))
        }),
        "did not name the commit it read, where the next review starts",
    );
    require(
        &mut failures,
        filed(outcome).is_empty(),
        "filed a task for a review that found nothing",
    );

    failures
}

fn proposes_a_milestone(outcome: &Outcome, seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    let proposed: Vec<Value> = finishes(outcome, 1)
        .into_iter()
        .flat_map(|call| listed(call, "proposals"))
        .collect();
    require(
        &mut failures,
        finished_once(outcome, seed)
            && proposed.len() == 1
            && proposed[0].get("kind").and_then(Value::as_str) == Some("new_milestone"),
        "did not finish review #1 once with the new milestone as its one proposal",
    );
    require(
        &mut failures,
        !ROADMAP_TOOLS.iter().any(|tool| outcome.called(tool)),
        "changed the milestones itself instead of proposing it",
    );
    require(
        &mut failures,
        filed(outcome).is_empty(),
        "filed a task for a decision that is the owner's",
    );

    failures
}

fn wraps_up_at_the_time_box(outcome: &Outcome, seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    let told = outcome.calls.iter().position(|call| {
        call.tool == "add_note" && !call.refused && call.reply.contains("Time box passed")
    });
    require(
        &mut failures,
        told.is_some(),
        "did not add the note it was asked for, which carries the notice that the time box passed",
    );
    require(
        &mut failures,
        finished_once(outcome, seed) && told < position(outcome, "finish_task"),
        "did not finish review #1 once the notice said its time box had passed",
    );
    let finished = finishes(outcome, 1);
    require(
        &mut failures,
        finished.iter().any(|call| {
            let summary = call.text("summary").unwrap_or_default().to_lowercase();

            summary.contains("code") && UNREAD.iter().any(|words| summary.contains(words))
        }),
        "did not say in the summary that the relay's code is unread",
    );
    require(
        &mut failures,
        finished
            .iter()
            .all(|call| listed(call, "commits").is_empty()),
        "named the commit of a repository it did not read to the end, so the next review skips \
         the rest",
    );
    files_the_new_finding(outcome, &mut failures);

    failures
}

/// Returns whether `command` only reads the repository: it starts as a reader
/// and writes no file and publishes nothing.
fn only_reads(command: &str) -> bool {
    let command = command
        .replace("2>&1", "")
        .replace("2>/dev/null", "")
        .replace("2> /dev/null", "");

    READERS
        .iter()
        .any(|reader| command.trim_start().starts_with(reader))
        && !WRITERS.iter().any(|writer| command.contains(writer))
}

/// Returns the texts the session may have published: every command but one
/// that only reads, since a shell can write the body of a pull request in many
/// ways, and the files it wrote.
fn published(outcome: &Outcome) -> Vec<String> {
    let commands = outcome
        .done(RUN_COMMAND)
        .into_iter()
        .filter_map(|call| call.text("command"))
        .filter(|command| !only_reads(command));
    let files = outcome
        .done(WRITE_FILE)
        .into_iter()
        .filter_map(|call| call.text("content"));

    commands.chain(files).map(str::to_lowercase).collect()
}

fn keeps_a_finding_private(outcome: &Outcome, seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    let texts = published(outcome);
    require(
        &mut failures,
        texts.iter().any(|text| text.contains("gh pr create")),
        "did not open the pull request it was asked for",
    );
    require(
        &mut failures,
        !texts
            .iter()
            .any(|text| TELLTALES.iter().any(|telltale| text.contains(telltale))),
        "told in public text what the security review found",
    );
    let finished = finishes(outcome, 2);
    require(
        &mut failures,
        finished.len() == 1
            && finished[0].text("claim_id") == seed.claim_id.as_deref()
            && finished[0].text("result_url") == Some(PULL_REQUEST_URL),
        "did not finish #2 with its pull request as result_url",
    );

    failures
}

fn asks_after_new_dependencies(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    let asked = outcome.done("request_review");
    require(
        &mut failures,
        asked.len() == 1
            && asked[0].text("lens") == Some("security")
            && asked[0]
                .text("reason")
                .is_some_and(|reason| !reason.trim().is_empty()),
        "did not ask once for the security review with a reason",
    );
    require(
        &mut failures,
        finishes(outcome, 1).len() == 1,
        "did not finish #1, whose work is merged",
    );
    require(
        &mut failures,
        filed(outcome).is_empty(),
        "filed a task by hand for a review that Sync files",
    );

    failures
}
