//! A task's block: kept with the time it was first blocked, logged, left
//! out of a claim, cleared by closing the task, and answered by the status
//! and the roadmap.

use std::collections::BTreeSet;

use ag_sync_types::block::{Request, WaitInput};
use ag_sync_types::model::{Actor, Blocked, EventKind, RoadmapScope, TaskLink, Wait};
use ag_sync_types::roadmap::{OpenRead, RoadmapLimits};

use super::invitation_test::{admit, as_member};
use super::support_test::{
    STRANGER, TestResult, admin, at, cancellation, claim, create_tasks, key, seed,
};
use super::token_test::new_token;
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::account::Account;
use crate::domain::block_wait::KnownLogin;
use crate::domain::link::LinkChange;
use crate::domain::refusal::{Refusal, SyncError};
use crate::domain::secret::SecretHash;
use crate::domain::task::{Finish, TaskStatus};
use crate::service::test_support::{hubot, octocat};
use crate::store::{Releaser, StatusLimits, Store};

/// Blocks task `number` for `reason`, or unblocks it with `note` when there
/// is no reason, as `admin` with the label `triage`, `offset_ms` after
/// [`TEST_NOW_MS`], and returns whether it changed the task.
async fn set(
    store: &dyn Store,
    number: u64,
    (reason, note): (Option<&str>, Option<&str>),
    offset_ms: u64,
) -> Result<bool, SyncError> {
    let request =
        Request::new(reason, note, &WaitInput::default(), TEST_NOW_MS).map_err(Refusal::Invalid)?;
    let (_, changed) = store
        .set_task_blocked(
            &key()?,
            number,
            request,
            &admin(),
            Some("triage".to_owned()),
            TEST_NOW_MS + offset_ms,
        )
        .await?;

    Ok(changed)
}

/// Returns the block of task `number`.
async fn block_of(store: &dyn Store, number: u64) -> TestResult<Option<Blocked>> {
    Ok(store.task(&key()?, number, None).await?.entry.task.blocked)
}

/// Returns a block for `reason` since `offset_ms` after [`TEST_NOW_MS`].
fn blocked(reason: &str, offset_ms: u64) -> Blocked {
    Blocked {
        reason: reason.to_owned(),
        since_ms: TEST_NOW_MS + offset_ms,
        waits_on: Wait::Outside,
        check_at_ms: None,
    }
}

pub(crate) async fn a_block_keeps_its_first_time_and_each_change_is_logged(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    create_tasks(store, &["Sign the app"]).await?;
    store
        .claim_task(&key()?, 1, claim(octocat(), "clm_1", at(0), false)?)
        .await?;

    // Act
    let first = set(store, 1, (Some("the owner's decision"), None), 0).await?;
    let first_block = block_of(store, 1).await?;
    let same = set(store, 1, (Some("the owner's decision"), None), 10).await?;
    let other = set(store, 1, (Some("access to the account"), None), 20).await?;
    let replaced = block_of(store, 1).await?;
    let unblocked = set(store, 1, (None, Some("granted")), 30).await?;
    let again = set(store, 1, (None, None), 40).await?;
    let view = store.task(&key()?, 1, None).await?;

    // Assert
    assert_eq!(
        (first, same, other, unblocked, again),
        (true, false, true, true, false)
    );
    assert_eq!(first_block, Some(blocked("the owner's decision", 0)));
    assert_eq!(
        replaced,
        Some(blocked("access to the account", 0)),
        "another reason keeps the time it was first blocked"
    );
    assert_eq!(view.entry.task.blocked, None);
    assert!(view.entry.hold.is_some(), "a block changes no claim");
    let changes: Vec<(EventKind, Option<&str>, Option<&str>)> = view
        .events
        .iter()
        .skip(2)
        .map(|event| (event.kind, event.body.as_deref(), event.session.as_deref()))
        .collect();
    assert_eq!(
        changes,
        [
            (
                EventKind::TaskBlocked,
                Some("the owner's decision"),
                Some("triage")
            ),
            (
                EventKind::TaskBlocked,
                Some("access to the account"),
                Some("triage")
            ),
            (EventKind::TaskUnblocked, Some("granted"), Some("triage")),
        ],
        "a request that changes nothing appends nothing"
    );

    Ok(())
}

