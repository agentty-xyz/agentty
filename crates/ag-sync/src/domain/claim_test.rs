use ag_sync_types::human_input::{Kind, Level, When};
use ag_sync_types::model::{EventKind, HumanInput, HumanInputRecorded, TaskState};

use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::claim::{
    ClaimDecision, ClaimRequest, check_held, check_proof, check_worker, check_worker_claims, decide,
};
use crate::domain::project::ProjectKey;
use crate::domain::refusal::{Gated, Refusal};
use crate::domain::secret::SecretHash;
use crate::domain::task::test_support::{held, held_by_worker, now, open_task, unheld};
use crate::domain::task::{Hold, TaskStatus};
use crate::service::test_support::{STALE_AFTER_MS, hubot, octocat};

fn key() -> Result<ProjectKey, Refusal> {
    ProjectKey::parse("acme")
}

fn required(when: When) -> HumanInput {
    HumanInput {
        topic: None,
        kind: Some(Kind::Decision),
        level: Level::Required,
        set_at_ms: 5,
        what: Some("pick the model".to_owned()),
        when: Some(when),
    }
}

fn gated(number: u64, when: When) -> Refusal {
    Refusal::HumanInputRequired(Box::new(Gated {
        number,
        project: "acme".to_owned(),
        what: "pick the model".to_owned(),
        when,
        work: None,
    }))
}

fn request(takeover: bool) -> Result<ClaimRequest, Refusal> {
    ClaimRequest::new(
        hubot(),
        SecretHash::of("clm_new"),
        Some(" review "),
        now(),
        takeover,
    )
}

#[test]
fn requests_clean_the_label_and_record_a_hold_taken_now() -> Result<(), Refusal> {
    // Arrange
    let request = request(false)?;
    let long_label = "s".repeat(101);

    // Act
    let hold = request.hold();
    let refused = ClaimRequest::new(
        hubot(),
        SecretHash::of("x"),
        Some(&long_label),
        now(),
        false,
    );

    // Assert
    assert_eq!(
        hold,
        Hold {
            account: hubot(),
            claimed_at_ms: TEST_NOW_MS,
            last_activity_at_ms: TEST_NOW_MS,
            session: Some("review".to_owned()),
            worker: None,
            held_until_ms: None,
        }
    );
    assert_eq!(
        refused,
        Err(Refusal::Invalid(
            "session must be at most 100 characters".to_owned()
        ))
    );

    Ok(())
}

#[test]
fn an_unheld_open_task_is_claimed_fresh() -> Result<(), Refusal> {
    // Arrange
    let entry = unheld(open_task(1, "Open"));

    // Act
    let decision = decide(&entry, &request(true)?, &key()?);

    // Assert
    assert_eq!(decision, Ok(ClaimDecision::Fresh));
    assert_eq!(ClaimDecision::Fresh.event_kind(), EventKind::TaskClaimed);
    assert_eq!(
        ClaimDecision::TakeOver.event_kind(),
        EventKind::ClaimTakenOver
    );

    Ok(())
}

#[test]
fn a_held_task_is_refused_without_a_takeover() -> Result<(), Refusal> {
    // Arrange
    let active = held(open_task(1, "Active"), octocat(), TEST_NOW_MS);
    let quiet = held(
        open_task(2, "Quiet"),
        octocat(),
        TEST_NOW_MS - STALE_AFTER_MS - 1,
    );

    // Act
    let active_decision = decide(&active, &request(false)?, &key()?);
    let quiet_decision = decide(&quiet, &request(false)?, &key()?);

    // Assert
    assert!(matches!(
        active_decision,
        Err(Refusal::TaskHeld {
            number: 1,
            state: TaskState::InProgress,
            takeover_refused: false,
            ..
        })
    ));
    assert!(matches!(
        quiet_decision,
        Err(Refusal::TaskHeld {
            ref holder,
            number: 2,
            state: TaskState::Stale,
            takeover_refused: false,
            needs_decision: true,
        }) if holder.github_login == "octocat"
    ));

    Ok(())
}

#[test]
fn a_takeover_is_allowed_by_the_holding_account_or_for_a_stale_claim_with_a_decision()
-> Result<(), Refusal> {
    // Arrange
    let quiet = held(
        open_task(1, "Quiet"),
        octocat(),
        TEST_NOW_MS - STALE_AFTER_MS - 1,
    );
    let own = held(open_task(2, "Own"), hubot(), TEST_NOW_MS);
    let other = held(open_task(3, "Other"), octocat(), TEST_NOW_MS);
    let decided = ClaimRequest {
        takeover_decision: true,
        ..request(true)?
    };

    // Act
    let quiet_decision = decide(&quiet, &decided, &key()?);
    let own_decision = decide(&own, &request(true)?, &key()?);
    let other_decision = decide(&other, &decided, &key()?);

    // Assert
    assert_eq!(quiet_decision, Ok(ClaimDecision::TakeOver));
    assert_eq!(own_decision, Ok(ClaimDecision::TakeOver));
    assert!(matches!(
        other_decision,
        Err(Refusal::TaskHeld {
            number: 3,
            state: TaskState::InProgress,
            takeover_refused: true,
            needs_decision: false,
            ..
        })
    ));

    Ok(())
}

