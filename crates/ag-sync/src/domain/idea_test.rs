use ag_sync_types::idea::{Idea, IdeaState};
use ag_sync_types::limit::{IDEA_FAILURE_MAX_CHARS, IDEA_REJECTION_MAX_CHARS, IDEA_TEXT_MAX_CHARS};
use ag_sync_types::model::{MemberRole, TaskKind};
use ag_sync_types::proposal::{Proposal, ProposedMilestone, ProposedTask};

use crate::BoxError;
use crate::domain::account::Account;
use crate::domain::idea::{
    IdeaId, MAX_RUNS, Recovery, accept, accepted_body, answer, begin_planning, day_of, fail,
    failure_reason, held, propose, recover, reject, submit,
};
use crate::domain::project::ProjectKey;
use crate::domain::refusal::Refusal;
use crate::entropy::test_support::{CountingEntropy, FailingEntropy};

/// 2026-12-10T12:00:00Z.
const NOON_MS: u64 = 1_796_904_000_000;

/// The first millisecond of 2026-12-10 UTC and of the day after it.
const DAY_START_MS: u64 = 1_796_860_800_000;
const DAY_END_MS: u64 = 1_796_947_200_000;

fn octocat() -> Account {
    Account {
        github_id: 1,
        github_login: "octocat".to_owned(),
    }
}

fn id() -> IdeaId {
    IdeaId(format!("idea_{}", "ab".repeat(12)))
}

fn key() -> Result<ProjectKey, Refusal> {
    ProjectKey::parse("acme")
}

fn proposal() -> Proposal {
    Proposal {
        milestone: ProposedMilestone::Existing(1),
        questions: Vec::new(),
        tasks: vec![ProposedTask {
            acceptance_criteria: vec!["Search works".to_owned()],
            brief: "Add it".to_owned(),
            depends_on: Vec::new(),
            depends_on_new: Vec::new(),
            human_input: None,
            kind: TaskKind::Task,
            links: Vec::new(),
            repository: None,
            title: "Add search".to_owned(),
        }],
    }
}

/// Returns the idea [`submit`] stores for `text` as a project's first of
/// the day.
fn submitted() -> Result<Idea, Refusal> {
    submit((&id(), &key()?), "Add search", 0, (&octocat(), NOON_MS))
}

#[test]
fn an_identifier_is_issued_random_and_parsed_only_in_its_shape() -> Result<(), BoxError> {
    // Arrange
    let digits = "0a".repeat(12);
    let cases = [
        (format!("idea_{digits}"), true),
        (format!("inv_{digits}"), false),
        (format!("idea_{}", "0A".repeat(12)), false),
        (format!("idea_{}", "g".repeat(24)), false),
        (format!("idea_{digits}0"), false),
        ("idea_".to_owned(), false),
    ];

    // Act
    let issued = IdeaId::issue(&CountingEntropy::default())?;
    let failed = IdeaId::issue(&FailingEntropy);

    // Assert
    assert_eq!(issued.as_str(), format!("idea_{}", "01".repeat(12)));
    assert!(failed.is_err());
    for (value, parses) in cases {
        assert_eq!(
            IdeaId::parse(&value).map(|id| id.as_str().to_owned()),
            parses.then_some(value),
        );
    }

    Ok(())
}

#[test]
fn the_identifier_of_a_stored_idea_is_the_one_it_holds() -> Result<(), Refusal> {
    // Arrange
    let idea = submitted()?;

    // Act
    let named = IdeaId::of(&idea);

    // Assert
    assert_eq!(named, id());

    Ok(())
}

#[test]
fn a_day_runs_from_midnight_to_midnight_utc() {
    // Act
    let (noon_start, noon_end) = day_of(NOON_MS);
    let (first_start, first_end) = day_of(DAY_START_MS);
    let (last_start, last_end) = day_of(DAY_END_MS - 1);

    // Assert
    assert_eq!((noon_start, noon_end), (DAY_START_MS, DAY_END_MS));
    assert_eq!((first_start, first_end), (DAY_START_MS, DAY_END_MS));
    assert_eq!((last_start, last_end), (DAY_START_MS, DAY_END_MS));
}

#[test]
fn a_submission_stores_the_cleaned_text_as_a_submitted_idea() -> Result<(), Refusal> {
    // Act
    let idea = submit(
        (&id(), &key()?),
        "  Add\u{200b} search\r\n",
        19,
        (&octocat(), NOON_MS),
    )?;

    // Assert
    assert_eq!(
        idea,
        Idea {
            failure: None,
            id: id().as_str().to_owned(),
            project: "acme".to_owned(),
            proposal: None,
            state: IdeaState::Submitted,
            submitted_at_ms: NOON_MS,
            submitter: "octocat".to_owned(),
            text: "Add search".to_owned(),
        }
    );

    Ok(())
}

