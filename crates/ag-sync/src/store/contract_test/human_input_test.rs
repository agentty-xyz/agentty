//! A task's human-input forecast and the input a person records for it: a
//! forecast is stored from creation, set later and logged once, and a
//! recorded input replaces the one before and never changes with the
//! forecast.

use ag_sync_types::block::{Request as BlockRequest, WaitInput};
use ag_sync_types::decision_change::PersonAnswer;
use ag_sync_types::edit::Request as EditRequest;
use ag_sync_types::human_input::{Forecast, Kind, Level, Topic, When};
use ag_sync_types::model::{
    Blocked, EventKind, HumanInput, HumanInputRecorded, RoadmapScope, Wait,
};
use ag_sync_types::roadmap::{OpenRead, RoadmapLimits};

use super::support_test::{
    TestResult, admin, at, cancellation, claim, create_tasks, key, new_task, seed, start, starting,
};
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::claim::Note;
use crate::domain::refusal::{Refusal, SyncError};
use crate::domain::secret::SecretHash;
use crate::domain::task::{Finish, TaskEntry, TaskStatus};
use crate::service::test_support::{OWNER, STALE_AFTER_MS, hubot, octocat};
use crate::store::{NewTask, PlannedTask, StatusLimits, Store};

/// Returns a forecast of `level`, a decision due at `when`, asking `what`.
pub(super) fn forecast(level: Level, when: When, what: &str) -> Forecast {
    Forecast {
        topic: None,
        kind: Some(Kind::Decision),
        level,
        what: Some(what.to_owned()),
        when: Some(when),
    }
}

/// Returns `octocat`'s new task titled `title` forecast as `forecast`.
pub(crate) fn task_with(title: &str, forecast: &Forecast) -> TestResult<NewTask> {
    let task = new_task(title)?;

    Ok(NewTask {
        draft: task.draft.clone().with_human_input(Some(forecast))?,
        ..task
    })
}

/// Sets task `number`'s forecast, and its title when given, `offset_ms`
/// after [`TEST_NOW_MS`], as `admin`.
pub(crate) async fn set(
    store: &dyn Store,
    number: u64,
    (title, forecast): (Option<&str>, Forecast),
    offset_ms: u64,
) -> Result<TaskEntry, SyncError> {
    let request =
        EditRequest::new(title, None, None, Some(forecast), None).map_err(Refusal::Invalid)?;

    store
        .edit_task(
            &key()?,
            number,
            request,
            &admin(),
            Some("planning".to_owned()),
            TEST_NOW_MS + offset_ms,
        )
        .await
        .map(|edited| edited.entry)
}

/// Records `text` for task `number` as `octocat`, `offset_ms` after
/// [`TEST_NOW_MS`].
pub(crate) async fn record(
    store: &dyn Store,
    number: u64,
    text: &str,
    offset_ms: u64,
) -> Result<TaskEntry, SyncError> {
    let answer = PersonAnswer {
        decision: None,
        session: None,
        text: text.to_owned(),
    };

    store
        .record_human_input(
            &key()?,
            number,
            &answer,
            &octocat(),
            TEST_NOW_MS + offset_ms,
        )
        .await
        .map(|recorded| recorded.task)
}

/// Returns the kind, body, and actor of the events that name task `number`,
/// after its creation.
async fn changes(
    store: &dyn Store,
    number: u64,
) -> TestResult<Vec<(EventKind, Option<String>, String)>> {
    let view = store.task(&key()?, number, None).await?;

    Ok(view
        .events
        .into_iter()
        .skip(1)
        .map(|event| (event.kind, event.body, event.actor))
        .collect())
}

/// Returns the forecast and the recorded input of task `number`.
async fn stored(
    store: &dyn Store,
    number: u64,
) -> TestResult<(Option<HumanInput>, Option<HumanInputRecorded>)> {
    let task = store.task(&key()?, number, None).await?.entry.task;

    Ok((task.human_input, task.human_input_recorded))
}

