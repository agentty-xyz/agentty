//! A person's answer as a decision of their own, and what it does when it
//! changes what an agent decided: who may change it, and that the work of an
//! open, a done, and a canceled task follows.

use ag_sync_types::decision_change::PersonAnswer;
use ag_sync_types::decision_record::{DecisionBasis, DecisionRecord, DecisionSubject};
use ag_sync_types::human_input::{Forecast, Kind, Level};
use ag_sync_types::model::{EventKind, HumanInputRecorded, MilestoneStatus, TaskKind, TaskLink};

use super::human_input_test::{set, task_with};
use super::pull_request_test::{PULL, apply, linking, merge, seed_listing};
use super::recorded_decision_test::{
    asking, choosing, decidable, decide, hold, own, refused, settle,
};
use super::support_test::{
    Joinable, LISTED, OWNER, STRANGER, TestResult, at, cancellation, claim, key, seed,
};
use crate::body::FiledFollowUp;
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::account::Account;
use crate::domain::decision_change::SESSION;
use crate::domain::decision_record::DecisionQuery;
use crate::domain::project::ProjectAccess;
use crate::domain::pull_request::Applied;
use crate::domain::refusal::{Refusal, SyncError};
use crate::domain::secret::SecretHash;
use crate::domain::task::{Finish, TaskStatus};
use crate::service::test_support::{hubot, octocat};
use crate::store::{AnswerRecorded, ClosedTask, NewTask, Store};

/// Returns the answer `text`, recorded by the session `web`, which changes the
/// decision `seq` if one is given.
fn answer(seq: Option<u64>, text: &str) -> PersonAnswer {
    PersonAnswer {
        decision: seq,
        session: Some("web".to_owned()),
        text: text.to_owned(),
    }
}

/// Records [`answer`] to task `number` as the owner, `offset_ms` after
/// [`TEST_NOW_MS`].
pub(crate) async fn change(
    store: &dyn Store,
    number: u64,
    (seq, text): (Option<u64>, &str),
    offset_ms: u64,
) -> Result<AnswerRecorded, SyncError> {
    store
        .record_human_input(
            &key()?,
            number,
            &answer(seq, text),
            &octocat(),
            TEST_NOW_MS + offset_ms,
        )
        .await
}

/// Finishes task `number`, held by [`hold`], saying that its work follows a
/// change when `follows` says so.
async fn finish(
    store: &dyn Store,
    number: u64,
    follows: bool,
    offset_ms: u64,
) -> Result<ClosedTask, SyncError> {
    store
        .finish_task(
            &key()?,
            number,
            SecretHash::of(&format!("clm_{number}")),
            &octocat(),
            Finish {
                work_follows_change: follows,
                ..Finish::new("Done", None)?
            },
            TEST_NOW_MS + offset_ms,
        )
        .await
}

/// Creates the project [`key`] with task 1, held, on which an agent decided a
/// question of its own, and returns the decision.
pub(crate) async fn decided_beside(store: &dyn Store) -> TestResult<DecisionRecord> {
    seed(store).await?;
    hold(store, 1, &Forecast::none()).await?;

    decide(store, 1, choosing("SQLite", own()), 10).await
}

/// Returns every decision about task `number`.
pub(crate) async fn decisions(store: &dyn Store, number: u64) -> TestResult<Vec<DecisionRecord>> {
    store
        .decision_records(&key()?, DecisionQuery::about(number))
        .await
}

/// Returns the `seq` of the latest event, and how many tasks there are, the
/// closed ones too.
pub(crate) async fn extent(store: &dyn Store) -> TestResult<(u64, usize)> {
    let changes = store.changes(&key()?, 0, 200).await?;
    let created = changes
        .events
        .iter()
        .filter(|event| event.kind == EventKind::TaskCreated)
        .count();

    Ok((changes.latest_seq, created))
}

