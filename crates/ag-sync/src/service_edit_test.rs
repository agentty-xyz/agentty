//! Use cases that change a task, a milestone, a project's repositories and
//! decisions, its members, and an account's access, over the in-memory store.

use std::sync::Arc;
use std::time::Duration;

use ag_sync_types::human_input::{Forecast, Kind, Level, When};
use ag_sync_types::model::{MemberRole, MilestoneStatus, TaskKind, TaskLink};
use ag_sync_types::review::{Lens, ScheduleEdit};
use tokio::sync::Notify;

use super::test_support::{
    Harness, OWNER, PROJECT_KEY, STALE_AFTER_MS, STRANGER, access, actor, hubot, octocat,
};
use super::{SyncService, TaskRequest, runway_of};
use crate::body::{
    ApplyReviewPreset, ChangeMilestoneDependencies, ChangeProjectRepositories,
    ChangeTaskDependencies, ChangeTaskKind, ChangeTaskLinks, CloseMilestone, CreateMilestone,
    CreateToken, EditMilestone, InviteMember, MoveMilestone, RecordHumanInput, SetReviewSchedule,
    SetStandingDecision, SetTaskBlocked, SetTaskMilestone, SetTaskRepository, SubmitIdea,
    TaskAction,
};
use crate::clock::Clock;
use crate::clock::test_support::ManualClock;
use crate::domain::block_wait::Named;
use crate::domain::link::LinkChange;
use crate::domain::refusal::{Refusal, SyncError};
use crate::domain::task::Staleness;
use crate::entropy::test_support::CountingEntropy;
use crate::store::Store;
use crate::store::memory::MemoryStore;

/// Result type of the suite.
type TestResult = Result<(), SyncError>;

/// The repository the projects of the suite list.
const REPOSITORY: &str = "acme/app";

/// Returns the request that files an unclaimed task titled `title` under
/// milestone 1.
fn plain(title: &str) -> TaskRequest {
    TaskRequest {
        spike: ag_sync_types::spike::Draft::default(),
        acceptance_criteria: vec!["It works".to_owned()],
        brief: format!("Goal of {title}\nDone when it works"),
        claim: false,
        depends_on: Vec::new(),
        follows_up: None,
        found_in: None,
        human_input: Some(Forecast::none()),
        kind: TaskKind::Task,
        links: Vec::new(),
        milestone: 1,
        not_duplicates: Vec::new(),
        repository: None,
        session: Some("api".to_owned()),
        title: title.to_owned(),
        worker: None,
    }
}

/// Returns a link to `target`.
fn link(target: &str) -> TaskLink {
    TaskLink {
        label: None,
        target: target.to_owned(),
    }
}

/// Returns a harness whose project lists [`REPOSITORY`] and holds two
/// tasks with distinct words.
async fn with_tasks() -> Result<Harness, SyncError> {
    let harness = Harness::new().await?;
    harness
        .service
        .change_repositories(
            &harness.project,
            &octocat(),
            (&[REPOSITORY.to_owned()], &[]),
            None,
        )
        .await?;
    for title in ["Reconnect the oven", "Draw the seed chart"] {
        let mut request = plain(title);
        request.repository = Some(REPOSITORY.to_owned());
        harness
            .service
            .create_task(&harness.project, &octocat(), &request)
            .await?;
    }

    Ok(harness)
}

