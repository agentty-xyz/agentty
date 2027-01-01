//! A research task: its experiment is kept and read back by every store, the
//! account that created or holds it changes the experiment while it is open,
//! its kind never changes, the first write of its holder after its time box
//! ends records that it passed, once, and it finishes with an outcome and its
//! findings, after the follow-ups its holder filed.

use ag_sync_types::edit::Request as EditRequest;
use ag_sync_types::human_input::Topic;
use ag_sync_types::model::{
    EventKind, MilestoneStatus, Research, ResearchOutcome, TaskKind, TaskState,
};
use ag_sync_types::research::Edit;

use super::support_test::{
    OWNER, TestResult, admin, at, cancellation, claim, create_tasks, key, new_milestone, new_task,
    new_task_in, owned, seed,
};
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::account::Account;
use crate::domain::claim::Note;
use crate::domain::refusal::{Refusal, SyncError};
use crate::domain::related::{Basis, Finished};
use crate::domain::search::{Scope, SearchQuery};
use crate::domain::secret::SecretHash;
use crate::domain::task::{Finish, KindChange, TaskStatus};
use crate::domain::time_box::Passed;
use crate::service::test_support::{hubot, octocat};
use crate::store::{ClosedTask, Edited, FinishedResearch, NewTask, PlannedTask, Store};

/// The experiment the scenarios file.
fn experiment() -> Research {
    Research {
        hypothesis: "A fixed pool halves the build time".to_owned(),
        out_of_scope: vec!["Windows".to_owned()],
        signal: "The cold build takes under ten minutes".to_owned(),
        time_box_hours: 8,
    }
}

/// Returns `octocat`'s new research task titled `title`, which tests
/// [`experiment`].
pub(crate) fn new_research(title: &str) -> TestResult<NewTask> {
    Ok(NewTask {
        kind: KindChange {
            kind: TaskKind::Research,
            research: Some(experiment()),
            ..KindChange::default()
        },
        ..new_task(title)?
    })
}

/// Changes the research task `number` as `actor` by `edit`.
async fn change(
    store: &dyn Store,
    number: u64,
    edit: Edit,
    actor: &Account,
) -> Result<(), SyncError> {
    let request = EditRequest::new(None, None, None, None, Some(edit)).map_err(Refusal::Invalid)?;
    store
        .edit_task(
            &key()?,
            number,
            request,
            actor,
            Some("research".to_owned()),
            TEST_NOW_MS,
        )
        .await?;

    Ok(())
}

/// What a read of a task shows of its research task: its kind, research task,
/// outcome, when its time box ends, and the bodies of its edits, kept small so
/// that a scenario holds no whole read across its steps.
#[derive(Debug, PartialEq)]
struct Shown {
    edits: Vec<(Option<String>, Option<String>)>,
    ends_at_ms: Option<u64>,
    events: usize,
    kind: TaskKind,
    outcome: Option<ResearchOutcome>,
    research: Option<Research>,
}

/// Reads task `number` and returns what it shows of its research task.
async fn shown(store: &dyn Store, number: u64) -> TestResult<Shown> {
    let read = store.task(&key()?, number, None).await?;

    Ok(Shown {
        edits: read
            .events
            .iter()
            .filter(|event| event.kind == EventKind::TaskEdited)
            .map(|event| (event.body.clone(), event.session.clone()))
            .collect(),
        ends_at_ms: read.entry.time_box_ends_at_ms(),
        events: read.events.len(),
        kind: read.entry.task.kind,
        outcome: read.entry.task.research_outcome,
        research: read.entry.task.research,
    })
}

/// Returns an edit that sets the time box to `hours`.
fn time_box(hours: u64) -> Edit {
    Edit {
        time_box_hours: Some(hours),
        ..Edit::default()
    }
}

