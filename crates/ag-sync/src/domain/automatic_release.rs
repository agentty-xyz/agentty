//! What the events of a task's claims tell of a claim Sync released by
//! itself: whether its work waits to be resumed, and why a `claim_id` that a
//! caller still presents no longer holds the task.

use ag_sync_types::calendar;
use ag_sync_types::model::{EventKind, TaskLink};

use crate::domain::account::Account;
use crate::domain::claim::RELEASE_SESSION;
use crate::domain::event::Event;

/// What the event of an automatic release starts with, before the time since
/// when the claim was quiet, which a full stop follows.
pub(crate) const BODY_START: &str = "Released automatically: the claim was quiet since ";

/// How many of the latest events of a task's claims [`LostClaim::of`] reads.
pub(crate) const CLAIM_EVENTS_READ: usize = 2;

/// Returns whether an event of `kind` says that a claim of its task started,
/// changed hands, or was released.
pub fn is_claim_event(kind: EventKind) -> bool {
    matches!(
        kind,
        EventKind::TaskClaimed | EventKind::ClaimTakenOver | EventKind::ClaimReleased
    )
}

/// The release of an abandoned claim by Sync itself.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AutomaticRelease {
    /// When Sync released the claim, in Unix epoch milliseconds.
    pub at_ms: u64,
    /// The login of the account that held the claim.
    pub holder: String,
    /// Since when the claim was quiet, in Unix epoch milliseconds.
    pub quiet_since_ms: u64,
}

impl AutomaticRelease {
    /// Returns the automatic release that `event` records, told by its session
    /// label and its body, or `None` for any other event, such as a release
    /// by the holder.
    pub fn of(event: &Event) -> Option<Self> {
        if event.kind != EventKind::ClaimReleased
            || event.session.as_deref() != Some(RELEASE_SESSION)
        {
            return None;
        }
        let (quiet_since, _) = event
            .body
            .as_deref()?
            .strip_prefix(BODY_START)?
            .split_once(". ")?;

        Some(Self {
            at_ms: event.at_ms,
            holder: event.actor.clone(),
            quiet_since_ms: calendar::instant(quiet_since)?,
        })
    }

    /// Returns the release that left a task unclaimed, when the last of
    /// `events`, the latest events of its claims, oldest first, is one.
    pub fn standing(events: &[Event]) -> Option<Self> {
        events.last().and_then(Self::of)
    }

    /// Returns whether the released claim was `account`'s. The event names the
    /// holder by login alone, so an account renamed since does not match.
    pub fn was_held_by(&self, account: &Account) -> bool {
        self.holder.eq_ignore_ascii_case(&account.github_login)
    }
}

/// An open task that an automatic release left unclaimed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReleasedTask {
    /// The task's latest link, the last in the order they were added.
    pub link: Option<TaskLink>,
    /// The release.
    pub release: AutomaticRelease,
}

/// Why a presented `claim_id` does not hold its task, as the latest events of
/// the task's claims tell. The id itself is not looked up, since a store may
/// not keep it once its claim ended.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum LostClaim {
    /// Sync released the claim by itself, and nobody claimed the task since.
    Released(AutomaticRelease),
    /// Sync released the claim by itself, and the task was claimed since.
    ClaimedSince {
        /// The login of the account that claimed it.
        holder: String,
        /// The release.
        release: AutomaticRelease,
        /// The label of the claiming session, if it gave one.
        session: Option<String>,
    },
    /// Anything else: the holder or the owner released the claim, it was
    /// taken over, or it never was one.
    #[default]
    Other,
}

impl LostClaim {
    /// Returns what `events`, the latest [`CLAIM_EVENTS_READ`] events of a
    /// task's claims, oldest first, tell of a claim that is gone. A claim that
    /// followed the release and ended too makes it [`Self::Other`], since the
    /// presented id may be that claim's.
    pub fn of(events: &[Event]) -> Self {
        if let Some(release) = AutomaticRelease::standing(events) {
            return Self::Released(release);
        }

        match events {
            [.., released, claimed] if claimed.kind == EventKind::TaskClaimed => {
                AutomaticRelease::of(released).map_or(Self::Other, |release| Self::ClaimedSince {
                    holder: claimed.actor.clone(),
                    release,
                    session: claimed.session.clone(),
                })
            }
            _ => Self::Other,
        }
    }
}

#[cfg(test)]
#[path = "automatic_release_test.rs"]
mod tests;
