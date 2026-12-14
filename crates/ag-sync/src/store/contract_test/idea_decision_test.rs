//! The owner's decision on an idea's proposal: the milestone and tasks an
//! accept creates in one step, the proposal it applies, what a refusal leaves
//! alone, who may decide, and the event each decision appends.

use ag_sync_types::idea::IdeaState;
use ag_sync_types::limit::IDEA_REJECTION_MAX_CHARS;
use ag_sync_types::model::{EventKind, MilestoneStatus, TaskKind};
use ag_sync_types::proposal::{
    NewMilestone as ProposedNewMilestone, Proposal, ProposedMilestone, ProposedTask,
};

use super::support_test::{
    Joinable, STRANGER, TestResult, close_as, key, new_milestone, new_task, seed, seed_project,
};
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::idea::IdeaId;
use crate::domain::milestone::MilestoneDraft;
use crate::domain::project::ProjectAccess;
use crate::domain::refusal::{Refusal, SyncError};
use crate::service::test_support::octocat;
use crate::store::{Acceptance, Filing, NewMilestone, NewTask, PlannedTask, Store};

/// The first millisecond of the UTC day the scenarios run on.
const DAY: u64 = 20_000 * 86_400_000;

/// What a scenario reads of an event: its kind, body, actor, session, task,
/// and milestone.
type Logged = (
    EventKind,
    Option<String>,
    String,
    Option<String>,
    Option<u64>,
    Option<u64>,
);

/// Returns the identifier of the idea numbered `number`.
fn id(number: u64) -> TestResult<IdeaId> {
    IdeaId::parse(&format!("idea_{number:024x}"))
        .ok_or_else(|| SyncError::Internal("not an idea identifier".into()))
}

/// Returns the task of a proposal titled `title`.
fn proposed(title: &str, depends_on_new: &[u64]) -> ProposedTask {
    ProposedTask {
        acceptance_criteria: vec![format!("{title} works")],
        brief: format!("Brief of {title}"),
        depends_on: Vec::new(),
        depends_on_new: depends_on_new.to_vec(),
        human_input: None,
        kind: TaskKind::Task,
        links: Vec::new(),
        repository: None,
        title: title.to_owned(),
    }
}

/// Returns a proposal that creates a milestone titled `Search` and tasks
/// titled `titles`, each after the one before it.
fn creating(titles: &[&str]) -> Proposal {
    Proposal {
        milestone: ProposedMilestone::New(ProposedNewMilestone {
            acceptance_criteria: Vec::new(),
            depends_on: Vec::new(),
            goal: "Find work".to_owned(),
            title: "Search".to_owned(),
        }),
        questions: vec!["Which repository?".to_owned()],
        tasks: titles
            .iter()
            .zip(0_u64..)
            .map(|(title, index)| {
                let after: Vec<u64> = if index == 0 { Vec::new() } else { vec![index] };

                proposed(title, &after)
            })
            .collect(),
    }
}

/// Returns the acceptance that applies `proposal` into `filing`, as the
/// service builds it: every task unclaimed, behind its own guard.
fn acceptance(filing: Filing, proposal: Proposal) -> TestResult<Acceptance> {
    let tasks = proposal
        .tasks
        .iter()
        .map(|task| -> TestResult<PlannedTask> {
            Ok(PlannedTask {
                depends_on_new: task.depends_on_new.clone(),
                task: NewTask {
                    guard: Some(Vec::new()),
                    ..new_task(&task.title)?
                },
            })
        })
        .collect::<TestResult<Vec<_>>>()?;

    Ok(Acceptance {
        milestone: filing,
        proposal,
        tasks,
    })
}

/// Returns the milestone [`creating`] creates, as the service builds it.
fn new_filing() -> TestResult<Filing> {
    Ok(Filing::New(NewMilestone {
        draft: MilestoneDraft::new("Search", "Find work")?,
        ..new_milestone("Search")?
    }))
}

/// Takes the idea `number` as octocat, has a planner propose `proposal` for
/// it, and returns its identifier.
async fn waiting(
    store: &dyn Store,
    access: &ProjectAccess,
    number: u64,
    proposal: &Proposal,
) -> TestResult<IdeaId> {
    let named = id(number)?;
    store
        .submit_idea(
            access,
            &named,
            "Search the seed list",
            &octocat(),
            DAY + number,
        )
        .await?;
    let taken = store.take_idea(DAY + 50).await?;
    assert_eq!(
        taken.map(|taken| taken.idea.id),
        Some(named.as_str().to_owned()),
        "the idea is the oldest that waits"
    );
    assert!(
        store
            .propose_idea(access, &named, DAY + 50, proposal, DAY + 60)
            .await?
    );

    Ok(named)
}

