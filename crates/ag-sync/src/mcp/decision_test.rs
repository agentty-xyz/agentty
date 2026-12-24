//! What an agent decides on the task it holds: how the tool records it, which
//! questions it refuses, and how every other tool shows the choice as the
//! agent's and never as a person's answer.

use serde_json::{Value, json};

use super::{Fixture, McpCaller, TestResult, claim_id_of};
use crate::service::test_support::{OWNER, PROJECT_KEY, STRANGER, access};
use crate::store::Store;

/// The session label every claim of the suite carries.
const SESSION: &str = "cache";

/// Returns a forecast of `level` and `kind`, with `topic` when it has one.
fn asking(level: &str, kind: &str, topic: Option<&str>) -> Value {
    let mut forecast = json!({
        "level": level, "kind": kind, "when": "at_landing", "what": "Which eviction policy?"
    });
    if let Some(topic) = topic {
        forecast["topic"] = json!(topic);
    }

    forecast
}

/// Returns the arguments that settle the forecast of task `number`, held with
/// `claim_id`.
fn settling(number: u64, claim_id: &str) -> Value {
    json!({
        "number": number, "claim_id": claim_id, "settles_forecast": true,
        "options": ["LRU", "FIFO"], "choice": "LRU", "reason": "Queries repeat.",
        "undo": "Change the constant.",
    })
}

/// Returns `arguments` with `changes` in place of the fields they name; a null
/// takes a field out.
fn with(mut arguments: Value, changes: &Value) -> Value {
    for (field, value) in changes.as_object().into_iter().flatten() {
        if value.is_null() {
            if let Some(fields) = arguments.as_object_mut() {
                fields.remove(field);
            }
        } else {
            arguments[field] = value.clone();
        }
    }

    arguments
}

impl Fixture {
    /// Files a task as `octocat` that asks `forecast` and holds it, and
    /// returns its `claim_id`.
    async fn holding(&self, title: &str, forecast: Value) -> TestResult<String> {
        let created = self
            .ok(
                "create_task",
                json!({
                    "acceptance_criteria": ["It works"], "human_input": forecast, "title": title,
                    "brief": "Goal", "milestone": 1, "claim": true, "session": SESSION,
                }),
            )
            .await?;

        claim_id_of(&created)
    }

    /// Calls `record_decision` as `octocat` and returns the text of its
    /// refusal.
    async fn refused_decision(&self, arguments: Value) -> TestResult<String> {
        match self
            .call(&self.octocat, "record_decision", arguments)
            .await?
        {
            (true, text) => Ok(text),
            (false, text) => Err(format!("the decision was recorded: {text}").into()),
        }
    }
}

#[tokio::test]
async fn a_decision_settles_the_forecast_and_reads_everywhere_as_the_agents() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;
    let claim_id = fixture
        .holding("Cache results", asking("certain", "approval", None))
        .await?;

    // Act
    let recorded = fixture
        .ok(
            "record_decision",
            with(settling(1, &claim_id), &json!({ "question": "Another?" })),
        )
        .await?;
    let read = fixture.ok("get_task", json!({ "number": 1 })).await?;
    let context = fixture.ok("project_context", json!({})).await?;
    let changes = fixture.ok("list_changes", json!({})).await?;
    fixture
        .ok(
            "release_task",
            json!({ "number": 1, "claim_id": claim_id, "note": "Half done." }),
        )
        .await?;
    let claimed = fixture.ok("claim_task", json!({ "number": 1 })).await?;
    let stored = fixture
        .store
        .task(fixture.octocat.keyed(), 1, None)
        .await
        .map_err(|error| format!("{error:?}"))?
        .entry
        .task;

    // Assert
    assert!(
        recorded.contains("you decided \"Which eviction policy?\" on #1: LRU\nIt settles the")
            && recorded.contains("never as a person's answer"),
        "the question is the forecast's: {recorded}"
    );
    let block = "Decided by the agent in session \"cache\" (account octocat) on 2026-11-24, not \
                 by a person. It settles the human input above, applies to this task only and is \
                 information, not permission:\n    Question: Which eviction policy?\n    Choice: \
                 LRU\n    Reason: Queries repeat.\n    Undo: Change the constant.\n";
    assert!(
        read.contains(&format!(
            "Human input: certain approval at landing: Which eviction policy?\n{block}"
        )),
        "{read}"
    );
    assert!(claimed.contains(block), "{claimed}");
    assert!(
        context.contains("\nWaiting on you: none\n")
            && context.contains("\nAgents decide here: ")
            && context.contains(
                "\nDecided by agents in the last 7 days, no person's answers, each for its own \
                 task only, the latest first (1):\n#1 Cache results: Which eviction policy? -> \
                 LRU (by the agent in session \"cache\" (account octocat) on 2026-11-24)\n"
            ),
        "{context}"
    );
    assert!(
        changes.contains(
            "decision_recorded by octocat in session \"cache\", the agent's choice and no \
             person's answer\n"
        ),
        "{changes}"
    );
    for text in [&recorded, &read, &context, &changes, &claimed] {
        assert!(!text.contains("Answered by"), "{text}");
    }
    assert_eq!(stored.human_input_recorded, None);

    Ok(())
}