#[tokio::test]
async fn a_task_changes_its_kind_blocks_and_unblocks_and_changes_its_links() -> TestResult {
    // Arrange
    let harness = with_tasks().await?;
    let service = &harness.service;
    let project = &harness.project;

    // Act
    let bug = service
        .change_task_kind(
            project,
            &octocat(),
            1,
            (TaskKind::Bug, Some(&link("https://example.com/run/1"))),
            Some("api"),
        )
        .await?;
    let (blocked, changed) = service
        .set_task_blocked(
            project,
            &octocat(),
            1,
            (Some("Waits for a key"), None),
            Named::default(),
            None,
        )
        .await?;
    let (unblocked, unblocked_changed) = service
        .set_task_blocked(
            project,
            &octocat(),
            1,
            (None, Some("The key came")),
            Named::default(),
            None,
        )
        .await?;
    let linked = service
        .change_task_links(
            project,
            &octocat(),
            1,
            LinkChange {
                add: vec![link("branch-one"), link("branch-two")],
                remove: Vec::new(),
            },
            None,
        )
        .await?;
    let trimmed = service
        .change_task_links(
            project,
            &octocat(),
            1,
            LinkChange {
                add: Vec::new(),
                remove: vec!["branch-one".to_owned()],
            },
            None,
        )
        .await?;

    // Assert
    assert_eq!(bug.task.kind, TaskKind::Bug);
    assert!(changed);
    assert_eq!(
        blocked.task.blocked.map(|blocked| blocked.reason),
        Some("Waits for a key".to_owned())
    );
    assert!(unblocked_changed);
    assert_eq!(unblocked.task.blocked, None);
    assert_eq!(linked.task.links.as_deref().unwrap_or_default().len(), 2);
    assert_eq!(
        trimmed
            .task
            .links
            .as_deref()
            .unwrap_or_default()
            .iter()
            .map(|link| link.target.as_str())
            .collect::<Vec<_>>(),
        ["branch-two"]
    );

    Ok(())
}

#[tokio::test]
async fn the_request_forms_of_the_task_changes_act_as_the_requesting_person() -> TestResult {
    // Arrange
    let harness = with_tasks().await?;
    let service = &harness.service;
    let project = &harness.project;
    let admin = actor();

    // Act
    let kind = service
        .change_task_kind_for(
            project,
            1,
            &ChangeTaskKind {
                actor: admin.clone(),
                found_in: Some(link("https://example.com/run/2")),
                kind: TaskKind::Bug,
                session: Some("api".to_owned()),
            },
        )
        .await?;
    let blocked = service
        .set_task_blocked_for(
            project,
            1,
            &SetTaskBlocked {
                actor: admin.clone(),
                note: None,
                reason: Some("Waits for review".to_owned()),
                session: None,
            },
        )
        .await?;
    let links = service
        .change_task_links_for(
            project,
            1,
            &ChangeTaskLinks {
                actor: admin.clone(),
                add: vec![link("plan-entry")],
                remove: Vec::new(),
                session: None,
            },
        )
        .await?;

    // Assert
    assert_eq!(kind.task.kind, TaskKind::Bug);
    assert!(blocked.task.blocked.is_some());
    assert_eq!(links.task.links.as_deref().unwrap_or_default().len(), 1);

    Ok(())
}

#[tokio::test]
async fn the_request_forms_of_the_dependency_milestone_and_repository_changes_act_as_the_person()
-> TestResult {
    // Arrange
    let harness = with_tasks().await?;
    let service = &harness.service;
    let project = &harness.project;
    let admin = actor();
    let two = service
        .create_milestone(
            project,
            &octocat(),
            ("Second", "Another goal", &[]),
            &[],
            (None, None),
        )
        .await?;

    // Act
    let dependency = service
        .change_task_dependencies_for(
            project,
            2,
            &ChangeTaskDependencies {
                actor: admin.clone(),
                add: vec![1],
                remove: Vec::new(),
                session: Some("api".to_owned()),
            },
        )
        .await?;
    let independent = service
        .change_task_dependencies_for(
            project,
            2,
            &ChangeTaskDependencies {
                actor: admin.clone(),
                add: Vec::new(),
                remove: vec![1],
                session: None,
            },
        )
        .await?;
    let filed = service
        .set_task_milestone_for(
            project,
            2,
            &SetTaskMilestone {
                actor: admin.clone(),
                milestone: two.number,
            },
        )
        .await?;
    let refiled = service
        .set_task_milestone(project, &octocat(), 2, 1)
        .await?;
    let repository = service
        .set_task_repository_for(
            project,
            2,
            &SetTaskRepository {
                actor: admin.clone(),
                repository: REPOSITORY.to_owned(),
                session: None,
            },
        )
        .await?;
    let named = service
        .set_task_repository(project, &octocat(), 1, (REPOSITORY, Some("api")))
        .await?;
    let listed = service
        .change_repositories_for(
            project,
            &ChangeProjectRepositories {
                actor: admin,
                add: vec!["acme/docs".to_owned()],
                remove: Vec::new(),
                session: None,
            },
        )
        .await?;

    // Assert
    assert_eq!(
        dependency
            .dependencies
            .map(|tasks| tasks.iter().map(|task| task.number).collect::<Vec<_>>()),
        Some(vec![1])
    );
    assert_eq!(independent.dependencies, Some(Vec::new()));
    assert_eq!(filed.milestone.number, two.number);
    assert_eq!(refiled.milestone.number, 1);
    assert_eq!(repository.task.repository.as_deref(), Some(REPOSITORY));
    assert_eq!(named.task.repository.as_deref(), Some(REPOSITORY));
    assert_eq!(listed.repositories, [REPOSITORY, "acme/docs"]);

    Ok(())
}