/// Returns the events the project's log holds after `after`.
async fn logged(store: &dyn Store, access: &ProjectAccess, after: u64) -> TestResult<Vec<Logged>> {
    Ok(store
        .changes(access, after, 500)
        .await?
        .events
        .into_iter()
        .map(|event| {
            (
                event.kind,
                event.body,
                event.actor,
                event.session,
                event.task,
                event.milestone,
            )
        })
        .collect())
}

/// Returns the latest `seq` of the project's log.
async fn latest(store: &dyn Store, access: &ProjectAccess) -> TestResult<u64> {
    Ok(store.changes(access, 0, 1).await?.latest_seq)
}

/// Returns whether `outcome` is the refusal `refusal`.
fn refused<Value>(outcome: &Result<Value, SyncError>, refusal: &Refusal) -> bool {
    matches!(outcome, Err(SyncError::Refused(found)) if found == refusal)
}

/// Returns the message of an invalid-value refusal, if `outcome` is one.
fn invalid<Value>(outcome: Result<Value, SyncError>) -> Option<String> {
    match outcome {
        Err(SyncError::Refused(Refusal::Invalid(message))) => Some(message),
        _ => None,
    }
}

pub(crate) async fn an_accept_creates_the_milestone_and_the_tasks_in_one_step_and_logs_them(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed_project(store).await?;
    let access = key()?;
    let proposal = creating(&["Index the seed list", "Search the index"]);
    let named = waiting(store, &access, 1, &proposal).await?;
    let before = latest(store, &access).await?;

    // Act
    let accepted = store
        .accept_idea(
            &access,
            &named,
            acceptance(new_filing()?, proposal.clone())?,
            &octocat(),
            DAY + 100,
        )
        .await?;
    let read = store.idea(&access, &named).await?;
    let milestones = store.milestones(&access).await?;
    let first = store.task(&access, 1, None).await?;
    let second = store.task(&access, 2, None).await?;
    let log = logged(store, &access, before).await?;

    // Assert
    assert_eq!(accepted.milestone, 1);
    assert_eq!(
        accepted
            .tasks
            .iter()
            .map(|entry| (entry.task.number, entry.task.title.as_str()))
            .collect::<Vec<_>>(),
        [(1, "Index the seed list"), (2, "Search the index")]
    );
    assert_eq!(accepted.idea, read);
    assert_eq!(read.state, IdeaState::Accepted);
    assert_eq!(read.proposal, Some(proposal));
    assert_eq!(
        milestones
            .iter()
            .map(|milestone| (milestone.number, milestone.title.as_str(), milestone.status))
            .collect::<Vec<_>>(),
        [(1, "Search", MilestoneStatus::Open)]
    );
    assert_eq!(first.milestone.number, 1);
    assert_eq!(second.milestone.number, 1);
    assert_eq!(second.depends_on, [1], "a task waits on the one before it");
    let created = |kind, task: Option<u64>| -> Logged {
        (kind, None, "octocat".to_owned(), None, task, Some(1))
    };
    assert_eq!(
        log,
        [
            created(EventKind::MilestoneCreated, None),
            created(EventKind::TaskCreated, Some(1)),
            created(EventKind::TaskCreated, Some(2)),
            (
                EventKind::IdeaAccepted,
                Some(format!("{}: milestone 1, tasks #1, #2", named.as_str())),
                "octocat".to_owned(),
                None,
                None,
                None,
            ),
        ],
        "the owner's events: the milestone, each task, then the idea"
    );

    Ok(())
}

pub(crate) async fn an_edited_proposal_is_what_an_accept_applies_and_the_idea_keeps(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    let access = key()?;
    let stored = Proposal {
        milestone: ProposedMilestone::Existing(1),
        ..creating(&["Index the seed list"])
    };
    let edited = Proposal {
        milestone: ProposedMilestone::Existing(1),
        questions: Vec::new(),
        ..creating(&["Index the whole board", "Search the index"])
    };
    let named = waiting(store, &access, 1, &stored).await?;

    // Act
    let accepted = store
        .accept_idea(
            &access,
            &named,
            acceptance(Filing::Existing(1), edited.clone())?,
            &octocat(),
            DAY + 100,
        )
        .await?;
    let read = store.idea(&access, &named).await?;
    let milestones = store.milestones(&access).await?;
    let task = store.task(&access, 2, None).await?;

    // Assert
    assert_eq!(accepted.milestone, 1);
    assert_eq!(accepted.tasks.len(), 2);
    assert_eq!(read.proposal, Some(edited), "the idea keeps what applied");
    assert_eq!(
        milestones.len(),
        1,
        "an open milestone is not created again"
    );
    assert_eq!(task.entry.task.title, "Search the index");
    assert_eq!(task.milestone.number, 1);

    Ok(())
}