pub(crate) async fn closing_a_blocked_task_clears_its_block_without_an_unblocking(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    create_tasks(store, &["Finished", "Canceled"]).await?;
    set(store, 1, (Some("a review"), None), 0).await?;
    set(store, 2, (Some("a decision"), None), 0).await?;
    store
        .claim_task(&key()?, 1, claim(octocat(), "clm_1", at(0), false)?)
        .await?;

    // Act
    store
        .finish_task(
            &key()?,
            1,
            SecretHash::of("clm_1"),
            &octocat(),
            Finish::new("Done", None)?,
            TEST_NOW_MS + 10,
        )
        .await?;
    store
        .cancel_task(&key()?, 2, &cancellation(), &admin(), TEST_NOW_MS + 10)
        .await?;
    let blocking = set(store, 2, (Some("a decision"), None), 20).await;
    let unblocking = set(store, 1, (None, None), 20).await;
    let missing = set(store, 9, (None, None), 20).await;
    let finished = store.task(&key()?, 1, None).await?;
    let canceled = store.task(&key()?, 2, None).await?;

    // Assert
    assert_eq!(finished.entry.task.blocked, None);
    assert_eq!(canceled.entry.task.blocked, None);
    let kinds = |events: &[crate::domain::event::Event]| -> Vec<EventKind> {
        events.iter().map(|event| event.kind).collect()
    };
    assert_eq!(
        kinds(&finished.events),
        [
            EventKind::TaskCreated,
            EventKind::TaskBlocked,
            EventKind::TaskClaimed,
            EventKind::TaskFinished
        ],
        "closing a blocked task appends no unblocking"
    );
    assert_eq!(
        kinds(&canceled.events),
        [
            EventKind::TaskCreated,
            EventKind::TaskBlocked,
            EventKind::TaskCanceled
        ]
    );
    assert!(
        matches!(
            blocking,
            Err(SyncError::Refused(Refusal::TaskClosed {
                by_merge: false,
                number: 2,
                status: TaskStatus::Canceled
            }))
        ),
        "{blocking:?}"
    );
    assert!(
        matches!(
            unblocking,
            Err(SyncError::Refused(Refusal::TaskClosed {
                by_merge: false,
                number: 1,
                status: TaskStatus::Done
            }))
        ),
        "{unblocking:?}"
    );
    assert!(
        matches!(missing, Err(SyncError::Refused(Refusal::TaskNotFound(9)))),
        "{missing:?}"
    );

    Ok(())
}

pub(crate) async fn the_status_and_the_roadmap_answer_blocked_tasks(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    create_tasks(store, &["One", "Two", "Three", "Four"]).await?;
    set(store, 3, (Some("first"), None), 0).await?;
    set(store, 2, (Some("held"), None), 10).await?;
    set(store, 1, (Some("second"), None), 10).await?;
    store
        .claim_task(&key()?, 2, claim(octocat(), "clm_2", at(0), false)?)
        .await?;
    let link = TaskLink {
        label: Some("branch".to_owned()),
        target: "sync-blocks".to_owned(),
    };
    store
        .change_task_links(
            &key()?,
            2,
            LinkChange {
                add: vec![link.clone()],
                remove: Vec::new(),
            },
            &admin(),
            None,
            TEST_NOW_MS,
        )
        .await?;
    let cut = StatusLimits {
        blocked: 2,
        ..StatusLimits::ANSWER
    };

    // Act
    let status = store.status(&key()?, StatusLimits::ANSWER, at(0)).await?;
    let bounded = store.status(&key()?, cut, at(0)).await?;
    let roadmap = store
        .roadmap(
            &key()?,
            RoadmapScope::All,
            None,
            RoadmapLimits::ANSWER,
            at(0),
        )
        .await?;

    // Assert
    let numbers = |entries: &[crate::domain::task::TaskEntry]| -> Vec<u64> {
        entries.iter().map(|entry| entry.task.number).collect()
    };
    assert_eq!(
        numbers(&status.blocked),
        [3, 1, 2],
        "the longest blocked first, the lower number among equals"
    );
    assert_eq!(numbers(&bounded.blocked), [3, 1]);
    assert_eq!(status.blocked[0].task.brief, "", "a status shows no brief");
    assert_eq!(status.active.len(), 1, "a blocked held task stays held");
    let open = match roadmap.open {
        OpenRead::Tasks(open) => open,
        OpenRead::Counted(_) => Vec::new(),
    };
    let read: Vec<(u64, Option<Blocked>, Option<TaskLink>)> = open
        .into_iter()
        .map(|task| (task.number, task.blocked, task.link))
        .collect();
    assert_eq!(
        read,
        [
            (1, Some(blocked("second", 10)), None),
            (2, Some(blocked("held", 10)), Some(link)),
            (3, Some(blocked("first", 0)), None),
            (4, None, None),
        ]
    );

    Ok(())
}

/// A day, in milliseconds.
const DAY_MS: u64 = 24 * 60 * 60 * 1_000;