#[tokio::test]
async fn milestones_are_created_read_edited_moved_closed_and_reopened() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    let project = &harness.project;
    let admin = actor();

    // Act
    let second = service
        .create_milestone_for(
            project,
            &CreateMilestone {
                acceptance_criteria: vec!["It ships".to_owned()],
                actor: admin.clone(),
                after: None,
                before: None,
                depends_on: Vec::new(),
                goal: "Ship the second thing.".to_owned(),
                title: "Second".to_owned(),
            },
        )
        .await?;
    let third = service
        .create_milestone_for(
            project,
            &CreateMilestone {
                acceptance_criteria: Vec::new(),
                actor: admin.clone(),
                after: None,
                before: Some(1),
                depends_on: Vec::new(),
                goal: String::new(),
                title: "Third".to_owned(),
            },
        )
        .await?;
    let read = service.milestone(project, second.milestone.number).await?;
    let listed = service.list_milestones(project).await?;
    let edited = service
        .edit_milestone_for(
            project,
            second.milestone.number,
            &EditMilestone {
                acceptance_criteria: None,
                actor: admin.clone(),
                goal: Some("Ship the second thing well.".to_owned()),
                title: Some("Second, again".to_owned()),
            },
        )
        .await?;
    let moved = service
        .move_milestone_for(
            project,
            second.milestone.number,
            &MoveMilestone {
                actor: admin.clone(),
                after: None,
                before: Some(third.milestone.number),
                session: None,
            },
        )
        .await?;
    let depending = service
        .change_milestone_dependencies_for(
            project,
            third.milestone.number,
            &ChangeMilestoneDependencies {
                actor: admin.clone(),
                add: vec![second.milestone.number],
                remove: Vec::new(),
                session: Some("api".to_owned()),
            },
        )
        .await?;

    // Assert
    assert_eq!(second.milestone.title, "Second");
    assert_eq!(third.milestone.number, 3);
    assert_eq!(read.milestone.goal, "Ship the second thing.");
    assert_eq!(
        listed
            .milestones
            .iter()
            .map(|milestone| milestone.number)
            .collect::<Vec<_>>(),
        [1, 2, 3]
    );
    assert_eq!(edited.milestone.title, "Second, again");
    assert_eq!(moved.milestone.number, second.milestone.number);
    assert_eq!(
        depending
            .dependencies
            .iter()
            .map(|milestone| milestone.number)
            .collect::<Vec<_>>(),
        [second.milestone.number]
    );

    Ok(())
}

#[tokio::test]
async fn a_milestone_is_closed_and_reopened_by_request_or_by_a_session() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    let project = &harness.project;
    let admin = actor();
    let second = service
        .create_milestone(
            project,
            &octocat(),
            ("Second", "Another goal", &["It ships".to_owned()]),
            &[],
            (None, None),
        )
        .await?;

    // Act
    let closed = service
        .close_milestone_for(
            project,
            second.number,
            &CloseMilestone {
                actor: admin.clone(),
                criteria_met: Some(vec![1]),
                status: MilestoneStatus::Done,
            },
        )
        .await?;
    let reopened = service
        .reopen_milestone_for(
            project,
            second.number,
            &TaskAction {
                actor: admin.clone(),
            },
        )
        .await?;
    service
        .close_milestone(
            project,
            &octocat(),
            second.number,
            MilestoneStatus::Canceled,
            None,
        )
        .await?;
    let again = service
        .reopen_milestone(project, &octocat(), second.number)
        .await?;

    // Assert
    assert_eq!(closed.milestone.status, MilestoneStatus::Done);
    assert_eq!(reopened.milestone.status, MilestoneStatus::Open);
    assert_eq!(again.status, MilestoneStatus::Open);

    Ok(())
}

