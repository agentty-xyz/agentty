//! What a standing decision answers: the open tasks whose unanswered
//! forecast names its topic, at filing, at a forecast change, and when it is
//! set; and how editing it re-records its answers, and revoking it or moving a
//! forecast to another topic withdraws them.

use ag_sync_types::edit::Request as EditRequest;
use ag_sync_types::human_input::{Forecast, Level, Topic, When};
use ag_sync_types::model::{EventKind, HumanInputRecorded};
use ag_sync_types::owner_queue::queued;

use super::human_input_test::{forecast, record, task_with};
use super::support_test::{TestResult, admin, at, cancellation, claim, key, new_task, seed};
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::refusal::{Refusal, SyncError};
use crate::domain::secret::SecretHash;
use crate::domain::task::{Finish, TaskEntry};
use crate::service::test_support::{hubot, octocat};
use crate::store::{PlannedTask, Store};

/// What a scenario reads of an event: its kind, task, body, and actor.
type Logged = (EventKind, Option<u64>, Option<String>, String);

/// Returns a forecast of `level` due at `when` whose topic is `topic`.
fn topical(level: Level, when: When, topic: Option<Topic>) -> Forecast {
    Forecast {
        topic,
        ..forecast(level, when, "Land the pull request?")
    }
}

/// Returns the answer a decision of `topic` set by `octocat` at `at_ms`
/// gives.
fn answer(topic: Topic, text: &str, at_ms: u64) -> HumanInputRecorded {
    HumanInputRecorded {
        at_ms,
        by: "octocat".to_owned(),
        text: text.to_owned(),
        topic: Some(topic),
    }
}

/// Returns the answer `octocat` recorded as a person `offset_ms` after
/// [`TEST_NOW_MS`].
fn person(text: &str, offset_ms: u64) -> HumanInputRecorded {
    HumanInputRecorded {
        at_ms: TEST_NOW_MS + offset_ms,
        by: "octocat".to_owned(),
        text: text.to_owned(),
        topic: None,
    }
}

/// Files a task per title, each forecast as the forecast beside it.
async fn file(store: &dyn Store, tasks: &[(&str, &Forecast)]) -> TestResult {
    for (title, forecast) in tasks {
        store
            .create_task(&key()?, task_with(title, forecast)?)
            .await?;
    }

    Ok(())
}

/// Sets the forecast of task `number` to `forecast` as `admin`, `offset_ms`
/// after [`TEST_NOW_MS`].
async fn forecast_as(
    store: &dyn Store,
    number: u64,
    forecast: Forecast,
    offset_ms: u64,
) -> Result<TaskEntry, SyncError> {
    let request =
        EditRequest::new(None, None, None, Some(forecast), None).map_err(Refusal::Invalid)?;

    store
        .edit_task(
            &key()?,
            number,
            request,
            &admin(),
            None,
            TEST_NOW_MS + offset_ms,
        )
        .await
        .map(|edited| edited.entry)
}

/// Returns the recorded input of each of the tasks 1 to `last`.
async fn recorded(store: &dyn Store, last: u64) -> TestResult<Vec<Option<HumanInputRecorded>>> {
    let mut answers = Vec::new();
    for number in 1..=last {
        let entry = store.task(&key()?, number, None).await?.entry;
        answers.push(entry.task.human_input_recorded);
    }

    Ok(answers)
}

/// Returns which of the tasks 1 to `last` wait on a person's answer.
async fn waiting(store: &dyn Store, last: u64) -> TestResult<Vec<u64>> {
    let mut numbers = Vec::new();
    for number in 1..=last {
        let task = store.task(&key()?, number, None).await?.entry.task;
        if queued(
            task.human_input.as_ref(),
            task.human_input_recorded.as_ref(),
        ) {
            numbers.push(number);
        }
    }

    Ok(numbers)
}