/// Files five tasks: `required` and an unset one, one forecast `none`, one
/// planned with a forecast, and one with a forecast that is finished; then
/// claims tasks 1 and 5.
async fn file_tasks(store: &dyn Store, required: &Forecast, none: &Forecast) -> TestResult {
    store
        .create_task(&key()?, task_with("Required", required)?)
        .await?;
    store.create_task(&key()?, new_task("Unset")?).await?;
    store.create_task(&key()?, task_with("None", none)?).await?;
    store
        .create_tasks(
            &key()?,
            vec![PlannedTask {
                depends_on_new: Vec::new(),
                task: task_with(
                    "Planned",
                    &forecast(Level::Likely, When::MidWork, "approve the plan"),
                )?,
            }],
        )
        .await?;
    store
        .create_task(
            &key()?,
            task_with(
                "Finished",
                &forecast(Level::Certain, When::AtLanding, "check the page"),
            )?,
        )
        .await?;
    store
        .claim_task(&key()?, 5, claim(octocat(), "clm_5", at(0), false)?)
        .await?;
    store
        .claim_task(&key()?, 1, claim(octocat(), "clm_1", at(0), false)?)
        .await?;
    store
        .finish_task(
            &key()?,
            5,
            SecretHash::of("clm_5"),
            &octocat(),
            Finish::new("Done", None)?,
            TEST_NOW_MS + 10,
        )
        .await?;

    Ok(())
}

pub(crate) async fn a_task_is_filed_with_its_forecast_and_every_read_carries_it(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    let required = forecast(Level::Required, When::AtLanding, "pick the model");
    let none = Forecast::none();
    file_tasks(store, &required, &none).await?;

    // Act
    let overview = store.overview(&key()?, 10, 10, at(20)).await?;
    let status = store.status(&key()?, StatusLimits::ANSWER, at(20)).await?;
    let roadmap = store
        .roadmap(
            &key()?,
            RoadmapScope::All,
            None,
            RoadmapLimits::ANSWER,
            at(20),
        )
        .await?;
    let first = store.task(&key()?, 1, None).await?;

    // Assert
    let level = |entry: &TaskEntry| entry.task.human_input.as_ref().map(|input| input.level);
    assert_eq!(
        overview.open.iter().map(level).collect::<Vec<_>>(),
        [
            Some(Level::Required),
            None,
            Some(Level::None),
            Some(Level::Likely)
        ]
    );
    assert_eq!(
        overview.closed.iter().map(level).collect::<Vec<_>>(),
        [Some(Level::Certain)]
    );
    assert_eq!(first.entry.task.human_input, Some(required.at(TEST_NOW_MS)));
    assert_eq!(first.entry.task.human_input_recorded, None);
    assert_eq!(
        status.active.len() + status.finished.len(),
        2,
        "a status reads the held and the finished tasks"
    );
    assert!(
        status
            .active
            .iter()
            .all(|entry| entry.task.human_input.is_none()),
        "a status shows no human input"
    );
    let open_in_roadmap = match roadmap.open {
        OpenRead::Tasks(open) => open.len(),
        OpenRead::Counted(_) => 0,
    };
    assert_eq!(open_in_roadmap, 4, "a roadmap reads every open task");
    let events = changes(store, 1).await?;
    assert_eq!(
        events.iter().map(|event| event.0).collect::<Vec<_>>(),
        [EventKind::TaskClaimed],
        "a creation with a forecast appends task_created alone"
    );
    assert_eq!(stored(store, 3).await?, (Some(none.at(TEST_NOW_MS)), None));
    assert_eq!(stored(store, 2).await?, (None, None));

    Ok(())
}