pub(crate) async fn each_answer_of_a_person_is_a_decision_that_ends_the_one_before(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    let access = asking(Level::Required, Kind::Access, None);
    store
        .create_task(&key()?, task_with("Rotate the key", &access)?)
        .await?;

    // Act
    let first = change(store, 1, (None, " Tomorrow "), 10).await?;
    let second = change(store, 1, (None, "Rotated it"), 20).await?;
    let kept = decisions(store, 1).await?;
    let events = store.task(&key()?, 1, None).await?.events;

    // Assert
    assert_eq!(
        first.answer,
        DecisionRecord {
            at_ms: TEST_NOW_MS + 10,
            basis: DecisionBasis::Person,
            by_github_id: Some(OWNER),
            by_login: "octocat".to_owned(),
            choice: "Tomorrow".to_owned(),
            ended_seq: None,
            options: Vec::new(),
            question: "Which store?".to_owned(),
            reason: None,
            seq: first.answer.seq,
            session: Some("web".to_owned()),
            source_seq: None,
            task: Some(1),
            topic: None,
            undo: None,
        }
    );
    assert_eq!((first.changed, first.follow_up), (None, None));
    assert_eq!(second.changed, None, "no agent decided");
    assert_eq!(second.task.task.decided_seq, Some(second.answer.seq));
    assert_eq!(
        second.task.task.human_input_recorded,
        Some(HumanInputRecorded {
            at_ms: TEST_NOW_MS + 20,
            by: "octocat".to_owned(),
            text: "Rotated it".to_owned(),
            topic: None,
        })
    );
    assert_eq!(
        kept,
        [
            second.answer.clone(),
            DecisionRecord {
                ended_seq: Some(second.answer.seq),
                ..first.answer
            }
        ]
    );
    let logged = events.last().map(|event| {
        (
            event.seq,
            event.kind,
            event.body.as_deref(),
            event.session.as_deref(),
        )
    });
    assert_eq!(
        logged,
        Some((
            second.answer.seq,
            EventKind::HumanInputRecorded,
            Some("Rotated it"),
            Some("web")
        ))
    );

    Ok(())
}

pub(crate) async fn only_the_owner_and_the_creator_change_what_an_agent_decided<S: Joinable>(
    store: &S,
) -> TestResult {
    // Arrange: #1 is the owner's and #2 hubot's, both decided by agents; a
    // person already changed #1's second decision.
    seed(store).await?;
    let third = Account {
        github_id: 77,
        github_login: "monalisa".to_owned(),
    };
    let project = key()?.project;
    store.join(&project, STRANGER).await?;
    store.join(&project, third.github_id).await?;
    hold(store, 1, &decidable()).await?;
    store
        .create_task(
            &key()?,
            NewTask {
                creator: hubot(),
                ..task_with("Name the port", &decidable())?
            },
        )
        .await?;
    store
        .claim_task(&key()?, 2, claim(octocat(), "clm_2", at(0), false)?)
        .await?;
    let settled = settle(store, 1, 10).await?;
    let beside = decide(store, 1, choosing("SQLite", own()), 11).await?;
    let beside = change(store, 1, (Some(beside.seq), "Files"), 12).await?;
    settle(store, 2, 13).await?;
    let as_member = |account: Account, number: u64, seq: Option<u64>| {
        let project = project.clone();
        async move {
            let access = ProjectAccess {
                member: account.github_id,
                project,
            };

            store
                .record_human_input(&access, number, &answer(seq, "Mine"), &account, TEST_NOW_MS)
                .await
        }
    };
    let before = extent(store).await?;

    // Act
    let refusals = [
        as_member(hubot(), 1, None).await,
        as_member(hubot(), 1, Some(settled.seq)).await,
        as_member(hubot(), 1, Some(beside.answer.seq)).await,
        as_member(third, 2, None).await,
    ];
    let after = extent(store).await?;
    let by_creator = as_member(hubot(), 2, None).await?;

    // Assert
    for (refusal, number) in refusals.iter().zip([1, 1, 1, 2]) {
        assert!(
            refused(refusal, &Refusal::NotDecisionChanger(number)),
            "{refusal:?}"
        );
    }
    assert_eq!(after, before, "a refusal records nothing");
    assert_eq!(by_creator.answer.by_login, "hubot");
    assert_eq!(by_creator.answer.by_github_id, Some(STRANGER));

    Ok(())
}

