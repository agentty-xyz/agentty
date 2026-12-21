use ag_sync_types::model::{MemberRole, MilestoneStatus};
use ag_sync_types::review::{Lens, ReviewSchedule, Schedule};

use crate::domain::account::Account;
use crate::domain::milestone::Milestone;
use crate::domain::refusal::Refusal;
use crate::domain::review::{Removal, apply_preset, is_home, lens, remove, set};

fn octocat() -> Account {
    Account {
        github_id: 1,
        github_login: "octocat".to_owned(),
    }
}

fn milestone(status: MilestoneStatus) -> Milestone {
    Milestone {
        first_claimed_at_ms: None,
        acceptance_criteria: Vec::new(),
        criteria_confirmed: false,
        closed_at_ms: (status != MilestoneStatus::Open).then_some(3),
        created_at_ms: 1,
        created_by: "octocat".to_owned(),
        depends_on: Vec::new(),
        goal: String::new(),
        number: 3,
        position: 3,
        status,
        title: "Health".to_owned(),
        updated_at_ms: 2,
    }
}

fn schedule(lens: Lens) -> Schedule {
    Schedule {
        enabled: true,
        every_days: 14,
        lens,
        milestone: 3,
        next_due_at_ms: None,
        on_dependency_change: false,
        scope: "Advisories".to_owned(),
        time_box_hours: 4,
    }
}

fn kept(lens: Lens) -> ReviewSchedule {
    ReviewSchedule {
        schedule: Schedule {
            next_due_at_ms: Some(900),
            ..schedule(lens)
        },
        updated_at_ms: 5,
        updated_by: "hubot".to_owned(),
    }
}

#[test]
fn a_lens_is_read_by_its_name() {
    // Act
    let security = lens("security");
    let other = lens("speed");

    // Assert
    assert_eq!(security, Ok(Lens::Security));
    assert_eq!(
        other,
        Err(Refusal::invalid(
            "lens must be one of board, security, structure, docs, design, delivery"
        ))
    );
}

#[test]
fn the_owner_sets_a_new_schedule_that_is_due_at_once() {
    // Arrange
    let home = milestone(MilestoneStatus::Open);

    // Act
    let set = set(
        MemberRole::Owner,
        (&schedule(Lens::Security), Some(&home)),
        None,
        (&octocat(), 9),
    )
    .expect("the owner sets it");

    // Assert
    assert_eq!(set.body.as_deref(), Some("security"));
    assert_eq!(set.schedule.schedule, schedule(Lens::Security));
    assert_eq!(set.schedule.updated_by, "octocat");
    assert_eq!(set.schedule.updated_at_ms, 9);
}

#[test]
fn a_changed_schedule_keeps_its_due_time_and_the_same_one_changes_nothing() {
    // Arrange
    let home = milestone(MilestoneStatus::Open);
    let current = kept(Lens::Security);
    let changed = Schedule {
        every_days: 30,
        next_due_at_ms: Some(1),
        ..schedule(Lens::Security)
    };
    let same = schedule(Lens::Security);

    // Act
    let edit = set(
        MemberRole::Owner,
        (&changed, Some(&home)),
        Some(&current),
        (&octocat(), 9),
    )
    .expect("the owner changes it");
    let unchanged = set(
        MemberRole::Owner,
        (&same, Some(&home)),
        Some(&current),
        (&octocat(), 9),
    )
    .expect("the owner sets it again");

    // Assert
    assert_eq!(edit.body.as_deref(), Some("security"));
    assert_eq!(edit.schedule.schedule.every_days, 30);
    assert_eq!(edit.schedule.schedule.next_due_at_ms, Some(900));
    assert_eq!(unchanged.body, None);
    assert_eq!(unchanged.schedule, current);
}