pub(crate) async fn a_forecast_is_set_and_changed_and_each_change_is_logged_once(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    create_tasks(store, &["Plain", "Closed"]).await?;
    let likely = forecast(Level::Likely, When::MidWork, "approve the plan");
    let required = forecast(Level::Required, When::BeforeStart, "pick the model");

    // Act
    let first = set(store, 1, (None, likely.clone()), 10).await?;
    let same = set(store, 1, (None, likely.clone()), 20).await?;
    let raised = set(store, 1, (None, required.clone()), 30).await?;
    let renamed = set(store, 1, (Some("Pick the model"), Forecast::none()), 40).await?;
    store
        .cancel_task(&key()?, 2, &cancellation(), &admin(), TEST_NOW_MS)
        .await?;
    let closed = set(store, 2, (None, likely.clone()), 50).await;
    let missing = set(store, 9, (None, likely.clone()), 50).await;

    // Assert
    assert_eq!(
        first.task.human_input,
        Some(likely.clone().at(TEST_NOW_MS + 10))
    );
    assert_eq!(
        same.task.human_input,
        Some(likely.at(TEST_NOW_MS + 10)),
        "the forecast it has keeps the time it was set"
    );
    assert_eq!(raised.task.human_input, Some(required.at(TEST_NOW_MS + 30)));
    assert_eq!(
        renamed.task.human_input,
        Some(Forecast::none().at(TEST_NOW_MS + 40))
    );
    assert_eq!(renamed.task.title, "Pick the model");
    assert_eq!(
        [
            first.task.updated_at_ms,
            same.task.updated_at_ms,
            raised.task.updated_at_ms,
        ],
        [TEST_NOW_MS + 10, TEST_NOW_MS + 10, TEST_NOW_MS + 30],
        "setting the forecast it has changes nothing, the time included"
    );
    let bodies: Vec<String> = changes(store, 1)
        .await?
        .into_iter()
        .filter_map(|(_, body, _)| body)
        .collect();
    assert_eq!(
        bodies,
        [
            "likely, decision, mid-work: approve the plan",
            "required, decision, before start: pick the model, was likely",
            "title, was \"Plain\"",
            "none, was required",
        ]
    );
    let kinds: Vec<EventKind> = changes(store, 1)
        .await?
        .into_iter()
        .map(|(kind, _, _)| kind)
        .collect();
    assert_eq!(
        kinds,
        [
            EventKind::TaskHumanInputSet,
            EventKind::TaskHumanInputSet,
            EventKind::TaskEdited,
            EventKind::TaskHumanInputSet,
        ],
        "a task_edited comes before the task_human_input_set it changed with"
    );
    assert!(
        matches!(&closed, Err(SyncError::Refused(Refusal::Invalid(message))) if message.starts_with("human_input can change only while a task is open")),
        "{closed:?}"
    );
    assert!(
        matches!(missing, Err(SyncError::Refused(Refusal::TaskNotFound(9)))),
        "{missing:?}"
    );

    Ok(())
}

pub(crate) async fn a_forecast_stores_reads_and_changes_its_topic_and_each_change_is_logged_once(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    let topic = |topic: Option<Topic>| Forecast {
        topic,
        ..forecast(Level::Likely, When::AtLanding, "land it")
    };
    store
        .create_task(
            &key()?,
            task_with("Filed with a topic", &topic(Some(Topic::Merge)))?,
        )
        .await?;
    store
        .create_task(&key()?, task_with("Filed without", &topic(None))?)
        .await?;

    // Act
    let filed = stored(store, 1).await?;
    let overview = store.overview(&key()?, 10, 10, at(20)).await?;
    let same = set(store, 1, (None, topic(Some(Topic::Merge))), 10).await?;
    let changed = set(store, 1, (None, topic(Some(Topic::Takeover))), 20).await?;
    let named = set(store, 2, (None, topic(Some(Topic::Release))), 30).await?;
    let cleared = set(store, 2, (None, topic(None)), 40).await?;

    // Assert
    assert_eq!(filed.0, Some(topic(Some(Topic::Merge)).at(TEST_NOW_MS)));
    assert_eq!(
        overview
            .open
            .iter()
            .map(|entry| entry
                .task
                .human_input
                .as_ref()
                .and_then(|input| input.topic))
            .collect::<Vec<_>>(),
        [Some(Topic::Merge), None]
    );
    assert_eq!(
        same.task.human_input.map(|input| input.set_at_ms),
        Some(TEST_NOW_MS),
        "setting the topic it has changes nothing"
    );
    assert_eq!(
        changed.task.human_input,
        Some(topic(Some(Topic::Takeover)).at(TEST_NOW_MS + 20)),
        "a topic alone is a change that stamps its time"
    );
    assert_eq!(
        named.task.human_input.and_then(|input| input.topic),
        Some(Topic::Release)
    );
    assert_eq!(cleared.task.human_input.and_then(|input| input.topic), None);
    let bodies: Vec<String> = changes(store, 1)
        .await?
        .into_iter()
        .filter_map(|(_, body, _)| body)
        .collect();
    assert_eq!(
        bodies,
        ["likely, decision, at landing, takeover: land it, was likely"]
    );
    let bodies: Vec<String> = changes(store, 2)
        .await?
        .into_iter()
        .filter_map(|(_, body, _)| body)
        .collect();
    assert_eq!(
        bodies,
        [
            "likely, decision, at landing, release: land it, was likely",
            "likely, decision, at landing: land it, was likely",
        ]
    );
    assert_eq!(
        stored(store, 2).await?.0,
        Some(topic(None).at(TEST_NOW_MS + 40))
    );

    Ok(())
}

