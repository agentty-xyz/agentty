//! Explicit lifecycle state for non-durable session-output messages.

use std::hash::{Hash, Hasher};
use std::sync::Arc;

use rustc_hash::FxHasher;

use crate::domain::turn_timeline::TimelineSnapshot;

/// Stable identity for one replaceable session-output message.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub(crate) enum TransientMessageSlot {
    /// Live timeline of the current provider turn: its narration,
    /// reasoning, and tool rows, until the persisted result replaces it.
    Turn,
    /// Durable workspace setup projected into inline session output.
    WorkspacePreparation,
    /// The task the platform's Sync holds for the session: the check of
    /// its first message, a conflict with another session, or the answer.
    /// Never persisted or replayed to the provider.
    PlatformSync,
    /// Focused review loading, result, or failure output.
    Review,
    /// Agentty-generated turn, such as selected forge review comments or a
    /// watched review-request follow-up, waiting in the shared worker queue.
    GeneratedTurnQueue,
    /// Active Agentty-generated turn whose label replaces the working
    /// indicator.
    GeneratedTurnProgress,
    /// Short-lived workflow feedback produced while finalizing a turn.
    WorkflowNotice,
    /// Manual branch or review-request publish progress and result.
    BranchPublish,
    /// Merge of the linked pull request on its forge while it runs.
    ReviewRequestMerge,
    /// Session sync waiting behind the active worker command.
    SyncQueue,
    /// Model and response-speed changes waiting until the session worker
    /// finishes every accepted turn and action.
    SettingsQueue,
    /// Published-branch auto-push progress replaced by its durable result.
    PublishedBranchSync,
}

/// Placement of one transient message relative to durable transcript content.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) enum TransientMessageAnchor {
    /// Immediately after durable content from the latest completed turn.
    AfterCompletedTurn,
    /// Immediately after content from the active user turn.
    AfterActiveTurn,
    /// At the end of the output, beside other active status rows.
    Tail,
}

/// Order in which anchored transient blocks appear in session output.
///
/// Keep aligned with the anchored blocks in `SESSION_OUTPUT_BLOCK_ORDER`
/// (`ui/session_output_assembly.rs`); the fingerprint stays stable only while
/// this order matches the rendered block order.
const TRANSIENT_MESSAGE_ANCHOR_ORDER: [TransientMessageAnchor; 3] = [
    TransientMessageAnchor::AfterCompletedTurn,
    TransientMessageAnchor::AfterActiveTurn,
    TransientMessageAnchor::Tail,
];

/// Removal policy for one transient message.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) enum TransientMessageLifecycle {
    /// Remove when a later user turn becomes active.
    ClearOnNewTurn,
    /// Retain until its owning workflow explicitly resolves it.
    UntilResolved,
}

/// Typed content for one transient message.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(crate) enum TransientMessageBody {
    /// Markdown content rendered through the shared markdown cache.
    Markdown(String),
    /// Plain status or failure text that must not interpret markdown syntax.
    Plain(String),
    /// Animated status text with explicit loading semantics.
    Loading(String),
    /// Calm waiting text for work queued behind the active command.
    Queued(QueuedAction),
    /// Grouped live timeline of a running turn.
    Timeline(Arc<TimelineSnapshot>),
}

impl TransientMessageBody {
    /// Returns the message text independent of its render treatment; a
    /// timeline has none.
    pub(crate) fn text(&self) -> &str {
        match self {
            Self::Markdown(text) | Self::Plain(text) | Self::Loading(text) => text,
            Self::Queued(action) => &action.text,
            Self::Timeline(_) => "",
        }
    }

    /// Returns whether this body renders a time-driven pending indicator.
    pub(crate) fn is_pending_indicator(&self) -> bool {
        matches!(self, Self::Loading(_) | Self::Queued(_))
    }
}

/// Display metadata for one workflow action in the shared session queue.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(crate) struct QueuedAction {
    /// Session-local submission order shared with queued chat messages.
    pub(crate) order: u64,
    /// Calm waiting label shown in session output.
    pub(crate) text: String,
}

impl QueuedAction {
    /// Creates queued-action display metadata at its reserved order.
    pub(crate) fn new(order: u64, text: String) -> Self {
        Self { order, text }
    }
}

/// Labels shown for one Agentty-generated turn whose prompt stays hidden.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct GeneratedTurnLabels {
    /// Loading label that replaces the working indicator while the turn runs.
    pub(crate) active: String,
    /// Calm waiting label shown while the turn waits in the worker queue.
    pub(crate) queued: String,
}

impl GeneratedTurnLabels {
    /// Builds the labels for resolving `comment_count` forge review comments.
    pub(crate) fn review_comments(comment_count: usize) -> Self {
        let noun = if comment_count == 1 {
            "review comment"
        } else {
            "review comments"
        };

        Self {
            active: format!("Resolving {comment_count} {noun}..."),
            queued: format!("resolve {comment_count} {noun}"),
        }
    }
}