pub(crate) async fn a_research_task_keeps_its_experiment_and_every_read_shows_it(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    create_tasks(store, &["Plain task"]).await?;
    store
        .create_task(&key()?, new_research("Try the pool")?)
        .await?;
    let in_a_call = PlannedTask {
        depends_on_new: Vec::new(),
        task: NewTask {
            kind: KindChange {
                kind: TaskKind::Research,
                research: Some(Research {
                    out_of_scope: Vec::new(),
                    time_box_hours: 40,
                    ..experiment()
                }),
                ..KindChange::default()
            },
            guard: Some(Vec::new()),
            ..new_task("Try the cache")?
        },
    };
    store.create_tasks(&key()?, vec![in_a_call]).await?;
    let unclaimed = shown(store, 2).await?;
    store
        .claim_task(&key()?, 2, claim(octocat(), "clm_2", at(0), false)?)
        .await?;

    // Act
    let plain = shown(store, 1).await?;
    let held = shown(store, 2).await?;
    let called = shown(store, 3).await?;
    let found = store
        .search(
            &key()?,
            &SearchQuery {
                kind: Some(TaskKind::Research),
                ..SearchQuery::new("Try the pool cache", Scope::All, None)?
            },
        )
        .await?;
    let numbers: Vec<u64> = found
        .found
        .iter()
        .map(|found| found.entry.task.number)
        .collect();

    // Assert
    assert_eq!((plain.research, plain.outcome), (None, None));
    assert_eq!(held.kind, TaskKind::Research);
    assert_eq!((held.research, held.outcome), (Some(experiment()), None));
    assert_eq!(
        called.research,
        Some(Research {
            out_of_scope: Vec::new(),
            time_box_hours: 40,
            ..experiment()
        })
    );
    assert_eq!(unclaimed.ends_at_ms, None);
    assert_eq!(held.ends_at_ms, Some(TEST_NOW_MS + 8 * 3_600_000));
    assert_eq!(
        numbers.len(),
        2,
        "only the research tasks are found: {numbers:?}"
    );
    assert!(numbers.iter().all(|number| [2, 3].contains(number)));

    Ok(())
}

pub(crate) async fn the_creator_or_the_holder_changes_the_experiment_while_it_is_open(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    store
        .create_task(&key()?, new_research("Try the pool")?)
        .await?;
    create_tasks(store, &["Plain task"]).await?;

    // Act
    change(store, 1, time_box(16), &octocat()).await?;
    change(store, 1, time_box(16), &octocat()).await?;
    let stranger = change(store, 1, time_box(24), &admin()).await;
    store
        .claim_task(&key()?, 1, claim(hubot(), "clm_1", at(0), false)?)
        .await?;
    change(
        store,
        1,
        Edit {
            hypothesis: Some("A larger pool halves the build time".to_owned()),
            out_of_scope: Some(Vec::new()),
            ..Edit::default()
        },
        &hubot(),
    )
    .await?;
    let not_a_research_task = change(store, 2, time_box(16), &octocat()).await;
    let too_long = change(store, 1, time_box(41), &octocat()).await;
    let read = shown(store, 1).await?;
    store
        .cancel_task(&key()?, 1, &cancellation(), &admin(), TEST_NOW_MS)
        .await?;
    let closed = change(store, 1, time_box(20), &octocat()).await;

    // Assert
    assert!(
        matches!(&stranger, Err(SyncError::Refused(Refusal::Invalid(text))) if text.starts_with("research of #1 can change only")),
        "{stranger:?}"
    );
    assert!(
        matches!(&not_a_research_task, Err(SyncError::Refused(Refusal::Invalid(text))) if text.starts_with("research is for a research task only")),
        "{not_a_research_task:?}"
    );
    assert!(
        matches!(&too_long, Err(SyncError::Refused(Refusal::Invalid(text))) if text.starts_with("time_box_hours")),
        "{too_long:?}"
    );
    assert!(
        matches!(&closed, Err(SyncError::Refused(Refusal::Invalid(text))) if text.starts_with("research can change only while a task is open")),
        "{closed:?}"
    );
    assert_eq!(
        read.research,
        Some(Research {
            hypothesis: "A larger pool halves the build time".to_owned(),
            out_of_scope: Vec::new(),
            time_box_hours: 16,
            ..experiment()
        })
    );
    assert_eq!(
        read.edits,
        [
            (Some("time box".to_owned()), Some("research".to_owned())),
            (
                Some("hypothesis and out of scope".to_owned()),
                Some("research".to_owned())
            ),
        ],
        "naming the time box it has appends nothing"
    );

    Ok(())
}

