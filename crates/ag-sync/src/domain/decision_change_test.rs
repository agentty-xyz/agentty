use ag_sync_types::decision_change::PersonAnswer;
use ag_sync_types::decision_record::{DecisionBasis, DecisionRecord};
use ag_sync_types::human_input::Forecast;
use ag_sync_types::limit::{
    AGENT_CHOICE_MAX_CHARS, BRIEF_MAX_CHARS, DECISION_QUESTION_MAX_CHARS, DECISION_UNDO_MAX_CHARS,
    HUMAN_INPUT_TEXT_MAX_CHARS, LOGIN_MAX_CHARS, SESSION_MAX_CHARS, TITLE_MAX_CHARS,
};
use ag_sync_types::model::{MemberRole, TaskKind};
use ag_sync_types::person_input;

use crate::domain::account::Account;
use crate::domain::decision_change::{
    DecisionChange, Filed, SESSION, UNLABELED_SESSION, change_by, check_followed, follow_up,
    outdated, plan, recorded_by,
};
use crate::domain::refusal::Refusal;
use crate::domain::task::test_support::open_task;
use crate::domain::task::{Task, TaskStatus};

/// Returns the person who changes the decisions of the suite.
fn person() -> Account {
    Account {
        github_id: 5,
        github_login: "hubot".to_owned(),
    }
}

/// Returns what an agent decided on task 4, which nobody changed.
fn decided() -> DecisionRecord {
    DecisionRecord {
        at_ms: 7,
        basis: DecisionBasis::Agent,
        by_github_id: Some(1),
        by_login: "octocat".to_owned(),
        choice: "SQLite".to_owned(),
        ended_seq: None,
        options: vec!["Postgres".to_owned(), "SQLite".to_owned()],
        question: "Which store?".to_owned(),
        reason: Some("One machine".to_owned()),
        seq: 7,
        session: Some("api".to_owned()),
        source_seq: None,
        task: Some(4),
        topic: None,
        undo: Some("Change the flag".to_owned()),
    }
}

/// Returns the change of [`decided`] to the answer `text`.
fn changed(text: &str) -> DecisionChange {
    DecisionChange {
        answer: DecisionRecord {
            basis: DecisionBasis::Person,
            by_login: "hubot".to_owned(),
            choice: text.to_owned(),
            options: Vec::new(),
            reason: None,
            seq: 9,
            session: Some("web".to_owned()),
            undo: None,
            ..decided()
        },
        decided: DecisionRecord {
            ended_seq: Some(9),
            ..decided()
        },
        earlier: Vec::new(),
    }
}

/// Returns the done task 4, whose work is done in `acme/app`.
fn done() -> Task {
    Task {
        repository: Some("acme/app".to_owned()),
        status: TaskStatus::Done,
        ..open_task(4, "Pick a store")
    }
}

#[test]
fn the_owner_and_the_creator_change_a_decision_and_no_other_member() {
    // Arrange: `octocat`, whose identifier is 1, created the task.
    let answer = PersonAnswer {
        decision: Some(7),
        session: None,
        text: "Postgres".to_owned(),
    };
    let by = |member, role| plan(&done(), &answer, &[decided()], (member, role));

    // Act
    let owner = by(5, MemberRole::Owner);
    let creator = by(1, MemberRole::Member);
    let member = by(5, MemberRole::Member);
    let unnamed = plan(
        &done(),
        &PersonAnswer {
            decision: None,
            ..answer.clone()
        },
        &[decided()],
        (5, MemberRole::Owner),
    );

    // Assert
    assert!(owner.is_ok_and(|planned| planned.changed == Some(decided())));
    assert!(creator.is_ok());
    assert_eq!(member, Err(Refusal::NotDecisionChanger(4)));
    assert!(
        matches!(unnamed, Err(Refusal::TaskClosed { number: 4, .. })),
        "{unnamed:?}"
    );
}

#[test]
fn a_finish_says_that_the_work_follows_a_change_only_when_there_is_one() {
    // Arrange
    let change = changed("Postgres");
    let records = [change.answer.clone(), change.decided.clone()];

    // Act
    let unconfirmed = check_followed(4, &records, false);
    let confirmed = check_followed(4, &records, true);
    let unchanged = check_followed(4, &[decided()], false);
    let needless = check_followed(4, &[decided()], true);

    // Assert
    assert_eq!(
        unconfirmed,
        Err(Refusal::DecisionChanged {
            changes: vec![change],
            number: 4,
        })
    );
    assert_eq!((confirmed, unchanged), (Ok(()), Ok(())));
    assert!(
        matches!(&needless, Err(Refusal::Invalid(why)) if why.ends_with("on #4: leave it out")),
        "{needless:?}"
    );
}

