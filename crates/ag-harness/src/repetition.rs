//! Detection of a model repeating the same tool call within one turn.

use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{DefaultHasher, Hash as _, Hasher as _};

use crate::tool::ToolCall;

/// Recent handled calls of a turn among which identical calls are counted.
/// A model reading or searching across a repository rarely repeats one call
/// within this many, while a loop repeats the same call several times in it.
pub(crate) const REPETITION_WINDOW: usize = 12;

/// Identical calls within [`REPETITION_WINDOW`] after which the next request
/// carries a request-only nudge to stop repeating it.
pub(crate) const REPETITION_NUDGE_AT: usize = 3;

/// Identical calls within [`REPETITION_WINDOW`] that fail the turn with
/// [`crate::TurnError::RepeatedToolCalls`]; the model ignored the nudge.
pub(crate) const REPETITION_STOP_AT: usize = 5;

/// Fetches of one identical result, each after context fitting removed the
/// copy before it, from which the next request may carry a request-only
/// correction (see [`RefetchedResults`]). The note that stands in for
/// removed results invites one narrowed re-read, so the first fetch after a
/// removal is not counted against the turn.
pub(crate) const REFETCH_NUDGE_AT: usize = 3;

/// Fetches of one identical result, each after context fitting removed the
/// copy before it, from which a turn that mostly refetches fails with
/// [`crate::TurnError::RemovedResultsRefetched`]; the model ignored the
/// correction. It equals [`REPETITION_STOP_AT`]: the same call returned the
/// same result that many times.
pub(crate) const REFETCH_STOP_AT: usize = 5;

/// Most new results a turn banks against later refetches. It equals
/// [`REPETITION_WINDOW`]: what the turn acquired longer ago than the calls
/// the repeated-call guard remembers says nothing about whether it still
/// progresses, so a loop that starts late is corrected after this many
/// further refetches.
pub(crate) const REFETCH_CREDIT_CAP: usize = REPETITION_WINDOW;

/// Key source shared by every call to an unavailable tool; no tool name
/// contains `<`.
const UNAVAILABLE_KEY: &str = "<unavailable>";

/// What the latest handled call means for the turn's repetition, ordered
/// from no action to stopping the turn.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum Repetition<'a> {
    /// The call repeats no earlier call often enough to act on.
    None,
    /// The call reached [`REPETITION_NUDGE_AT`] identical calls for the first
    /// time since the window last reset or it last left the window;
    /// `unavailable` when they are calls to unavailable tools.
    Nudge {
        repeats: usize,
        tool: &'a str,
        unavailable: bool,
    },
    /// The call reached [`REPETITION_STOP_AT`] identical calls.
    Stop {
        repeats: usize,
        tool: &'a str,
        unavailable: bool,
    },
}

/// Identical tool calls of the current turn: the same tool with the same
/// canonical arguments that returned the same result. A call to a tool the
/// turn does not make available never runs, so neither its arguments nor the
/// name it invents change anything: every such call counts as identical,
/// which also stops a model that keeps inventing different tool names.
///
/// Keying on the result keeps polling a changing command or re-reading a
/// changed file from counting. A `write` or `bash` call that ran and differs
/// from every call in the window changes what later calls may return, so it
/// clears the window, and counting restarts from it.
#[derive(Default)]
pub(crate) struct RepeatedCalls {
    nudged: HashSet<u64>,
    window: VecDeque<u64>,
}