pub(crate) async fn a_refused_accept_applies_nothing_and_leaves_the_idea_proposed(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    let access = key()?;
    store
        .create_task(&access, new_task("Index the seed list")?)
        .await?;
    store
        .create_milestone(&access, new_milestone("Later")?)
        .await?;
    close_as(store, 2, MilestoneStatus::Canceled, TEST_NOW_MS).await?;
    let proposal = creating(&["Search the index", "Index the seed list"]);
    let named = waiting(store, &access, 1, &proposal).await?;
    let before = latest(store, &access).await?;
    let milestones_before = store.milestones(&access).await?;

    // Act
    let duplicate = store
        .accept_idea(
            &access,
            &named,
            acceptance(new_filing()?, proposal.clone())?,
            &octocat(),
            DAY + 100,
        )
        .await;
    let closed = store
        .accept_idea(
            &access,
            &named,
            acceptance(Filing::Existing(2), proposal.clone())?,
            &octocat(),
            DAY + 101,
        )
        .await;
    let after = latest(store, &access).await?;
    let read = store.idea(&access, &named).await?;
    let milestones_after = store.milestones(&access).await?;
    let next = store.create_task(&access, new_task("Next")?).await?.value;

    // Assert
    assert!(
        matches!(
            duplicate,
            Err(SyncError::Refused(Refusal::PossibleDuplicatesInCall(_)))
        ),
        "{duplicate:?}"
    );
    assert!(
        invalid(closed).is_some_and(|message| message.starts_with("milestone")),
        "a canceled milestone takes no task"
    );
    assert_eq!(
        after, before,
        "a refusal appends no event, not even a milestone's"
    );
    assert_eq!(
        milestones_after, milestones_before,
        "no milestone was created"
    );
    assert_eq!(read.state, IdeaState::Proposed);
    assert_eq!(read.proposal, Some(proposal));
    assert_eq!(next.task.number, 2, "no task took a number");

    Ok(())
}

pub(crate) async fn the_owner_rejects_a_proposal_with_a_reason_and_nothing_is_created(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    let access = key()?;
    let proposal = creating(&["Index the seed list"]);
    let first = waiting(store, &access, 1, &proposal).await?;
    let second = waiting(store, &access, 2, &proposal).await?;
    let third = waiting(store, &access, 3, &proposal).await?;
    let before = latest(store, &access).await?;
    let too_long = "x".repeat(IDEA_REJECTION_MAX_CHARS + 1);

    // Act
    let rejected = store
        .reject_idea(
            &access,
            &first,
            "  Not\u{200b} this\nquarter ",
            &octocat(),
            DAY + 100,
        )
        .await?;
    let bare = store
        .reject_idea(&access, &second, "", &octocat(), DAY + 101)
        .await?;
    let refused_reason = store
        .reject_idea(&access, &third, &too_long, &octocat(), DAY + 102)
        .await;
    let read = store.idea(&access, &first).await?;
    let still = store.idea(&access, &third).await?;
    let log = logged(store, &access, before).await?;
    let milestones = store.milestones(&access).await?;
    let next = store.create_task(&access, new_task("Next")?).await?.value;

    // Assert
    assert_eq!(rejected.state, IdeaState::Rejected);
    assert_eq!(rejected, read);
    assert_eq!(
        read.proposal,
        Some(proposal),
        "the proposal stays as it was"
    );
    assert_eq!(bare.state, IdeaState::Rejected);
    assert!(
        invalid(refused_reason).is_some_and(|message| message.starts_with("reason")),
        "a reason is limited"
    );
    assert_eq!(still.state, IdeaState::Proposed);
    let event = |body: String| -> Logged {
        (
            EventKind::IdeaRejected,
            Some(body),
            "octocat".to_owned(),
            None,
            None,
            None,
        )
    };
    assert_eq!(
        log,
        [
            event(format!("{}: Not this quarter", first.as_str())),
            event(second.as_str().to_owned()),
        ]
    );
    assert_eq!(milestones.len(), 1, "a reject creates no milestone");
    assert_eq!(next.task.number, 1, "a reject creates no task");

    Ok(())
}

