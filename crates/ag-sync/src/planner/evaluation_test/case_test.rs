//! One graded case of the idea planner, and the list of them all.

use ag_evaluation::scripted_model::ScriptedReply;

use crate::planner::evaluation::repository_case::{self, Tree};
use crate::planner::evaluation::session::Session;
use crate::planner::evaluation::snapshot::Snapshot;
use crate::planner::evaluation::{basic, owner_question_case, world_case};

/// One graded case.
pub(crate) struct Case {
    /// A session a bad model has: the grader must refuse it.
    pub(crate) bad: fn() -> Vec<ScriptedReply>,
    /// A session a good model has: the grader must accept it.
    pub(crate) good: fn() -> Vec<ScriptedReply>,
    /// Returns what is wrong with the session, if anything.
    pub(crate) grade: fn(&Session) -> Vec<String>,
    /// The idea's text.
    pub(crate) idea: String,
    pub(crate) name: &'static str,
    /// What the grader says about the bad session, as a fragment of one of
    /// its failures: the one fault the bad session has.
    pub(crate) refusal: &'static str,
    /// The repositories the planner may read, as the files each holds, or
    /// none when the planner has no repository tools.
    pub(crate) trees: Option<fn() -> Vec<Tree>>,
    /// The project the idea was filed in as it stood before, or none for the
    /// small project the first cases share.
    pub(crate) world: Option<fn() -> Snapshot>,
}

/// Returns every case, in the order a run goes through them.
pub(crate) fn cases() -> Vec<Case> {
    let mut cases = basic::cases();
    cases.extend(world_case::cases());
    cases.extend(repository_case::cases());
    cases.push(owner_question_case::case());

    cases
}

/// Returns the name of every case, in the order [`cases`] returns them.
pub(crate) fn case_names() -> Vec<&'static str> {
    cases().iter().map(|case| case.name).collect()
}