/// Returns each event of the project's log after `after` as [`Logged`].
async fn logged(store: &dyn Store, after: u64) -> TestResult<Vec<Logged>> {
    Ok(store
        .changes(&key()?, after, 100)
        .await?
        .events
        .into_iter()
        .map(|event| (event.kind, event.task, event.body, event.actor))
        .collect())
}

/// Returns the latest `seq` of the project's log.
async fn latest(store: &dyn Store) -> TestResult<u64> {
    Ok(store.changes(&key()?, 0, 1).await?.latest_seq)
}

pub(crate) async fn a_decision_answers_a_matching_task_at_filing_and_at_a_forecast_change(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    store
        .set_decision(&key()?, (Topic::Merge, "Merge it"), &octocat(), 5)
        .await?;
    let merge = |level, when| topical(level, when, Some(Topic::Merge));
    let planned = |task| -> TestResult<PlannedTask> {
        Ok(PlannedTask {
            depends_on_new: Vec::new(),
            task,
        })
    };

    // Act
    let filed = store
        .create_task(
            &key()?,
            task_with("Gated", &merge(Level::Required, When::BeforeStart))?,
        )
        .await?
        .value;
    let call = store
        .create_tasks(
            &key()?,
            vec![
                planned(task_with("Likely", &merge(Level::Likely, When::MidWork))?)?,
                planned(task_with(
                    "Other topic",
                    &topical(Level::Required, When::AtLanding, Some(Topic::Takeover)),
                )?)?,
                planned(task_with(
                    "No topic",
                    &topical(Level::Required, When::AtLanding, None),
                )?)?,
                planned(task_with("None", &Forecast::none())?)?,
                planned(new_task("Unset")?)?,
            ],
        )
        .await?
        .value;
    store
        .create_task(&key()?, new_task("Changed later")?)
        .await?;
    let unset = recorded(store, 7).await?;
    forecast_as(store, 7, merge(Level::Required, When::AtLanding), 20).await?;
    let changed = recorded(store, 7).await?;
    let log = logged(store, 0).await?;

    // Assert
    let given = Some(answer(Topic::Merge, "Merge it", 5));
    assert_eq!(filed.task.human_input_recorded, given, "at filing");
    assert_eq!(
        call.iter()
            .map(|entry| entry.task.human_input_recorded.clone())
            .collect::<Vec<_>>(),
        [given.clone(), None, None, None, None],
        "in a call: only the matching forecast"
    );
    assert_eq!(unset[6], None, "a task with no forecast has no answer");
    assert_eq!(changed[6], given, "at a forecast change");
    let kinds = |number: u64| -> Vec<EventKind> {
        log.iter()
            .filter(|event| event.1 == Some(number))
            .map(|event| event.0)
            .collect()
    };
    assert_eq!(
        kinds(1),
        [EventKind::TaskCreated, EventKind::HumanInputRecorded],
        "the answer follows the creation"
    );
    assert_eq!(
        kinds(7),
        [
            EventKind::TaskCreated,
            EventKind::TaskHumanInputSet,
            EventKind::HumanInputRecorded,
        ],
        "the answer follows the change of forecast that matched"
    );
    let body = Some("from the standing decision on merge: Merge it".to_owned());
    for number in [1, 7] {
        assert!(
            log.contains(&(
                EventKind::HumanInputRecorded,
                Some(number),
                body.clone(),
                "octocat".to_owned()
            )),
            "the answer is an event by the decision's setter"
        );
    }

    Ok(())
}