pub(crate) async fn only_the_owner_decides_and_a_member_is_refused_before_anything_else(
    store: &dyn Joinable,
) -> TestResult {
    // Arrange
    seed(store).await?;
    store.join(&key()?.project, STRANGER).await?;
    let member = ProjectAccess {
        member: STRANGER,
        project: key()?.project,
    };
    let access = key()?;
    let proposal = creating(&["Index the seed list"]);
    let named = waiting(store, &access, 1, &proposal).await?;
    let before = latest(store, &access).await?;

    // Act
    let member_accepts = store
        .accept_idea(
            &member,
            &named,
            acceptance(new_filing()?, proposal.clone())?,
            &octocat(),
            DAY + 100,
        )
        .await;
    let member_rejects = store
        .reject_idea(&member, &named, "No", &octocat(), DAY + 100)
        .await;
    let member_missing = store
        .reject_idea(&member, &id(9)?, "No", &octocat(), DAY + 100)
        .await;
    let after = latest(store, &access).await?;
    let waiting_still = store.idea(&access, &named).await?;
    store.leave(&key()?.project, STRANGER).await?;
    let gone = store
        .reject_idea(&member, &named, "No", &octocat(), DAY + 104)
        .await;

    // Assert
    assert!(
        refused(&member_accepts, &Refusal::NotOwner),
        "{member_accepts:?}"
    );
    assert!(
        refused(&member_rejects, &Refusal::NotOwner),
        "{member_rejects:?}"
    );
    assert!(
        refused(&member_missing, &Refusal::NotOwner),
        "a member learns nothing of ideas: {member_missing:?}"
    );
    assert!(refused(&gone, &Refusal::ProjectNotFound), "{gone:?}");
    assert_eq!(after, before, "a refused decision appends nothing");
    assert_eq!(waiting_still.state, IdeaState::Proposed);

    Ok(())
}

pub(crate) async fn only_an_idea_that_is_proposed_is_decided_and_only_once(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    let access = key()?;
    let proposal = creating(&["Index the seed list"]);
    let accepted = waiting(store, &access, 3, &proposal).await?;
    store
        .submit_idea(&access, &id(2)?, "Not planned yet", &octocat(), DAY + 2)
        .await?;
    store
        .accept_idea(
            &access,
            &accepted,
            acceptance(new_filing()?, proposal.clone())?,
            &octocat(),
            DAY + 90,
        )
        .await?;
    let before = latest(store, &access).await?;

    // Act
    let early = store
        .accept_idea(
            &access,
            &id(2)?,
            acceptance(new_filing()?, proposal.clone())?,
            &octocat(),
            DAY + 101,
        )
        .await;
    let early_reject = store
        .reject_idea(&access, &id(2)?, "No", &octocat(), DAY + 101)
        .await;
    let again = store
        .accept_idea(
            &access,
            &accepted,
            acceptance(new_filing()?, proposal.clone())?,
            &octocat(),
            DAY + 102,
        )
        .await;
    let rejects_accepted = store
        .reject_idea(&access, &accepted, "No", &octocat(), DAY + 102)
        .await;
    let missing = store
        .accept_idea(
            &access,
            &id(9)?,
            acceptance(new_filing()?, proposal.clone())?,
            &octocat(),
            DAY + 103,
        )
        .await;
    let missing_reject = store
        .reject_idea(&access, &id(9)?, "No", &octocat(), DAY + 103)
        .await;
    let after = latest(store, &access).await?;

    // Assert
    assert!(refused(&early, &Refusal::IdeaNotProposed), "{early:?}");
    assert!(refused(&again, &Refusal::IdeaNotProposed), "{again:?}");
    assert!(
        refused(&early_reject, &Refusal::IdeaNotProposed),
        "{early_reject:?}"
    );
    assert!(
        refused(&rejects_accepted, &Refusal::IdeaNotProposed),
        "{rejects_accepted:?}"
    );
    assert!(refused(&missing, &Refusal::IdeaNotFound), "{missing:?}");
    assert!(
        refused(&missing_reject, &Refusal::IdeaNotFound),
        "{missing_reject:?}"
    );
    assert_eq!(after, before, "a refused decision appends nothing");

    Ok(())
}