#[test]
fn another_accounts_stale_claim_needs_the_takeover_decision() -> Result<(), Refusal> {
    // Arrange
    let quiet = held(
        open_task(1, "Quiet"),
        octocat(),
        TEST_NOW_MS - STALE_AFTER_MS - 1,
    );

    // Act
    let refused = decide(&quiet, &request(true)?, &key()?);
    let not_asked = decide(&quiet, &request(false)?, &key()?);
    let decided = ClaimRequest {
        takeover_decision: true,
        ..request(false)?
    };
    let decided_not_asked = decide(&quiet, &decided, &key()?);

    // Assert
    assert!(matches!(
        refused,
        Err(Refusal::TaskHeld {
            number: 1,
            state: TaskState::Stale,
            takeover_refused: true,
            needs_decision: true,
            ..
        })
    ));
    assert!(matches!(
        not_asked,
        Err(Refusal::TaskHeld {
            takeover_refused: false,
            needs_decision: true,
            ..
        })
    ));
    assert!(matches!(
        decided_not_asked,
        Err(Refusal::TaskHeld {
            takeover_refused: false,
            needs_decision: false,
            ..
        })
    ));

    Ok(())
}

#[test]
fn the_holding_accounts_claims_stay_takeable_without_the_decision() -> Result<(), Refusal> {
    // Arrange
    let live = held(open_task(1, "Live"), hubot(), TEST_NOW_MS);
    let quiet = held(
        open_task(2, "Quiet"),
        hubot(),
        TEST_NOW_MS - STALE_AFTER_MS - 1,
    );
    let studio_quiet = held_by_worker(
        open_task(3, "Studio"),
        hubot(),
        "studio",
        TEST_NOW_MS - STALE_AFTER_MS - 1,
    );
    let laptop = request(true)?.for_worker(Some("laptop"));

    // Act
    let live_decision = decide(&live, &request(true)?, &key()?);
    let quiet_decision = decide(&quiet, &request(true)?, &key()?);
    let other_worker_stale = decide(&studio_quiet, &laptop, &key()?);

    // Assert
    assert_eq!(live_decision, Ok(ClaimDecision::TakeOver));
    assert_eq!(quiet_decision, Ok(ClaimDecision::TakeOver));
    assert_eq!(other_worker_stale, Ok(ClaimDecision::TakeOver));

    Ok(())
}

#[test]
fn a_request_names_its_worker_and_the_hold_records_it() -> Result<(), Refusal> {
    // Arrange
    let named = request(false)?.for_worker(Some(" studio "));
    let blank = request(false)?.for_worker(Some("  "));
    let none = request(false)?.for_worker(None);

    // Act
    let hold = named.hold();

    // Assert
    assert_eq!(hold.worker.as_deref(), Some("studio"));
    assert_eq!(hold.to_api().worker.as_deref(), Some("studio"));
    assert_eq!(blank.worker, None);
    assert_eq!(none.worker, None);

    Ok(())
}

#[test]
fn a_worker_must_be_one_of_the_accounts_workers_spelled_as_it_reported() -> Result<(), Refusal> {
    // Arrange
    let workers = ["Studio".to_owned(), "laptop".to_owned()];

    // Act
    let named = check_worker(request(false)?.for_worker(Some("STUDIO")), &workers)?;
    let unnamed = check_worker(request(false)?, &workers)?;
    let unknown = check_worker(request(false)?.for_worker(Some("tower")), &workers);

    // Assert
    assert_eq!(named.worker.as_deref(), Some("Studio"));
    assert_eq!(unnamed.worker, None);
    assert!(matches!(
        unknown,
        Err(Refusal::Invalid(message)) if message.starts_with("worker must be")
    ));

    Ok(())
}

#[test]
fn only_a_creation_that_claims_names_a_worker() {
    // Arrange
    let cases = [
        (true, Some("studio")),
        (false, None),
        (false, Some(" ")),
        (false, Some("studio")),
    ];

    // Act
    let checked: Vec<bool> = cases
        .iter()
        .map(|(claims, worker)| check_worker_claims(*claims, *worker).is_ok())
        .collect();

    // Assert
    assert_eq!(checked, [true, true, true, false]);
}

