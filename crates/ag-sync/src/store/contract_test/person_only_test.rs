//! An agent's edit of a forecast that only a person answers: every store
//! refuses the one that takes the question away from the person before they
//! answered it, and changes nothing then.

use ag_sync_types::edit::Request as EditRequest;
use ag_sync_types::human_input::{Forecast, Kind, Level, Topic, When};
use ag_sync_types::model::HumanInput;

use super::human_input_test::{record, task_with};
use super::support_test::{TestResult, key, seed};
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::refusal::{Refusal, SyncError};
use crate::service::test_support::octocat;
use crate::store::Store;

/// Returns a forecast of `level`, `kind`, and `topic`, due at landing.
fn asking(level: Level, kind: Kind, topic: Option<Topic>) -> Forecast {
    Forecast {
        kind: Some(kind),
        level,
        what: Some("rotate the key".to_owned()),
        topic,
        when: Some(When::AtLanding),
    }
}

/// Sets task `number`'s title and forecast as an agent of `octocat` does,
/// `offset_ms` after [`TEST_NOW_MS`], and returns the forecast it then has.
async fn edit(
    store: &dyn Store,
    number: u64,
    (title, forecast): (Option<&str>, Forecast),
    offset_ms: u64,
) -> Result<Option<HumanInput>, SyncError> {
    let request = EditRequest::new(title, None, None, Some(forecast), None)
        .map_err(Refusal::Invalid)?
        .keeping_person_only();
    let edited = store
        .edit_task(
            &key()?,
            number,
            request,
            &octocat(),
            None,
            TEST_NOW_MS + offset_ms,
        )
        .await?;

    Ok(edited.entry.task.human_input)
}

/// Returns whether `result` is the refusal that names `record_input`.
fn is_refused(result: &Result<Option<HumanInput>, SyncError>) -> bool {
    matches!(
        result,
        Err(SyncError::Refused(Refusal::Invalid(text)))
            if text.starts_with("human_input of #") && text.contains("record_input")
    )
}

pub(crate) async fn an_agent_never_edits_an_unanswered_question_away_from_the_person_it_needs(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    let asked = [
        asking(Level::Certain, Kind::Access, None),
        asking(Level::Likely, Kind::Approval, Some(Topic::Spending)),
        asking(Level::Required, Kind::Decision, None),
    ];
    for forecast in &asked {
        store
            .create_task(&key()?, task_with("Rotate the key", forecast)?)
            .await?;
    }

    // Act
    let by_level = edit(store, 1, (Some("Renamed"), Forecast::none()), 10).await;
    let by_kind = edit(
        store,
        1,
        (None, asking(Level::Certain, Kind::Approval, None)),
        10,
    )
    .await;
    let by_topic = edit(
        store,
        2,
        (None, asking(Level::Likely, Kind::Approval, None)),
        10,
    )
    .await;
    let lowered = edit(
        store,
        3,
        (None, asking(Level::Certain, Kind::Access, None)),
        10,
    )
    .await;

    // Assert
    for result in [&by_level, &by_kind, &by_topic, &lowered] {
        assert!(is_refused(result), "{result:?}");
    }
    for (number, forecast) in (1_u64..).zip(asked) {
        let view = store.task(&key()?, number, None).await?;
        assert_eq!(view.entry.task.title, "Rotate the key");
        assert_eq!(view.entry.task.human_input, Some(forecast.at(TEST_NOW_MS)));
        assert_eq!(view.events.len(), 1, "a refused edit logs nothing");
    }

    Ok(())
}

pub(crate) async fn a_standing_decision_never_answers_a_persons_question_through_an_agents_edit(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    store
        .set_decision(&key()?, (Topic::Merge, "Land it"), &octocat(), TEST_NOW_MS)
        .await?;
    let spending = asking(Level::Likely, Kind::Approval, Some(Topic::Spending));
    store
        .create_task(&key()?, task_with("Rotate the key", &spending)?)
        .await?;

    // Act
    let raised = asking(Level::Required, Kind::Approval, Some(Topic::Merge));
    let by_raise = edit(store, 1, (None, raised), 10).await;
    let access = asking(Level::Likely, Kind::Access, Some(Topic::Merge));
    let by_kind = edit(store, 1, (None, access), 10).await;

    // Assert
    for result in [&by_raise, &by_kind] {
        assert!(is_refused(result), "{result:?}");
    }
    let task = store.task(&key()?, 1, None).await?.entry.task;
    assert_eq!(task.human_input, Some(spending.at(TEST_NOW_MS)));
    assert_eq!(task.human_input_recorded, None);

    Ok(())
}

pub(crate) async fn an_agent_rewords_and_raises_a_persons_question_and_edits_it_once_answered(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    let access = asking(Level::Certain, Kind::Access, None);
    store
        .create_task(&key()?, task_with("Rotate the key", &access)?)
        .await?;
    let reworded = Forecast {
        what: Some("rotate the signing key".to_owned()),
        ..access
    };
    let raised = Forecast {
        level: Level::Required,
        ..reworded.clone()
    };

    // Act
    let after_wording = edit(store, 1, (None, reworded.clone()), 10).await?;
    let after_raise = edit(store, 1, (None, raised.clone()), 20).await?;
    let unanswered = edit(store, 1, (None, Forecast::none()), 30).await;
    record(store, 1, "Rotated it", 40).await?;
    let next = edit(store, 1, (None, reworded.clone()), 50).await?;
    let asked_again = edit(store, 1, (None, Forecast::none()), 60).await;
    record(store, 1, "Still rotated", 70).await?;
    let cleared = edit(store, 1, (None, Forecast::none()), 80).await?;

    // Assert
    assert_eq!(after_wording, Some(reworded.clone().at(TEST_NOW_MS + 10)));
    assert_eq!(after_raise, Some(raised.at(TEST_NOW_MS + 20)));
    assert!(is_refused(&unanswered), "{unanswered:?}");
    assert_eq!(next, Some(reworded.at(TEST_NOW_MS + 50)));
    assert!(
        is_refused(&asked_again),
        "an answer older than the question does not open it: {asked_again:?}"
    );
    assert_eq!(cleared, Some(Forecast::none().at(TEST_NOW_MS + 80)));

    Ok(())
}
