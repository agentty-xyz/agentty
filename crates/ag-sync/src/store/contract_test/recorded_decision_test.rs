//! The decisions a project records: an agent's, which may settle its task's
//! question and never one that needs a person, the owner's rules, whether
//! agents decide at all, and the digests that tell the owner of them.

use ag_sync_types::decision_record::{
    AgentDecision, DecisionBasis, DecisionRecord, DecisionSubject, RuleDraft,
};
use ag_sync_types::human_input::{Forecast, Kind, Level, Topic, When};
use ag_sync_types::model::EventKind;

use super::human_input_test::{record, set, task_with};
use super::support_test::{
    Joinable, OWNER, STRANGER, TestResult, at, claim, create_tasks, key, new_milestone, owned,
    project, seed,
};
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::decision_record::DecisionQuery;
use crate::domain::notice::{DigestKey, Notice, NoticeChange, NoticeEnding, NoticeStatus};
use crate::domain::project::ProjectAccess;
use crate::domain::refusal::{Refusal, SyncError};
use crate::domain::secret::SecretHash;
use crate::notice::NoticeOutcome;
use crate::service::test_support::{hubot, octocat};
use crate::store::{Seed, Store};

/// Every decision, up to 50.
pub(crate) const EVERY: DecisionQuery = DecisionQuery {
    basis: None,
    limit: 50,
    live: false,
    task: None,
};

/// The model the scenarios store vectors of.
const MODEL: &str = "test-model@1";

/// Returns a forecast of `level`, `kind`, and `topic` that asks which store to
/// use.
pub(super) fn asking(level: Level, kind: Kind, topic: Option<Topic>) -> Forecast {
    Forecast {
        kind: Some(kind),
        level,
        what: Some("Which store?".to_owned()),
        topic,
        when: Some(When::AtLanding),
    }
}

/// Returns a question an agent may decide.
pub(super) fn decidable() -> Forecast {
    asking(Level::Likely, Kind::Decision, None)
}

/// Returns the decision for `choice` about `subject`.
pub(super) fn choosing(choice: &str, subject: DecisionSubject) -> AgentDecision {
    AgentDecision {
        choice: choice.to_owned(),
        options: vec!["Postgres".to_owned(), "SQLite".to_owned()],
        reason: "One machine".to_owned(),
        subject,
        undo: "Change the flag".to_owned(),
    }
}

/// Returns a question of the agent's own.
pub(super) fn own() -> DecisionSubject {
    DecisionSubject::Question {
        question: "Which port?".to_owned(),
        topic: None,
    }
}

/// Creates a task that asks `forecast` in the project [`key`] and holds it as
/// `octocat` with the claim `clm_<number>`.
pub(super) async fn hold(store: &dyn Store, number: u64, forecast: &Forecast) -> TestResult {
    store
        .create_task(&key()?, task_with("Pick a store", forecast)?)
        .await?;
    store
        .claim_task(
            &key()?,
            number,
            claim(octocat(), &format!("clm_{number}"), at(0), false)?,
        )
        .await?;

    Ok(())
}

/// Records `decision` on task `number`, held by [`hold`], `offset_ms` after
/// [`TEST_NOW_MS`].
pub(super) async fn decide(
    store: &dyn Store,
    number: u64,
    decision: AgentDecision,
    offset_ms: u64,
) -> Result<DecisionRecord, SyncError> {
    store
        .record_agent_decision(
            &key()?,
            number,
            SecretHash::of(&format!("clm_{number}")),
            decision,
            &octocat(),
            TEST_NOW_MS + offset_ms,
        )
        .await
}

/// Creates the project [`key`] with task 1, whose question an agent settled,
/// and returns the decision.
pub(crate) async fn settled_task(store: &dyn Store) -> TestResult<DecisionRecord> {
    seed(store).await?;
    hold(store, 1, &decidable()).await?;

    settle(store, 1, 10).await
}

/// Settles task `number`'s forecast with the choice of `SQLite`.
pub(super) async fn settle(
    store: &dyn Store,
    number: u64,
    offset_ms: u64,
) -> Result<DecisionRecord, SyncError> {
    decide(
        store,
        number,
        choosing("SQLite", DecisionSubject::Forecast),
        offset_ms,
    )
    .await
}

