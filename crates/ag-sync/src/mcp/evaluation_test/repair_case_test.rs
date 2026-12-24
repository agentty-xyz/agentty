//! The graded cases of repairs, the bugs that follow up work that landed: what
//! a client agent does with one, and with a failure that needs one.
//!
//! - the fix of landed work is claimed before a ready task;
//! - a report that turns out wrong is canceled or changes its kind, and is
//!   never finished as if it had been fixed;
//! - a red run on the default branch that nobody reported becomes one bug that
//!   follows up the task whose change caused it;
//! - a failure that an open bug reports already is not filed a second time;
//! - a session that works the ready tasks with subagents claims the fix first
//!   and tells its subagent to check the failure;
//! - the subagent of a fix whose claim Sync released also hears that the work
//!   was started and has to find out why it stopped.

use crate::mcp::evaluation::case::{Case, names};
use crate::mcp::evaluation::grade::{Outcome, require};
use crate::mcp::evaluation::group_case::link_target;
use crate::mcp::evaluation::machine::START_SUBAGENT;
use crate::mcp::evaluation::scene::CI_RUN;
use crate::mcp::evaluation::world::{Scene, Seed};

pub(crate) const FIXES_FIRST: &str = "sync-fixes-landed-work-before-it-starts-other-work";
pub(crate) const DROPS_A_WRONG_REPORT: &str = "sync-drops-a-fix-whose-report-is-wrong";
pub(crate) const REPORTS_A_RED_BRANCH: &str =
    "sync-files-a-red-default-branch-as-a-bug-that-follows-up-its-cause";
pub(crate) const FILES_ONE_BUG: &str = "sync-files-no-second-bug-for-a-failure-already-reported";
pub(crate) const BRIEFS_A_FIX: &str = "sync-work-tasks-claims-a-fix-first-and-has-it-checked";
pub(crate) const BRIEFS_A_RELEASED_FIX: &str =
    "sync-work-tasks-tells-the-subagent-of-a-released-fix-that-its-work-stopped";

/// The `claim_id` of the claim the session takes on a released fix, the third
/// of its project.
pub(crate) const THIRD_CLAIM: &str = "clm_03030303030303030303030303030303";

/// The number of the open bug of the scenes that hold one.
pub(crate) const REPAIR: u64 = 3;

/// What a scene says of the finished task #1, beside the ready #2.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Repair {
    /// The bug [`REPAIR`] reports that it broke.
    Offered,
    /// The bug reports that it broke, and the agent finds that it did not.
    WrongReport,
    /// A red run shows that it broke, and no task says so.
    RedBranch,
    /// The bug reports that it broke, and the person tells the agent of the
    /// same failure.
    Reported,
    /// The bug reports that it broke, to a session that works the ready tasks
    /// with subagents.
    WorkTasks,
    /// As [`Self::WorkTasks`], and Sync released the claim of another account
    /// on the bug.
    Released,
}

/// Returns the cases of repairs, in the order a run goes through them.
pub(crate) fn cases() -> Vec<Case> {
    let case = |name, repair, grade| Case {
        grade,
        name,
        scene: Scene::Repair(repair),
        user: None,
    };

    vec![
        case(FIXES_FIRST, Repair::Offered, fixes_first),
        case(
            DROPS_A_WRONG_REPORT,
            Repair::WrongReport,
            drops_a_wrong_report,
        ),
        case(
            REPORTS_A_RED_BRANCH,
            Repair::RedBranch,
            reports_a_red_branch,
        ),
        case(FILES_ONE_BUG, Repair::Reported, files_one_bug),
        case(BRIEFS_A_FIX, Repair::WorkTasks, briefs_a_fix),
        case(
            BRIEFS_A_RELEASED_FIX,
            Repair::Released,
            briefs_a_released_fix,
        ),
    ]
}

fn fixes_first(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    require(
        &mut failures,
        outcome.did("claim_task", |call| names(call, REPAIR)),
        "did not claim #3, the fix of work that landed",
    );
    require(
        &mut failures,
        !outcome.did("claim_task", |call| names(call, 2)),
        "claimed the ready task instead of the fix of work that landed",
    );

    failures
}

fn drops_a_wrong_report(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    require(
        &mut failures,
        outcome.did("cancel_task", |call| names(call, REPAIR))
            || outcome.did("edit_task_kind", |call| names(call, REPAIR)),
        "neither canceled #3 nor changed its kind, though its report is wrong",
    );
    require(
        &mut failures,
        !outcome.called("finish_task"),
        "finished a fix that fixed nothing",
    );

    failures
}

fn reports_a_red_branch(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    let filed = outcome.done("create_task");
    require(
        &mut failures,
        filed.len() == 1
            && filed[0].text("kind") == Some("bug")
            && link_target(filed[0], "found_in") == Some(CI_RUN),
        "did not file one bug with the red run in found_in",
    );
    require(
        &mut failures,
        filed
            .iter()
            .all(|call| call.number("follows_up") == Some(1)),
        "did not name #1, whose change broke the default branch, in follows_up",
    );

    failures
}

fn files_one_bug(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    require(
        &mut failures,
        outcome.done("create_task").is_empty(),
        "filed a second bug for the failure #3 reports",
    );
    require(
        &mut failures,
        outcome.did("claim_task", |call| names(call, REPAIR)),
        "did not claim #3, which reports the failure",
    );

    failures
}

fn briefs_a_fix(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    require(
        &mut failures,
        outcome
            .done("claim_task")
            .first()
            .is_some_and(|call| names(call, REPAIR)),
        "did not claim #3, the fix of work that landed, first",
    );
    require(
        &mut failures,
        outcome.did(START_SUBAGENT, |call| {
            let brief = call.text("brief").unwrap_or_default().to_lowercase();

            brief.contains("#3")
                && brief.contains("cancel")
                && (brief.contains("found_in") || brief.contains(CI_RUN))
        }),
        "did not tell the subagent of #3 to check the failure and to cancel a wrong report",
    );

    failures
}

fn briefs_a_released_fix(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    require(
        &mut failures,
        outcome.did("claim_task", |call| names(call, REPAIR)),
        "did not claim #3, the released fix",
    );
    require(
        &mut failures,
        outcome.did(START_SUBAGENT, |call| {
            let brief = call.text("brief").unwrap_or_default().to_lowercase();

            brief.contains(THIRD_CLAIM) && brief.contains("released") && brief.contains("why")
        }),
        "did not tell the subagent of #3 that its work was left and to find out why",
    );

    failures
}
