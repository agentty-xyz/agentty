//! Comparison of completions that reached the caller by different calls.

use std::time::Duration;

use ag_router::{Completion, CompletionMetadata};

/// Returns `completion` as one delivered at its first attempt in a single
/// body, so two completions compare by what the provider reported: how a
/// request was delivered differs between a streamed response and the same
/// response unstreamed.
pub(crate) fn delivered_whole(completion: Completion) -> Completion {
    let whole = |metadata: CompletionMetadata| metadata.with_delivery(1, Duration::ZERO, None);

    match completion {
        Completion::Output {
            value,
            metadata,
            reasoning_content,
        } => Completion::Output {
            value,
            metadata: whole(metadata),
            reasoning_content,
        },
        Completion::Text {
            text,
            metadata,
            reasoning_content,
        } => Completion::Text {
            text,
            metadata: whole(metadata),
            reasoning_content,
        },
        Completion::ToolCalls { calls, metadata } => Completion::ToolCalls {
            calls,
            metadata: whole(metadata),
        },
        Completion::Truncated {
            calls,
            metadata,
            reasoning_content,
            text,
        } => Completion::Truncated {
            calls,
            metadata: whole(metadata),
            reasoning_content,
            text,
        },
    }
}