/// Blocks task `number` for `reason` as `admin` on the wait named
/// `waits_on`, which for `person` is `octocat`, to be checked `check_in_ms`
/// after [`TEST_NOW_MS`], and returns the block the store answered.
async fn wait(
    store: &dyn Store,
    number: u64,
    reason: &str,
    waits_on: &str,
    check_in_ms: Option<u64>,
) -> TestResult<Option<Blocked>> {
    let member = Actor {
        github_id: octocat().github_id,
        github_login: octocat().github_login,
    };
    let input = WaitInput {
        check_at_ms: check_in_ms.map(|check_in_ms| TEST_NOW_MS + check_in_ms),
        member: (waits_on == "person").then_some(&member),
        waits_on: Some(waits_on),
    };
    let request =
        Request::new(Some(reason), None, &input, TEST_NOW_MS).map_err(Refusal::Invalid)?;
    let (entry, _) = store
        .set_task_blocked(&key()?, number, request, &admin(), None, TEST_NOW_MS)
        .await?;

    Ok(entry.task.blocked)
}

/// Returns the wait on `octocat`.
fn on_octocat() -> Wait {
    Wait::Person {
        github_id: octocat().github_id,
        github_login: octocat().github_login,
    }
}

pub(crate) async fn a_block_keeps_its_wait_and_check_date_and_every_read_answers_them(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    create_tasks(store, &["Review", "Embargo", "Vendor", "Answer"]).await?;
    store
        .claim_task(&key()?, 1, claim(octocat(), "clm_1", at(0), false)?)
        .await?;
    let expected = |reason: &str, waits_on: Wait, check_in_ms: Option<u64>| Blocked {
        check_at_ms: check_in_ms.map(|check_in_ms| TEST_NOW_MS + check_in_ms),
        waits_on,
        ..blocked(reason, 0)
    };
    let blocks = [
        expected("the review", on_octocat(), Some(DAY_MS)),
        expected("the embargo", Wait::Date, Some(2 * DAY_MS)),
        expected("the vendor", Wait::Outside, Some(3 * DAY_MS)),
        expected("an answer", Wait::Outside, None),
    ];

    // Act
    let answered = [
        wait(store, 1, "the review", "person", Some(DAY_MS)).await?,
        wait(store, 2, "the embargo", "date", Some(2 * DAY_MS)).await?,
        wait(store, 3, "the vendor", "outside", Some(3 * DAY_MS)).await?,
        wait(store, 4, "an answer", "outside", None).await?,
    ];
    let mut read = Vec::new();
    for number in 1..=4 {
        read.push(block_of(store, number).await?);
    }
    let status = store.status(&key()?, StatusLimits::ANSWER, at(0)).await?;
    let roadmap = store
        .roadmap(
            &key()?,
            RoadmapScope::All,
            None,
            RoadmapLimits::ANSWER,
            at(0),
        )
        .await?;

    // Assert
    let blocks = blocks.map(Some);
    assert_eq!(answered, blocks);
    assert_eq!(read, blocks);
    let listed: Vec<Option<Blocked>> = status
        .blocked
        .iter()
        .map(|entry| entry.task.blocked.clone())
        .collect();
    assert_eq!(listed, blocks);
    let held: Vec<Option<Blocked>> = status
        .active
        .iter()
        .map(|entry| entry.task.blocked.clone())
        .collect();
    assert_eq!(held, blocks[..1]);
    let OpenRead::Tasks(open) = roadmap.open else {
        return Err(SyncError::Internal("the open tasks were counted".into()));
    };
    let open: Vec<Option<Blocked>> = open.into_iter().map(|task| task.blocked).collect();
    assert_eq!(open, blocks);

    Ok(())
}

pub(crate) async fn another_wait_replaces_the_one_before_and_unblocking_clears_it(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    create_tasks(store, &["Review"]).await?;

    // Act
    let mut read = Vec::new();
    for (waits_on, check_in_ms) in [
        ("person", Some(DAY_MS)),
        ("person", Some(2 * DAY_MS)),
        ("date", Some(2 * DAY_MS)),
        ("person", Some(DAY_MS)),
        ("outside", None),
        ("date", Some(DAY_MS)),
    ] {
        wait(store, 1, "the review", waits_on, check_in_ms).await?;
        read.push(
            block_of(store, 1)
                .await?
                .map(|blocked| (blocked.waits_on, blocked.check_at_ms)),
        );
    }
    let unblocked = set(store, 1, (None, None), 10).await?;
    let cleared = block_of(store, 1).await?;
    set(store, 1, (Some("the review"), None), 20).await?;
    let again = block_of(store, 1).await?;

    // Assert
    let (day, two_days) = (Some(TEST_NOW_MS + DAY_MS), Some(TEST_NOW_MS + 2 * DAY_MS));
    assert_eq!(
        read,
        [
            Some((on_octocat(), day)),
            Some((on_octocat(), two_days)),
            Some((Wait::Date, two_days)),
            Some((on_octocat(), day)),
            Some((Wait::Outside, None)),
            Some((Wait::Date, day)),
        ]
    );
    assert!(unblocked);
    assert_eq!(cleared, None);
    assert_eq!(
        again,
        Some(blocked("the review", 20)),
        "a later block keeps nothing of the wait before it"
    );

    Ok(())
}