pub(crate) async fn an_open_task_finishes_only_once_its_work_follows_the_change(
    store: &dyn Store,
) -> TestResult {
    // Arrange: a person changed the question of #1 that its agent settled,
    // whose forecast then changed too, and nothing changed on #2.
    seed(store).await?;
    hold(store, 1, &decidable()).await?;
    hold(store, 2, &decidable()).await?;
    let decided = settle(store, 1, 10).await?;
    let changed = change(store, 1, (None, "Postgres"), 20).await?;
    set(
        store,
        1,
        (None, asking(Level::Certain, Kind::Decision, None)),
        30,
    )
    .await?;
    let before = extent(store).await?;

    // Act
    let unconfirmed = finish(store, 1, false, 40).await;
    let after = extent(store).await?;
    let needless = finish(store, 2, true, 40).await;
    let confirmed = finish(store, 1, true, 50).await?;
    let ordinary = finish(store, 2, false, 50).await?;

    // Assert
    assert_eq!(changed.changed, Some(decided.clone()));
    assert_eq!(changed.follow_up, None, "the open task itself follows");
    assert_eq!(changed.task.task.decided_seq, Some(changed.answer.seq));
    assert!(
        matches!(&unconfirmed, Err(SyncError::Refused(Refusal::DecisionChanged {
            changes,
            number: 1,
        })) if matches!(changes.as_slice(), [change]
            if change.answer.choice == "Postgres" && change.decided.seq == decided.seq)),
        "{unconfirmed:?}"
    );
    assert_eq!(after, before);
    assert!(
        matches!(&needless, Err(SyncError::Refused(Refusal::Invalid(why)))
            if why.starts_with("work_follows_change confirms a changed decision")),
        "{needless:?}"
    );
    assert_eq!(confirmed.entry.task.status, TaskStatus::Done);
    assert_eq!(ordinary.entry.task.status, TaskStatus::Done);

    Ok(())
}

pub(crate) async fn a_merge_leaves_a_task_open_whose_decision_a_person_changed(
    store: &dyn Store,
) -> TestResult {
    // Arrange: both tasks link the pull request, and one decision changed.
    seed_listing(store, &key()?, &[LISTED]).await?;
    for (number, title) in [(1, "One"), (2, "Two")] {
        store.create_task(&key()?, linking(title, PULL)?).await?;
        store
            .claim_task(
                &key()?,
                number,
                claim(octocat(), &format!("clm_{number}"), at(0), false)?,
            )
            .await?;
        decide(store, number, choosing("SQLite", own()), 10).await?;
    }
    let seq = decisions(store, 1).await?[0].seq;
    change(store, 1, (Some(seq), "Postgres"), 20).await?;

    // Act
    let changed = apply(store, 1, &merge()).await?;
    let again = apply(store, 1, &merge()).await?;
    let unchanged = apply(store, 2, &merge()).await?;
    let view = store.task(&key()?, 1, None).await?;

    // Assert
    assert_eq!(
        (changed, again, unchanged),
        (Applied::Noted, Applied::Unchanged, Applied::Finished)
    );
    assert_eq!(view.entry.task.status, TaskStatus::Open);
    let note = view.events.last().and_then(|event| event.body.as_deref());
    assert!(
        note.is_some_and(|note| {
            note.starts_with("Automatically noted: ")
                && note.contains("a person changed what an agent decided on it")
        }),
        "{note:?}"
    );

    Ok(())
}

pub(crate) async fn a_change_on_a_done_task_files_one_follow_up_and_reopens_its_milestone(
    store: &dyn Store,
) -> TestResult {
    // Arrange: #1 was the last task of its milestone, which closed with it.
    seed_listing(store, &key()?, &[LISTED]).await?;
    store
        .create_task(
            &key()?,
            NewTask {
                links: Vec::<TaskLink>::new(),
                draft: task_with("Pick a store", &decidable())?.draft,
                ..linking("Pick a store", PULL)?
            },
        )
        .await?;
    store
        .claim_task(&key()?, 1, claim(octocat(), "clm_1", at(0), false)?)
        .await?;
    let decided = settle(store, 1, 10).await?;
    finish(store, 1, false, 20).await?;
    let closed = store.milestones(&key()?).await?[0].status;

    // Act
    let changed = change(store, 1, (Some(decided.seq), "Postgres"), 30).await?;
    let extent_once = extent(store).await?;
    let repeated = change(store, 1, (Some(decided.seq), "Postgres"), 40).await;
    let extent_twice = extent(store).await?;
    let filed = store.task(&key()?, 2, None).await?;
    let milestone = store.milestones(&key()?).await?.remove(0);

    // Assert
    assert_eq!(closed, MilestoneStatus::Done);
    assert_eq!(
        changed.follow_up,
        Some(FiledFollowUp {
            milestone: 1,
            number: 2,
            reopened: true,
        })
    );
    assert_eq!(changed.task.task.status, TaskStatus::Done);
    assert_eq!(changed.task.task.decided_seq, Some(changed.answer.seq));
    assert!(
        matches!(&repeated, Err(SyncError::Refused(Refusal::Invalid(why)))
            if why.contains("no longer stands")),
        "{repeated:?}"
    );
    assert_eq!(extent_once.1, 2);
    assert_eq!(extent_twice, extent_once, "a repeated call changes nothing");
    assert_eq!(milestone.status, MilestoneStatus::Open);
    assert_eq!(milestone.closed_at_ms, None);
    let task = &filed.entry.task;
    assert_eq!(
        (task.kind, task.follows_up, task.milestone, task.status),
        (TaskKind::Task, Some(1), 1, TaskStatus::Open),
        "ordinary work, which is no repair"
    );
    assert_eq!(task.found_in, None);
    assert_eq!(task.repository.as_deref(), Some(LISTED));
    assert_eq!(task.created_by, "octocat");
    for part in ["SQLite", "Postgres", "session \"web\"", "Change the flag"] {
        assert!(task.brief.contains(part), "{part}: {}", task.brief);
    }
    let events = store
        .changes(&key()?, changed.answer.seq - 1, 10)
        .await?
        .events;
    let logged: Vec<_> = events
        .iter()
        .map(|event| (event.kind, event.task, event.session.as_deref()))
        .collect();
    assert_eq!(
        logged,
        [
            (EventKind::HumanInputRecorded, Some(1), Some("web")),
            (EventKind::MilestoneReopened, None, Some("web")),
            (EventKind::TaskCreated, Some(2), Some(SESSION)),
        ]
    );

    Ok(())
}

