//! Pure routing decisions for ordinary session messages.
//!
//! Plans select an existing workflow, not a new lifecycle transition. Payload
//! validation, preparation, persistence, and execution-time eligibility remain
//! with the adapters and workflows that already own them.

use ag_session::SessionStatus;

/// Submission meaning resolved by the caller before command admission.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum MessageIntent {
    /// Save a draft until an explicit start action.
    Stage,
    /// Submit the first prompt, regardless of the current foreground status.
    Start,
    /// Route a follow-up using the current foreground status.
    FollowUp,
}

/// The workflow selected from submission intent and foreground session state.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum MessagePlan {
    /// Save a terminal draft for an explicit start later.
    Stage,
    /// Save an API draft and start it only after staging succeeds.
    StageAndStart,
    /// Submit the first prompt of a regular session.
    Start,
    /// Append ordinary chat behind the active turn or rebase.
    Queue,
    /// Attempt a follow-up through the existing reply workflow.
    Resume,
}

impl MessagePlan {
    /// Preserves composer intent even when the session is missing or its status
    /// has changed. The selected workflow retains responsibility for rejection.
    /// `has_queued_messages` tells whether the session still holds queued
    /// chat prompts.
    pub(super) fn for_prompt(
        intent: MessageIntent,
        status: Option<SessionStatus>,
        has_queued_messages: bool,
    ) -> Self {
        match intent {
            MessageIntent::Stage => Self::Stage,
            MessageIntent::Start => Self::Start,
            MessageIntent::FollowUp => Self::for_existing(status, has_queued_messages),
        }
    }

    /// Routes a validated API message, retaining automatic draft startup.
    pub(super) fn for_api(
        status: SessionStatus,
        is_draft: bool,
        has_queued_messages: bool,
    ) -> Self {
        if status == SessionStatus::Draft {
            return if is_draft {
                Self::StageAndStart
            } else {
                Self::Start
            };
        }

        Self::for_existing(Some(status), has_queued_messages)
    }

    /// Defers non-busy eligibility to reply handling, including preparation
    /// prompts that may be accepted before the first worker turn.
    ///
    /// An idle session that allows review actions, such as one in `Review`,
    /// `Watching`, or `AgentReview`, and still holds queued prompts, such as
    /// those a restart restored, queues the message behind them, so the
    /// prompts run first and in their order.
    fn for_existing(status: Option<SessionStatus>, has_queued_messages: bool) -> Self {
        let is_busy = matches!(
            status,
            Some(SessionStatus::InProgress | SessionStatus::Rebasing)
        );
        let waits_behind_queue =
            has_queued_messages && status.is_some_and(SessionStatus::allows_review_actions);
        if is_busy || waits_behind_queue {
            Self::Queue
        } else {
            Self::Resume
        }
    }
}

#[cfg(test)]
#[path = "message_admission_test.rs"]
mod tests;