#[test]
fn one_worker_never_takes_over_another_workers_live_claim() -> Result<(), Refusal> {
    // Arrange
    let live = held_by_worker(open_task(1, "Live"), hubot(), "studio", TEST_NOW_MS);
    let quiet = held_by_worker(
        open_task(2, "Quiet"),
        hubot(),
        "studio",
        TEST_NOW_MS - STALE_AFTER_MS - 1,
    );
    let unnamed = held(open_task(3, "Unnamed"), hubot(), TEST_NOW_MS);
    let laptop = request(true)?.for_worker(Some("laptop"));

    // Act
    let other_worker = decide(&live, &laptop, &key()?);
    let same_worker = decide(&live, &request(true)?.for_worker(Some("Studio")), &key()?);
    let no_worker = decide(&live, &request(true)?, &key()?);
    let stale = decide(&quiet, &laptop, &key()?);
    let held_without_worker = decide(&unnamed, &laptop, &key()?);

    // Assert
    assert!(matches!(
        other_worker,
        Err(Refusal::TaskHeld {
            number: 1,
            state: TaskState::InProgress,
            takeover_refused: true,
            ..
        })
    ));
    assert_eq!(same_worker, Ok(ClaimDecision::TakeOver));
    assert_eq!(no_worker, Ok(ClaimDecision::TakeOver));
    assert_eq!(stale, Ok(ClaimDecision::TakeOver));
    assert_eq!(held_without_worker, Ok(ClaimDecision::TakeOver));

    Ok(())
}

#[test]
fn a_closed_task_takes_no_claim() -> Result<(), Refusal> {
    // Arrange
    let mut task = open_task(1, "Done");
    task.status = TaskStatus::Done;

    // Act
    let decision = decide(&unheld(task), &request(true)?, &key()?);

    // Assert
    assert_eq!(
        decision,
        Err(Refusal::TaskClosed {
            number: 1,
            status: TaskStatus::Done,
        })
    );

    Ok(())
}

#[test]
fn proofs_must_be_the_live_claim_of_an_open_task() {
    // Arrange
    let open = open_task(1, "Open");
    let mut canceled = open_task(2, "Canceled");
    canceled.status = TaskStatus::Canceled;
    let live = SecretHash::of("clm_live");

    // Act
    let proven = check_proof(&open, Some(&live), &live);
    let wrong = check_proof(&open, Some(&live), &SecretHash::of("clm_other"));
    let unheld_check = check_proof(&open, None, &live);
    let closed = check_proof(&canceled, None, &live);

    // Assert
    assert_eq!(proven, Ok(()));
    assert_eq!(wrong, Err(Refusal::NotYourClaim(1)));
    assert_eq!(unheld_check, Err(Refusal::NotYourClaim(1)));
    assert_eq!(
        closed,
        Err(Refusal::TaskClosed {
            number: 2,
            status: TaskStatus::Canceled,
        })
    );
}

#[test]
fn an_administrator_release_needs_a_live_claim() {
    // Arrange
    let held_entry = held(open_task(1, "Held"), octocat(), TEST_NOW_MS);
    let unheld_entry = unheld(open_task(2, "Unheld"));

    // Act
    let held_check = check_held(&held_entry);
    let unheld_check = check_held(&unheld_entry);

    // Assert
    assert_eq!(held_check, Ok(()));
    assert_eq!(unheld_check, Err(Refusal::TaskUnclaimed(2)));
}

#[test]
fn a_claim_of_a_task_gated_before_start_is_refused_until_a_person_answers() -> Result<(), Refusal> {
    // Arrange
    let mut task = open_task(1, "Gated");
    task.human_input = Some(required(When::BeforeStart));
    let mut answered = task.clone();
    answered.human_input_recorded = Some(HumanInputRecorded {
        at_ms: 9,
        by: "octocat".to_owned(),
        text: "the small one".to_owned(),
        topic: None,
    });
    let mut landing = open_task(2, "Gated at landing");
    landing.human_input = Some(required(When::AtLanding));

    // Act
    let refused = decide(&unheld(task), &request(false)?, &key()?);
    let after_answer = decide(&unheld(answered), &request(false)?, &key()?);
    let at_landing = decide(&unheld(landing), &request(false)?, &key()?);

    // Assert
    assert_eq!(refused, Err(gated(1, When::BeforeStart)));
    assert_eq!(after_answer, Ok(ClaimDecision::Fresh));
    assert_eq!(at_landing, Ok(ClaimDecision::Fresh));

    Ok(())
}

#[test]
fn a_takeover_of_a_gated_task_is_refused_after_the_other_refusals() -> Result<(), Refusal> {
    // Arrange
    let quiet_at = TEST_NOW_MS - STALE_AFTER_MS - 1;
    let gate = || {
        let mut task = open_task(1, "Gated");
        task.human_input = Some(required(When::BeforeStart));
        task
    };
    let stale = held(gate(), octocat(), quiet_at);
    let own = held(gate(), hubot(), TEST_NOW_MS);
    let other = held(gate(), octocat(), TEST_NOW_MS);

    // Act
    let decided = ClaimRequest {
        takeover_decision: true,
        ..request(true)?
    };
    let stale_takeover = decide(&stale, &decided, &key()?);
    let own_takeover = decide(&own, &request(true)?, &key()?);
    let other_takeover = decide(&other, &request(true)?, &key()?);

    // Assert
    assert_eq!(stale_takeover, Err(gated(1, When::BeforeStart)));
    assert_eq!(own_takeover, Err(gated(1, When::BeforeStart)));
    assert!(matches!(
        other_takeover,
        Err(Refusal::TaskHeld {
            takeover_refused: true,
            ..
        })
    ));

    Ok(())
}