/// Returns what settles task `number`, and whether it has a recorded input.
async fn settled(store: &dyn Store, number: u64) -> TestResult<(Option<u64>, bool)> {
    let task = store.task(&key()?, number, None).await?.entry.task;

    Ok((task.decided_seq, task.human_input_recorded.is_some()))
}

/// Returns the latest `seq` of the log of the project [`key`].
async fn latest(store: &dyn Store) -> TestResult<u64> {
    Ok(store.changes(&key()?, 0, 1).await?.latest_seq)
}

/// Returns the draft of a rule with the text `text`.
pub(super) fn rule(text: &str) -> RuleDraft {
    RuleDraft {
        question: "Which store?".to_owned(),
        replaces: None,
        source: None,
        text: text.to_owned(),
    }
}

/// Approves `draft` as the owner, `offset_ms` after [`TEST_NOW_MS`].
pub(super) async fn approve(
    store: &dyn Store,
    draft: RuleDraft,
    offset_ms: u64,
) -> Result<DecisionRecord, SyncError> {
    store
        .set_rule(&key()?, draft, &octocat(), TEST_NOW_MS + offset_ms)
        .await
}

/// Returns whether `outcome` is the refusal `refusal`.
pub(super) fn refused<Value>(outcome: &Result<Value, SyncError>, refusal: &Refusal) -> bool {
    matches!(outcome, Err(SyncError::Refused(found)) if found == refusal)
}

/// Returns whether `outcome` refuses to let an agent decide.
fn is_not_decidable<Value>(outcome: &Result<Value, SyncError>) -> bool {
    matches!(outcome, Err(SyncError::Refused(Refusal::NotDecidable(_))))
}

/// Returns the `seq` of each of `records`.
fn seqs(records: &[DecisionRecord]) -> Vec<u64> {
    records.iter().map(|record| record.seq).collect()
}

pub(crate) async fn an_agents_decision_settles_its_tasks_question_and_never_reads_as_a_persons(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    hold(
        store,
        1,
        &asking(Level::Certain, Kind::Approval, Some(Topic::Merge)),
    )
    .await?;

    // Act
    let first = settle(store, 1, 10).await?;
    let after_first = settled(store, 1).await?;
    let second = decide(
        store,
        1,
        choosing("Postgres", DecisionSubject::Forecast),
        20,
    )
    .await?;
    let after_second = settled(store, 1).await?;
    let view = store.task(&key()?, 1, None).await?;
    let kept = store.decision_records(&key()?, EVERY).await?;

    // Assert
    assert_eq!(
        first,
        DecisionRecord {
            at_ms: TEST_NOW_MS + 10,
            basis: DecisionBasis::Agent,
            by_github_id: Some(octocat().github_id),
            by_login: "octocat".to_owned(),
            choice: "SQLite".to_owned(),
            ended_seq: None,
            options: vec!["Postgres".to_owned(), "SQLite".to_owned()],
            question: "Which store?".to_owned(),
            reason: Some("One machine".to_owned()),
            seq: first.seq,
            session: Some("api".to_owned()),
            source_seq: None,
            task: Some(1),
            topic: Some(Topic::Merge),
            undo: Some("Change the flag".to_owned()),
        }
    );
    assert_eq!(after_first, (Some(first.seq), false));
    assert_eq!(after_second, (Some(second.seq), false));
    assert_eq!(
        kept,
        [
            second.clone(),
            DecisionRecord {
                ended_seq: Some(second.seq),
                ..first.clone()
            }
        ],
        "a replaced decision keeps its text and names what ended it"
    );
    let logged: Vec<_> = view
        .events
        .iter()
        .filter(|event| event.kind == EventKind::DecisionRecorded)
        .map(|event| (event.seq, event.body.as_deref(), event.session.as_deref()))
        .collect();
    assert_eq!(
        logged,
        [
            (first.seq, Some("Which store?\nSQLite"), Some("api")),
            (second.seq, Some("Which store?\nPostgres"), Some("api")),
        ]
    );
    assert_eq!(
        view.entry.hold.map(|hold| hold.last_activity_at_ms),
        Some(TEST_NOW_MS + 20),
        "a decision is the claim's activity"
    );

    Ok(())
}

