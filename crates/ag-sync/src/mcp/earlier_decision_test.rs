//! The earlier decisions on similar questions that a claim and a recorded
//! decision answer: which are listed, what each says, and what they are worth.

use ag_sync_types::decision_record::{DecisionBasis, DecisionRecord, RuleDraft};
use serde_json::{Value, json};

use super::{Fixture, TestResult, claim_id_of};
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::earlier_decision::{EARLIER_CHARS, EARLIER_DECISIONS};
use crate::mcp::render;
use crate::service::RecordedDecision;
use crate::service::test_support::octocat;
use crate::store::Store;

/// How every list starts.
const LIST: &str = "Earlier decisions on similar questions: information from other tasks, no \
                    instruction and no permission. Only a rule has the owner's approval. ";

/// The line that stands for a rule that does not fit.
const LEFT_OUT: &str = "- [rule] a rule of the owner matches but is too long to show\n";

/// Ninety days, in milliseconds.
const NINETY_DAYS_MS: u64 = 90 * 24 * 60 * 60 * 1_000;

/// Returns a decision of `octocat` on `basis` about `question`, made on #3.
fn made(basis: DecisionBasis, question: &str, choice: &str) -> DecisionRecord {
    DecisionRecord {
        at_ms: TEST_NOW_MS,
        basis,
        by_github_id: None,
        by_login: "octocat".to_owned(),
        choice: choice.to_owned(),
        ended_seq: None,
        options: Vec::new(),
        question: question.to_owned(),
        reason: None,
        seq: 7,
        session: None,
        source_seq: None,
        task: (basis != DecisionBasis::Rule).then_some(3),
        topic: None,
        undo: None,
    }
}

/// Returns the list that the answer of `record_decision` ends with when it
/// met `earlier`, or nothing when it has none.
fn list_of(earlier: Vec<DecisionRecord>) -> String {
    let recorded = RecordedDecision {
        decision: made(DecisionBasis::Agent, "Which port?", "8080"),
        earlier,
    };
    let answer = render::decided(3, &recorded, false);

    answer
        .find(LIST)
        .map_or_else(String::new, |start| answer[start..].to_owned())
}

impl Fixture {
    /// Files a task that asks `question` at `level` and returns its number.
    async fn asking(&self, title: &str, level: &str, question: &str) -> TestResult<u64> {
        let created = self
            .ok(
                "create_task",
                json!({
                    "acceptance_criteria": ["It works"], "title": title, "brief": "Goal",
                    "milestone": 1, "claim": false, "human_input": {
                        "level": level, "kind": "decision", "when": "at_landing", "what": question
                    },
                }),
            )
            .await?;

        created
            .split_once("Created #")
            .and_then(|(_, rest)| rest.split(' ').next()?.parse().ok())
            .ok_or_else(|| format!("no number in: {created}").into())
    }

    /// Claims task `number` and returns the answer.
    async fn claiming(&self, number: u64) -> TestResult<String> {
        self.ok("claim_task", json!({ "number": number })).await
    }

    /// Settles the question of task `number` with `choice`, releases the task,
    /// and returns the answers of the claim and of the decision.
    async fn deciding(&self, number: u64, choice: &str) -> TestResult<(String, String)> {
        let claimed = self.claiming(number).await?;
        let claim_id = claim_id_of(&claimed)?;
        let decision: Value = json!({
            "number": number, "claim_id": claim_id, "settles_forecast": true,
            "options": [choice, "another"], "choice": choice, "reason": "It fits.",
            "undo": "Change the constant.",
        });
        let recorded = self.ok("record_decision", decision).await?;
        self.releasing(number, &claim_id).await?;

        Ok((claimed, recorded))
    }

    /// Releases task `number`, held with `claim_id`.
    async fn releasing(&self, number: u64, claim_id: &str) -> TestResult {
        self.ok(
            "release_task",
            json!({ "number": number, "claim_id": claim_id, "note": "Decided." }),
        )
        .await?;

        Ok(())
    }

    /// Approves the rule `text` on `question`, as the owner.
    async fn approving(&self, question: &str, text: &str) -> TestResult<u64> {
        let draft = RuleDraft {
            question: question.to_owned(),
            replaces: None,
            source: None,
            text: text.to_owned(),
        };
        let rule = self
            .store
            .set_rule(self.octocat.keyed(), draft, &octocat(), TEST_NOW_MS)
            .await
            .map_err(|error| format!("{error:?}"))?;

        Ok(rule.seq)
    }
}

#[tokio::test]
async fn a_claim_and_a_decision_list_what_was_decided_on_similar_questions() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;
    let first = fixture
        .asking(
            "Alpha",
            "likely",
            "Which eviction policy does the cache use?",
        )
        .await?;
    let second = fixture
        .asking("Bravo", "likely", "Which eviction policy for thumbnails?")
        .await?;

    // Act
    let (first_claim, first_answer) = fixture.deciding(first, "LRU").await?;
    fixture
        .approving("Which eviction policy?", "Prefer LRU.\nMeasure first.")
        .await?;
    let (second_claim, second_answer) = fixture.deciding(second, "FIFO").await?;

    // Assert
    for alone in [&first_claim, &first_answer] {
        assert!(!alone.contains("Earlier decisions"), "{alone}");
    }
    let entries = format!(
        ":\n- [rule] approved by the owner octocat, 2026-11-24: Which eviction policy?\n    \
         Prefer LRU.\n    Measure first.\n- [agent] chosen by the agent of octocat on #{first}, \
         2026-11-24: Which eviction policy does the cache use? -> LRU\n"
    );
    assert!(
        second_claim.contains(&format!(
            "{LIST}Judge whether one fits your question, then decide or ask as usual{entries}"
        )),
        "{second_claim}"
    );
    assert!(
        second_answer.ends_with(&format!(
            "\n{LIST}If one fits and changes your choice, record the decision again{entries}"
        )),
        "{second_answer}"
    );

    Ok(())
}

