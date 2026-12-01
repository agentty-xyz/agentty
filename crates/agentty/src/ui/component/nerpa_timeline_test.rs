//! Nerpa greeting timeline scene selection and motion reporting unit tests.

use std::time::{Duration, Instant};

use super::NerpaTimeline;
use crate::ui::component::nerpa_greeting::NerpaScene;

/// Wall time, in milliseconds after the Unix epoch, while the resting seal's
/// tail rests.
const TAIL_RESTING_UNIX_MILLIS: u128 = 1_000;

/// Wall time, in milliseconds after the Unix epoch, inside the resting
/// seal's tail wag.
const TAIL_WAGGING_UNIX_MILLIS: u128 = 5_000;

/// Time long enough for both the surfacing and the dive to finish.
const LONG_AFTER_MS: u64 = 10_000;

/// Begins a frame `offset_ms` after `start` and returns the scene the
/// timeline picks for `session_id`.
fn scene_at(
    timeline: &NerpaTimeline,
    start: Instant,
    offset_ms: u64,
    session_id: &str,
    awaits_first_message: bool,
) -> Option<NerpaScene> {
    timeline.begin_frame(start + Duration::from_millis(offset_ms));

    timeline.scene(session_id, awaits_first_message)
}

#[test]
fn test_scene_rests_before_any_frame_begins() {
    // Arrange
    let timeline = NerpaTimeline::default();

    // Act
    let empty_scene = timeline.scene("session-id", true);
    let started_scene = timeline.scene("session-id", false);

    // Assert
    assert_eq!(empty_scene, Some(NerpaScene::Resting));
    assert_eq!(started_scene, None);
}

#[test]
fn test_scene_surfaces_when_an_empty_session_appears_then_rests() {
    // Arrange
    let timeline = NerpaTimeline::default();
    let start = Instant::now();

    // Act
    let first_scene = scene_at(&timeline, start, 0, "session-id", true);
    let later_scene = scene_at(&timeline, start, 250, "session-id", true);
    let settled_scene = scene_at(&timeline, start, LONG_AFTER_MS, "session-id", true);

    // Assert
    assert_eq!(first_scene, Some(NerpaScene::Surfacing { elapsed_ms: 0 }));
    assert_eq!(later_scene, Some(NerpaScene::Surfacing { elapsed_ms: 250 }));
    assert_eq!(settled_scene, Some(NerpaScene::Resting));
}

#[test]
fn test_scene_surfaces_again_after_a_frame_without_the_session() {
    // Arrange
    let timeline = NerpaTimeline::default();
    let start = Instant::now();
    scene_at(&timeline, start, 0, "session-id", true);
    scene_at(&timeline, start, LONG_AFTER_MS, "session-id", true);

    // Act
    timeline.begin_frame(start + Duration::from_millis(LONG_AFTER_MS + 100));
    let reopened_scene = scene_at(&timeline, start, LONG_AFTER_MS + 200, "session-id", true);

    // Assert
    assert_eq!(
        reopened_scene,
        Some(NerpaScene::Surfacing { elapsed_ms: 0 })
    );
}

#[test]
fn test_scene_surfaces_for_another_session() {
    // Arrange
    let timeline = NerpaTimeline::default();
    let start = Instant::now();
    scene_at(&timeline, start, 0, "session-id", true);

    // Act
    let other_scene = scene_at(&timeline, start, 100, "other-session-id", true);

    // Assert
    assert_eq!(other_scene, Some(NerpaScene::Surfacing { elapsed_ms: 0 }));
}

#[test]
fn test_scene_dives_after_the_first_message_then_disappears() {
    // Arrange
    let timeline = NerpaTimeline::default();
    let start = Instant::now();
    scene_at(&timeline, start, 0, "session-id", true);
    scene_at(&timeline, start, LONG_AFTER_MS, "session-id", true);

    // Act
    let dive_start = scene_at(&timeline, start, LONG_AFTER_MS + 100, "session-id", false);
    let dive_middle = scene_at(&timeline, start, LONG_AFTER_MS + 400, "session-id", false);
    let after_dive = scene_at(&timeline, start, 2 * LONG_AFTER_MS, "session-id", false);

    // Assert
    assert_eq!(dive_start, Some(NerpaScene::Diving { elapsed_ms: 0 }));
    assert_eq!(dive_middle, Some(NerpaScene::Diving { elapsed_ms: 300 }));
    assert_eq!(after_dive, None);
}

#[test]
fn test_scene_skips_the_dive_for_a_session_opened_after_its_first_message() {
    // Arrange
    let timeline = NerpaTimeline::default();
    let start = Instant::now();
    scene_at(&timeline, start, 0, "session-id", true);
    timeline.begin_frame(start + Duration::from_millis(100));

    // Act
    let reopened_scene = scene_at(&timeline, start, 200, "session-id", false);
    let never_greeted_scene = scene_at(&timeline, start, 300, "other-session-id", false);

    // Assert
    assert_eq!(reopened_scene, None);
    assert_eq!(never_greeted_scene, None);
}

#[test]
fn test_scene_surfaces_again_when_a_dived_session_is_empty_again() {
    // Arrange
    let timeline = NerpaTimeline::default();
    let start = Instant::now();
    scene_at(&timeline, start, 0, "session-id", true);
    scene_at(&timeline, start, 100, "session-id", false);

    // Act
    let emptied_scene = scene_at(&timeline, start, 200, "session-id", true);

    // Assert
    assert_eq!(emptied_scene, Some(NerpaScene::Surfacing { elapsed_ms: 0 }));
}

#[test]
fn test_is_moving_follows_the_painted_scene() {
    // Arrange
    let timeline = NerpaTimeline::default();
    let start = Instant::now();

    // Act
    timeline.begin_frame(start);
    let unpainted = timeline.is_moving(TAIL_WAGGING_UNIX_MILLIS, TAIL_WAGGING_UNIX_MILLIS);
    timeline.record_painted(NerpaScene::Surfacing { elapsed_ms: 0 });
    let surfacing = timeline.is_moving(TAIL_RESTING_UNIX_MILLIS, TAIL_RESTING_UNIX_MILLIS);
    timeline.record_painted(NerpaScene::Diving { elapsed_ms: 0 });
    let diving = timeline.is_moving(TAIL_RESTING_UNIX_MILLIS, TAIL_RESTING_UNIX_MILLIS);
    timeline.record_painted(NerpaScene::Resting);
    let resting_tail = timeline.is_moving(TAIL_RESTING_UNIX_MILLIS, TAIL_RESTING_UNIX_MILLIS);
    let wagging_now = timeline.is_moving(TAIL_WAGGING_UNIX_MILLIS, TAIL_RESTING_UNIX_MILLIS);
    let wagged_last_draw = timeline.is_moving(TAIL_RESTING_UNIX_MILLIS, TAIL_WAGGING_UNIX_MILLIS);
    timeline.begin_frame(start + Duration::from_millis(100));
    let next_frame = timeline.is_moving(TAIL_WAGGING_UNIX_MILLIS, TAIL_WAGGING_UNIX_MILLIS);

    // Assert
    assert!(!unpainted);
    assert!(surfacing);
    assert!(diving);
    assert!(!resting_tail);
    assert!(wagging_now);
    assert!(wagged_last_draw);
    assert!(!next_frame);
}