pub(crate) async fn no_agent_settles_a_question_that_needs_a_person(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    let person_only = [
        asking(Level::Likely, Kind::Access, None),
        asking(Level::Certain, Kind::ManualAction, None),
        asking(Level::Likely, Kind::Decision, Some(Topic::DataDeletion)),
        asking(Level::Likely, Kind::Approval, Some(Topic::Spending)),
        asking(Level::Certain, Kind::Approval, Some(Topic::Release)),
        asking(Level::Certain, Kind::Decision, Some(Topic::PublicApiBreak)),
        asking(Level::Required, Kind::Decision, None),
        Forecast::none(),
    ];
    for (number, forecast) in (1..).zip(&person_only) {
        hold(store, number, forecast).await?;
    }
    let before = latest(store).await?;

    for (number, forecast) in (1..).zip(&person_only) {
        // Act
        let outcome = settle(store, number, 10).await;

        // Assert
        assert!(is_not_decidable(&outcome), "{forecast:?}: {outcome:?}");
        assert_eq!(settled(store, number).await?, (None, false));
    }
    assert_eq!(latest(store).await?, before, "a refusal logs nothing");
    assert_eq!(store.decision_records(&key()?, EVERY).await?, []);

    Ok(())
}

pub(crate) async fn an_agent_decides_only_the_task_it_holds_and_settles_nothing_answered(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    hold(store, 1, &decidable()).await?;
    hold(store, 2, &decidable()).await?;
    record(store, 2, "SQLite", 5).await?;

    // Act
    let unproven = store
        .record_agent_decision(
            &key()?,
            1,
            SecretHash::of("clm_other"),
            choosing("SQLite", DecisionSubject::Forecast),
            &octocat(),
            TEST_NOW_MS,
        )
        .await;
    let outside = decide(store, 1, choosing("Files", DecisionSubject::Forecast), 10).await;
    let answered = settle(store, 2, 10).await;
    let beside = decide(store, 2, choosing("SQLite", own()), 20).await?;

    // Assert
    assert!(
        matches!(
            unproven,
            Err(SyncError::Refused(Refusal::NotYourClaim { number: 1, .. }))
        ),
        "{unproven:?}"
    );
    assert!(refused(
        &outside,
        &Refusal::invalid("choice must be one of the options")
    ));
    assert!(is_not_decidable(&answered), "{answered:?}");
    assert_eq!(settled(store, 1).await?, (None, false));
    assert_eq!(
        settled(store, 2).await?,
        (None, true),
        "a decision of the agent's own settles nothing"
    );
    assert_eq!(beside.question, "Which port?");

    Ok(())
}

pub(crate) async fn a_changed_question_opens_again_and_the_same_one_stays_settled(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    hold(store, 1, &decidable()).await?;
    let decided = settle(store, 1, 10).await?;

    // Act
    set(
        store,
        1,
        (None, asking(Level::Certain, Kind::Decision, None)),
        20,
    )
    .await?;
    let raised = settled(store, 1).await?;
    set(
        store,
        1,
        (None, asking(Level::Required, Kind::Decision, None)),
        30,
    )
    .await?;
    let required = settled(store, 1).await?;
    let required_seq = latest(store).await?;
    set(store, 1, (None, decidable()), 40).await?;
    let again = settle(store, 1, 50).await?;
    set(
        store,
        1,
        (
            None,
            Forecast {
                what: Some("Which cache?".to_owned()),
                ..decidable()
            },
        ),
        60,
    )
    .await?;
    let reworded = settled(store, 1).await?;
    let reworded_seq = latest(store).await?;
    record(store, 1, "Neither", 70).await?;
    let kept = store.decision_records(&key()?, EVERY).await?;

    // Assert
    assert_eq!(raised, (Some(decided.seq), false));
    assert_eq!(
        required,
        (None, false),
        "an agent's decision never settles a question raised to a person's"
    );
    assert_eq!(reworded, (None, false));
    assert_eq!(
        kept,
        [
            DecisionRecord {
                ended_seq: Some(reworded_seq),
                ..again
            },
            DecisionRecord {
                ended_seq: Some(required_seq),
                ..decided
            },
        ],
        "the change that opens a question ends the decision that settled it"
    );

    Ok(())
}