pub(crate) async fn a_research_task_keeps_its_kind(store: &dyn Store) -> TestResult {
    // Arrange
    seed(store).await?;
    store
        .create_task(&key()?, new_research("Try the pool")?)
        .await?;

    // Act
    let refused = store
        .change_task_kind(
            &key()?,
            1,
            KindChange {
                kind: TaskKind::Task,
                ..KindChange::default()
            },
            &octocat(),
            None,
            TEST_NOW_MS,
        )
        .await;
    let read = shown(store, 1).await?;

    // Assert
    assert!(
        matches!(&refused, Err(SyncError::Refused(Refusal::Invalid(text))) if text.starts_with("kind of research #1 cannot be changed")),
        "{refused:?}"
    );
    assert_eq!(read.kind, TaskKind::Research);
    assert_eq!(read.research, Some(experiment()));
    assert_eq!(read.events, 1);

    Ok(())
}

/// One hour, in milliseconds.
const HOUR_MS: u64 = 3_600_000;

/// Returns the time `hours` after [`TEST_NOW_MS`].
fn after(hours: u64) -> u64 {
    TEST_NOW_MS + hours * HOUR_MS
}

/// Notes task `number` as `account`, holding the claim `claim_id`, at
/// `at_ms`, and returns what the note found passed.
async fn note(
    store: &dyn Store,
    (number, claim_id): (u64, &str),
    account: &Account,
    at_ms: u64,
) -> TestResult<Option<Passed>> {
    let noted = store
        .add_note(
            &key()?,
            number,
            SecretHash::of(claim_id),
            account,
            Note::new("Step"),
            at_ms,
        )
        .await?;

    Ok(noted.passed)
}

/// Edits task `number` as `actor` at `at_ms` by `edit`, and by `title`.
async fn edit_at(
    store: &dyn Store,
    number: u64,
    (title, edit): (Option<&str>, Option<Edit>),
    (actor, at_ms): (&Account, u64),
) -> Result<Edited, SyncError> {
    let request = EditRequest::new(title, None, None, None, edit).map_err(Refusal::Invalid)?;

    store
        .edit_task(&key()?, number, request, actor, None, at_ms)
        .await
}

/// Returns who and when each `time_box_passed` event of task `number` names.
async fn passed_events(
    store: &dyn Store,
    number: u64,
) -> TestResult<Vec<(String, Option<String>, u64)>> {
    let read = store.task(&key()?, number, None).await?;

    Ok(read
        .events
        .iter()
        .filter(|event| event.kind == EventKind::TimeBoxPassed)
        .map(|event| (event.actor.clone(), event.session.clone(), event.at_ms))
        .collect())
}

