//! Tool-call identifiers a session already holds, and the identifier a new
//! call gets when its provider reuses one of them.

use std::collections::{HashMap, HashSet};

use crate::context;
use crate::model::ModelMessage;
use crate::tool::{MAX_TOOL_CALL_ID_BYTES, ToolCall};

/// Every tool-call identifier one session uses: those of its stored turns,
/// whether or not history still replays them, and those of the running turn.
///
/// Some providers number the calls of each response from zero, such as
/// `read:0`, so their later responses repeat identifiers. A result, a
/// repeated-read pointer, a cleared-result notice, and a summary source each
/// find a call by its identifier, so every call is recorded under one no
/// other call of its session holds. That includes the calls of turns history
/// left out or a checkpoint covers, which a model switch or a fork replays
/// again beside later turns.
#[derive(Debug)]
pub(crate) struct CallIds {
    /// Last number tried for each reused identifier, after which the search
    /// for its next free one continues.
    numbers: HashMap<String, u64>,
    taken: HashSet<String>,
}

impl CallIds {
    /// Starts from the identifiers the session's store holds, as `stored`,
    /// and those of the calls in `messages`, the turn's request.
    pub(crate) fn new(mut stored: HashSet<String>, messages: &[ModelMessage]) -> Self {
        stored.extend(Self::of(messages).map(str::to_string));

        Self {
            numbers: HashMap::new(),
            taken: stored,
        }
    }

    /// Returns the identifier of every tool call in `messages`, in order.
    pub(crate) fn of(messages: &[ModelMessage]) -> impl Iterator<Item = &str> {
        messages
            .iter()
            .flat_map(context::tool_calls)
            .map(ToolCall::id)
    }

    /// Returns one response's `calls`, in order, each under an identifier no
    /// other call holds, and remembers those identifiers.
    ///
    /// A call whose identifier is free keeps it unchanged. Any other call
    /// gets its identifier followed by `-` and the lowest number from 2 that
    /// makes it free, such as `read:0-2`, which no call of the same response
    /// uses either.
    pub(crate) fn issue(&mut self, calls: Vec<ToolCall>) -> Vec<ToolCall> {
        let sent: HashSet<String> = calls.iter().map(|call| call.id().to_string()).collect();

        calls
            .into_iter()
            .map(|call| {
                if self.taken.insert(call.id().to_string()) {
                    return call;
                }
                let number = self.numbers.entry(call.id().to_string()).or_insert(1);
                loop {
                    *number += 1;
                    let id = Self::numbered(call.id(), *number);
                    if !sent.contains(&id) && self.taken.insert(id.clone()) {
                        return call.with_id(id);
                    }
                }
            })
            .collect()
    }

    /// Returns `id` followed by `-` and `number`, with `id` cut at a
    /// character boundary where the result would otherwise exceed
    /// [`MAX_TOOL_CALL_ID_BYTES`].
    fn numbered(id: &str, number: u64) -> String {
        let suffix = format!("-{number}");
        let kept = id.floor_char_boundary(MAX_TOOL_CALL_ID_BYTES - suffix.len());

        format!("{}{suffix}", &id[..kept])
    }
}

#[cfg(test)]
#[path = "call_id_test.rs"]
mod tests;