pub(crate) async fn a_person_records_no_input_a_task_does_not_forecast_nor_text_outside_its_limits(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    create_tasks(store, &["Unset", "Quiet"]).await?;
    set(store, 2, (None, Forecast::none()), 0).await?;
    store
        .create_task(
            &key()?,
            task_with(
                "Closed",
                &forecast(Level::Certain, When::BeforeStart, "pick the model"),
            )?,
        )
        .await?;
    store
        .create_task(
            &key()?,
            task_with(
                "Held",
                &forecast(Level::Required, When::AtLanding, "check the page"),
            )?,
        )
        .await?;
    store
        .cancel_task(&key()?, 3, &cancellation(), &admin(), TEST_NOW_MS)
        .await?;

    // Act
    let unset = record(store, 1, "an answer", 10).await;
    let quiet = record(store, 2, "an answer", 10).await;
    let closed = record(store, 3, "an answer", 10).await;
    let missing = record(store, 9, "an answer", 10).await;
    let empty = record(store, 4, " \u{200B}\n ", 10).await;
    let long = record(store, 4, &"a".repeat(2_001), 10).await;
    let view = store.task(&key()?, 4, None).await?;

    // Assert
    assert!(
        matches!(unset, Err(SyncError::Refused(Refusal::NoHumanInput(1)))),
        "{unset:?}"
    );
    assert!(
        matches!(quiet, Err(SyncError::Refused(Refusal::NoHumanInput(2)))),
        "{quiet:?}"
    );
    assert!(
        matches!(
            closed,
            Err(SyncError::Refused(Refusal::TaskClosed {
                by_merge: false,
                number: 3,
                status: TaskStatus::Canceled
            }))
        ),
        "{closed:?}"
    );
    assert!(
        matches!(missing, Err(SyncError::Refused(Refusal::TaskNotFound(9)))),
        "{missing:?}"
    );
    let text_message = "text must be 1 to 2000 characters";
    for refused in [&empty, &long] {
        assert!(
            matches!(refused, Err(SyncError::Refused(Refusal::Invalid(message))) if message == text_message),
            "{refused:?}"
        );
    }
    assert_eq!(view.entry.task.human_input_recorded, None);
    assert_eq!(view.events.len(), 1, "a refusal appends nothing");

    Ok(())
}

pub(crate) async fn a_person_records_input_that_replaces_the_one_before_and_the_log_keeps_both(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    store
        .create_task(
            &key()?,
            task_with(
                "Held",
                &forecast(Level::Required, When::AtLanding, "check the page"),
            )?,
        )
        .await?;
    store
        .claim_task(&key()?, 1, claim(octocat(), "clm_1", at(0), false)?)
        .await?;

    // Act
    let first = record(store, 1, "  Use **Opus**\r\nfor planning \n", 20).await?;
    let second = record(store, 1, "Use Sonnet instead", 30).await?;
    let raised = set(
        store,
        1,
        (
            None,
            forecast(Level::Certain, When::MidWork, "check the page again"),
        ),
        40,
    )
    .await?;
    let view = store.task(&key()?, 1, None).await?;

    // Assert
    assert_eq!(
        first.task.human_input_recorded,
        Some(HumanInputRecorded {
            at_ms: TEST_NOW_MS + 20,
            by: "octocat".to_owned(),
            text: "Use **Opus**\nfor planning".to_owned(),
            topic: None,
        })
    );
    assert_eq!(
        second.task.human_input_recorded,
        Some(HumanInputRecorded {
            at_ms: TEST_NOW_MS + 30,
            by: "octocat".to_owned(),
            text: "Use Sonnet instead".to_owned(),
            topic: None,
        }),
        "a new answer replaces the one before"
    );
    assert_eq!(
        raised.task.human_input_recorded, second.task.human_input_recorded,
        "a change of the forecast never touches the recorded input"
    );
    assert!(view.entry.hold.is_some(), "recording changes no claim");
    let events: Vec<(EventKind, Option<&str>, &str)> = view
        .events
        .iter()
        .skip(2)
        .map(|event| (event.kind, event.body.as_deref(), event.actor.as_str()))
        .collect();
    assert_eq!(
        events,
        [
            (
                EventKind::HumanInputRecorded,
                Some("Use **Opus**\nfor planning"),
                "octocat"
            ),
            (
                EventKind::HumanInputRecorded,
                Some("Use Sonnet instead"),
                "octocat"
            ),
            (
                EventKind::TaskHumanInputSet,
                Some("certain, decision, mid-work: check the page again, was required"),
                "admin"
            ),
        ],
        "the log keeps both answers, and a refusal appends nothing"
    );

    Ok(())
}