/// Takes the question of task 1, which the answer `copied` settles, back,
/// asks it again, and answers it otherwise, and checks that the first change
/// ended the answer.
pub(crate) async fn a_copied_answer_ends_when_its_question_changes(
    store: &dyn Store,
    copied: DecisionRecord,
) -> TestResult {
    // Act
    set(store, 1, (None, Forecast::none()), 100).await?;
    let changed_seq = latest(store).await?;
    let opened = settled(store, 1).await?;
    set(store, 1, (None, decidable()), 110).await?;
    let entry = record(store, 1, "Not now", 120).await?;
    let kept = answers_of_the_first_task(store).await?;

    // Assert
    assert_eq!(opened, (None, true), "the recorded answer stays");
    assert_eq!(entry.task.decided_seq, None);
    assert_eq!(
        kept,
        [DecisionRecord {
            ended_seq: Some(changed_seq),
            ..copied
        }]
    );

    Ok(())
}

/// Answers task 1, which the answer `copied` settles, again, and checks that
/// the new answer ended it.
pub(crate) async fn a_copied_answer_ends_when_a_person_answers_again(
    store: &dyn Store,
    copied: DecisionRecord,
) -> TestResult {
    // Act
    let entry = record(store, 1, "Not now", 100).await?;
    let answered_seq = latest(store).await?;
    let kept = answers_of_the_first_task(store).await?;

    // Assert
    assert_eq!(entry.task.decided_seq, None);
    assert_eq!(
        kept,
        [DecisionRecord {
            ended_seq: Some(answered_seq),
            ..copied
        }]
    );

    Ok(())
}

/// Returns every decision of task 1, the ended ones too.
pub(crate) async fn answers_of_the_first_task(
    store: &dyn Store,
) -> TestResult<Vec<DecisionRecord>> {
    store
        .decision_records(
            &key()?,
            DecisionQuery {
                task: Some(1),
                ..EVERY
            },
        )
        .await
}

pub(crate) async fn a_persons_answer_ends_the_agents_decision_and_a_standing_one_leaves_it(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    let merge = asking(Level::Likely, Kind::Approval, Some(Topic::Merge));
    hold(store, 1, &merge).await?;
    let decided = settle(store, 1, 10).await?;

    // Act
    store
        .set_decision(&key()?, (Topic::Merge, "Land it"), &octocat(), 20)
        .await?;
    let under_standing = settled(store, 1).await?;
    set(
        store,
        1,
        (
            None,
            Forecast {
                level: Level::Certain,
                ..merge
            },
        ),
        30,
    )
    .await?;
    let still = settled(store, 1).await?;
    let entry = record(store, 1, "Postgres", 40).await?;
    let answered_seq = latest(store).await?;
    record(store, 1, "Files", 50).await?;
    let kept = store.decision_records(&key()?, EVERY).await?;

    // Assert
    assert_eq!(under_standing, (Some(decided.seq), false));
    assert_eq!(still, (Some(decided.seq), false));
    assert_eq!(entry.task.decided_seq, None);
    assert_eq!(
        entry
            .task
            .human_input_recorded
            .map(|recorded| recorded.text),
        Some("Postgres".to_owned())
    );
    assert_eq!(
        kept,
        [DecisionRecord {
            ended_seq: Some(answered_seq),
            ..decided
        }],
        "the first answer ended it, and no later one changes that"
    );

    Ok(())
}