pub(crate) async fn a_required_gate_a_decision_answered_lets_the_claim_and_the_finish_succeed(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    store
        .set_decision(&key()?, (Topic::Merge, "Merge it"), &octocat(), 5)
        .await?;
    let before_start = topical(Level::Required, When::BeforeStart, Some(Topic::Merge));
    let at_landing = topical(Level::Required, When::AtLanding, Some(Topic::Merge));
    file(store, &[("Gated", &before_start), ("Landing", &at_landing)]).await?;

    // Act
    let claimed = store
        .claim_task(&key()?, 1, claim(hubot(), "clm_1", at(30), false)?)
        .await;
    store
        .claim_task(&key()?, 2, claim(hubot(), "clm_2", at(30), false)?)
        .await?;
    let finished = store
        .finish_task(
            &key()?,
            2,
            SecretHash::of("clm_2"),
            &hubot(),
            Finish::new("Done", None)?,
            TEST_NOW_MS + 40,
        )
        .await;

    // Assert
    assert!(claimed.is_ok(), "the claim: {claimed:?}");
    assert!(finished.is_ok(), "the finish: {finished:?}");

    Ok(())
}

pub(crate) async fn setting_a_decision_answers_each_matching_open_task_and_no_person_is_replaced(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    let merge = topical(Level::Required, When::BeforeStart, Some(Topic::Merge));
    let takeover = topical(Level::Required, When::BeforeStart, Some(Topic::Takeover));
    let at_landing = topical(Level::Required, When::AtLanding, Some(Topic::Merge));
    file(
        store,
        &[
            ("Waiting", &merge),
            ("Answered by a person", &merge),
            ("Held", &at_landing),
            ("Canceled", &merge),
            ("Other topic", &takeover),
        ],
    )
    .await?;
    store.create_task(&key()?, new_task("Unset")?).await?;
    record(store, 2, "I say no", 10).await?;
    store
        .claim_task(&key()?, 3, claim(hubot(), "clm_3", at(0), false)?)
        .await?;
    store
        .cancel_task(&key()?, 4, &cancellation(), &admin(), TEST_NOW_MS)
        .await?;
    let before = latest(store).await?;

    // Act
    store
        .set_decision(&key()?, (Topic::Merge, "Merge it"), &octocat(), 50)
        .await?;
    let after_set = latest(store).await?;
    store
        .set_decision(&key()?, (Topic::Merge, "Merge it"), &octocat(), 60)
        .await?;
    let log = logged(store, before).await?;
    let answers = recorded(store, 6).await?;

    // Assert
    let given = Some(answer(Topic::Merge, "Merge it", 50));
    assert_eq!(
        answers,
        [
            given.clone(),
            Some(person("I say no", 10)),
            given,
            None,
            None,
            None
        ],
        "a person's answer, a closed task, another topic, and an unset task keep theirs"
    );
    assert_eq!(
        log.iter()
            .map(|event| (event.0, event.1))
            .collect::<Vec<_>>(),
        [
            (EventKind::DecisionSet, None),
            (EventKind::HumanInputRecorded, Some(1)),
            (EventKind::HumanInputRecorded, Some(3)),
        ],
        "the setting, then each answer by ascending number"
    );
    assert_eq!(
        latest(store).await?,
        after_set,
        "setting the same text answers nothing"
    );

    Ok(())
}

/// Sets the decision of `merge` as `octocat` at 5, files five tasks it
/// answers, and then: a person answers the second, whose forecast then
/// changes to one the decision matches, the third is canceled,
/// the fourth moves on to another topic, and `hubot` claims the fifth.
async fn answered_tasks(store: &dyn Store) -> TestResult {
    seed(store).await?;
    store
        .set_decision(&key()?, (Topic::Merge, "Merge it"), &octocat(), 5)
        .await?;
    let merge = topical(Level::Required, When::BeforeStart, Some(Topic::Merge));
    file(
        store,
        &[
            ("Open", &merge),
            ("Replaced by a person", &merge),
            ("Closed", &merge),
            ("Moved on", &merge),
            ("Held", &merge),
        ],
    )
    .await?;
    record(store, 2, "No, wait", 10).await?;
    forecast_as(
        store,
        2,
        topical(Level::Certain, When::AtLanding, Some(Topic::Merge)),
        12,
    )
    .await?;
    store
        .cancel_task(&key()?, 3, &cancellation(), &admin(), TEST_NOW_MS)
        .await?;
    forecast_as(
        store,
        4,
        topical(Level::Required, When::BeforeStart, Some(Topic::Takeover)),
        10,
    )
    .await?;
    store
        .claim_task(&key()?, 5, claim(hubot(), "clm_5", at(0), false)?)
        .await?;

    Ok(())
}

