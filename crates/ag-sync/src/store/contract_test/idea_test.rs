//! A project's ideas: the daily limit counted at submission, what each
//! project reads of them, and the event each submission appends.

use ag_sync_types::idea::{Idea, IdeaState};
use ag_sync_types::limit::IDEAS_PER_DAY;
use ag_sync_types::model::EventKind;

use super::support_test::{OWNER, STRANGER, TestResult, key, owned, project, seed_project};
use crate::clock::rfc3339;
use crate::domain::activity::DAY_MS;
use crate::domain::idea::IdeaId;
use crate::domain::project::ProjectAccess;
use crate::domain::refusal::{Refusal, SyncError};
use crate::service::test_support::{hubot, octocat};
use crate::store::{Seed, Store};

/// The first millisecond of the UTC day the scenarios start on.
const DAY: u64 = 20_000 * DAY_MS;

/// What a scenario reads of an event of an idea: its kind, body, actor,
/// session, task, and milestone.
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

/// Creates the project `other` of the owner and returns its access.
async fn other(store: &dyn Store) -> TestResult<ProjectAccess> {
    store
        .create_project(project("other")?, Seed::default())
        .await?;

    owned("other", OWNER)
}

/// Returns `octocat`'s idea `number` of the project `access` at `at_ms`.
async fn submit(
    store: &dyn Store,
    access: &ProjectAccess,
    number: u64,
    at_ms: u64,
) -> TestResult<Idea> {
    store
        .submit_idea(
            access,
            &id(number)?,
            &format!("Idea {number}"),
            &octocat(),
            at_ms,
        )
        .await
}

/// Returns the events that the project's log holds after `after`.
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

/// Returns the refusal of the day's limit, which names when the day ends.
fn limit(day_start_ms: u64) -> Refusal {
    Refusal::IdeaLimit(format!(
        "This project took {IDEAS_PER_DAY} ideas today, the most it takes in a UTC day. It takes \
         ideas again at {}",
        rfc3339(day_start_ms + DAY_MS)
    ))
}

pub(crate) async fn a_member_submits_ideas_and_every_read_answers_them_and_each_is_an_event(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed_project(store).await?;
    let access = key()?;
    let before = latest(store, &access).await?;

    // Act
    let first = store
        .submit_idea(
            &access,
            &id(1)?,
            "  Add\u{200b} search\r\n",
            &octocat(),
            DAY + 10,
        )
        .await?;
    let second = store
        .submit_idea(&access, &id(2)?, "Fix the relay", &hubot(), DAY + 20)
        .await?;
    let read = store.idea(&access, &id(1)?).await?;
    let listed = store.ideas(&access, 10).await?;
    let latest_only = store.ideas(&access, 1).await?;
    let missing = store.idea(&access, &id(3)?).await;
    let empty = store
        .submit_idea(&access, &id(3)?, " \n ", &octocat(), DAY + 30)
        .await;
    let log = logged(store, &access, before).await?;

    // Assert
    assert_eq!(
        first,
        Idea {
            failure: None,
            id: id(1)?.as_str().to_owned(),
            project: "acme".to_owned(),
            proposal: None,
            state: IdeaState::Submitted,
            submitted_at_ms: DAY + 10,
            submitter: "octocat".to_owned(),
            text: "Add search".to_owned(),
        }
    );
    assert_eq!(second.submitter, "hubot");
    assert_eq!(read, first);
    assert_eq!(listed, [second.clone(), first.clone()], "newest first");
    assert_eq!(latest_only, [second]);
    assert!(refused(&missing, &Refusal::IdeaNotFound), "{missing:?}");
    assert!(
        matches!(&empty, Err(SyncError::Refused(Refusal::Invalid(message))) if message.starts_with("text ")),
        "{empty:?}"
    );
    let submitted = |number: u64, actor: &str| -> TestResult<Logged> {
        Ok((
            EventKind::IdeaSubmitted,
            Some(id(number)?.as_str().to_owned()),
            actor.to_owned(),
            None,
            None,
            None,
        ))
    };
    assert_eq!(
        log,
        [submitted(1, "octocat")?, submitted(2, "hubot")?],
        "an invalid text is no idea and no event"
    );

    Ok(())
}