pub(crate) async fn the_holders_first_write_after_the_box_records_it_once_until_it_is_raised(
    store: &dyn Store,
) -> TestResult {
    // Arrange: a research task with an eight-hour box, held from the start, and
    // a plain task held the same way.
    seed(store).await?;
    store
        .create_task(&key()?, new_research("Try the pool")?)
        .await?;
    create_tasks(store, &["Plain task"]).await?;
    store
        .claim_task(&key()?, 1, claim(octocat(), "clm_1", at(0), false)?)
        .await?;
    store
        .claim_task(&key()?, 2, claim(octocat(), "clm_2", at(0), false)?)
        .await?;
    let ends_at_ms = after(8);

    // Act
    let inside = note(store, (1, "clm_1"), &octocat(), after(7)).await?;
    let none_inside = passed_events(store, 1).await?;
    let first = note(store, (1, "clm_1"), &octocat(), after(9)).await?;
    let one = passed_events(store, 1).await?;
    let second = note(store, (1, "clm_1"), &octocat(), after(10)).await?;
    let still_one = passed_events(store, 1).await?;
    let plain = note(store, (2, "clm_2"), &octocat(), after(100)).await?;
    let plain_events = passed_events(store, 2).await?;
    let raised = edit_at(
        store,
        1,
        (None, Some(time_box(12))),
        (&octocat(), after(10)),
    )
    .await?;
    let inside_the_raise = note(store, (1, "clm_1"), &octocat(), after(11)).await?;
    let past_the_raise = note(store, (1, "clm_1"), &octocat(), after(13)).await?;
    let two = passed_events(store, 1).await?;
    let raised_again = edit_at(
        store,
        1,
        (None, Some(time_box(20))),
        (&octocat(), after(14)),
    )
    .await?;
    let by_edit = edit_at(
        store,
        1,
        (Some("Try the larger pool"), None),
        (&octocat(), after(21)),
    )
    .await?;
    let three = passed_events(store, 1).await?;

    // Assert
    assert_eq!(inside, None);
    assert_eq!(none_inside, Vec::new());
    assert_eq!(
        first,
        Some(Passed {
            ends_at_ms,
            kind: TaskKind::Research,
            noticed_at_ms: after(9)
        })
    );
    assert_eq!(
        one,
        [("octocat".to_owned(), Some("api".to_owned()), after(9))]
    );
    assert_eq!(second, None);
    assert_eq!(still_one, one, "a box that stays passed is recorded once");
    assert_eq!((plain, plain_events), (None, Vec::new()));
    assert_eq!(raised.passed, None);
    assert_eq!(inside_the_raise, None);
    assert_eq!(
        past_the_raise.map(|passed| passed.ends_at_ms),
        Some(after(12))
    );
    assert_eq!(two.len(), 2, "the raised box passed again: {two:?}");
    assert_eq!(raised_again.passed, None);
    assert_eq!(
        by_edit.passed.map(|passed| passed.ends_at_ms),
        Some(after(20))
    );
    assert_eq!(three.len(), 3, "an edit is a write too: {three:?}");

    Ok(())
}

pub(crate) async fn a_claim_notes_the_box_for_its_new_holder_and_another_accounts_edit_does_not(
    store: &dyn Store,
) -> TestResult {
    // Arrange: a research task claimed by octocat at the start, with an
    // eight-hour box, and a takeover once the box and the stale threshold
    // passed.
    seed(store).await?;
    store
        .create_task(&key()?, new_research("Try the pool")?)
        .await?;
    store
        .claim_task(&key()?, 1, claim(octocat(), "clm_1", at(0), false)?)
        .await?;
    store
        .set_decision(
            &key()?,
            (Topic::Takeover, "Agents may take over"),
            &octocat(),
            5,
        )
        .await?;

    // Act
    let taken = store
        .claim_task(&key()?, 1, claim(hubot(), "clm_2", at(9 * HOUR_MS), true)?)
        .await?;
    let by_the_creator = edit_at(
        store,
        1,
        (Some("Try the larger pool"), None),
        (&octocat(), after(10)),
    )
    .await?;
    let by_the_holder = edit_at(
        store,
        1,
        (Some("Try the largest pool"), None),
        (&hubot(), after(11)),
    )
    .await?;
    let events = passed_events(store, 1).await?;

    // Assert
    assert_eq!(
        taken.passed,
        Some(Passed {
            ends_at_ms: after(8),
            kind: TaskKind::Research,
            noticed_at_ms: after(9)
        }),
        "the box runs from the first claim, through the takeover"
    );
    assert_eq!(by_the_creator.passed, None);
    assert_eq!(by_the_holder.passed, None);
    assert_eq!(
        events,
        [("hubot".to_owned(), Some("api".to_owned()), after(9))]
    );

    Ok(())
}