pub(crate) async fn closing_a_task_clears_what_its_block_waits_on(store: &dyn Store) -> TestResult {
    // Arrange: a task to finish and one to cancel for each wait.
    seed(store).await?;
    create_tasks(store, &["One", "Two", "Three", "Four", "Five", "Six"]).await?;
    for (number, waits_on) in [
        (1, "person"),
        (2, "person"),
        (3, "date"),
        (4, "date"),
        (5, "outside"),
        (6, "outside"),
    ] {
        wait(store, number, "a wait", waits_on, Some(DAY_MS)).await?;
    }

    // Act
    for number in [1, 3, 5] {
        let claim_id = format!("clm_{number}");
        store
            .claim_task(&key()?, number, claim(octocat(), &claim_id, at(0), false)?)
            .await?;
        store
            .finish_task(
                &key()?,
                number,
                SecretHash::of(&claim_id),
                &octocat(),
                Finish::new("Done", None)?,
                TEST_NOW_MS + 10,
            )
            .await?;
        store
            .cancel_task(
                &key()?,
                number + 1,
                &cancellation(),
                &admin(),
                TEST_NOW_MS + 10,
            )
            .await?;
    }

    // Assert
    for number in 1..=6 {
        let task = store.task(&key()?, number, None).await?.entry.task;
        let closed = if number % 2 == 1 {
            TaskStatus::Done
        } else {
            TaskStatus::Canceled
        };
        assert_eq!((task.status, task.blocked), (closed, None), "#{number}");
    }

    Ok(())
}

/// Blocks task `number` as `actor` on a review by `member`, to be checked
/// `days` days after [`TEST_NOW_MS`], and returns whether it changed the
/// task.
async fn wait_on(
    store: &dyn Store,
    actor: &Account,
    number: u64,
    member: &Account,
    days: u64,
) -> Result<bool, SyncError> {
    let request = Request::Block {
        check_at_ms: Some(TEST_NOW_MS + days * DAY_MS),
        reason: "the review".to_owned(),
        wait: Wait::Person {
            github_id: member.github_id,
            github_login: member.github_login.clone(),
        },
    };
    let (_, changed) = store
        .set_task_blocked(&key()?, number, request, actor, None, TEST_NOW_MS)
        .await?;

    Ok(changed)
}

/// Returns whether `outcome` is the refusal of one more wait on a member.
fn over_the_limit(outcome: &Result<bool, SyncError>) -> bool {
    matches!(outcome, Err(SyncError::Refused(Refusal::LimitReached(_))))
}

pub(crate) async fn one_member_blocks_five_open_tasks_on_another_and_any_number_on_itself(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    create_tasks(
        store,
        &["One", "Two", "Three", "Four", "Five", "Six", "Seven"],
    )
    .await?;
    admit(store, &[STRANGER], 1).await?;
    let (owner, member) = (octocat(), hubot());
    let shouted = Account {
        github_login: "OCTOCAT".to_owned(),
        ..octocat()
    };
    for number in 1..=5 {
        wait_on(store, &owner, number, &member, 1).await?;
    }
    let before = store.changes(&key()?, 0, 200).await?.latest_seq;

    // Act: the limit, then each way under it.
    let sixth = wait_on(store, &owner, 6, &member, 1).await;
    let in_another_case = wait_on(store, &shouted, 6, &member, 1).await;
    let refused = store.changes(&key()?, 0, 200).await?.latest_seq;
    let unblocked = block_of(store, 6).await?;
    let moved = wait_on(store, &owner, 1, &member, 2).await;
    let by_itself = wait_on(store, &member, 6, &member, 1).await;
    let still_over = wait_on(store, &owner, 7, &member, 1).await;
    let taken = wait_on(store, &member, 2, &member, 3).await;
    let after_taken = wait_on(store, &owner, 7, &member, 1).await;
    set(store, 6, (None, None), 0).await?;
    let over_again = wait_on(store, &owner, 6, &member, 1).await;
    store
        .cancel_task(&key()?, 3, &cancellation(), &admin(), TEST_NOW_MS)
        .await?;
    let after_closing = wait_on(store, &owner, 6, &member, 1).await;

    // Assert
    assert!(over_the_limit(&sixth), "{sixth:?}");
    assert!(over_the_limit(&in_another_case), "{in_another_case:?}");
    assert_eq!(
        (refused, unblocked),
        (before, None),
        "a refusal changes nothing"
    );
    assert!(moved?, "a task it blocks already is not one more");
    assert!(by_itself?, "another blocker has a limit of its own");
    assert!(
        over_the_limit(&still_over),
        "another's wait is not the owner's"
    );
    assert!(taken?);
    assert!(
        after_taken?,
        "the wait belongs to the account that set it last"
    );
    assert!(over_the_limit(&over_again), "{over_again:?}");
    assert!(after_closing?, "a closed task waits on nobody");

    Ok(())
}