/// Worker-owned lifecycle transition for one Agentty-generated turn.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum GeneratedTurnUpdate {
    /// The turn began executing and shows `label` while it runs.
    Started {
        /// Whether the turn leaves the session's files as they are, as a
        /// read-only automatic orchestrator turn does, so a focused review
        /// of the session's diff stays valid through it and shows again
        /// once it ends.
        keeps_review: bool,
        /// The loading label the turn shows.
        label: String,
    },
    /// The turn finished executing, successfully or not.
    Finished,
    /// The turn was canceled or settled before it began executing.
    Skipped,
}

/// One replaceable session-output message with explicit placement and lifetime.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(crate) struct TransientMessage {
    pub(crate) anchor: TransientMessageAnchor,
    pub(crate) body: TransientMessageBody,
    pub(crate) lifecycle: TransientMessageLifecycle,
    pub(crate) slot: TransientMessageSlot,
    /// User-prompt transcript position that produced this message, when known.
    pub(crate) turn_position: Option<i64>,
}

/// Per-session slot store for non-durable output messages.
///
/// `version` changes only when observable slot content changes. `fingerprint`
/// gives render caches a content identity that remains valid when refreshes
/// reconstruct an equivalent store with a new local version sequence. Slots
/// retain insertion order so concurrently visible workflow rows follow their
/// start chronology; replacing a slot does not move it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct TransientMessageStore {
    fingerprint: u64,
    messages: Vec<TransientMessage>,
    version: u64,
}

impl TransientMessageStore {
    /// Returns the monotonic observable-content version.
    pub(crate) fn version(&self) -> u64 {
        self.version
    }

    /// Returns a content-derived cache identity that remains stable when
    /// equivalent messages are reconstructed in a refreshed session snapshot.
    pub(crate) fn fingerprint(&self) -> u64 {
        self.fingerprint
    }

    /// Returns all current messages in stable display order.
    pub(crate) fn messages(&self) -> &[TransientMessage] {
        &self.messages
    }

    /// Returns one current slot value.
    pub(crate) fn get(&self, slot: TransientMessageSlot) -> Option<&TransientMessage> {
        self.messages.iter().find(|message| message.slot == slot)
    }

    /// Posts a new slot or replaces its content without changing its position.
    pub(crate) fn upsert(&mut self, message: TransientMessage) {
        if let Some(existing) = self
            .messages
            .iter_mut()
            .find(|existing| existing.slot == message.slot)
        {
            if *existing == message {
                return;
            }

            *existing = message;
            self.bump_version();

            return;
        }

        self.messages.push(message);
        self.bump_version();
    }

    /// Removes one slot and returns its previous value.
    pub(crate) fn retract(&mut self, slot: TransientMessageSlot) -> Option<TransientMessage> {
        let message_index = self
            .messages
            .iter()
            .position(|message| message.slot == slot)?;
        let message = self.messages.remove(message_index);
        self.bump_version();

        Some(message)
    }

    /// Removes turn-scoped messages with no producing turn or from before
    /// `active_turn_position`.
    pub(crate) fn clear_for_new_turn(&mut self, active_turn_position: i64) {
        let previous_len = self.messages.len();
        self.messages.retain(|message| {
            message.lifecycle != TransientMessageLifecycle::ClearOnNewTurn
                || message
                    .turn_position
                    .is_some_and(|turn_position| turn_position >= active_turn_position)
        });
        if self.messages.len() != previous_len {
            self.bump_version();
        }
    }

    fn bump_version(&mut self) {
        self.version = self.version.wrapping_add(1);
        self.fingerprint = Self::calculate_fingerprint(&self.messages);
    }

    /// Hashes messages grouped by anchor in rendered block order so that
    /// display-invisible cross-anchor insertion permutations keep one identity
    /// while order changes within an anchor still invalidate render caches.
    fn calculate_fingerprint(messages: &[TransientMessage]) -> u64 {
        let mut hasher = FxHasher::default();
        for anchor in TRANSIENT_MESSAGE_ANCHOR_ORDER {
            anchor.hash(&mut hasher);
            for message in messages.iter().filter(|message| message.anchor == anchor) {
                message.hash(&mut hasher);
            }
        }

        hasher.finish()
    }
}

impl Default for TransientMessageStore {
    fn default() -> Self {
        let messages = Vec::new();
        let fingerprint = Self::calculate_fingerprint(&messages);

        Self {
            fingerprint,
            messages,
            version: 0,
        }
    }
}

#[cfg(test)]
#[path = "transient_message_test.rs"]
mod tests;