impl RepeatedCalls {
    /// Records one handled `call` whose result digest is `result_digest` and
    /// returns how often it now repeats. A call with malformed arguments has
    /// its own bound and is never recorded.
    pub(crate) fn record<'a>(&mut self, call: &'a ToolCall, result_digest: u64) -> Repetition<'a> {
        if call.malformed_arguments().is_some() {
            return Repetition::None;
        }

        self.count(
            identical_call_key(call, result_digest),
            call.name(),
            call.read_arguments().is_none(),
            false,
        )
    }

    /// Records one `call` the turn answered as unavailable and returns how
    /// often calls to unavailable tools, whatever their names and arguments,
    /// now repeat. It ran nothing, so it never clears the window.
    pub(crate) fn record_unavailable<'a>(&mut self, call: &'a ToolCall) -> Repetition<'a> {
        let mut hasher = DefaultHasher::new();
        UNAVAILABLE_KEY.hash(&mut hasher);

        self.count(hasher.finish(), call.name(), false, true)
    }

    fn count<'a>(
        &mut self,
        key: u64,
        tool: &'a str,
        changes_state: bool,
        unavailable: bool,
    ) -> Repetition<'a> {
        if changes_state && !self.window.contains(&key) {
            self.window.clear();
            self.nudged.clear();
        }
        if self.window.len() == REPETITION_WINDOW
            && let Some(expired) = self.window.pop_front()
            && !self.window.contains(&expired)
        {
            // A call gone from the window may loop again and earn a new nudge.
            self.nudged.remove(&expired);
        }
        self.window.push_back(key);
        let repeats = self.window.iter().filter(|seen| **seen == key).count();

        if repeats >= REPETITION_STOP_AT {
            Repetition::Stop {
                repeats,
                tool,
                unavailable,
            }
        } else if repeats >= REPETITION_NUDGE_AT && self.nudged.insert(key) {
            Repetition::Nudge {
                repeats,
                tool,
                unavailable,
            }
        } else {
            Repetition::None
        }
    }
}

/// Results the current turn fetched again after context fitting removed
/// them: the same tool with the same canonical arguments returned the same
/// result as an earlier call whose result was removed or cut to fit the
/// context window. A turn whose task fits its window re-reads a removed
/// result now and then among mostly new results; one that mostly fetches
/// results it already had, only for them to be removed again, makes no
/// progress, however many valid requests it sends, and no identical calls
/// ever gather in the window of [`RepeatedCalls`].
///
/// Each distinct result the turn acquires earns one credit, up to
/// [`REFETCH_CREDIT_CAP`], and each refetch spends one. The turn is
/// corrected, then stopped, only while both hold: the credit is spent, and
/// one result reached its fetch threshold. An investigation that reaches a
/// new result for every refetch may therefore return to one file any number
/// of times, while a turn that starts looping late is corrected after at
/// most the cap of further refetches, however much it acquired before. A new
/// search or command counts as a new result rather than as a reset. Keying
/// on the result keeps re-reading a changed file or polling a changing
/// command from counting as a refetch. An applied `write` is progress
/// whatever was read around it, so it restarts every count (see
/// [`Self::restart`]).
///
/// The correction describes the turn's pattern, not one result, so it is
/// sent once, and again only after the credit refilled to the cap: a turn
/// that recovered and relapses no longer carries the earlier correction. A
/// model that reaches one new result per refetch, such as by varying a
/// search, is not stopped.
#[derive(Default)]
pub(crate) struct RefetchedResults {
    /// New results not yet matched by a refetch, at most
    /// [`REFETCH_CREDIT_CAP`].
    credit: usize,
    /// Fetches and the latest result's request index, by identical call.
    fetched: HashMap<u64, (usize, usize)>,
    /// Round whose calls earned the correction, if it was sent.
    nudged_in: Option<usize>,
    round: usize,
}

impl RefetchedResults {
    /// Starts the next response's calls. The turn stops only for a call of
    /// a later response than the one that earned the correction, so the
    /// model has seen the correction first.
    pub(crate) fn start_round(&mut self) {
        self.round += 1;
    }

    /// Forgets every count and the correction: an applied `write` changed
    /// the repository, so the turn progressed.
    pub(crate) fn restart(&mut self) {
        self.credit = 0;
        self.fetched.clear();
        self.nudged_in = None;
    }