#[test]
fn the_twenty_first_idea_of_a_day_is_refused_with_the_time_the_day_ends() -> Result<(), Refusal> {
    // Act
    let refused = submit((&id(), &key()?), "Add search", 20, (&octocat(), NOON_MS));
    let far_over = submit((&id(), &key()?), "Add search", 500, (&octocat(), NOON_MS));

    // Assert
    let message = "This project took 20 ideas today, the most it takes in a UTC day. It takes \
                   ideas again at 2026-12-11T00:00:00Z";
    assert_eq!(refused, Err(Refusal::IdeaLimit(message.to_owned())));
    assert_eq!(far_over, refused);

    Ok(())
}

#[test]
fn a_text_outside_its_limits_is_invalid_before_the_limit_is_counted() -> Result<(), Refusal> {
    // Arrange
    let long = "x".repeat(IDEA_TEXT_MAX_CHARS + 1);
    let fits = "x".repeat(IDEA_TEXT_MAX_CHARS);

    // Act
    let empty = submit((&id(), &key()?), " \n ", 20, (&octocat(), NOON_MS));
    let too_long = submit((&id(), &key()?), &long, 20, (&octocat(), NOON_MS));
    let longest = submit((&id(), &key()?), &fits, 0, (&octocat(), NOON_MS));

    // Assert
    for refused in [empty, too_long] {
        assert!(matches!(refused, Err(Refusal::Invalid(message)) if message.starts_with("text ")),);
    }
    assert_eq!(longest.map(|idea| idea.text), Ok(fits));

    Ok(())
}

#[test]
fn the_planner_moves_an_idea_only_forward() -> Result<(), Refusal> {
    // Arrange
    let waiting = submitted()?;
    let proposal = proposal();

    // Act
    let planning = begin_planning(&waiting);
    let proposed = planning.as_ref().and_then(|idea| propose(idea, &proposal));
    let failed = planning
        .as_ref()
        .and_then(|idea| fail(idea, "No budget left"));

    // Assert
    assert_eq!(
        planning.as_ref().map(|idea| idea.state),
        Some(IdeaState::Planning)
    );
    assert_eq!(
        proposed
            .as_ref()
            .map(|idea| (idea.state, idea.proposal.clone())),
        Some((IdeaState::Proposed, Some(proposal.clone())))
    );
    assert_eq!(
        failed
            .as_ref()
            .map(|idea| (idea.state, idea.failure.clone())),
        Some((IdeaState::Failed, Some("No budget left".to_owned())))
    );
    assert_eq!(planning.as_ref().and_then(begin_planning), None);
    assert_eq!(propose(&waiting, &proposal), None);
    assert_eq!(fail(&waiting, "No budget left"), None);
    for done in [proposed, failed].into_iter().flatten() {
        assert_eq!(begin_planning(&done), None);
        assert_eq!(propose(&done, &proposal), None);
        assert_eq!(fail(&done, "Again"), None);
    }

    Ok(())
}

#[test]
fn a_failure_reason_is_one_cleaned_line_cut_to_its_limit() {
    // Arrange
    let long = "é".repeat(IDEA_FAILURE_MAX_CHARS + 20);
    let spaced = format!("{}  x", "a".repeat(IDEA_FAILURE_MAX_CHARS - 2));

    // Act
    let cut = failure_reason(&long);
    let trimmed = failure_reason(&spaced);

    // Assert
    assert_eq!(
        failure_reason("  Ran out\nof budget\u{200b} "),
        "Ran out of budget"
    );
    assert_eq!(cut, "é".repeat(IDEA_FAILURE_MAX_CHARS));
    assert_eq!(trimmed, "a".repeat(IDEA_FAILURE_MAX_CHARS - 2));
    for empty in ["", " \n\t ", "\u{200b}"] {
        assert_eq!(failure_reason(empty), "The planner run failed");
    }
}

#[test]
fn a_run_holds_an_idea_until_its_lease_ends() {
    // Act
    let holds: Vec<bool> = [999, 1_000, 1_001]
        .into_iter()
        .map(|now_ms| held(0, (now_ms, 1_000)))
        .collect();
    let saturated = held(u64::MAX, (u64::MAX, u64::MAX));

    // Assert
    assert_eq!(holds, [true, false, false]);
    assert!(!saturated);
}

#[test]
fn a_stopped_run_requeues_its_idea_until_the_runs_are_spent() -> Result<(), Refusal> {
    // Arrange
    let planning = begin_planning(&submitted()?).ok_or(Refusal::IdeaNotFound)?;

    // Act
    let requeued = [0, 1, MAX_RUNS - 1].map(|runs| recover(&planning, runs));
    let failed = [MAX_RUNS, MAX_RUNS + 1].map(|runs| recover(&planning, runs));
    let waiting = recover(&submitted()?, 1);
    let ended = fail(&planning, "No budget left")
        .as_ref()
        .map(|done| recover(done, 1));

    // Assert
    for recovery in requeued {
        assert_eq!(
            recovery.as_ref().map(|recovery| recovery.idea().state),
            Some(IdeaState::Submitted)
        );
        assert!(matches!(recovery, Some(Recovery::Requeue(_))));
    }
    for recovery in failed {
        assert!(matches!(recovery, Some(Recovery::Fail(_))));
        assert_eq!(
            recovery.as_ref().map(|recovery| recovery.idea().state),
            Some(IdeaState::Failed)
        );
        assert_eq!(
            recovery
                .as_ref()
                .and_then(|recovery| recovery.idea().failure.as_deref()),
            Some("The planner run was interrupted 3 times")
        );
    }
    assert_eq!(MAX_RUNS, 3);
    assert_eq!(waiting, None, "only a planning idea is recovered");
    assert_eq!(ended, Some(None));

    Ok(())
}

