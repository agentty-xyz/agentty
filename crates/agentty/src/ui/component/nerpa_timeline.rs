//! Per-session timing that picks the nerpa greeting scene for each draw.

use std::cell::{Cell, RefCell};
use std::time::Instant;

use crate::ui::component::nerpa_greeting::{NerpaGreeting, NerpaScene};

/// Remembers when the shown session's nerpa surfaced and dove, so each draw
/// paints the matching [`NerpaScene`].
///
/// The seal surfaces whenever a draw shows an empty session that the
/// previous draw did not show, such as after opening it from the session
/// list, and dives when a session it greeted in the previous draw receives
/// its first message. Elapsed times read the monotonic frame instant passed
/// to [`Self::begin_frame`], which keeps advancing while feature recordings
/// pin the wall clock.
///
/// Before any frame begins, such as in a still render, the greeting rests.
#[derive(Default)]
pub struct NerpaTimeline {
    /// Number of frames begun so far.
    frame_count: Cell<u64>,
    /// Monotonic instant of the frame being drawn.
    frame_instant: Cell<Option<Instant>>,
    /// Session the timeline follows, with its surfacing and diving instants.
    greeting: RefCell<Option<GreetingTrack>>,
    /// Scene the latest draw painted, or `None` when it painted no greeting.
    painted_scene: Cell<Option<NerpaScene>>,
}

impl NerpaTimeline {
    /// Starts a draw at the monotonic `instant`, forgetting the scene the
    /// previous draw painted.
    pub fn begin_frame(&self, instant: Instant) {
        self.frame_count.set(self.frame_count.get().wrapping_add(1));
        self.frame_instant.set(Some(instant));
        self.painted_scene.set(None);
    }

    /// Returns the scene to paint for `session_id` in the current draw, or
    /// `None` when its chat shows no greeting.
    ///
    /// `awaits_first_message` tells whether the session is still empty.
    pub fn scene(&self, session_id: &str, awaits_first_message: bool) -> Option<NerpaScene> {
        let Some(instant) = self.frame_instant.get() else {
            return awaits_first_message.then_some(NerpaScene::Resting);
        };
        let frame_count = self.frame_count.get();
        let mut greeting = self.greeting.borrow_mut();
        let continues = greeting
            .as_ref()
            .is_some_and(|track| track.continues(session_id, awaits_first_message, frame_count));
        if !continues {
            if !awaits_first_message {
                return None;
            }

            *greeting = Some(GreetingTrack {
                dived_at: None,
                last_frame: frame_count,
                session_id: session_id.to_string(),
                surfaced_at: instant,
            });
        }

        let track = greeting.as_mut()?;
        track.last_frame = frame_count;
        if awaits_first_message {
            return Some(NerpaScene::after_opening(
                instant
                    .saturating_duration_since(track.surfaced_at)
                    .as_millis(),
            ));
        }

        let dived_at = *track.dived_at.get_or_insert(instant);

        NerpaScene::after_first_message(instant.saturating_duration_since(dived_at).as_millis())
    }

    /// Records that the current draw painted `scene`.
    pub fn record_painted(&self, scene: NerpaScene) {
        self.painted_scene.set(Some(scene));
    }

    /// Returns whether the greeting the latest draw painted moves between
    /// that draw at `last_draw_unix_millis` and now, at
    /// `current_unix_millis`.
    ///
    /// A surfacing or diving seal moves on every frame, including the frame
    /// that settles it after the scene ends. A resting seal only moves while
    /// its tail wags, including the frame that settles the tail after a wag.
    pub fn is_moving(&self, current_unix_millis: u128, last_draw_unix_millis: u128) -> bool {
        match self.painted_scene.get() {
            Some(NerpaScene::Resting) => {
                NerpaGreeting::is_wagging(current_unix_millis)
                    || NerpaGreeting::is_wagging(last_draw_unix_millis)
            }
            Some(NerpaScene::Diving { .. } | NerpaScene::Surfacing { .. }) => true,
            None => false,
        }
    }
}

/// Greeting timing of the session a [`NerpaTimeline`] follows.
struct GreetingTrack {
    /// Instant the session's first message was first drawn, once it was.
    dived_at: Option<Instant>,
    /// Number of the latest frame that showed the session's chat.
    last_frame: u64,
    /// Session whose chat shows the greeting.
    session_id: String,
    /// Instant the session's chat started showing the greeting.
    surfaced_at: Instant,
}

impl GreetingTrack {
    /// Returns whether the frame numbered `frame_count`, showing
    /// `session_id`, continues this track instead of surfacing a new seal.
    ///
    /// The track continues only while the previous frame showed the same
    /// session, and a session that is empty again after its dive surfaces a
    /// new seal.
    fn continues(&self, session_id: &str, awaits_first_message: bool, frame_count: u64) -> bool {
        self.session_id == session_id
            && frame_count.wrapping_sub(self.last_frame) <= 1
            && !(awaits_first_message && self.dived_at.is_some())
    }
}

#[cfg(test)]
#[path = "nerpa_timeline_test.rs"]
mod tests;