/// Returns whether `result` is the refusal of a gate on task `number` of the
/// project `acme` that asks for "pick the policy" at `when`, with no task
/// or milestone attached, as a store refuses.
fn is_gated<T>(result: &Result<T, SyncError>, number: u64, when: When) -> bool {
    matches!(
        result,
        Err(SyncError::Refused(Refusal::HumanInputRequired(gated)))
            if gated.number == number
                && gated.project == "acme"
                && gated.what == "pick the policy"
                && gated.when == when
                && gated.work.is_none()
    )
}

/// Blocks task `number` for `reason`, `offset_ms` after [`TEST_NOW_MS`], as
/// `admin`.
async fn block(store: &dyn Store, number: u64, reason: &str, offset_ms: u64) -> TestResult {
    let request = BlockRequest::new(Some(reason), None, &WaitInput::default(), TEST_NOW_MS)
        .map_err(Refusal::Invalid)?;
    store
        .set_task_blocked(
            &key()?,
            number,
            request,
            &admin(),
            None,
            TEST_NOW_MS + offset_ms,
        )
        .await?;

    Ok(())
}

pub(crate) async fn an_unanswered_required_forecast_due_before_start_refuses_every_way_to_take_the_task(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    let required = forecast(Level::Required, When::BeforeStart, "pick the policy");
    store
        .create_task(&key()?, task_with("Pick the oven retry policy", &required)?)
        .await?;
    store
        .create_task(
            &key()?,
            task_with(
                "Certain work",
                &forecast(Level::Certain, When::BeforeStart, "pick the policy"),
            )?,
        )
        .await?;
    create_tasks(store, &["Held work"]).await?;
    store
        .claim_task(&key()?, 3, claim(octocat(), "clm_3", at(0), false)?)
        .await?;
    set(store, 3, (None, required), 10).await?;
    let softer = store
        .claim_task(&key()?, 2, claim(hubot(), "clm_h2", at(20), false)?)
        .await;
    store
        .set_decision(
            &key()?,
            (Topic::Takeover, "Agents may take over"),
            &octocat(),
            15,
        )
        .await?;
    let seq = store.changes(&key()?, 0, 50).await?.latest_seq;
    let quiet = at(STALE_AFTER_MS + 20);

    // Act
    let fresh = store
        .claim_task(&key()?, 1, claim(hubot(), "clm_h1", at(20), false)?)
        .await;
    let own_takeover = store
        .claim_task(&key()?, 3, claim(octocat(), "clm_o3", at(20), true)?)
        .await;
    let stale_takeover = store
        .claim_task(&key()?, 3, claim(hubot(), "clm_h3", quiet, true)?)
        .await;
    let plain = store
        .claim_task(&key()?, 3, claim(hubot(), "clm_h3", at(20), false)?)
        .await;
    let similar = store
        .start_work(
            &key()?,
            start(&hubot(), "clm_s1", "Pick the oven retry policy", at(20))?,
        )
        .await;
    let named = store
        .start_work(
            &key()?,
            starting(&hubot(), "clm_s2", "Unrelated title", at(20), |request| {
                request.takeover = Some(1);
            })?,
        )
        .await;
    let stale_start = store
        .start_work(
            &key()?,
            starting(&hubot(), "clm_s3", "Unrelated title", quiet, |request| {
                request.takeover = Some(3);
            })?,
        )
        .await;
    let after_refusals = store.changes(&key()?, 0, 50).await?.latest_seq;
    // Assert
    assert!(is_gated(&fresh, 1, When::BeforeStart), "{fresh:?}");
    assert!(softer.is_ok(), "only a required forecast gates: {softer:?}");
    assert!(
        is_gated(&own_takeover, 3, When::BeforeStart),
        "{own_takeover:?}"
    );
    assert!(
        is_gated(&stale_takeover, 3, When::BeforeStart),
        "{stale_takeover:?}"
    );
    assert!(
        matches!(
            &plain,
            Err(SyncError::Refused(Refusal::TaskHeld { number: 3, .. }))
        ),
        "a claim held by another session is refused first: {plain:?}"
    );
    assert!(is_gated(&similar, 1, When::BeforeStart), "{similar:?}");
    assert!(is_gated(&named, 1, When::BeforeStart), "{named:?}");
    assert!(
        is_gated(&stale_start, 3, When::BeforeStart),
        "{stale_start:?}"
    );
    assert_eq!(after_refusals, seq, "a refusal appends nothing");

    Ok(())
}