#[test]
fn an_answered_idea_is_cleaned_again() -> Result<(), Refusal> {
    // Arrange
    let stored = Idea {
        failure: Some("Ran\u{200b} out\nof budget".to_owned()),
        state: IdeaState::Failed,
        submitter: "octo\u{200b}cat".to_owned(),
        text: "Add\u{200b} search".to_owned(),
        ..submitted()?
    };

    // Act
    let read = answer(stored);

    // Assert
    assert_eq!(read.text, "Add search");
    assert_eq!(read.submitter, "octocat");
    assert_eq!(read.failure, Some("Ran out of budget".to_owned()));

    Ok(())
}

/// Returns the idea [`submitted`] stores once the planner proposed
/// [`proposal`] for it.
fn proposed() -> Result<Idea, Refusal> {
    let planning = begin_planning(&submitted()?).ok_or(Refusal::IdeaNotFound)?;

    propose(&planning, &proposal()).ok_or(Refusal::IdeaNotFound)
}

#[test]
fn the_owner_accepts_a_proposed_idea_with_the_proposal_it_applies() -> Result<(), Refusal> {
    // Arrange
    let waiting = proposed()?;
    let mut edited = proposal();
    edited.tasks[0].title = "Add search to the board".to_owned();

    // Act
    let accepted = accept(MemberRole::Owner, Some(&waiting), &edited)?;

    // Assert
    assert_eq!(
        accepted,
        Idea {
            proposal: Some(edited),
            state: IdeaState::Accepted,
            ..waiting
        }
    );

    Ok(())
}

#[test]
fn only_the_owner_decides_and_only_a_proposed_idea() -> Result<(), Refusal> {
    // Arrange
    let waiting = proposed()?;
    let submitted = submitted()?;
    let accepted = accept(MemberRole::Owner, Some(&waiting), &proposal())?;

    // Act
    let member = accept(MemberRole::Member, Some(&waiting), &proposal());
    let member_rejects = reject(MemberRole::Member, Some(&waiting), "No");
    let member_first = accept(MemberRole::Member, None, &proposal());
    let missing = accept(MemberRole::Owner, None, &proposal());
    let missing_reject = reject(MemberRole::Owner, None, "No");
    let early = accept(MemberRole::Owner, Some(&submitted), &proposal());
    let twice = accept(MemberRole::Owner, Some(&accepted), &proposal());
    let rejected_after = reject(MemberRole::Owner, Some(&accepted), "No");

    // Assert
    assert_eq!(member, Err(Refusal::NotOwner));
    assert_eq!(member_rejects, Err(Refusal::NotOwner));
    assert_eq!(member_first, Err(Refusal::NotOwner));
    assert_eq!(missing, Err(Refusal::IdeaNotFound));
    assert_eq!(missing_reject, Err(Refusal::IdeaNotFound));
    assert_eq!(early, Err(Refusal::IdeaNotProposed));
    assert_eq!(twice, Err(Refusal::IdeaNotProposed));
    assert_eq!(rejected_after, Err(Refusal::IdeaNotProposed));

    Ok(())
}

#[test]
fn a_reject_keeps_the_proposal_and_names_its_cleaned_reason() -> Result<(), Refusal> {
    // Arrange
    let waiting = proposed()?;
    let too_long = "x".repeat(IDEA_REJECTION_MAX_CHARS + 1);

    // Act
    let (rejected, body) = reject(
        MemberRole::Owner,
        Some(&waiting),
        "  Not\u{200b} now\r\nlater ",
    )?;
    let (_, bare) = reject(MemberRole::Owner, Some(&waiting), "  ")?;
    let refused = reject(MemberRole::Owner, Some(&waiting), &too_long);

    // Assert
    assert_eq!(
        rejected,
        Idea {
            state: IdeaState::Rejected,
            ..waiting
        }
    );
    assert_eq!(body, format!("{}: Not now later", id().as_str()));
    assert_eq!(bare, id().as_str());
    assert!(
        matches!(&refused, Err(Refusal::Invalid(message)) if message.contains("reason")),
        "{refused:?}"
    );

    Ok(())
}

#[test]
fn an_accept_names_the_milestone_and_the_tasks_it_created() {
    // Act
    let body = accepted_body(&id(), 7, &[31, 32]);

    // Assert
    assert_eq!(
        body,
        format!("{}: milestone 7, tasks #31, #32", id().as_str())
    );
}