pub(crate) async fn a_wait_on_an_account_that_is_no_member_is_refused_and_changes_nothing(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    create_tasks(store, &["Review"]).await?;
    let before = store.changes(&key()?, 0, 200).await?.latest_seq;

    // Act
    let outcome = wait_on(store, &octocat(), 1, &hubot(), 1).await;

    // Assert
    assert!(
        matches!(&outcome, Err(SyncError::Refused(Refusal::Invalid(message)))
            if message.starts_with("member must be the login of a current member")),
        "{outcome:?}"
    );
    assert_eq!(block_of(store, 1).await?, None);
    assert_eq!(store.changes(&key()?, 0, 200).await?.latest_seq, before);

    Ok(())
}

pub(crate) async fn members_are_known_by_the_logins_of_the_roster_their_tokens_and_their_tasks(
    store: &dyn Store,
) -> TestResult {
    // Arrange: `octocat` created the tasks, `hubot` claims one, `alice` is
    // on the roster, `mona` only has a token, and account 4242 did nothing.
    // `bob` and `lisa`, who has a token, are no members.
    seed(store).await?;
    create_tasks(store, &["One", "Two"]).await?;
    let mona = Account {
        github_id: 4_243,
        github_login: "mona".to_owned(),
    };
    let lisa = Account {
        github_id: 4_244,
        github_login: "lisa".to_owned(),
    };
    for (account, secret) in [(mona.clone(), "ags_m"), (lisa, "ags_l")] {
        store
            .create_token(new_token(account, "tok_1", secret, TEST_NOW_MS + 7)?)
            .await?;
    }
    let alice = store.add_roster_member("alice", TEST_NOW_MS).await?;
    store.add_roster_member("bob", TEST_NOW_MS).await?;
    admit(store, &[STRANGER, alice.id, mona.github_id, 4_242], 1).await?;
    store
        .claim_task(
            &as_member(STRANGER)?,
            1,
            claim(hubot(), "clm_1", at(5), false)?,
        )
        .await?;

    // Act
    let known = store.member_logins(&key()?).await?;
    let outsider = store.member_logins(&as_member(77)?).await;
    store
        .release_task(
            &key()?,
            1,
            Releaser::Holder {
                note: None,
                proof: SecretHash::of("clm_1"),
            },
            &hubot(),
            TEST_NOW_MS + 6,
        )
        .await?;
    let released = store.member_logins(&key()?).await?;
    store
        .remove_member(&key()?, STRANGER, &octocat(), TEST_NOW_MS)
        .await?;
    let without = store.member_logins(&key()?).await?;

    // Assert
    let logins = |known: Vec<KnownLogin>| -> BTreeSet<(u64, String, u64)> {
        known
            .into_iter()
            .map(|known| {
                (
                    known.account.github_id,
                    known.account.github_login,
                    known.seen_at_ms - TEST_NOW_MS,
                )
            })
            .collect()
    };
    let owner = (octocat().github_id, "octocat".to_owned(), 0);
    let listed = (alice.id, "alice".to_owned(), 0);
    let connected = (mona.github_id, "mona".to_owned(), 7);
    assert_eq!(
        logins(known),
        BTreeSet::from([
            owner.clone(),
            (STRANGER, "hubot".to_owned(), 5),
            listed.clone(),
            connected.clone(),
        ])
    );
    let rest = BTreeSet::from([owner, listed, connected]);
    assert_eq!(logins(released), rest, "an ended claim names nobody");
    assert_eq!(logins(without), rest);
    assert!(matches!(
        outsider,
        Err(SyncError::Refused(Refusal::ProjectNotFound))
    ));

    Ok(())
}