pub(crate) async fn a_claim_held_when_the_forecast_became_required_stays_and_an_answer_lifts_the_gate(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    let required = forecast(Level::Required, When::BeforeStart, "pick the policy");
    store
        .create_task(&key()?, task_with("Gated", &required)?)
        .await?;
    create_tasks(store, &["Held work"]).await?;
    store
        .claim_task(&key()?, 2, claim(octocat(), "clm_2", at(0), false)?)
        .await?;
    set(store, 2, (None, required), 10).await?;

    // Act
    let held = store.task(&key()?, 2, None).await?.entry;
    store
        .add_note(
            &key()?,
            2,
            SecretHash::of("clm_2"),
            &octocat(),
            Note::new("still mine"),
            TEST_NOW_MS + 30,
        )
        .await?;
    record(store, 1, "retry three times", 40).await?;
    let answered = store
        .claim_task(&key()?, 1, claim(hubot(), "clm_h1", at(50), false)?)
        .await?;

    // Assert
    assert_eq!(
        held.hold
            .as_ref()
            .map(|hold| hold.account.github_login.as_str()),
        Some("octocat"),
        "a claim held when the forecast became required stays"
    );
    let recorded = answered.entry.task.human_input_recorded;
    assert_eq!(
        recorded.map(|recorded| (recorded.by, recorded.text)),
        Some(("octocat".to_owned(), "retry three times".to_owned())),
        "a claim answers what a person recorded"
    );
    assert_eq!(
        answered.entry.hold.map(|hold| hold.account.github_login),
        Some("hubot".to_owned()),
        "an answered task is claimed"
    );

    Ok(())
}

pub(crate) async fn an_unanswered_required_forecast_due_at_landing_refuses_only_the_finish(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    let required = forecast(Level::Required, When::AtLanding, "pick the policy");
    for title in ["Landing work", "Other work", "Canceled work"] {
        store
            .create_task(&key()?, task_with(title, &required)?)
            .await?;
    }
    for (number, id) in [(1, "clm_1"), (2, "clm_2")] {
        store
            .claim_task(&key()?, number, claim(octocat(), id, at(0), false)?)
            .await?;
    }
    let finish = |criteria: Option<Vec<u64>>| -> TestResult<Finish> {
        Ok(Finish {
            criteria_met: criteria,
            ..Finish::new("Done", None)?
        })
    };
    let seq = store.changes(&key()?, 0, 50).await?.latest_seq;

    // Act
    let wrong_claim = store
        .finish_task(
            &key()?,
            1,
            SecretHash::of("clm_x"),
            &octocat(),
            finish(None)?,
            TEST_NOW_MS + 10,
        )
        .await;
    let bad_criteria = store
        .finish_task(
            &key()?,
            1,
            SecretHash::of("clm_1"),
            &octocat(),
            finish(Some(vec![7]))?,
            TEST_NOW_MS + 10,
        )
        .await;
    let gated = store
        .finish_task(
            &key()?,
            1,
            SecretHash::of("clm_1"),
            &octocat(),
            finish(None)?,
            TEST_NOW_MS + 10,
        )
        .await;
    let after_refusals = store.changes(&key()?, 0, 50).await?.latest_seq;

    // Assert
    assert!(
        matches!(
            &wrong_claim,
            Err(SyncError::Refused(Refusal::NotYourClaim { number: 1, .. }))
        ),
        "a lost claim is refused first: {wrong_claim:?}"
    );
    assert!(
        matches!(&bad_criteria, Err(SyncError::Refused(Refusal::Invalid(_)))),
        "criteria_met the rules refuse come first: {bad_criteria:?}"
    );
    assert!(is_gated(&gated, 1, When::AtLanding), "{gated:?}");
    assert_eq!(after_refusals, seq, "a refusal appends nothing");

    Ok(())
}

