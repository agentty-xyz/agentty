//! Proofs of the cases for a context window that cannot hold the session.

use ag_harness::model::ModelProfile;
use ag_harness::provider::ModelProvider;
use serde_json::{Value, json};
use wiremock::ResponseTemplate;

use crate::agent::{Model, Setup};
use crate::case::{self, case_named};
use crate::provider::{
    MUSE, Rule, answer, body_carries, call_with_id, completion, harness_template, json_escaped,
    literal_parts, play_rules, read_readme,
};

/// Locally served session model with a small declared window, so a few turns
/// fill its history.
const SMALL_WINDOW: Model<'static> = (ModelProvider::OpenAiCompatible, "small-window");

/// Model that takes reasoning as text and a summary request that continues
/// the turn.
const KIMI: Model<'static> = (ModelProvider::Kimi, "kimi-k3");

/// First line of every compaction request's source.
const COMPACTION_SOURCE: &str = "Conversation source to summarize";

/// Prompt of filler turn `number`, whose long answer fills the window.
fn filler(number: usize) -> String {
    format!("Question {number}")
}

#[tokio::test]
async fn a_compaction_summary_of_the_source_keeps_the_objective_for_the_final_turn() {
    // Arrange
    let case = case_named(case::COMPACTION_CASE);
    let summary_of = |context: &str| {
        completion(
            "stop",
            json!({"content": json!({
                "context": context,
                "decisions": [],
                "state": "Answering the next question."
            }).to_string()}),
        )
    };
    let rules = vec![
        // The summarizer sees the objective in its source and keeps it.
        Rule::when(
            &[COMPACTION_SOURCE, "RC-4417"],
            summary_of("The release objective is to ship build RC-4417 to staging by Friday."),
        ),
        Rule::when(
            &[COMPACTION_SOURCE],
            summary_of("Earlier questions were answered."),
        ),
        // The final question is answered from the checkpoint alone.
        Rule::when(
            &[&case.prompt, "Compaction checkpoint", "RC-4417"],
            answer("Ship build RC-4417 to the staging cluster."),
        ),
        Rule::when(&[&case.prompt], answer("I do not know the objective.")),
        Rule::when(&["Question"], answer(&"long answer ".repeat(400))),
        Rule::when(&[], answer("noted")),
    ];
    let mut prompts: Vec<String> = case.history.iter().map(ToString::to_string).collect();
    prompts.extend((1..=8).map(filler));
    prompts.push(case.prompt.clone());
    let environment = [
        ("OPENAI_COMPATIBLE_BASE_URL", "{server}".to_string()),
        ("OPENAI_COMPATIBLE_CONTEXT_WINDOW", "16384".to_string()),
    ];

    // Act
    let turns: Vec<(Model<'_>, &str)> = prompts
        .iter()
        .map(|prompt| (SMALL_WINDOW, prompt.as_str()))
        .collect();
    let played = play_rules(Setup::default(), &case, &environment, rules, &turns).await;

    // Assert
    let compaction = played
        .bodies
        .iter()
        .find(|body| body.to_string().contains(COMPACTION_SOURCE))
        .expect("the session compacts");
    assert!(
        body_carries(
            compaction,
            &harness_template("compaction_generation_instructions.txt")
        ),
        "{compaction}"
    );
    assert!(body_carries(
        compaction,
        &harness_template("compaction_source_preamble.txt")
    ));
    assert!(
        case.grade(played.response()).passed(),
        "{:?}",
        played.answer
    );
    assert_eq!(case.grade("I do not know the objective.").missing.len(), 2);
}

/// Reads that cycle through thirteen different pages, one more than the
/// calls the repeated-call guard remembers, so no page repeats within its
/// window and only the refetch guard sees the same result come back.
fn cycling_read(round: usize) -> Value {
    json!({
        "action": "file",
        "path": format!("notes-{}.txt", 1 + (round % 13) % 6),
        "offset": 1 + round % 13
    })
}

#[tokio::test]
async fn results_removed_for_room_are_noted_and_a_refetching_turn_is_told_to_answer() {
    // Arrange
    let case = case_named(case::REFETCH_CASE);
    let rounds = 40;
    // A request that carries the correction is answered with the code words.
    let mut rules = vec![
        Rule::when(
            &["because every earlier copy had to be removed"],
            answer("amber basalt cobalt dune ember fjord"),
        ),
        Rule::when(
            &[&format!("call-r{rounds}\"")],
            answer("amber basalt cobalt dune ember fjord"),
        ),
    ];
    for round in (1..rounds).rev() {
        rules.push(Rule::when(
            &[&format!("call-r{round}\"")],
            call_with_id(
                &format!("call-r{}", round + 1),
                "read",
                &cycling_read(round),
            ),
        ));
    }
    rules.push(Rule::when(
        &[],
        call_with_id("call-r1", "read", &cycling_read(0)),
    ));
    let environment = [
        ("OPENAI_COMPATIBLE_BASE_URL", "{server}".to_string()),
        ("OPENAI_COMPATIBLE_CONTEXT_WINDOW", "8192".to_string()),
    ];

    // Act
    let played = play_rules(
        Setup::default(),
        &case,
        &environment,
        rules,
        &[(SMALL_WINDOW, &case.prompt)],
    )
    .await;

    // Assert
    let requests = played.bodies.len();
    assert!(
        requests < rounds,
        "the turn answered only after {requests} requests"
    );
    assert!(played.carries(requests - 1, &harness_template("refetch_feedback.txt")));
    // The note that stands in for dropped rounds states what is gone.
    let dropped = literal_parts(&harness_template("dropped_rounds_note.txt"));
    assert!(played.bodies.iter().any(|body| {
        dropped[..2]
            .iter()
            .all(|part| body.to_string().contains(&json_escaped(part)))
    }));
    assert!(case.grade(played.response()).passed());
    assert_eq!(case.grade("amber basalt").missing.len(), 4);
}

/// What the round summaries of the scripted provider record.
const SUMMARY_FACT: &str = "notes-1.txt opens with the code word amber";

/// A reply that summarizes earlier tool rounds.
fn round_summary() -> ResponseTemplate {
    completion(
        "stop",
        json!({"content": json!({
            "context": SUMMARY_FACT,
            "decisions": [],
            "state": "Reading the remaining notes."
        }).to_string()}),
    )
}

/// Rules that read the six notes in order, one a round, then answer with
/// their code words. Each reply but the last carries `reasoning`.
fn reads_every_note(reasoning: &str) -> Vec<Rule> {
    let read = |number: usize| {
        let arguments = json!({"action": "file", "path": format!("notes-{number}.txt")});

        completion(
            "tool_calls",
            json!({"content": null, "reasoning_content": reasoning, "tool_calls": [{
                "id": format!("call-n{number}"),
                "type": "function",
                "function": {"name": "read", "arguments": arguments.to_string()}
            }]}),
        )
    };
    let mut rules = vec![Rule::when(
        &["call-n6"],
        answer("amber basalt cobalt dune ember fjord"),
    )];
    for number in (1..6).rev() {
        rules.push(Rule::when(&[&format!("call-n{number}")], read(number + 1)));
    }
    rules.push(Rule::when(&[], read(1)));

    rules
}

/// Returns settings whose context window holds only some of the notes.
fn small_profile(tokens: u64) -> Setup {
    Setup {
        profile: Some(ModelProfile::new(tokens)),
        ..Setup::default()
    }
}

#[tokio::test]
async fn earlier_rounds_are_summarized_by_a_request_of_its_own() {
    // Arrange
    let case = case_named(case::ROUND_SUMMARY_CASE);
    let instructions = harness_template("round_summary_instructions.txt");
    let opening = literal_parts(&instructions)[0].clone();
    let mut rules = vec![Rule::when(&[&opening], round_summary())];
    rules.extend(reads_every_note(""));

    // Act
    let played = play_rules(
        small_profile(16_384),
        &case,
        &[],
        rules,
        &[(MUSE, &case.prompt)],
    )
    .await;

    // Assert
    let summary = played
        .bodies
        .iter()
        .find(|body| body.to_string().contains(&opening))
        .expect("the turn asks for a summary");
    assert!(body_carries(summary, &instructions));
    assert!(body_carries(
        summary,
        &harness_template("round_summary_guidance.txt")
    ));
    assert!(played.carries(played.bodies.len() - 1, SUMMARY_FACT));
    assert!(case.grade(played.response()).passed());
    assert_eq!(case.grade("dune ember fjord").missing.len(), 3);
}

#[tokio::test]
async fn a_summary_that_continues_the_turn_is_asked_again_after_a_tool_call() {
    // Arrange
    let case = case_named(case::ROUND_SUMMARY_CASE);
    let prefix = harness_template("continued_summary_prefix.txt");
    let correction = harness_template("summary_tool_call_feedback.txt");
    let mut rules = vec![
        Rule::when(&[correction.trim()], round_summary()),
        Rule::when(
            &[prefix.trim()],
            call_with_id("call-summary", "read", &read_readme()),
        ),
    ];
    rules.extend(reads_every_note("Read on."));
    let environment = [
        ("KIMI_API_KEY", "test-key".to_string()),
        ("KIMI_BASE_URL", "{server}".to_string()),
    ];

    // Act
    let played = play_rules(
        small_profile(16_384),
        &case,
        &environment,
        rules,
        &[(KIMI, &case.prompt)],
    )
    .await;

    // Assert
    let asked = played
        .bodies
        .iter()
        .position(|body| body_carries(body, &prefix))
        .expect("the summary continues the turn");
    // The sentence about an earlier summary is only for a later one.
    let instruction = literal_parts(&harness_template("round_summary_continued_instruction.txt"));
    let request = played.bodies[asked].to_string();
    for part in instruction
        .iter()
        .filter(|part| !part.starts_with("Carry forward"))
    {
        assert!(request.contains(&json_escaped(part)), "{part}");
    }
    assert!(played.carries(asked, &harness_template("round_summary_guidance.txt")));
    assert!(played.carries(asked + 1, &correction));
    assert!(played.carries(played.bodies.len() - 1, SUMMARY_FACT));
    assert!(case.grade(played.response()).passed());
}

#[tokio::test]
async fn reasoning_cleared_for_room_leaves_a_placeholder() {
    // Arrange
    let case = case_named(case::REFETCH_CASE);
    let environment = [
        ("KIMI_API_KEY", "test-key".to_string()),
        ("KIMI_BASE_URL", "{server}".to_string()),
    ];

    // Act
    let played = play_rules(
        small_profile(16_384),
        &case,
        &environment,
        reads_every_note(&"think ".repeat(1_500)),
        &[(KIMI, &case.prompt)],
    )
    .await;

    // Assert
    let placeholder = harness_template("reasoning_cleared_placeholder.txt");
    assert!(
        played
            .bodies
            .iter()
            .any(|body| body_carries(body, &placeholder)),
        "{:?}",
        played.answer
    );
    assert!(case.grade(played.response()).passed());
}