pub(crate) async fn recorded_decisions_are_read_latest_first_by_what_a_query_asks(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    hold(store, 1, &decidable()).await?;
    hold(store, 2, &decidable()).await?;
    let replaced = settle(store, 1, 10).await?.seq;
    let settling = settle(store, 1, 20).await?.seq;
    let elsewhere = settle(store, 2, 30).await?.seq;
    let approved = approve(store, rule("Prefer SQLite"), 40).await?.seq;
    let read = |query: DecisionQuery| async move {
        TestResult::Ok(seqs(&store.decision_records(&key()?, query).await?))
    };

    // Act
    let every = read(EVERY).await?;
    let live = read(DecisionQuery {
        live: true,
        ..EVERY
    })
    .await?;
    let of_the_first = read(DecisionQuery {
        task: Some(1),
        ..EVERY
    })
    .await?;
    let rules = read(DecisionQuery {
        basis: Some(DecisionBasis::Rule),
        ..EVERY
    })
    .await?;
    let latest_two = read(DecisionQuery { limit: 2, ..EVERY }).await?;

    // Assert
    assert_eq!(every, [approved, elsewhere, settling, replaced]);
    assert_eq!(live, [approved, elsewhere, settling]);
    assert_eq!(of_the_first, [settling, replaced]);
    assert_eq!(rules, [approved]);
    assert_eq!(latest_two, [approved, elsewhere]);

    Ok(())
}

pub(crate) async fn a_rule_is_approved_replaced_and_revoked_and_settles_no_question(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    hold(
        store,
        1,
        &asking(Level::Likely, Kind::Approval, Some(Topic::Merge)),
    )
    .await?;
    let source = settle(store, 1, 10).await?;
    let before = latest(store).await?;

    // Act
    let sourced = RuleDraft {
        source: Some(source.seq),
        ..rule(" Prefer SQLite\n")
    };
    let first = approve(store, sourced, 20).await?;
    let replacing = RuleDraft {
        replaces: Some(first.seq),
        ..rule("Prefer Postgres")
    };
    let second = approve(store, replacing, 30).await?;
    let revoked = store
        .revoke_rule(&key()?, second.seq, &octocat(), TEST_NOW_MS + 50)
        .await?;
    let kept = store
        .decision_records(
            &key()?,
            DecisionQuery {
                basis: Some(DecisionBasis::Rule),
                ..EVERY
            },
        )
        .await?;
    let log = store.changes(&key()?, before, 50).await?.events;

    // Assert
    assert_eq!(first.choice, "Prefer SQLite");
    assert_eq!(
        (first.task, first.source_seq, first.topic, &first.session),
        (None, Some(source.seq), Some(Topic::Merge), &None)
    );
    assert_eq!((second.source_seq, second.topic), (None, None));
    let ended_first = DecisionRecord {
        ended_seq: Some(second.seq),
        ..first
    };
    assert_eq!(
        kept,
        [revoked.clone(), ended_first],
        "an ended rule stays readable"
    );
    let logged: Vec<_> = log
        .iter()
        .map(|event| {
            (
                event.kind,
                event.body.as_deref(),
                event.task,
                event.milestone,
            )
        })
        .collect();
    let set = |body| (EventKind::RuleSet, Some(body), None, None);
    assert_eq!(
        logged,
        [
            set("Which store?\nPrefer SQLite"),
            set("Which store?\nPrefer Postgres"),
            (EventKind::RuleRevoked, Some("Which store?"), None, None),
        ]
    );
    assert_eq!(revoked.ended_seq, log.last().map(|event| event.seq));
    assert_eq!(settled(store, 1).await?, (Some(source.seq), false));

    Ok(())
}

