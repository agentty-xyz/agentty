use ag_sync_types::human_input::{Kind, Level, Topic, When};
use ag_sync_types::model::{EventKind, HumanInput, MilestoneStatus, TaskKind, Wait};
use ag_sync_types::review::Outcome;

use super::super::record::{
    bound, finding_outcome_from, forecast_from, kind_from, kind_of, level_from, limit,
    milestone_status_of, outcome_from, status_of, status_text, topic_of, wait_from,
};
use crate::domain::refusal::SyncError;
use crate::domain::task::TaskStatus;
use crate::notice::NoticeOutcome;

#[test]
fn statuses_round_trip_and_an_unknown_one_is_undecodable() {
    // Arrange
    let statuses = [TaskStatus::Open, TaskStatus::Done, TaskStatus::Canceled];

    // Act
    let decoded = statuses.map(|status| status_of(status_text(status)).ok());
    let unknown = status_of("paused");

    // Assert
    assert_eq!(decoded, statuses.map(Some));
    assert!(matches!(unknown, Err(SyncError::Internal(_))));
}

#[test]
fn event_kinds_round_trip_and_an_unknown_one_is_undecodable() {
    // Arrange
    let kinds = [
        EventKind::TaskCreated,
        EventKind::TaskClaimed,
        EventKind::ClaimTakenOver,
        EventKind::NoteAdded,
        EventKind::ClaimReleased,
        EventKind::TaskFinished,
        EventKind::TaskCanceled,
        EventKind::MilestoneCreated,
        EventKind::MilestoneEdited,
        EventKind::MilestoneMoved,
        EventKind::MilestoneUrgencyChanged,
        EventKind::MilestoneDependencyAdded,
        EventKind::MilestoneDependencyRemoved,
        EventKind::MilestoneDone,
        EventKind::MilestoneCanceled,
        EventKind::MilestoneReopened,
        EventKind::TaskMilestoneSet,
        EventKind::TaskMilestoneCleared,
        EventKind::TaskDependencyAdded,
        EventKind::TaskDependencyRemoved,
        EventKind::TaskLinkAdded,
        EventKind::TaskLinkRemoved,
        EventKind::TaskKindChanged,
        EventKind::TaskBlocked,
        EventKind::TaskUnblocked,
        EventKind::TaskEdited,
        EventKind::TaskRepositorySet,
        EventKind::ProjectRepositoryAdded,
        EventKind::ProjectRepositoryRemoved,
        EventKind::DecisionSet,
        EventKind::DecisionRevoked,
        EventKind::DecisionRecorded,
        EventKind::AgentsDecideSet,
        EventKind::RuleSet,
        EventKind::RuleRevoked,
        EventKind::IdeaSubmitted,
        EventKind::IdeaProposed,
        EventKind::IdeaFailed,
        EventKind::IdeaAccepted,
        EventKind::IdeaRejected,
        EventKind::TimeBoxPassed,
        EventKind::ReviewScheduleSet,
        EventKind::ReviewScheduleRemoved,
        EventKind::ReviewRecorded,
    ];

    // Act
    let decoded = kinds.map(|kind| kind_of(kind.as_str()).ok());
    let unknown = kind_of("task_paused");

    // Assert
    assert_eq!(decoded, kinds.map(Some));
    assert!(matches!(unknown, Err(SyncError::Internal(_))));
}

#[test]
fn milestone_statuses_round_trip_and_an_unknown_one_is_undecodable() {
    // Arrange
    let statuses = [
        MilestoneStatus::Open,
        MilestoneStatus::Done,
        MilestoneStatus::Canceled,
    ];

    // Act
    let decoded = statuses.map(|status| milestone_status_of(status.as_str()).ok());
    let unknown = milestone_status_of("paused");

    // Assert
    assert_eq!(decoded, statuses.map(Some));
    assert!(matches!(unknown, Err(SyncError::Internal(_))));
}

#[test]
fn task_kinds_round_trip_and_an_unknown_one_is_undecodable() {
    // Arrange
    let kinds = [
        TaskKind::Task,
        TaskKind::Bug,
        TaskKind::Checkpoint,
        TaskKind::Spike,
        TaskKind::Review,
    ];

    // Act
    let decoded = kinds.map(|kind| kind_from(kind.as_str()).ok());
    let unknown = kind_from("epic");

    // Assert
    assert_eq!(decoded, kinds.map(Some));
    assert!(matches!(unknown, Err(SyncError::Internal(_))));
}

#[test]
fn bounds_and_limits_saturate_at_the_largest_bigint() {
    // Act
    let bounds = [bound(0), bound(7), bound(u64::MAX)];
    let limits = [limit(0), limit(50), limit(usize::MAX)];

    // Assert
    assert_eq!(bounds, [0, 7, i64::MAX]);
    assert_eq!(limits, [0, 50, i64::MAX]);
}