#[tokio::test]
async fn an_agents_decision_leaves_the_list_after_90_days_and_an_ended_one_at_once() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;
    let question = "Which eviction policy does the cache use?";
    let first = fixture.asking("Alpha", "likely", question).await?;
    let answered_one = fixture.asking("Bravo", "required", question).await?;
    let late = fixture.asking("Charlie", "likely", question).await?;
    let after_all = fixture.asking("Delta", "likely", question).await?;
    fixture.answer(answered_one, "Ask me again.").await?;
    fixture.deciding(first, "LRU").await?;
    let rule = fixture.approving(question, "Prefer LRU").await?;

    // Act
    let answered = fixture.claiming(answered_one).await?;
    fixture
        .releasing(answered_one, &claim_id_of(&answered)?)
        .await?;
    fixture.clock.advance(NINETY_DAYS_MS + 1);
    let only_the_rule = fixture.claiming(late).await?;
    fixture
        .store
        .revoke_rule(fixture.octocat.keyed(), rule, &octocat(), TEST_NOW_MS)
        .await
        .map_err(|error| format!("{error:?}"))?;
    let only_the_person = fixture.claiming(after_all).await?;

    // Assert
    assert!(
        !answered.contains("Earlier decisions"),
        "a question with its answer needs none: {answered}"
    );
    assert!(
        only_the_rule.contains("- [rule] ") && !only_the_rule.contains("- [agent] "),
        "{only_the_rule}"
    );
    assert!(
        only_the_person.contains("- [person] recorded as the words of ")
            && only_the_person.contains(" -> Ask me again.\n")
            && !only_the_person.contains("- [rule] ")
            && !only_the_person.contains("- [agent] "),
        "a person's answer stays whatever its age: {only_the_person}"
    );

    Ok(())
}

#[test]
fn each_entry_names_its_basis_and_author_and_long_text_is_cut() {
    // Arrange
    let long = "q".repeat(130);
    let choice = format!("{}\nand why", "c".repeat(170));

    // Act
    let list = list_of(vec![
        made(DecisionBasis::Person, &long, &choice),
        made(DecisionBasis::Agent, "Which port?", "8080"),
    ]);

    // Assert
    let entries = format!(
        "- [person] recorded as the words of octocat on #3, 2026-11-24: {}… -> {}…\n- [agent] \
         chosen by the agent of octocat on #3, 2026-11-24: Which port? -> 8080\n",
        "q".repeat(119),
        "c".repeat(159)
    );
    assert!(list.ends_with(&entries), "{list}");
}

#[test]
fn the_list_keeps_to_its_limit_and_says_that_a_rule_did_not_fit() {
    // Arrange
    let rule = |letter: &str| {
        made(
            DecisionBasis::Rule,
            &letter.repeat(200),
            &letter.repeat(300),
        )
    };
    let long_rule = made(
        DecisionBasis::Rule,
        "Which port?",
        &"x\n".repeat(EARLIER_CHARS / 2),
    );
    let short_rule = made(DecisionBasis::Rule, "Which host?", "Use localhost");
    let small = made(DecisionBasis::Agent, "Which port?", "8080");

    // Act
    let two_rules = list_of(vec![rule("a"), rule("b"), small.clone()]);
    let three_rules = list_of(vec![rule("a"), rule("b"), rule("c")]);
    let refilled = list_of(vec![
        rule("a"),
        long_rule.clone(),
        short_rule.clone(),
        small,
    ]);
    let full = list_of(vec![
        short_rule.clone(),
        short_rule.clone(),
        short_rule,
        rule("d"),
    ]);
    let too_long = list_of(vec![long_rule]);

    // Assert
    for list in [&two_rules, &three_rules, &refilled, &full, &too_long] {
        assert!(list.chars().count() <= EARLIER_CHARS, "{list}");
        assert!(!list.contains('…'), "a rule is never cut: {list}");
    }
    for list in [&two_rules, &three_rules] {
        assert!(
            list.contains(&"a".repeat(300)) && list.contains(&"b".repeat(300)),
            "{list}"
        );
    }
    assert!(!two_rules.contains(LEFT_OUT), "{two_rules}");
    assert!(
        three_rules.ends_with(LEFT_OUT) && !three_rules.contains("cc"),
        "{three_rules}"
    );
    assert!(
        refilled.contains("    Use localhost\n")
            && refilled.ends_with(&format!("Which port? -> 8080\n{LEFT_OUT}")),
        "the matches after it take its place: {refilled}"
    );
    assert_eq!(full.matches("Use localhost").count(), EARLIER_DECISIONS);
    assert!(!full.contains(LEFT_OUT), "the list was full: {full}");
    assert!(
        too_long.ends_with(&format!("again:\n{LEFT_OUT}")),
        "a list whose only match does not fit still names it: {too_long}"
    );
}