#[tokio::test]
async fn standing_decisions_and_ideas_are_set_listed_and_revoked_by_request() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    let project = &harness.project;
    let admin = actor();

    // Act
    let none_yet = service.decisions(project).await?;
    let set = service
        .set_decision(
            project,
            "merge",
            &SetStandingDecision {
                actor: admin.clone(),
                text: "Always the app repository.".to_owned(),
            },
        )
        .await?;
    let listed = service.decisions(project).await?;
    service
        .revoke_decision(
            project,
            "merge",
            &TaskAction {
                actor: admin.clone(),
            },
        )
        .await?;
    let revoked = service.decisions(project).await?;
    let unknown = service
        .revoke_decision(
            project,
            "no-such-topic",
            &TaskAction {
                actor: admin.clone(),
            },
        )
        .await;
    let taken = service
        .submit_idea_for(
            project,
            &SubmitIdea {
                actor: admin,
                text: "Add a search page".to_owned(),
            },
        )
        .await?;
    let ideas = service.ideas(project).await?;

    // Assert
    assert_eq!(none_yet.decisions, Vec::new());
    assert_eq!(set.text, "Always the app repository.");
    assert_eq!(listed.decisions, vec![set]);
    assert_eq!(revoked.decisions, Vec::new());
    assert!(matches!(
        unknown,
        Err(SyncError::Refused(Refusal::Invalid(_)))
    ));
    assert_eq!(
        ideas
            .ideas
            .iter()
            .map(|idea| idea.id.clone())
            .collect::<Vec<_>>(),
        [taken.id]
    );

    Ok(())
}

#[tokio::test]
async fn review_schedules_are_set_edited_listed_removed_and_preset_by_request() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    let project = &harness.project;
    let admin = actor();
    let set = |edit| SetReviewSchedule {
        actor: admin.clone(),
        edit,
    };

    // Act
    let none_yet = service.review_schedules(project).await?;
    let without_milestone = service
        .set_review_schedule(project, "security", &set(ScheduleEdit::default()))
        .await;
    let first = service
        .set_review_schedule(
            project,
            "security",
            &set(ScheduleEdit {
                milestone: Some(1),
                ..ScheduleEdit::default()
            }),
        )
        .await?;
    let edited = service
        .set_review_schedule(
            project,
            "security",
            &set(ScheduleEdit {
                every_days: Some(7),
                ..ScheduleEdit::default()
            }),
        )
        .await?;
    let unknown = service
        .set_review_schedule(project, "speed", &set(ScheduleEdit::default()))
        .await;
    let preset = service
        .apply_review_preset(
            project,
            &ApplyReviewPreset {
                actor: admin.clone(),
                milestone: 1,
            },
        )
        .await?;
    service
        .remove_review_schedule(
            project,
            "board",
            &TaskAction {
                actor: admin.clone(),
            },
        )
        .await?;
    let removed = service.review_schedules(project).await?;
    let unknown_removal = service
        .remove_review_schedule(project, "speed", &TaskAction { actor: admin })
        .await;

    // Assert
    assert_eq!(none_yet.schedules, Vec::new());
    assert!(matches!(
        without_milestone,
        Err(SyncError::Refused(Refusal::Invalid(message))) if message.starts_with("milestone")
    ));
    assert_eq!(first.schedule.lens, Lens::Security);
    assert_eq!(
        first.schedule.every_days, 14,
        "the lens's preset fills the rest"
    );
    assert_eq!(first.schedule.milestone, 1);
    assert_eq!(edited.schedule.every_days, 7);
    assert_eq!(
        edited.schedule.time_box_hours, 4,
        "an edit keeps what it leaves out"
    );
    assert!(matches!(
        unknown,
        Err(SyncError::Refused(Refusal::Invalid(_)))
    ));
    assert_eq!(preset.schedules.len(), 6);
    assert_eq!(preset.schedules.get(1), Some(&edited));
    assert_eq!(removed.schedules.len(), 5);
    assert!(matches!(
        unknown_removal,
        Err(SyncError::Refused(Refusal::Invalid(_)))
    ));

    Ok(())
}