#[test]
fn setting_refuses_a_member_a_schedule_out_of_limits_and_a_bad_home() {
    // Arrange
    let open = milestone(MilestoneStatus::Open);
    let done = milestone(MilestoneStatus::Done);
    let outside = Schedule {
        every_days: 0,
        ..schedule(Lens::Docs)
    };
    let docs = schedule(Lens::Docs);
    let run = |role, schedule, home| set(role, (schedule, home), None, (&octocat(), 9));

    // Act
    let member = run(MemberRole::Member, &docs, Some(&open));
    let invalid = run(MemberRole::Owner, &outside, Some(&open));
    let missing = run(MemberRole::Owner, &docs, None);
    let closed = run(MemberRole::Owner, &docs, Some(&done));

    // Assert
    assert_eq!(member, Err(Refusal::NotOwner));
    assert!(matches!(invalid, Err(Refusal::Invalid(text)) if text.starts_with("every_days")));
    assert_eq!(missing, Err(Refusal::MilestoneNotFound(3)));
    assert_eq!(
        closed,
        Err(Refusal::MilestoneClosed {
            number: 3,
            status: MilestoneStatus::Done
        })
    );
}

#[test]
fn removing_names_the_lens_and_the_home_and_refuses_a_member() {
    // Arrange
    let current = kept(Lens::Design);

    // Act
    let removed = remove(MemberRole::Owner, Some(&current));
    let none = remove(MemberRole::Owner, None);
    let member = remove(MemberRole::Member, Some(&current));

    // Assert
    assert_eq!(
        removed,
        Ok(Some(Removal {
            body: "design".to_owned(),
            milestone: 3
        }))
    );
    assert_eq!(none, Ok(None));
    assert_eq!(member, Err(Refusal::NotOwner));
}

#[test]
fn the_preset_adds_the_lenses_the_project_lacks_in_order() {
    // Arrange
    let home = milestone(MilestoneStatus::Open);
    let current = [kept(Lens::Security), kept(Lens::Docs)];

    // Act
    let added = apply_preset(
        MemberRole::Owner,
        (3, Some(&home)),
        &current,
        (&octocat(), 9),
    )
    .expect("the owner presets");
    let nothing = apply_preset(
        MemberRole::Owner,
        (3, Some(&home)),
        &Lens::ALL.map(kept),
        (&octocat(), 9),
    )
    .expect("the owner presets");

    // Assert
    let lenses: Vec<Lens> = added.iter().map(|added| added.schedule.lens).collect();
    assert_eq!(
        lenses,
        [Lens::Board, Lens::Structure, Lens::Design, Lens::Delivery]
    );
    assert!(added.iter().all(|added| added.schedule.milestone == 3
        && added.schedule.enabled
        && added.schedule.next_due_at_ms.is_none()
        && added.updated_by == "octocat"
        && added.updated_at_ms == 9));
    assert_eq!(nothing, []);
}

#[test]
fn the_preset_refuses_a_member_and_a_milestone_that_cannot_be_a_home() {
    // Arrange
    let open = milestone(MilestoneStatus::Open);
    let canceled = milestone(MilestoneStatus::Canceled);
    let run = |role, home| apply_preset(role, (3, home), &[], (&octocat(), 9));

    // Act
    let member = run(MemberRole::Member, Some(&open));
    let missing = run(MemberRole::Owner, None);
    let closed = run(MemberRole::Owner, Some(&canceled));

    // Assert
    assert_eq!(member, Err(Refusal::NotOwner));
    assert_eq!(missing, Err(Refusal::MilestoneNotFound(3)));
    assert_eq!(
        closed,
        Err(Refusal::MilestoneClosed {
            number: 3,
            status: MilestoneStatus::Canceled
        })
    );
}

#[test]
fn only_an_enabled_schedule_makes_its_milestone_a_home() {
    // Arrange
    let mut disabled = kept(Lens::Docs);
    disabled.schedule.enabled = false;
    let schedules = [disabled, kept(Lens::Security)];

    // Act
    let home = is_home(&schedules, 3);
    let other = is_home(&schedules, 4);
    let only_disabled = is_home(&schedules[..1], 3);

    // Assert
    assert!(home);
    assert!(!other);
    assert!(!only_disabled);
}