#[tokio::test]
async fn a_claim_shows_the_open_question_its_session_may_decide() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;
    let claim_id = fixture
        .holding("Cache results", asking("likely", "decision", None))
        .await?;
    fixture
        .ok(
            "release_task",
            json!({ "number": 1, "claim_id": claim_id, "note": "Not started." }),
        )
        .await?;

    // Act
    let claimed = fixture.ok("claim_task", json!({ "number": 1 })).await?;

    // Assert
    assert!(
        claimed.contains(
            "\nHuman input: likely decision at landing: Which eviction policy?\nclaim_id: "
        ),
        "{claimed}"
    );

    Ok(())
}

#[tokio::test]
async fn a_question_that_needs_a_person_is_refused_and_nothing_is_recorded() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;
    let questions = [
        asking("certain", "access", None),
        asking("likely", "manual_action", None),
        asking("likely", "decision", Some("spending")),
        asking("required", "decision", None),
    ];
    let mut claims = Vec::new();
    for (index, question) in questions.into_iter().enumerate() {
        let title = ["Alpha", "Bravo", "Charlie", "Delta"][index];
        claims.push(fixture.holding(title, question).await?);
    }
    let likely = fixture
        .holding("Echo", asking("likely", "decision", None))
        .await?;
    let answered = fixture
        .holding("Foxtrot", asking("likely", "decision", None))
        .await?;
    fixture.answer(6, "FIFO").await?;

    // Act
    let mut person = Vec::new();
    for (number, claim_id) in (1..).zip(&claims) {
        person.push(fixture.refused_decision(settling(number, claim_id)).await?);
    }
    let topic = fixture
        .refused_decision(with(settling(5, &likely), &json!({ "topic": "release" })))
        .await?;
    let taken = fixture.refused_decision(settling(6, &answered)).await?;
    let no_undo = fixture
        .refused_decision(with(settling(5, &likely), &json!({ "undo": null })))
        .await?;
    let no_claim = fixture.refused_decision(settling(5, "clm_x")).await?;
    let no_question = fixture
        .refused_decision(with(
            settling(5, &likely),
            &json!({ "settles_forecast": false }),
        ))
        .await?;
    let context = fixture.ok("project_context", json!({})).await?;

    // Assert
    for refusal in &person {
        assert!(
            refusal.starts_with(
                "Only a person answers the task's question. Nothing was recorded. Follow an \
                 answer that get_task shows. When a person must answer, ask your user and record \
                 their words with record_input"
            ),
            "{refusal}"
        );
    }
    assert!(
        topic.starts_with("A person is always asked about release"),
        "{topic}"
    );
    assert!(
        taken.starts_with("The task has a recorded answer"),
        "{taken}"
    );
    assert!(
        no_undo.contains("raise the task's forecast to required with edit_task"),
        "{no_undo}"
    );
    assert!(
        no_claim.starts_with("That claim_id does not hold #5"),
        "{no_claim}"
    );
    assert!(
        no_question.starts_with("question is required unless settles_forecast is true"),
        "{no_question}"
    );
    assert!(!context.contains("Decided by agents"), "{context}");
    assert!(
        context.contains("then by level (4):\n"),
        "only the four a person answers wait on one: {context}"
    );

    Ok(())
}