#[test]
fn a_stored_forecast_decodes_whole_and_an_unknown_name_is_undecodable() {
    // Arrange
    let text = |value: &str| Some(value.to_owned());
    let names = |level, kind, when| (text(level), text(kind), text(when));

    // Act
    let unset = forecast_from((None, None, None), None, None, None);
    let whole = forecast_from(
        names("required", "decision", "before_start"),
        text("pick"),
        text("merge"),
        Some(5),
    );
    let none = forecast_from((text("none"), None, None), None, None, Some(5));
    let bad_level = forecast_from(
        names("maybe", "decision", "mid_work"),
        text("x"),
        None,
        Some(5),
    );
    let bad_kind = forecast_from(
        names("likely", "wish", "mid_work"),
        text("x"),
        None,
        Some(5),
    );
    let bad_when = forecast_from(
        names("likely", "decision", "later"),
        text("x"),
        None,
        Some(5),
    );
    let bad_topic = forecast_from(
        names("likely", "decision", "mid_work"),
        text("x"),
        text("lunch"),
        Some(5),
    );

    // Assert
    assert!(matches!(unset, Ok(None)));
    assert!(matches!(
        whole,
        Ok(Some(HumanInput {
            kind: Some(Kind::Decision),
            level: Level::Required,
            set_at_ms: 5,
            what: Some(ref what),
            topic: Some(Topic::Merge),
            when: Some(When::BeforeStart),
        })) if what == "pick"
    ));
    assert!(matches!(
        none,
        Ok(Some(HumanInput {
            kind: None,
            level: Level::None,
            what: None,
            when: None,
            ..
        }))
    ));
    for refused in [bad_level, bad_kind, bad_when, bad_topic] {
        assert!(matches!(refused, Err(SyncError::Internal(_))));
    }
}

#[test]
fn a_stored_level_decodes_and_an_unknown_name_is_undecodable() {
    // Act
    let unset = level_from(None);
    let required = level_from(Some("required".to_owned()));
    let unknown = level_from(Some("maybe".to_owned()));

    // Assert
    assert!(matches!(unset, Ok(None)));
    assert!(matches!(required, Ok(Some(Level::Required))));
    assert!(matches!(unknown, Err(SyncError::Internal(_))));
}

#[test]
fn a_stored_outcome_decodes_and_an_unknown_name_is_undecodable() {
    // Act
    let unset = outcome_from(None);
    let opted_out = outcome_from(Some("opted_out".to_owned()));
    let unknown = outcome_from(Some("maybe".to_owned()));

    // Assert
    assert!(matches!(unset, Ok(None)));
    assert!(matches!(opted_out, Ok(Some(NoticeOutcome::OptedOut))));
    assert!(matches!(unknown, Err(SyncError::Internal(_))));
}

#[test]
fn topics_round_trip_and_an_unknown_one_is_undecodable() {
    // Act
    let decoded = Topic::ALL.map(|topic| topic_of(topic.as_str()).ok());
    let unknown = topic_of("lunch");

    // Assert
    assert_eq!(decoded, Topic::ALL.map(Some));
    assert!(matches!(unknown, Err(SyncError::Internal(_))));
}

#[test]
fn a_stored_finding_outcome_decodes_and_an_unknown_name_is_undecodable() {
    // Act
    let filed = finding_outcome_from("filed", 4);
    let still_open = finding_outcome_from("still_open", 5);
    let proposed = finding_outcome_from("proposed", 6);
    let unknown = finding_outcome_from("dropped", 7);

    // Assert
    assert!(matches!(filed, Ok(Outcome::Filed(4))));
    assert!(matches!(still_open, Ok(Outcome::StillOpen(5))));
    assert!(matches!(proposed, Ok(Outcome::Proposed(6))));
    assert!(matches!(unknown, Err(SyncError::Internal(_))));
}

#[test]
fn a_stored_wait_decodes_and_one_that_disagrees_with_its_member_is_undecodable() {
    // Arrange
    let mona = || Some((7, "mona".to_owned()));

    // Act
    let unnamed = wait_from(None, None);
    let outside = wait_from(Some("outside"), None);
    let date = wait_from(Some("date"), None);
    let person = wait_from(Some("person"), mona());
    let undecodable = [
        wait_from(Some("task"), None),
        wait_from(Some("person"), None),
        wait_from(Some("date"), mona()),
        wait_from(None, mona()),
    ];

    // Assert
    assert!(matches!(unnamed, Ok(Wait::Outside)));
    assert!(matches!(outside, Ok(Wait::Outside)));
    assert!(matches!(date, Ok(Wait::Date)));
    assert!(matches!(
        person,
        Ok(Wait::Person { github_id: 7, github_login }) if github_login == "mona"
    ));
    for wait in undecodable {
        assert!(matches!(wait, Err(SyncError::Internal(_))));
    }
}