/// Finishes research task `number`, which `octocat` holds with the claim
/// `clm_<number>`, with `findings`, `outcome`, and `result_url`.
async fn finish_research(
    store: &dyn Store,
    number: u64,
    outcome: Option<ResearchOutcome>,
    result_url: Option<&str>,
) -> Result<ClosedTask, SyncError> {
    store
        .finish_task(
            &key()?,
            number,
            SecretHash::of(&format!("clm_{number}")),
            &octocat(),
            Finish::new("Tried it: the cold build took 7 minutes", result_url)?
                .with_outcome(outcome),
            TEST_NOW_MS + 10,
        )
        .await
}

/// Returns the message of an invalid-value refusal, or the answer.
fn refusal<T: std::fmt::Debug>(answer: Result<T, SyncError>) -> String {
    match answer {
        Err(SyncError::Refused(Refusal::Invalid(message))) => message,
        other => format!("not an invalid-value refusal: {other:?}"),
    }
}

pub(crate) async fn a_research_task_finishes_only_with_an_outcome_and_no_pull_request(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    store
        .create_task(&key()?, new_research("Try the pool")?)
        .await?;
    create_tasks(store, &["Plain task"]).await?;
    store
        .claim_task(&key()?, 1, claim(octocat(), "clm_1", at(0), false)?)
        .await?;
    store
        .claim_task(&key()?, 2, claim(octocat(), "clm_2", at(0), false)?)
        .await?;
    let pull_request = "https://github.com/acme/app/pull/9";

    // Act
    let without = refusal(finish_research(store, 1, None, None).await);
    let with_pull_request = refusal(
        finish_research(
            store,
            1,
            Some(ResearchOutcome::Confirmed),
            Some(pull_request),
        )
        .await,
    );
    let open = shown(store, 1).await?;
    let plain = refusal(finish_research(store, 2, Some(ResearchOutcome::Refuted), None).await);
    let finished = finish_research(
        store,
        1,
        Some(ResearchOutcome::Refuted),
        Some("https://github.com/acme/app/tree/research-pool"),
    )
    .await?;
    let read = store.task(&key()?, 1, None).await?;
    let done = shown(store, 1).await?;
    let listed = store
        .search(
            &key()?,
            &SearchQuery::new("Try the pool Plain task", Scope::All, None)?,
        )
        .await?;

    // Assert
    assert!(
        without.starts_with("outcome must be confirmed, refuted, or inconclusive"),
        "{without}"
    );
    assert!(
        with_pull_request.starts_with("result_url names a pull request"),
        "{with_pull_request}"
    );
    assert!(
        plain.starts_with("outcome is for a research task only"),
        "{plain}"
    );
    assert_eq!(open.outcome, None);
    assert_eq!(
        finished.entry.task.research_outcome,
        Some(ResearchOutcome::Refuted)
    );
    assert_eq!(done.outcome, Some(ResearchOutcome::Refuted));
    assert_eq!(
        done.research,
        Some(experiment()),
        "the experiment stays as filed"
    );
    assert_eq!(
        read.entry.task.summary.as_deref(),
        Some("Tried it: the cold build took 7 minutes")
    );
    assert_eq!(
        read.entry.task.result_url.as_deref(),
        Some("https://github.com/acme/app/tree/research-pool")
    );
    assert_eq!(read.entry.state(at(0)), TaskState::Done);
    let mut outcomes: Vec<_> = listed
        .found
        .iter()
        .map(|found| (found.entry.task.number, found.entry.task.research_outcome))
        .collect();
    outcomes.sort_by_key(|(number, _)| *number);
    assert_eq!(outcomes, [(1, Some(ResearchOutcome::Refuted)), (2, None)]);

    Ok(())
}