pub(crate) async fn editing_a_decision_re_records_the_open_tasks_it_answered(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    answered_tasks(store).await?;
    let before = latest(store).await?;

    // Act
    store
        .set_decision(
            &key()?,
            (Topic::Merge, "Merge it, then watch"),
            &octocat(),
            80,
        )
        .await?;
    let edited = recorded(store, 5).await?;
    let log = logged(store, before).await?;

    // Assert
    let new = Some(answer(Topic::Merge, "Merge it, then watch", 80));
    assert_eq!(
        edited,
        [
            new.clone(),
            Some(person("No, wait", 10)),
            Some(answer(Topic::Merge, "Merge it", 5)),
            None,
            new
        ],
        "the open tasks it answered; not a person's, a closed one, or one that asks another topic"
    );
    assert_eq!(
        log.iter()
            .map(|event| (event.0, event.1))
            .collect::<Vec<_>>(),
        [
            (EventKind::DecisionSet, None),
            (EventKind::HumanInputRecorded, Some(1)),
            (EventKind::HumanInputRecorded, Some(5)),
        ]
    );

    Ok(())
}

pub(crate) async fn revoking_a_decision_withdraws_only_its_answers_on_open_tasks_and_they_gate_again(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    answered_tasks(store).await?;
    let before = latest(store).await?;

    // Act
    store
        .revoke_decision(&key()?, Topic::Merge, &octocat(), 90)
        .await?;
    let revoked = recorded(store, 5).await?;
    let log = logged(store, before).await?;
    let gated = store
        .claim_task(&key()?, 1, claim(hubot(), "clm_1", at(100), false)?)
        .await;
    let held = store.task(&key()?, 5, None).await?.entry;

    // Assert
    assert_eq!(
        revoked,
        [
            None,
            Some(person("No, wait", 10)),
            Some(answer(Topic::Merge, "Merge it", 5)),
            None,
            None
        ],
        "the open tasks' answers only"
    );
    let withdrawn = Some("from the standing decision on merge".to_owned());
    assert_eq!(
        log,
        [
            (
                EventKind::DecisionRevoked,
                None,
                Some("merge".to_owned()),
                "octocat".to_owned()
            ),
            (
                EventKind::HumanInputWithdrawn,
                Some(1),
                withdrawn.clone(),
                "octocat".to_owned()
            ),
            (
                EventKind::HumanInputWithdrawn,
                Some(5),
                withdrawn,
                "octocat".to_owned()
            ),
        ]
    );
    assert!(
        matches!(
            gated,
            Err(SyncError::Refused(Refusal::HumanInputRequired(_)))
        ),
        "a withdrawn answer gates the task again: {gated:?}"
    );
    assert_eq!(
        held.hold.map(|hold| hold.account.github_login),
        Some("hubot".to_owned()),
        "a held claim stays"
    );

    Ok(())
}

/// Files seven tasks that the decision of `merge` answers, in a project that
/// keeps one of `takeover` as well, and then: a person answers the sixth, and
/// `hubot` claims the second.
async fn tasks_to_move(store: &dyn Store) -> TestResult {
    seed(store).await?;
    for (topic, text) in [(Topic::Merge, "Merge it"), (Topic::Takeover, "Take it")] {
        store
            .set_decision(&key()?, (topic, text), &octocat(), 5)
            .await?;
    }
    let merge = topical(Level::Likely, When::AtLanding, Some(Topic::Merge));
    let titles = [
        "To spending",
        "To no topic",
        "To takeover",
        "To no question",
        "To another moment",
        "Answered by a person",
        "To likely spending",
    ];
    file(store, &titles.map(|title| (title, &merge))).await?;
    record(store, 6, "No, wait", 10).await?;
    store
        .claim_task(&key()?, 2, claim(hubot(), "clm_2", at(0), false)?)
        .await?;

    Ok(())
}