pub(crate) async fn the_twenty_first_idea_of_a_utc_day_is_refused_and_the_next_day_takes_one(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed_project(store).await?;
    let access = key()?;
    submit(store, &access, 100, DAY - 1).await?;
    for number in 1..=20 {
        let at_ms = match number {
            1 => DAY,
            20 => DAY + DAY_MS - 1,
            _ => DAY + number * 1_000,
        };
        submit(store, &access, number, at_ms).await?;
    }
    let before = latest(store, &access).await?;

    // Act
    let twenty_first = submit(store, &access, 21, DAY + DAY_MS - 1).await;
    let after_refusal = latest(store, &access).await?;
    let next_day = submit(store, &access, 23, DAY + DAY_MS).await?;
    let mut more = Vec::new();
    for number in 24..=42 {
        more.push(submit(store, &access, number, DAY + DAY_MS + number).await);
    }
    let again = submit(store, &access, 43, DAY + 2 * DAY_MS - 1).await;

    // Assert
    assert!(refused(&twenty_first, &limit(DAY)), "{twenty_first:?}");
    assert_eq!(after_refusal, before, "a refusal appends nothing");
    assert_eq!(next_day.submitted_at_ms, DAY + DAY_MS);
    assert!(more.iter().all(Result::is_ok), "{more:?}");
    assert!(refused(&again, &limit(DAY + DAY_MS)), "{again:?}");

    Ok(())
}

pub(crate) async fn another_projects_ideas_are_never_read_or_counted(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed_project(store).await?;
    let access = key()?;
    let elsewhere = other(store).await?;
    for number in 1..=20 {
        submit(store, &access, number, DAY + number).await?;
    }
    let stranger = ProjectAccess {
        member: STRANGER,
        project: access.project.clone(),
    };

    // Act
    let accepted = submit(store, &elsewhere, 101, DAY + 100).await?;
    let foreign = store.idea(&elsewhere, &id(1)?).await;
    let own_list = store.ideas(&access, 100).await?;
    let elsewhere_list = store.ideas(&elsewhere, 100).await?;
    let foreign_back = store.idea(&access, &id(101)?).await;
    let strangers = (
        store
            .submit_idea(&stranger, &id(200)?, "Mine", &hubot(), DAY)
            .await,
        store.idea(&stranger, &id(1)?).await,
        store.ideas(&stranger, 10).await,
    );

    // Assert
    assert_eq!(
        accepted.project, "other",
        "another project's twenty are not counted"
    );
    assert_eq!(
        own_list.len(),
        20,
        "only the project's own ideas are listed"
    );
    assert!(own_list.iter().all(|idea| idea.project == "acme"));
    assert_eq!(elsewhere_list, std::slice::from_ref(&accepted));
    assert!(refused(&foreign, &Refusal::IdeaNotFound), "{foreign:?}");
    assert!(
        refused(&foreign_back, &Refusal::IdeaNotFound),
        "{foreign_back:?}"
    );
    assert!(
        refused(&strangers.0, &Refusal::ProjectNotFound),
        "{:?}",
        strangers.0
    );
    assert!(
        refused(&strangers.1, &Refusal::ProjectNotFound),
        "{:?}",
        strangers.1
    );
    assert!(
        refused(&strangers.2, &Refusal::ProjectNotFound),
        "{:?}",
        strangers.2
    );

    Ok(())
}

pub(crate) async fn ideas_with_one_submission_time_list_by_identifier_descending(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed_project(store).await?;
    let access = key()?;
    for number in [2, 3, 1] {
        submit(store, &access, number, DAY + 5).await?;
    }
    submit(store, &access, 9, DAY + 1).await?;

    // Act
    let listed = store.ideas(&access, 10).await?;
    let none = store.ideas(&access, 0).await?;

    // Assert
    let ids: Vec<&str> = listed.iter().map(|idea| idea.id.as_str()).collect();
    assert_eq!(
        ids,
        [id(3)?, id(2)?, id(1)?, id(9)?]
            .each_ref()
            .map(IdeaId::as_str)
    );
    assert_eq!(none, Vec::<Idea>::new());

    Ok(())
}