pub(crate) async fn a_held_research_task_takes_follow_ups_and_a_confirmed_one_may_finish_with_none(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    store
        .create_milestone(&key()?, new_milestone("Research")?)
        .await?;
    store
        .create_task(&key()?, new_research("Try the pool")?)
        .await?;
    store
        .create_task(
            &key()?,
            NewTask {
                draft: new_task_in("Try the cache", 2)?.draft,
                ..new_research("Try the cache")?
            },
        )
        .await?;
    let follow_up = |title: &str, milestone: u64, number: u64| -> TestResult<NewTask> {
        Ok(NewTask {
            follows_up: Some(number),
            ..new_task_in(title, milestone)?
        })
    };
    let unheld = store
        .create_task(&key()?, follow_up("Adopt the pool", 1, 1)?)
        .await;
    store
        .claim_task(&key()?, 1, claim(octocat(), "clm_1", at(0), false)?)
        .await?;
    store
        .claim_task(&key()?, 2, claim(octocat(), "clm_2", at(0), false)?)
        .await?;
    let stranger = store
        .create_task(
            &key()?,
            NewTask {
                creator: hubot(),
                ..follow_up("Adopt the pool", 1, 1)?
            },
        )
        .await;

    // Act
    store
        .create_task(&key()?, follow_up("Adopt the pool", 1, 1)?)
        .await?;
    let ahead = finish_research(store, 1, Some(ResearchOutcome::Confirmed), None).await?;
    let last = finish_research(store, 2, Some(ResearchOutcome::Confirmed), None).await?;
    let produced = store.task(&key()?, 1, Some(10)).await?;
    let milestones = store.milestones(&key()?).await?;

    // Assert
    assert!(
        matches!(&unheld, Err(SyncError::Refused(Refusal::Invalid(text))) if text.starts_with("follows_up names #1, a research task you do not hold")),
        "{unheld:?}"
    );
    assert!(
        matches!(&stranger, Err(SyncError::Refused(Refusal::Invalid(text))) if text.starts_with("follows_up names #1, a research task you do not hold")),
        "{stranger:?}"
    );
    assert_eq!(
        ahead.settled, None,
        "the follow-up filed while it was held keeps its milestone open"
    );
    let closed = last
        .settled
        .expect("the lone research task closes its milestone")
        .milestone;
    assert_eq!(closed.number, 2);
    assert_eq!(closed.status, MilestoneStatus::Done);
    assert_eq!(
        milestones
            .iter()
            .map(|milestone| (milestone.number, milestone.status))
            .collect::<Vec<_>>(),
        [(1, MilestoneStatus::Open), (2, MilestoneStatus::Done)]
    );
    assert_eq!(
        produced
            .follow_ups
            .iter()
            .map(|task| (task.task.number, task.state(at(0))))
            .collect::<Vec<_>>(),
        [(3, TaskState::Unclaimed)]
    );

    Ok(())
}

pub(crate) async fn the_finished_research_is_listed_with_their_findings_and_the_vector_of_a_model(
    store: &dyn Store,
) -> TestResult {
    // Arrange: a refuted research task, an inconclusive one, an open one, a
    // canceled one, and a plain task done, in a project beside another's.
    const MODEL: &str = "test-model@1";
    seed(store).await?;
    for title in [
        "Try the pool",
        "Try the cache",
        "Try the queue",
        "Try the lock",
    ] {
        store.create_task(&key()?, new_research(title)?).await?;
    }
    create_tasks(store, &["Plain task"]).await?;
    for number in [1, 2] {
        store
            .claim_task(
                &key()?,
                number,
                claim(octocat(), &format!("clm_{number}"), at(0), false)?,
            )
            .await?;
    }
    finish_research(store, 1, Some(ResearchOutcome::Refuted), None).await?;
    finish_research(store, 2, Some(ResearchOutcome::Inconclusive), None).await?;
    store
        .cancel_task(&key()?, 4, &cancellation(), &admin(), TEST_NOW_MS)
        .await?;
    let pending = store
        .pending_embeddings(MODEL, None, 100)
        .await?
        .into_iter()
        .find(|pending| pending.position.number == 1)
        .ok_or_else(|| {
            SyncError::Internal("the research task is not waiting for a vector".into())
        })?;
    assert!(store.store_embedding(&pending, MODEL, &[0.6, 0.8]).await?);

    // Act
    let of_model = store.finished_research(&key()?, Some(MODEL)).await?;
    let of_another = store
        .finished_research(&key()?, Some("test-model@2"))
        .await?;
    let of_none = store.finished_research(&key()?, None).await?;
    let nowhere = store
        .finished_research(&owned("nowhere", OWNER)?, Some(MODEL))
        .await;

    // Assert
    let finished = |number, title: &str, outcome, vector: Option<Vec<f32>>| Finished {
        basis: Basis::Research {
            findings: "Tried it: the cold build took 7 minutes".to_owned(),
            outcome,
        },
        number,
        title: title.to_owned(),
        vector,
    };
    assert_eq!(
        of_model,
        [
            finished(
                1,
                "Try the pool",
                ResearchOutcome::Refuted,
                Some(vec![0.6, 0.8])
            ),
            finished(2, "Try the cache", ResearchOutcome::Inconclusive, None),
        ]
    );
    for read in [of_another, of_none] {
        assert_eq!(
            read.iter()
                .map(|research| (research.number, research.vector.clone()))
                .collect::<Vec<_>>(),
            [(1, None), (2, None)]
        );
    }
    assert!(
        matches!(nowhere, Err(SyncError::Refused(Refusal::ProjectNotFound))),
        "{nowhere:?}"
    );

    Ok(())
}