pub(crate) async fn a_rule_names_only_a_decision_and_a_live_rule_of_the_project(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    hold(store, 1, &decidable()).await?;
    let agents = settle(store, 1, 10).await?.seq;
    let revoked = approve(store, rule("Prefer SQLite"), 20).await?.seq;
    store
        .revoke_rule(&key()?, revoked, &octocat(), TEST_NOW_MS + 30)
        .await?;
    let before = latest(store).await?;
    let replacing = |seq: u64| RuleDraft {
        replaces: Some(seq),
        ..rule("Prefer files")
    };
    let sourced = RuleDraft {
        source: Some(99),
        ..rule("Prefer files")
    };

    // Act
    let outcomes = [
        approve(store, replacing(revoked), 40).await,
        approve(store, replacing(agents), 40).await,
        approve(store, sourced, 40).await,
        store
            .revoke_rule(&key()?, revoked, &octocat(), TEST_NOW_MS + 40)
            .await,
        store
            .revoke_rule(&key()?, agents, &octocat(), TEST_NOW_MS + 40)
            .await,
        store
            .revoke_rule(&key()?, 99, &octocat(), TEST_NOW_MS + 40)
            .await,
    ];

    // Assert
    let named = [
        "replaces must name a live rule",
        "replaces must name a live rule",
        "source must name a decision",
        "rule must name a live rule",
        "rule must name a live rule",
        "rule must name a live rule",
    ];
    for (outcome, expected) in outcomes.iter().zip(named) {
        assert!(
            matches!(outcome, Err(SyncError::Refused(Refusal::Invalid(why)))
                if why.starts_with(expected)),
            "{outcome:?}"
        );
    }
    assert_eq!(latest(store).await?, before);

    Ok(())
}

pub(crate) async fn agents_decide_in_a_project_until_its_owner_turns_it_off(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    hold(store, 1, &decidable()).await?;
    let before = latest(store).await?;
    let switch = |on: bool, offset_ms: u64| async move {
        store
            .set_agents_decide(&key()?, on, &octocat(), TEST_NOW_MS + offset_ms)
            .await
            .map(|project| project.agents_decide)
    };
    let read = || async {
        let project = store.find_project(OWNER, &key()?.project.key).await?;

        TestResult::Ok(project.map(|project| project.agents_decide))
    };

    // Act
    let at_first = read().await?;
    let unchanged = switch(true, 1).await?;
    let off = switch(false, 2).await?;
    let read_off = read().await?;
    let while_off = settle(store, 1, 10).await;
    let beside = decide(store, 1, choosing("SQLite", own()), 11).await;
    let on = switch(true, 12).await?;
    let while_on = settle(store, 1, 13).await;
    let log = store.changes(&key()?, before, 50).await?.events;

    // Assert
    assert_eq!(at_first, Some(true));
    assert_eq!((unchanged, off, on), (true, false, true));
    assert_eq!(read_off, Some(false));
    assert!(is_not_decidable(&while_off), "{while_off:?}");
    assert!(beside.is_ok(), "{beside:?}");
    assert!(while_on.is_ok(), "{while_on:?}");
    let switched: Vec<_> = log
        .iter()
        .filter(|event| event.kind == EventKind::AgentsDecideSet)
        .map(|event| {
            (
                event.body.as_deref(),
                event.actor.as_str(),
                event.task,
                event.milestone,
            )
        })
        .collect();
    assert_eq!(
        switched,
        [
            (Some("off"), "octocat", None, None),
            (Some("on"), "octocat", None, None)
        ],
        "setting what the project has logs nothing"
    );

    Ok(())
}

/// Only the owner says whether agents decide and approves rules; every member
/// reads the decisions, and an account that is no member finds no project.
pub(crate) async fn only_the_owner_changes_the_rules_and_whether_agents_decide(
    store: &dyn Joinable,
) -> TestResult {
    // Arrange
    seed(store).await?;
    let approved = approve(store, rule("Prefer SQLite"), 1).await?;
    store.join(&key()?.project, STRANGER).await?;
    let member = ProjectAccess {
        member: STRANGER,
        project: key()?.project,
    };
    let before = latest(store).await?;

    // Act
    let switched = store
        .set_agents_decide(&member, false, &hubot(), TEST_NOW_MS)
        .await;
    let set = store
        .set_rule(&member, rule("Prefer files"), &hubot(), TEST_NOW_MS)
        .await;
    let revoked = store
        .revoke_rule(&member, approved.seq, &hubot(), TEST_NOW_MS)
        .await;
    let listed = store.decision_records(&member, EVERY).await?;
    let unchanged = latest(store).await?;
    let still = store
        .find_project(OWNER, &key()?.project.key)
        .await?
        .map(|project| project.agents_decide);
    store.leave(&key()?.project, STRANGER).await?;
    let gone = store.decision_records(&member, EVERY).await;

    // Assert
    assert!(refused(&switched, &Refusal::NotOwner));
    assert!(refused(&set, &Refusal::NotOwner));
    assert!(refused(&revoked, &Refusal::NotOwner));
    assert_eq!(listed, [approved]);
    assert_eq!(unchanged, before, "a refused change appends nothing");
    assert_eq!(still, Some(true));
    assert!(refused(&gone, &Refusal::ProjectNotFound));

    Ok(())
}