#[tokio::test]
async fn members_are_invited_accepted_listed_removed_and_hand_the_project_on() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    let project = &harness.project;
    let guest = access(STRANGER, OWNER, PROJECT_KEY)?;
    let admin = actor();

    // Act
    let invited = service
        .invite(
            project,
            &InviteMember {
                github_id: STRANGER,
            },
        )
        .await?;
    let waiting = service.invitations(STRANGER).await?;
    let owner_view = service.members(project).await?;
    let accepted = service.accept_invitation(STRANGER, &invited.id).await?;
    let guests = service.member_projects(STRANGER).await?;
    let keys = service.project_keys(STRANGER).await?;
    let both = service.members(project).await?;
    service
        .leave_project(
            &guest,
            &TaskAction {
                actor: hubot_actor(),
            },
        )
        .await?;
    let alone = service.members(project).await?;
    let again = service
        .invite(
            project,
            &InviteMember {
                github_id: STRANGER,
            },
        )
        .await?;
    service.revoke_invitation(project, &again.id).await?;
    let third = service
        .invite(
            project,
            &InviteMember {
                github_id: STRANGER,
            },
        )
        .await?;
    service.decline_invitation(STRANGER, &third.id).await?;
    let fourth = service
        .invite(
            project,
            &InviteMember {
                github_id: STRANGER,
            },
        )
        .await?;
    service.accept_invitation(STRANGER, &fourth.id).await?;
    service
        .remove_member(project, &STRANGER.to_string(), &TaskAction { actor: admin })
        .await?;
    let fifth = service
        .invite(
            project,
            &InviteMember {
                github_id: STRANGER,
            },
        )
        .await?;
    service.accept_invitation(STRANGER, &fifth.id).await?;
    service
        .transfer_ownership(project, &STRANGER.to_string())
        .await?;
    let handed = service
        .members(&access(STRANGER, STRANGER, PROJECT_KEY)?)
        .await?;
    let missing = service
        .accept_invitation(STRANGER, "not-an-invitation")
        .await;

    // Assert
    assert_eq!(waiting.invitations.len(), 1);
    assert_eq!(owner_view.invitations.len(), 1);
    assert_eq!(accepted.key, PROJECT_KEY);
    assert_eq!(guests.len(), 1);
    assert_eq!(keys, [PROJECT_KEY]);
    assert_eq!(both.members.len(), 2);
    assert_eq!(alone.members.len(), 1);
    assert_eq!(
        handed.members.first().map(|member| member.role),
        Some(MemberRole::Owner)
    );
    assert!(matches!(missing, Err(SyncError::Refused(_))));

    Ok(())
}

/// Returns the person the guest of the suite acts as.
fn hubot_actor() -> ag_sync_types::model::Actor {
    ag_sync_types::model::Actor {
        github_id: STRANGER,
        github_login: hubot().github_login,
    }
}

#[tokio::test]
async fn an_account_revokes_all_its_tokens_at_once() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    let request = CreateToken {
        github_login: "octocat".to_owned(),
        name: "laptop".to_owned(),
    };
    service.create_token(OWNER, &request).await?;
    let second = service.create_token(OWNER, &request).await?;

    // Act
    service.revoke_all_tokens(OWNER).await?;
    let listed = service.list_tokens(OWNER).await?;
    let authenticated = service.authenticate(&second.token).await?;

    // Assert
    assert_eq!(listed.tokens, Vec::new());
    assert_eq!(authenticated, None);

    Ok(())
}

#[tokio::test]
async fn the_onboarding_funnel_counts_the_projects_of_a_window() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let window = format!(
        "from_ms={}&to_ms={}",
        harness.clock.now_ms() - 1,
        harness.clock.now_ms() + 1
    );

    // Act
    let funnel = harness.service.onboarding_funnel(Some(&window)).await?;
    let refused = harness.service.onboarding_funnel(Some("from_ms=x")).await;

    // Assert
    assert_eq!(funnel.created, 1);
    assert!(matches!(
        refused,
        Err(SyncError::Refused(Refusal::Invalid(_)))
    ));

    Ok(())
}

#[tokio::test]
async fn a_write_wakes_the_notifier_and_the_wait_worker_only_when_the_service_has_them()
-> TestResult {
    // Arrange
    let wake = Arc::new(Notify::new());
    let service = SyncService::new(
        Arc::new(MemoryStore::default()),
        Arc::new(ManualClock::new()),
        Arc::new(CountingEntropy::default()),
        STALE_AFTER_MS,
        Arc::new(Notify::new()),
    );
    service.wake_notices();
    let wait_wake = Arc::new(Notify::new());
    let service = service
        .with_notice_wake(Some(Arc::clone(&wake)))
        .with_wait_wake(Some(Arc::clone(&wait_wake)));

    // Act
    service.wake_notices();
    let woken = tokio::time::timeout(Duration::from_secs(5), wake.notified()).await;
    let wait_woken = tokio::time::timeout(Duration::from_secs(5), wait_wake.notified()).await;

    // Assert
    assert!(woken.is_ok());
    assert!(wait_woken.is_ok());

    Ok(())
}