pub(crate) async fn recent_research_outcomes_of_open_milestones_are_listed_latest_first_with_their_follow_ups(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    store
        .create_milestone(&key()?, new_milestone("Research")?)
        .await?;
    for title in ["Try the pool", "Try the cache", "Try the index"] {
        store.create_task(&key()?, new_research(title)?).await?;
    }
    store
        .create_task(
            &key()?,
            NewTask {
                draft: new_task_in("Try the queue", 2)?.draft,
                ..new_research("Try the queue")?
            },
        )
        .await?;
    store
        .create_task(&key()?, new_research("Try the lock")?)
        .await?;
    for number in 1..=4 {
        store
            .claim_task(
                &key()?,
                number,
                claim(octocat(), &format!("clm_{number}"), at(0), false)?,
            )
            .await?;
    }
    for title in ["Adopt the pool", "Adopt the pool again"] {
        store
            .create_task(
                &key()?,
                NewTask {
                    follows_up: Some(1),
                    ..new_task_in(title, 1)?
                },
            )
            .await?;
    }
    finish_research(store, 1, Some(ResearchOutcome::Confirmed), None).await?;
    finish_research(store, 2, Some(ResearchOutcome::Refuted), None).await?;
    store
        .finish_task(
            &key()?,
            3,
            SecretHash::of("clm_3"),
            &octocat(),
            Finish::new("Tried it", None)?.with_outcome(Some(ResearchOutcome::Inconclusive)),
            TEST_NOW_MS + 5,
        )
        .await?;
    let closed_milestone =
        finish_research(store, 4, Some(ResearchOutcome::Confirmed), None).await?;

    // Act
    let all = store.recent_research_outcomes(&key()?, 10).await?;
    let latest = store.recent_research_outcomes(&key()?, 2).await?;

    // Assert
    let shown = |research_tasks: &[FinishedResearch]| -> Vec<(u64, Option<ResearchOutcome>, u64)> {
        research_tasks
            .iter()
            .map(|research| {
                (
                    research.entry.task.number,
                    research.entry.task.research_outcome,
                    research.follow_ups,
                )
            })
            .collect()
    };
    assert_eq!(
        closed_milestone
            .settled
            .map(|settled| settled.milestone.number),
        Some(2),
        "the research task of the second milestone closed it"
    );
    assert_eq!(
        shown(&all),
        [
            (2, Some(ResearchOutcome::Refuted), 0),
            (1, Some(ResearchOutcome::Confirmed), 2),
            (3, Some(ResearchOutcome::Inconclusive), 0),
        ],
        "latest first, by closing time then number, without the open research task, the research \
         task of the closed milestone, and the follow-ups"
    );
    assert_eq!(shown(&latest), shown(&all)[..2]);
    assert_eq!(all[0].entry.task.status, TaskStatus::Done);

    Ok(())
}