pub(crate) async fn a_second_change_on_a_done_task_files_the_work_of_the_latest_answer(
    store: &dyn Store,
) -> TestResult {
    // Arrange: a question of the agent's own, and a milestone that stays open.
    let decided = decided_beside(store).await?;
    store
        .create_task(&key()?, task_with("Next", &decidable())?)
        .await?;
    finish(store, 1, false, 20).await?;

    // Act
    let first = change(store, 1, (Some(decided.seq), "Port 80"), 30).await?;
    let second = change(store, 1, (Some(first.answer.seq), "Port 81"), 40).await?;
    let plain = change(store, 1, (None, "Port 82"), 50).await;
    let kept = decisions(store, 1).await?;
    let latest = store.task(&key()?, 4, None).await?.entry.task;

    // Assert
    assert_eq!(
        [first.follow_up, second.follow_up],
        [3, 4].map(|number| Some(FiledFollowUp {
            milestone: 1,
            number,
            reopened: false,
        }))
    );
    assert_eq!(
        second.task.task.human_input_recorded, None,
        "a question of the agent's own is no forecast's"
    );
    assert_eq!(second.task.task.decided_seq, None);
    assert!(
        latest.brief.contains("the agent's:** SQLite")
            && latest.brief.contains("Change the flag")
            && latest.brief.contains("replaces:** Port 80")
            && latest.brief.contains("Sync filed #3 for an earlier answer"),
        "{}",
        latest.brief
    );
    assert_eq!(
        kept.iter()
            .map(|record| (record.choice.as_str(), record.ended_seq))
            .collect::<Vec<_>>(),
        [
            ("Port 81", None),
            ("Port 80", Some(second.answer.seq)),
            ("SQLite", Some(first.answer.seq)),
        ],
        "the replaced choices stay readable"
    );
    assert!(
        matches!(
            plain,
            Err(SyncError::Refused(Refusal::TaskClosed { number: 1, .. }))
        ),
        "{plain:?}"
    );

    Ok(())
}

pub(crate) async fn a_follow_up_names_no_earlier_one_that_was_never_filed_or_is_closed(
    store: &dyn Store,
) -> TestResult {
    // Arrange: the decision changed once while #1 was open, and #2 keeps the
    // milestone open.
    let decided = decided_beside(store).await?;
    let open = change(store, 1, (Some(decided.seq), "Port 80"), 15).await?;
    store
        .create_task(&key()?, task_with("Next", &decidable())?)
        .await?;
    finish(store, 1, true, 20).await?;

    // Act
    let first = change(store, 1, (Some(open.answer.seq), "Port 81"), 30).await?;
    store
        .cancel_task(&key()?, 3, &cancellation(), &octocat(), TEST_NOW_MS + 35)
        .await?;
    let second = change(store, 1, (Some(first.answer.seq), "Port 82"), 40).await?;

    // Assert
    assert_eq!(open.follow_up, None);
    assert_eq!(
        [first.follow_up, second.follow_up].map(|filed| filed.map(|filed| filed.number)),
        [Some(3), Some(4)]
    );
    for number in [3, 4] {
        let brief = store.task(&key()?, number, None).await?.entry.task.brief;
        assert!(
            brief.contains("the agent's:** SQLite") && !brief.contains("Sync filed #"),
            "{brief}"
        );
    }

    Ok(())
}