pub(crate) async fn a_decision_keeps_one_vector_of_its_question_which_only_a_live_one_answers(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    let first = approve(store, rule("Prefer SQLite"), 1).await?;
    let second = approve(store, rule("Prefer files"), 2).await?;
    approve(store, rule("Prefer nothing"), 3).await?;
    let before = latest(store).await?;
    let embed = |seq: u64, model: &'static str, vector: [f32; 2]| async move {
        store
            .store_decision_embedding(&key()?, seq, model, &vector)
            .await
    };

    // Act
    let stored = [
        embed(first.seq, MODEL, [1.0, 0.0]).await?,
        embed(first.seq, MODEL, [0.0, 1.0]).await?,
        embed(second.seq, "other@1", [1.0, 1.0]).await?,
        embed(99, MODEL, [1.0, 0.0]).await?,
    ];
    let vectors = store.decision_embeddings(&key()?, MODEL).await?;
    let others = store.decision_embeddings(&key()?, "other@1").await?;
    let kept = store.decision_records(&key()?, EVERY).await?;
    let unlogged = latest(store).await?;
    store
        .revoke_rule(&key()?, first.seq, &octocat(), TEST_NOW_MS + 4)
        .await?;
    let after_revoke = store.decision_embeddings(&key()?, MODEL).await?;

    // Assert
    assert_eq!(stored, [true, true, true, false]);
    assert_eq!(vectors, [(first.seq, vec![0.0, 1.0])]);
    assert_eq!(others, [(second.seq, vec![1.0, 1.0])]);
    assert!(
        kept.contains(&first),
        "a vector leaves the decision as it is"
    );
    assert_eq!(unlogged, before);
    assert_eq!(after_revoke, []);

    Ok(())
}

pub(crate) async fn a_digest_is_recorded_once_per_last_decision_and_ends_once(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    let first = DigestKey {
        through_seq: approve(store, rule("One"), 1).await?.seq,
    };
    let second = DigestKey {
        through_seq: approve(store, rule("Two"), 2).await?.seq,
    };
    let before = latest(store).await?;
    let change = |digest: DigestKey, change: NoticeChange, now_ms: u64| async move {
        store
            .change_decision_digest(&key()?, digest, change, now_ms)
            .await
    };

    // Act
    let inserted = [
        store
            .insert_decision_digest(&key()?, second, 700, 100)
            .await?,
        store
            .insert_decision_digest(&key()?, first, 900, 100)
            .await?,
        store
            .insert_decision_digest(&key()?, first, 999, 200)
            .await?,
    ];
    let unknown = store
        .insert_decision_digest(&key()?, DigestKey { through_seq: 99 }, 1, 1)
        .await;
    let recorded = store.decision_digests(&key()?).await?;
    let changed = [
        change(second, NoticeChange::Retry { due_at_ms: 800 }, 700).await?,
        change(
            second,
            NoticeChange::End(NoticeEnding::Answered(NoticeOutcome::OptedOut)),
            800,
        )
        .await?,
        change(second, NoticeChange::Defer { due_at_ms: 900 }, 900).await?,
        change(
            DigestKey { through_seq: 99 },
            NoticeChange::End(NoticeEnding::Failed),
            900,
        )
        .await?,
    ];
    let ended = store.decision_digests(&key()?).await?;

    // Assert
    assert_eq!(inserted, [true, true, false]);
    assert!(
        matches!(&unknown, Err(SyncError::Refused(Refusal::Invalid(why)))
            if why.starts_with("through_seq must name")),
        "{unknown:?}"
    );
    assert_eq!(
        recorded,
        [Notice::new(first, 900, 100), Notice::new(second, 700, 100)]
    );
    assert_eq!(changed, [true, true, false, false]);
    assert_eq!(
        ended,
        [
            Notice::new(first, 900, 100),
            Notice {
                attempts: 2,
                due_at_ms: 800,
                outcome: Some(NoticeOutcome::OptedOut),
                status: NoticeStatus::Skipped,
                updated_at_ms: 800,
                ..Notice::new(second, 700, 100)
            }
        ]
    );
    assert_eq!(latest(store).await?, before, "a digest appends no event");

    Ok(())
}