pub(crate) async fn an_input_due_at_landing_gates_no_other_move_and_an_answer_lifts_it(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    let required = forecast(Level::Required, When::AtLanding, "pick the policy");
    for title in ["Landing work", "Other work", "Canceled work"] {
        store
            .create_task(&key()?, task_with(title, &required)?)
            .await?;
    }
    for (number, id) in [(1, "clm_1"), (2, "clm_2")] {
        store
            .claim_task(&key()?, number, claim(octocat(), id, at(0), false)?)
            .await?;
    }

    // Act
    store
        .add_note(
            &key()?,
            1,
            SecretHash::of("clm_1"),
            &octocat(),
            Note::new("waiting"),
            TEST_NOW_MS + 11,
        )
        .await?;
    let canceled = store
        .cancel_task(&key()?, 3, &cancellation(), &admin(), TEST_NOW_MS + 12)
        .await?;
    let released = store
        .release_task(
            &key()?,
            2,
            crate::store::Releaser::Holder {
                note: None,
                proof: SecretHash::of("clm_2"),
            },
            &octocat(),
            TEST_NOW_MS + 13,
        )
        .await?;
    let reclaimed = store
        .claim_task(&key()?, 2, claim(hubot(), "clm_h2", at(14), false)?)
        .await;
    record(store, 1, "retry three times", 20).await?;
    let finished = store
        .finish_task(
            &key()?,
            1,
            SecretHash::of("clm_1"),
            &octocat(),
            Finish::new("Done", None)?,
            TEST_NOW_MS + 30,
        )
        .await?;

    // Assert
    assert_eq!(
        canceled.entry.task.status,
        TaskStatus::Canceled,
        "cancel is never gated"
    );
    assert!(released.hold.is_none(), "release is never gated");
    assert!(
        reclaimed.is_ok(),
        "a claim is not gated at landing: {reclaimed:?}"
    );
    assert_eq!(
        finished.entry.task.status,
        TaskStatus::Done,
        "an answered task finishes"
    );

    Ok(())
}

/// The block a task gated for "pick the policy" reads as, since
/// `since_ms`.
fn waiting(since_ms: u64) -> Blocked {
    Blocked {
        reason: "waiting for a person's input: pick the policy".to_owned(),
        since_ms,
        waits_on: Wait::Outside,
        check_at_ms: None,
    }
}

/// Files the seven tasks the blocked scenarios read: #1 and #2 gated before
/// start, with #2 also blocked by hand, #3 held, #4 gated at landing, #5
/// answered, #6 whose forecast was set late, and #7 plain.
async fn seed_gated(store: &dyn Store) -> TestResult {
    seed(store).await?;
    let required = forecast(Level::Required, When::BeforeStart, "pick the policy");
    let landing = forecast(Level::Required, When::AtLanding, "pick the policy");
    store
        .create_task(&key()?, task_with("Gated", &required)?)
        .await?;
    store
        .create_task(&key()?, task_with("Also blocked", &required)?)
        .await?;
    store
        .create_task(&key()?, task_with("Held", &landing)?)
        .await?;
    store
        .create_task(&key()?, task_with("At landing", &landing)?)
        .await?;
    store
        .create_task(&key()?, task_with("Answered", &required)?)
        .await?;
    store.create_task(&key()?, new_task("Later")?).await?;
    create_tasks(store, &["Plain"]).await?;
    store
        .claim_task(&key()?, 3, claim(octocat(), "clm_3", at(0), false)?)
        .await?;
    set(store, 3, (None, required.clone()), 5).await?;
    record(store, 5, "retry three times", 6).await?;
    block(store, 2, "waiting for the owner", 20).await?;
    set(store, 6, (None, required), 30).await?;

    Ok(())
}