/// Returns the forecast each of the seven tasks of [`tasks_to_move`] changes
/// to.
fn moved_forecasts() -> [Forecast; 7] {
    let spending = Some(Topic::Spending);

    [
        topical(Level::Required, When::BeforeStart, spending),
        topical(Level::Required, When::AtLanding, None),
        topical(Level::Required, When::BeforeStart, Some(Topic::Takeover)),
        Forecast::none(),
        topical(Level::Likely, When::MidWork, Some(Topic::Merge)),
        topical(Level::Likely, When::AtLanding, spending),
        topical(Level::Likely, When::AtLanding, spending),
    ]
}

pub(crate) async fn a_forecast_that_leaves_its_decisions_topic_loses_the_answer_and_a_persons_stays(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    tasks_to_move(store).await?;
    let before = latest(store).await?;

    // Act
    let mut reported = Vec::new();
    for (number, forecast) in (1_u64..).zip(moved_forecasts()) {
        let request = EditRequest::new(None, None, None, Some(forecast), None)
            .map_err(Refusal::Invalid)?
            .keeping_person_only();
        let session = Some("planning".to_owned());
        let edited = store
            .edit_task(&key()?, number, request, &hubot(), session, at(20).now_ms)
            .await?;
        reported.push(edited.withdrawn);
    }
    let answers = recorded(store, 7).await?;
    let log = store.changes(&key()?, before, 100).await?.events;
    let claimed = store
        .claim_task(&key()?, 1, claim(hubot(), "clm_1", at(30), false)?)
        .await;
    let finished = store
        .finish_task(
            &key()?,
            2,
            SecretHash::of("clm_2"),
            &hubot(),
            Finish::new("Done", None)?,
            TEST_NOW_MS + 30,
        )
        .await;

    // Assert
    assert_eq!(
        answers,
        [
            None,
            None,
            Some(answer(Topic::Takeover, "Take it", 5)),
            None,
            Some(answer(Topic::Merge, "Merge it", 5)),
            Some(person("No, wait", 10)),
            None
        ],
        "only the decision of the topic asked now answers, and a person's answer stays"
    );
    let merge = Some(Topic::Merge);
    assert_eq!(
        reported,
        [merge, merge, merge, merge, None, None, merge],
        "each edit names the decision whose answer it withdrew"
    );
    assert_eq!(
        waiting(store, 7).await?,
        [1, 2, 7],
        "the changed questions wait on a person"
    );
    for gated in [claimed.err(), finished.err()] {
        assert!(
            matches!(
                gated,
                Some(SyncError::Refused(Refusal::HumanInputRequired(_)))
            ),
            "a required one gates again: {gated:?}"
        );
    }
    let set = EventKind::TaskHumanInputSet;
    let withdrawn = EventKind::HumanInputWithdrawn;
    assert_eq!(
        log.iter()
            .map(|event| (event.task, event.kind))
            .collect::<Vec<_>>(),
        [
            (Some(1), set),
            (Some(1), withdrawn),
            (Some(2), set),
            (Some(2), withdrawn),
            (Some(3), set),
            (Some(3), withdrawn),
            (Some(3), EventKind::HumanInputRecorded),
            (Some(4), set),
            (Some(4), withdrawn),
            (Some(5), set),
            (Some(6), set),
            (Some(7), set),
            (Some(7), withdrawn),
        ]
    );
    for event in log.iter().filter(|event| event.kind == withdrawn) {
        assert_eq!(
            event.body.as_deref(),
            Some("from the standing decision on merge")
        );
        assert_eq!(event.actor, "hubot", "the edit withdrew it");
        assert_eq!(event.session.as_deref(), Some("planning"));
    }

    Ok(())
}