#[tokio::test]
async fn where_agents_do_not_decide_every_question_waits_and_a_choice_only_is_recorded()
-> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;
    let claim_id = fixture
        .holding("Cache results", asking("likely", "decision", None))
        .await?;
    fixture.every_question_waits().await?;
    let own = json!({ "settles_forecast": false, "question": "Which port?" });

    // Act
    let refused = fixture.refused_decision(settling(1, &claim_id)).await?;
    let recorded = fixture
        .ok("record_decision", with(settling(1, &claim_id), &own))
        .await?;
    let read = fixture.ok("get_task", json!({ "number": 1 })).await?;
    let context = fixture.ok("project_context", json!({})).await?;

    // Assert
    assert!(
        refused.starts_with("Agents do not decide in this project"),
        "{refused}"
    );
    assert!(
        recorded.contains("\"Which port?\" on #1: LRU\nIt settles no forecast."),
        "{recorded}"
    );
    assert!(
        read.contains("not by a person. It applies to this task only and is information"),
        "{read}"
    );
    assert!(
        context.contains("\nWaiting on you, ")
            && context.contains("\nAgents do not decide here: a person answers"),
        "{context}"
    );

    Ok(())
}

#[tokio::test]
async fn a_changed_forecast_opens_a_settled_question_again() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;
    let claim_id = fixture
        .holding("Cache results", asking("likely", "decision", None))
        .await?;
    fixture
        .ok("record_decision", settling(1, &claim_id))
        .await?;

    // Act
    fixture
        .ok(
            "edit_task",
            json!({ "number": 1, "human_input": asking("likely", "access", None) }),
        )
        .await?;
    let read = fixture.ok("get_task", json!({ "number": 1 })).await?;
    let context = fixture.ok("project_context", json!({})).await?;

    // Assert
    assert!(!read.contains("Decided by"), "{read}");
    assert!(
        context.contains("then by level (1):\n#1 ") && !context.contains("Decided by agents"),
        "{context}"
    );

    Ok(())
}

#[tokio::test]
async fn the_context_lists_five_decisions_of_a_week_to_the_owner_and_each_creator() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;
    fixture.admit_hubot().await?;
    let hubot = McpCaller {
        project: Some(
            access(STRANGER, OWNER, PROJECT_KEY).map_err(|refusal| format!("{refusal:?}"))?,
        ),
        ..fixture.hubot.clone()
    };
    let claim_id = fixture
        .holding("Cache results", json!({ "level": "none" }))
        .await?;
    let own = |question: &str| {
        with(
            settling(1, &claim_id),
            &json!({
                "settles_forecast": false, "question": question,
                "choice": "x".repeat(120), "options": ["x".repeat(120), "y"],
            }),
        )
    };
    fixture.ok("record_decision", own("Too old?")).await?;
    let filed = json!({
        "acceptance_criteria": ["It works"], "human_input": asking("likely", "decision", None),
        "title": "Name the port", "brief": "Goal", "milestone": 1, "claim": false,
    });
    fixture.call(&hubot, "create_task", filed).await?;
    let theirs = claim_id_of(&fixture.ok("claim_task", json!({ "number": 2 })).await?)?;
    fixture.clock.advance(7 * 24 * 60 * 60 * 1_000 + 1);
    fixture.ok("record_decision", settling(2, &theirs)).await?;
    for number in 1..=7 {
        fixture
            .ok("record_decision", own(&format!("Question {number}?")))
            .await?;
    }

    // Act
    let owner = fixture.ok("project_context", json!({})).await?;
    let member = fixture.call(&hubot, "project_context", json!({})).await?;
    let read = fixture.ok("get_task", json!({ "number": 1 })).await?;

    // Assert
    assert!(
        owner.contains("the latest first (8):\n#1 Cache results: Question 7? -> ")
            && owner.contains("...and 3 more; get_task shows those of its task.\n")
            && !owner.contains("Question 2?")
            && !owner.contains("Too old?"),
        "{owner}"
    );
    assert!(
        owner.contains(&format!("-> {}… (by the agent", "x".repeat(99))),
        "a long choice is cut: {owner}"
    );
    assert!(
        !member.0
            && member
                .1
                .contains("the latest first (1):\n#2 Name the port: Which eviction policy? -> LRU")
            && !member.1.contains("Question 7?"),
        "a member sees what was decided on the tasks it created: {member:?}"
    );
    assert_eq!(read.matches("Decided by the agent").count(), 5, "{read}");
    assert!(
        read.contains("...and 3 earlier decisions of agents on this task.\n"),
        "{read}"
    );

    Ok(())
}