pub(crate) async fn a_task_gated_before_start_reads_blocked_until_it_is_claimed_or_answered(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed_gated(store).await?;

    // Act
    let overview = store.overview(&key()?, 10, 10, at(40)).await?;
    let whole = store.task(&key()?, 1, None).await?.entry;

    // Assert
    let blocked_of = |number: u64| {
        overview
            .open
            .iter()
            .find(|entry| entry.task.number == number)
            .and_then(TaskEntry::blocked)
    };
    assert_eq!(blocked_of(1), Some(waiting(TEST_NOW_MS)));
    assert_eq!(
        blocked_of(2),
        Some(Blocked {
            reason: "waiting for the owner".to_owned(),
            since_ms: TEST_NOW_MS + 20,
            waits_on: Wait::Outside,
            check_at_ms: None,
        }),
        "a stored block's reason replaces the derived one"
    );
    assert_eq!(blocked_of(3), None, "a held task keeps its state");
    assert_eq!(
        blocked_of(4),
        None,
        "an input due at landing blocks nothing"
    );
    assert_eq!(blocked_of(5), None, "an answered task is not blocked");
    assert_eq!(
        blocked_of(6),
        Some(waiting(TEST_NOW_MS + 30)),
        "since its forecast was set"
    );
    assert_eq!(blocked_of(7), None);
    assert_eq!(whole.blocked(), Some(waiting(TEST_NOW_MS)));
    assert_eq!(
        whole.task.blocked, None,
        "the derived block is stored nowhere"
    );

    Ok(())
}

pub(crate) async fn a_status_and_the_roadmap_list_a_task_gated_before_start_as_blocked(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed_gated(store).await?;
    let cut = StatusLimits {
        blocked: 2,
        ..StatusLimits::ANSWER
    };

    // Act
    let status = store.status(&key()?, StatusLimits::ANSWER, at(40)).await?;
    let bounded = store.status(&key()?, cut, at(40)).await?;
    let roadmap = store
        .roadmap(
            &key()?,
            RoadmapScope::All,
            None,
            RoadmapLimits::ANSWER,
            at(40),
        )
        .await?;

    // Assert
    let numbers = |entries: &[TaskEntry]| -> Vec<u64> {
        entries.iter().map(|entry| entry.task.number).collect()
    };
    assert_eq!(
        numbers(&status.blocked),
        [1, 2, 6],
        "the longest blocked first, gated tasks included"
    );
    assert_eq!(
        numbers(&bounded.blocked),
        [1, 2],
        "a limit cuts the longest"
    );
    assert!(
        status
            .blocked
            .iter()
            .all(|entry| entry.task.human_input.is_none()),
        "a status shows no human input, and the block it reads as stays"
    );
    assert_eq!(status.blocked[0].task.blocked, Some(waiting(TEST_NOW_MS)));
    let open = match roadmap.open {
        OpenRead::Tasks(open) => open,
        OpenRead::Counted(_) => Vec::new(),
    };
    let read: Vec<(u64, bool)> = open
        .iter()
        .map(|task| (task.number, task.blocked.is_some()))
        .collect();
    assert_eq!(
        read,
        [
            (1, true),
            (2, true),
            (3, false),
            (4, false),
            (5, false),
            (6, true),
            (7, false)
        ]
    );

    Ok(())
}

pub(crate) async fn the_owner_queue_counts_the_open_tasks_forecast_to_need_input_that_has_none(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    store
        .set_agents_decide(&key()?, false, &octocat(), TEST_NOW_MS)
        .await?;
    for (title, forecast) in [
        (
            "Likely",
            forecast(Level::Likely, When::MidWork, "approve the plan"),
        ),
        (
            "Certain",
            forecast(Level::Certain, When::MidWork, "pick the host"),
        ),
        (
            "Required",
            forecast(Level::Required, When::BeforeStart, "pick the model"),
        ),
        ("None", Forecast::none()),
    ] {
        store
            .create_task(&key()?, task_with(title, &forecast)?)
            .await?;
    }
    store.create_task(&key()?, new_task("Unset")?).await?;
    let queued = async |store: &dyn Store| -> TestResult<u64> {
        let listed = store.list_projects(OWNER, at(10)).await?;

        Ok(listed[0].counts.owner_queue)
    };

    // Act
    let before = queued(store).await?;
    record(store, 3, "Opus", 10).await?;
    let answered = queued(store).await?;
    store
        .cancel_task(&key()?, 2, &cancellation(), &admin(), TEST_NOW_MS + 20)
        .await?;
    let canceled = queued(store).await?;
    set(store, 1, (None, Forecast::none()), 30).await?;
    let lowered = queued(store).await?;

    // Assert
    assert_eq!(before, 3, "likely, certain, and required count");
    assert_eq!(answered, 2, "a recorded input leaves the queue");
    assert_eq!(canceled, 1, "a closed task is in no queue");
    assert_eq!(lowered, 0, "a forecast lowered to none leaves the queue");

    Ok(())
}