#[tokio::test]
async fn a_follow_up_names_the_closed_task_it_follows_and_the_runway_reads_the_overview()
-> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    let project = &harness.project;
    let mut claimed = plain("Reconnect the oven");
    claimed.claim = true;
    let held = service.create_task(project, &octocat(), &claimed).await?;
    service
        .finish_task(
            project,
            &octocat(),
            1,
            &held.claim_id.unwrap_or_default(),
            ("Reconnected", None, false, None),
            None,
        )
        .await?;
    service.reopen_milestone(project, &octocat(), 1).await?;
    let mut follow = plain("Draw the seed chart");
    follow.follows_up = Some(1);
    service.create_task(project, &octocat(), &follow).await?;

    // Act
    let detail = service.detail(project, 2, None).await?;
    let overview = harness
        .store
        .overview(
            project,
            1,
            1,
            Staleness {
                now_ms: harness.clock.now_ms(),
                stale_after_ms: STALE_AFTER_MS,
            },
        )
        .await?;
    let runway = runway_of(&overview);

    // Assert
    assert_eq!(detail.follows_up.map(|task| task.number), Some(1));
    assert_eq!(runway.gates, Vec::new());

    Ok(())
}

#[tokio::test]
async fn a_milestone_read_shows_closed_tasks_even_when_open_ones_fill_the_group() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    let project = &harness.project;
    let syllables = [
        "ba", "ko", "mi", "su", "te", "ra", "no", "li", "pe", "do", "fu", "ga",
    ];
    let words: Vec<String> = syllables
        .iter()
        .flat_map(|first| {
            syllables
                .iter()
                .map(move |second| format!("{first}{second}"))
        })
        .collect();
    let mut claimed = plain(&words[0]);
    claimed.claim = true;
    let held = service.create_task(project, &octocat(), &claimed).await?;
    for word in &words[1..=2 * super::MILESTONE_GROUP_ROWS + 1] {
        service
            .create_task(project, &octocat(), &plain(word))
            .await?;
    }
    service
        .finish_task(
            project,
            &octocat(),
            1,
            &held.claim_id.unwrap_or_default(),
            ("Done", None, false, None),
            None,
        )
        .await?;

    // Act
    let read = service.read_milestone(project, 1).await?;

    // Assert
    assert_eq!(read.open.len(), super::MILESTONE_GROUP_ROWS);
    assert_eq!(read.more_open, super::MILESTONE_GROUP_ROWS + 1);
    assert_eq!(read.closed.len(), 1);
    assert_eq!(read.more_closed, 0);

    Ok(())
}

#[tokio::test]
async fn a_criterion_that_names_a_person_is_listed_until_the_tasks_question_is_answered()
-> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    let owner = octocat();
    let project = &harness.project;
    let criteria = ["The owner confirms the design".to_owned()];
    let asking = TaskRequest {
        acceptance_criteria: criteria.to_vec(),
        human_input: Some(Forecast {
            kind: Some(Kind::Approval),
            level: Level::Certain,
            topic: None,
            what: Some("Confirm the design?".to_owned()),
            when: Some(When::AtLanding),
        }),
        ..plain("Draw the seed chart")
    };
    service.create_task(project, &owner, &asking).await?;
    let edit = || {
        service.edit_task(
            project,
            &owner,
            1,
            (None, None, Some(&criteria)),
            (None, None),
            None,
        )
    };

    // Act
    let open = edit().await?;
    service
        .record_human_input_for(
            project,
            1,
            &RecordHumanInput {
                actor: actor(),
                text: "Confirmed".to_owned(),
            },
        )
        .await?;
    let answered = edit().await?;

    // Assert
    assert_eq!(open.person_findings.unforecast, [1]);
    assert_eq!(answered.person_findings.unforecast, Vec::<usize>::new());

    Ok(())
}