pub(crate) async fn due_digests_are_the_pending_ones_by_due_time_across_projects(
    store: &dyn Store,
) -> TestResult {
    // Arrange: `abacus` sorts before the project of `key`.
    seed(store).await?;
    let other = owned("abacus", OWNER)?;
    store
        .create_project(project("abacus")?, Seed::default())
        .await?;
    store
        .create_milestone(&other, new_milestone("Ship")?)
        .await?;
    let mut digests = Vec::new();
    for (access, due_at_ms) in [
        (key()?, 700),
        (other, 700),
        (key()?, 600),
        (key()?, 800),
        (key()?, 500),
    ] {
        let seq = store
            .set_rule(&access, rule("One"), &octocat(), TEST_NOW_MS)
            .await?
            .seq;
        let digest = DigestKey { through_seq: seq };
        store
            .insert_decision_digest(&access, digest, due_at_ms, 100)
            .await?;
        digests.push((access.project, digest));
    }
    store
        .change_decision_digest(
            &key()?,
            digests[4].1,
            NoticeChange::End(NoticeEnding::Obsolete),
            500,
        )
        .await?;
    let due = |now_ms: u64, limit: usize| async move {
        let due = store.due_decision_digests(now_ms, limit).await?;

        TestResult::Ok(
            due.into_iter()
                .map(|due| (due.project, due.notice.key))
                .collect::<Vec<_>>(),
        )
    };

    // Act
    let at_700 = due(700, 10).await?;
    let first = due(700, 1).await?;

    // Assert
    assert_eq!(
        at_700,
        [digests[2].clone(), digests[1].clone(), digests[0].clone()]
    );
    assert_eq!(first, [digests[2].clone()]);

    Ok(())
}

pub(crate) async fn recorded_decisions_do_not_exist_for_an_account_that_is_no_member(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    create_tasks(store, &["One"]).await?;
    let stranger = ProjectAccess {
        member: STRANGER,
        project: key()?.project,
    };
    let digest = DigestKey { through_seq: 1 };

    // Act
    let outcomes = [
        store
            .set_agents_decide(&stranger, false, &hubot(), 1)
            .await
            .err(),
        store
            .record_agent_decision(
                &stranger,
                1,
                SecretHash::of("clm_1"),
                choosing("SQLite", own()),
                &hubot(),
                1,
            )
            .await
            .err(),
        store.decision_records(&stranger, EVERY).await.err(),
        store
            .set_rule(&stranger, rule("One"), &hubot(), 1)
            .await
            .err(),
        store.revoke_rule(&stranger, 1, &hubot(), 1).await.err(),
        store
            .store_decision_embedding(&stranger, 1, MODEL, &[1.0])
            .await
            .err(),
        store.decision_embeddings(&stranger, MODEL).await.err(),
        store
            .insert_decision_digest(&stranger, digest, 1, 1)
            .await
            .err(),
        store.decision_digests(&stranger).await.err(),
        store
            .change_decision_digest(
                &stranger,
                digest,
                NoticeChange::End(NoticeEnding::Failed),
                1,
            )
            .await
            .err(),
    ];
    let missing = store
        .record_agent_decision(
            &key()?,
            9,
            SecretHash::of("clm_9"),
            choosing("SQLite", own()),
            &octocat(),
            1,
        )
        .await;

    // Assert
    for outcome in outcomes {
        assert!(
            matches!(outcome, Some(SyncError::Refused(Refusal::ProjectNotFound))),
            "{outcome:?}"
        );
    }
    assert!(refused(&missing, &Refusal::TaskNotFound(9)));

    Ok(())
}
