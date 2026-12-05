//! Tool-call identifiers as a provider with stricter identifier rules
//! receives them.
//!
//! A conversation keeps each call under the identifier its model sent, such
//! as a gateway model's `read:0`, and may replay it after a switch to a
//! provider that rejects that identifier. Requests to such a provider send
//! every identifier its rule rejects in a mapped form instead, for a call and
//! its result alike, while the stored conversation keeps the original.

use std::collections::{BTreeSet, HashMap, HashSet};

use sha2::{Digest as _, Sha256};

use crate::model::ModelMessage;
use crate::tool::ToolCall;

/// Most characters the Responses API accepts in a call identifier.
const MAX_RESPONSES_CHARS: usize = 64;
/// Longest identifier a mapped form takes, in bytes, so within
/// [`MAX_RESPONSES_CHARS`] characters; it also keeps Anthropic identifiers
/// short.
const MAX_SENT_BYTES: usize = 64;
/// Hexadecimal digits of the digest ending a mapped form.
const DIGEST_DIGITS: usize = 16;

/// The identifiers a provider accepts for a tool call.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CallIdRule {
    /// Anthropic Messages: `^[a-zA-Z0-9_-]+$`.
    Anthropic,
    /// `OpenAI` Responses: 1 to 64 characters.
    Responses,
}

impl CallIdRule {
    /// Returns whether the provider accepts `id` unchanged.
    fn accepts(self, id: &str) -> bool {
        match self {
            Self::Anthropic => !id.is_empty() && id.chars().all(Self::is_anthropic_char),
            Self::Responses => !id.is_empty() && id.chars().count() <= MAX_RESPONSES_CHARS,
        }
    }

    /// Returns `id` with every character the provider rejects replaced.
    fn sanitized(self, id: &str) -> String {
        match self {
            Self::Anthropic => id
                .chars()
                .map(|character| {
                    if Self::is_anthropic_char(character) {
                        character
                    } else {
                        '_'
                    }
                })
                .collect(),
            Self::Responses => id.to_string(),
        }
    }

    /// Returns whether an Anthropic identifier may hold `character`.
    fn is_anthropic_char(character: char) -> bool {
        character.is_ascii_alphanumeric() || character == '_' || character == '-'
    }
}

/// The identifier one request sends for each tool-call identifier its
/// messages hold.
///
/// An identifier the rule accepts is sent unchanged. Any other is sent as
/// its accepted characters, cut so the whole stays within
/// [`MAX_SENT_BYTES`], then `_` and the first 16 hexadecimal digits of its
/// SHA-256 digest, such as `read_0_…`. The form depends only on the
/// identifier unless it collides with another identifier of the same
/// request, so requests send the same one and keep the prompt cache. Should
/// a form equal an identifier the request sends unchanged or another one's
/// form, the identifier's digest is taken again with a counter until the
/// form is free, so two identifiers never share one; that salted form can
/// change once the identifier it collided with leaves the history.
#[derive(Debug)]
pub(crate) struct SentCallIds {
    mapped: HashMap<String, String>,
}

impl SentCallIds {
    /// Maps the identifiers of every call and result in `messages` under
    /// `rule`.
    pub(crate) fn new(messages: &[ModelMessage], rule: CallIdRule) -> Self {
        Self::of_ids(Self::ids(messages), rule)
    }

    /// Returns the identifier to send for `id`.
    pub(crate) fn sent<'a>(&'a self, id: &'a str) -> &'a str {
        self.mapped.get(id).map_or(id, String::as_str)
    }

    /// Returns the identifier of every call and result in `messages`.
    fn ids(messages: &[ModelMessage]) -> impl Iterator<Item = &str> {
        messages.iter().flat_map(|message| -> Vec<&str> {
            match message {
                ModelMessage::AssistantToolCall(call) => vec![call.id()],
                ModelMessage::AssistantToolCalls(calls) => calls.iter().map(ToolCall::id).collect(),
                ModelMessage::ToolResult { call_id, .. } => vec![call_id.as_str()],
                ModelMessage::Assistant(_)
                | ModelMessage::AssistantReasoning { .. }
                | ModelMessage::Instructions(_)
                | ModelMessage::System(_)
                | ModelMessage::User(_)
                | ModelMessage::UserInput(_) => Vec::new(),
            }
        })
    }

    /// Maps `ids` under `rule`, in sorted order so that resolving a shared
    /// form does not depend on message order.
    fn of_ids<'a>(ids: impl IntoIterator<Item = &'a str>, rule: CallIdRule) -> Self {
        let ids: BTreeSet<&str> = ids.into_iter().collect();
        let (kept, rejected): (Vec<&str>, Vec<&str>) =
            ids.into_iter().partition(|id| rule.accepts(id));
        let mut taken: HashSet<String> = kept.into_iter().map(str::to_string).collect();
        let mut mapped = HashMap::with_capacity(rejected.len());
        for id in rejected {
            let mut attempt = 0;
            let mut form = Self::form(id, rule, attempt);
            while !taken.insert(form.clone()) {
                attempt += 1;
                form = Self::form(id, rule, attempt);
            }
            mapped.insert(id.to_string(), form);
        }

        Self { mapped }
    }

    /// Returns the mapped form of `id` at `attempt`, which salts the digest
    /// after the first.
    fn form(id: &str, rule: CallIdRule, attempt: u64) -> String {
        let mut hasher = Sha256::new();
        hasher.update(id.as_bytes());
        if attempt > 0 {
            hasher.update(attempt.to_be_bytes());
        }
        let digest = hasher.finalize();
        let mut head = [0_u8; 8];
        head.copy_from_slice(&digest[..8]);
        let sanitized = rule.sanitized(id);
        let prefix =
            &sanitized[..sanitized.floor_char_boundary(MAX_SENT_BYTES - DIGEST_DIGITS - 1)];

        format!("{prefix}_{:016x}", u64::from_be_bytes(head))
    }
}

#[cfg(test)]
#[path = "call_id_test.rs"]
mod tests;