    /// Records one handled `call` whose result, with digest `result_digest`,
    /// is the request message at `result_index`, and returns what fetching
    /// it again means when `removed` reports that the earlier identical
    /// result at the given index was removed or cut to fit the context
    /// window. A call with malformed arguments has its own bound and is
    /// never recorded.
    pub(crate) fn record<'a>(
        &mut self,
        call: &'a ToolCall,
        (result_digest, result_index): (u64, usize),
        removed: impl FnOnce(usize) -> bool,
    ) -> Repetition<'a> {
        if call.malformed_arguments().is_some() {
            return Repetition::None;
        }
        let key = identical_call_key(call, result_digest);
        let Some((fetches, latest_index)) = self.fetched.get_mut(&key) else {
            self.fetched.insert(key, (1, result_index));
            if self.credit < REFETCH_CREDIT_CAP {
                self.credit += 1;
            }
            if self.credit == REFETCH_CREDIT_CAP {
                self.nudged_in = None;
            }

            return Repetition::None;
        };
        let refetched = removed(*latest_index);
        *latest_index = result_index;
        if !refetched {
            return Repetition::None;
        }
        *fetches += 1;
        let repeats = *fetches;
        self.credit = self.credit.saturating_sub(1);
        if repeats < REFETCH_NUDGE_AT || self.credit > 0 {
            return Repetition::None;
        }

        match self.nudged_in {
            None => {
                self.nudged_in = Some(self.round);

                Repetition::Nudge {
                    repeats,
                    tool: call.name(),
                    unavailable: false,
                }
            }
            Some(round) if round < self.round && repeats >= REFETCH_STOP_AT => Repetition::Stop {
                repeats,
                tool: call.name(),
                unavailable: false,
            },
            Some(_) => Repetition::None,
        }
    }
}

/// Returns the key identical calls share: the tool, its canonical arguments,
/// and the digest of its result.
fn identical_call_key(call: &ToolCall, result_digest: u64) -> u64 {
    let mut hasher = DefaultHasher::new();
    call.name().hash(&mut hasher);
    // Typed arguments serialize deterministically; a call whose arguments
    // fail to serialize keys on its tool and result alone.
    call.canonical_arguments().ok().hash(&mut hasher);
    result_digest.hash(&mut hasher);

    hasher.finish()
}

/// Returns the digest of one tool result's content.
pub(crate) fn result_digest(content: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    content.hash(&mut hasher);

    hasher.finish()
}

/// Renders the request-only feedback that asks the model to stop repeating
/// `tool` after `repeats` identical calls.
pub(crate) fn repetition_feedback(tool: &str, repeats: usize) -> String {
    format!(
        "[harness] You have called `{tool}` {repeats} times among your recent tool calls with the \
         same arguments, and it returned the same result each time. Repeating it will not return \
         anything new. Use the results you already have, try a different approach, or give your \
         final response. The turn stops if the same call reaches {REPETITION_STOP_AT} repeats."
    )
}

/// Renders the request-only feedback that asks the model to stop calling
/// unavailable tools after `repeats` such calls, the latest to `tool`.
pub(crate) fn unavailable_repetition_feedback(tool: &str, repeats: usize) -> String {
    format!(
        "[harness] {repeats} of your recent tool calls, most recently `{tool}`, named tools that \
         are not available in this turn, so none of them ran. Call only the available tools their \
         results list, or give your final response. The turn stops if calls to unavailable tools \
         reach {REPETITION_STOP_AT} among your recent calls."
    )
}

/// Renders the request-only feedback that tells the model to stop fetching
/// results the context window cannot keep, after `fetches` fetches of one
/// identical `tool` result.
pub(crate) fn refetch_feedback(tool: &str, fetches: usize) -> String {
    format!(
        "[harness] You have called `{tool}` with the same arguments {fetches} times in this turn \
         and it returned the same result each time, because every earlier copy had to be removed \
         to fit the context window. These results cannot all be kept, so fetching them again only \
         removes them again. Work from the notes and results you still have, read only the narrow \
         line ranges or specific searches you still need, and give your final response with what \
         you know. The turn stops if this continues."
    )
}

#[cfg(test)]
#[path = "repetition_test.rs"]
mod tests;