#[test]
fn a_follow_up_is_ordinary_work_that_quotes_both_answers_and_the_undo_note() {
    // Act
    let filed = follow_up(
        &done(),
        (&changed("Postgres"), &[]),
        person(),
        &["Acme/App".to_owned()],
        9,
    );
    let unlisted = follow_up(&done(), (&changed("Postgres"), &[]), person(), &[], 9);

    // Assert
    assert_eq!(
        filed.draft.title,
        "Follow the changed decision on #4: Which store?"
    );
    assert_eq!(
        filed.draft.brief,
        "A person changed a decision on #4 after that task was done, so Sync filed this one: its \
         work must follow the new answer.\n\n**Question:** Which store?\n\n**Old choice, the \
         agent's:** SQLite\n\n**New answer, recorded by session \"web\" as the words of hubot:** \
         Postgres\n\n**How the agent said to undo its choice; check that it still holds:** Change \
         the flag\n\n- Read #4 with `get_task`, its pull request, and what was built on it \
         since.\n- Change the work so that it follows the new answer, and undo what only a \
         replaced one needed."
    );
    assert_eq!(filed.draft.acceptance_criteria.len(), 1);
    assert_eq!(
        person_input::naming_a_person(&filed.draft.acceptance_criteria).len(),
        0
    );
    assert_eq!(filed.draft.human_input, Some(Forecast::none()));
    assert_eq!(filed.draft.milestone, 1);
    assert_eq!(filed.follows_up, Some(4));
    assert_eq!(filed.kind.kind, TaskKind::Task);
    assert_eq!(filed.creator, person());
    assert_eq!(filed.event_session().as_deref(), Some(SESSION));
    assert_eq!(filed.staleness.now_ms, 9);
    assert_eq!(filed.repository.as_deref(), Some("Acme/App"));
    assert_eq!(
        unlisted.repository, None,
        "the project left the repository out of its list"
    );
}

#[test]
fn a_follow_up_keeps_the_new_answer_whole_and_cuts_the_rest_to_its_limits() {
    // Arrange
    let answer = "é".repeat(HUMAN_INPUT_TEXT_MAX_CHARS);
    let mut change = changed(&answer);
    change.answer.question = "?".repeat(DECISION_QUESTION_MAX_CHARS);
    change.answer.session = Some("s".repeat(SESSION_MAX_CHARS));
    change.answer.by_login = "l".repeat(LOGIN_MAX_CHARS);
    change.decided.choice = "o".repeat(AGENT_CHOICE_MAX_CHARS);
    change.decided.undo = Some("u".repeat(DECISION_UNDO_MAX_CHARS));
    let mut again = change.clone();
    again.earlier = vec![
        changed("Files").answer,
        changed(&"p".repeat(HUMAN_INPUT_TEXT_MAX_CHARS)).answer,
    ];
    let filed: Vec<u64> = (100_001..=100_007).collect();

    // Act
    let first = follow_up(&done(), (&change, &[]), person(), &[], 9).draft;
    let second = follow_up(&done(), (&again, &filed), person(), &[], 9).draft;

    // Assert
    for draft in [&first, &second] {
        assert!(draft.brief.contains(&answer));
        assert!(draft.brief.contains("(cut here; get_task shows the whole)"));
        assert!(draft.brief.chars().count() <= BRIEF_MAX_CHARS);
        assert_eq!(draft.title.chars().count(), TITLE_MAX_CHARS);
        assert!(draft.title.ends_with('\u{2026}'));
        assert!(draft.brief.contains(&"o".repeat(AGENT_CHOICE_MAX_CHARS)));
        assert!(draft.brief.contains("**How the agent said to undo"));
    }
    assert!(first.brief.contains("uuu"));
    assert!(!first.brief.contains("earlier answer"), "{}", first.brief);
    assert!(
        second
            .brief
            .contains("**An earlier answer, which the new one replaces:** ppp")
    );
    assert!(
        second.brief.ends_with(
            "- Sync filed #100003, #100004, #100005, #100006, #100007 for an earlier answer, \
             which is out of date: cancel what is still open and held by no session."
        ),
        "{}",
        second.brief
    );
}

#[test]
fn only_an_earlier_answer_that_filed_a_follow_up_makes_one_outdated() {
    // Arrange: 9 changed the decision while the task was open, so it filed
    // nothing; 20 and 30 filed 5 and 6, and 6 is closed. Another decision's
    // change filed 7, at the time of none of them.
    let at = |seq: u64, ended_seq: Option<u64>| DecisionRecord {
        at_ms: seq,
        ended_seq,
        seq,
        ..changed("Postgres").answer
    };
    let records = [
        at(40, None),
        at(30, Some(40)),
        at(20, Some(30)),
        at(9, Some(20)),
        changed("Postgres").decided,
    ];
    let filed = [
        Filed {
            at_ms: 25,
            number: 7,
            seq: 26,
        },
        Filed {
            at_ms: 20,
            number: 5,
            seq: 22,
        },
    ];

    // Act
    let change = change_by(&records, 40);
    let found = change.as_ref().map(|change| outdated(change, &filed));
    let none = change_by(&records, 20);

    // Assert
    assert_eq!(found, Some(vec![5]));
    assert_eq!(change.map(|change| change.earlier.len()), Some(3));
    assert_eq!(none, None, "a later answer replaced it");
}

#[test]
fn an_answer_recorded_by_no_session_differs_from_one_of_an_unlabeled_session() {
    // Arrange
    let answer = DecisionRecord {
        session: None,
        ..changed("Postgres").answer
    };

    let unlabeled = DecisionRecord {
        session: Some(UNLABELED_SESSION.to_owned()),
        ..answer.clone()
    };

    // Act
    let named = recorded_by(&answer);
    let by_session = recorded_by(&unlabeled);

    // Assert
    assert_eq!(named, "as the words of hubot");
    assert_eq!(
        by_session,
        "by a session that gave no label as the words of hubot"
    );
}