pub(crate) async fn a_change_on_a_canceled_task_is_only_recorded(store: &dyn Store) -> TestResult {
    // Arrange
    seed(store).await?;
    hold(store, 1, &decidable()).await?;
    let decided = settle(store, 1, 10).await?;
    store
        .cancel_task(&key()?, 1, &cancellation(), &octocat(), TEST_NOW_MS + 20)
        .await?;
    let before = extent(store).await?;

    // Act
    let changed = change(store, 1, (Some(decided.seq), "Postgres"), 30).await?;
    let after = extent(store).await?;
    let milestone = store.milestones(&key()?).await?.remove(0);

    // Assert
    assert_eq!(changed.follow_up, None);
    assert_eq!(after, (before.0 + 1, before.1), "one event and no task");
    assert_eq!(milestone.status, MilestoneStatus::Canceled);
    assert_eq!(changed.task.task.decided_seq, Some(changed.answer.seq));

    Ok(())
}

pub(crate) async fn a_change_that_names_no_standing_decision_of_the_task_changes_nothing(
    store: &dyn Store,
) -> TestResult {
    // Arrange: an agent decided on #1, and a person answered #2 themselves.
    seed(store).await?;
    hold(store, 1, &decidable()).await?;
    hold(store, 2, &decidable()).await?;
    let decided = decide(store, 1, choosing("SQLite", DecisionSubject::Forecast), 10).await?;
    let answered = change(store, 2, (None, "Files"), 20).await?.answer;
    let before = extent(store).await?;

    // Act
    let refusals = [
        change(store, 2, (Some(decided.seq), "Postgres"), 30).await,
        change(store, 2, (Some(answered.seq), "Postgres"), 30).await,
        change(store, 1, (Some(decided.seq), "SQLite"), 30).await,
        change(store, 1, (Some(decided.seq), " "), 30).await,
    ];
    let missing = change(store, 9, (Some(decided.seq), "Postgres"), 30).await;
    let after = extent(store).await?;
    let kept = decisions(store, 1).await?;

    // Assert
    for refusal in &refusals {
        assert!(
            matches!(refusal, Err(SyncError::Refused(Refusal::Invalid(_)))),
            "{refusal:?}"
        );
    }
    assert!(refused(&missing, &Refusal::TaskNotFound(9)));
    assert_eq!(after, before);
    assert_eq!(kept, [decided]);

    Ok(())
}

/// Creates the project [`key`] with the done task 1 in a closed milestone, on
/// which an agent settled the forecast, and returns the decision.
pub(crate) async fn done_with_a_decision(store: &dyn Store) -> TestResult<DecisionRecord> {
    seed(store).await?;

    finish_decided(store).await
}

/// Files task 1 in the project [`key`], whose milestone 1 is open, has an
/// agent settle its forecast and finish it, and returns the decision.
pub(crate) async fn finish_decided(store: &dyn Store) -> TestResult<DecisionRecord> {
    hold(store, 1, &decidable()).await?;
    let decided = settle(store, 1, 10).await?;
    finish(store, 1, false, 20).await?;

    Ok(decided)
}

/// Changes the decision `decided` of the done task that
/// [`done_with_a_decision`] made, in a store that cannot keep the follow-up,
/// and checks that nothing of the change is kept.
pub(crate) async fn a_change_that_cannot_file_its_follow_up_is_not_kept(
    store: &dyn Store,
    decided: DecisionRecord,
) -> TestResult {
    let before = extent(store).await?;

    // Act
    let failed = change(store, 1, (Some(decided.seq), "Postgres"), 30).await;
    let after = extent(store).await?;
    let task = store.task(&key()?, 1, None).await?.entry.task;
    let milestone = store.milestones(&key()?).await?.remove(0);

    // Assert
    assert!(matches!(failed, Err(SyncError::Internal(_))), "{failed:?}");
    assert_eq!(after, before);
    assert_eq!(task.decided_seq, Some(decided.seq));
    assert_eq!(decisions(store, 1).await?, [decided]);
    assert_eq!(task.human_input_recorded, None);
    assert_eq!(milestone.status, MilestoneStatus::Done);

    Ok(())
}
