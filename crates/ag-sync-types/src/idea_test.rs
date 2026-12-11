use serde_json::json;

use crate::idea::{Idea, IdeaState, clean_text, limit_message};
use crate::limit::IDEA_TEXT_MAX_CHARS;
use crate::model::TaskKind;
use crate::proposal::{Proposal, ProposedMilestone, ProposedTask};

fn submitted() -> Idea {
    Idea {
        failure: None,
        id: "idea-1".to_owned(),
        project: "acme".to_owned(),
        proposal: None,
        state: IdeaState::Submitted,
        submitted_at_ms: 1_000,
        submitter: "octocat".to_owned(),
        text: "Add search".to_owned(),
    }
}

#[test]
fn names_round_trip_through_their_text() {
    // Act
    let parsed = IdeaState::ALL.map(|state| IdeaState::parse(state.as_str()));
    let unknown = IdeaState::parse("accept");

    // Assert
    assert_eq!(parsed, IdeaState::ALL.map(Some));
    assert_eq!(
        IdeaState::ALL.map(IdeaState::as_str),
        [
            "submitted",
            "planning",
            "proposed",
            "failed",
            "accepted",
            "rejected"
        ]
    );
    assert_eq!(unknown, None);
}

#[test]
fn an_idea_moves_only_forward_through_the_planner_and_the_owner_but_a_stopped_run_requeues_it() {
    // Act
    let allowed: Vec<(IdeaState, IdeaState)> = IdeaState::ALL
        .into_iter()
        .flat_map(|from| IdeaState::ALL.into_iter().map(move |to| (from, to)))
        .filter(|(from, to)| from.can_become(*to))
        .collect();

    // Assert
    assert_eq!(
        allowed,
        vec![
            (IdeaState::Submitted, IdeaState::Planning),
            (IdeaState::Planning, IdeaState::Submitted),
            (IdeaState::Planning, IdeaState::Proposed),
            (IdeaState::Planning, IdeaState::Failed),
            (IdeaState::Proposed, IdeaState::Accepted),
            (IdeaState::Proposed, IdeaState::Rejected),
        ]
    );
}

#[test]
fn a_failed_accepted_or_rejected_idea_is_final() {
    // Act
    let finals: Vec<IdeaState> = IdeaState::ALL
        .into_iter()
        .filter(|state| state.is_final())
        .collect();
    let leaves_a_final_state = IdeaState::ALL
        .iter()
        .any(|state| state.is_final() && IdeaState::ALL.iter().any(|next| state.can_become(*next)));

    // Assert
    assert_eq!(
        finals,
        vec![IdeaState::Failed, IdeaState::Accepted, IdeaState::Rejected]
    );
    assert!(!leaves_a_final_state);
}

#[test]
fn an_idea_text_is_cleaned_and_bounded() {
    // Arrange
    let exact = "é".repeat(IDEA_TEXT_MAX_CHARS);
    let long = "é".repeat(IDEA_TEXT_MAX_CHARS + 1);

    // Act
    let cleaned = clean_text("  Add\u{0} search\u{200B}\r\nto the board \u{202E}");
    let accepted = clean_text(&exact);
    let empty = clean_text(" \u{0}\n ");
    let too_long = clean_text(&long);

    // Assert
    assert_eq!(cleaned, Ok("Add search\nto the board".to_owned()));
    assert_eq!(accepted, Ok(exact));
    let refusal = Err(format!(
        "text must be 1 to {IDEA_TEXT_MAX_CHARS} characters"
    ));
    assert_eq!(empty, refusal);
    assert_eq!(too_long, refusal);
}

#[test]
fn an_idea_keeps_its_shape_on_the_wire() {
    // Arrange
    let proposed = Idea {
        proposal: Some(Proposal {
            milestone: ProposedMilestone::Existing(3),
            questions: vec!["Which repository?".to_owned()],
            tasks: vec![ProposedTask {
                acceptance_criteria: vec!["Search works".to_owned()],
                brief: "Add it".to_owned(),
                depends_on: vec![1],
                depends_on_new: Vec::new(),
                human_input: None,
                kind: TaskKind::Task,
                links: Vec::new(),
                repository: None,
                title: "Add search".to_owned(),
            }],
        }),
        state: IdeaState::Proposed,
        ..submitted()
    };
    let failed = Idea {
        failure: Some("the run spent its budget".to_owned()),
        state: IdeaState::Failed,
        ..submitted()
    };

    // Act
    let submitted_json = serde_json::to_value(submitted()).unwrap_or_default();
    let proposed_json = serde_json::to_value(&proposed).unwrap_or_default();
    let failed_json = serde_json::to_value(&failed).unwrap_or_default();
    let round_trip: Result<Idea, _> = serde_json::from_value(proposed_json.clone());

    // Assert
    assert_eq!(
        submitted_json,
        json!({
            "id": "idea-1",
            "project": "acme",
            "state": "submitted",
            "submitted_at_ms": 1_000,
            "submitter": "octocat",
            "text": "Add search",
        })
    );
    assert_eq!(
        proposed_json["proposal"],
        json!({
            "milestone": { "existing": 3 },
            "questions": ["Which repository?"],
            "tasks": [{
                "acceptance_criteria": ["Search works"],
                "brief": "Add it",
                "depends_on": [1],
                "title": "Add search",
            }],
        })
    );
    assert_eq!(failed_json["failure"], json!("the run spent its budget"));
    assert_eq!(round_trip.ok(), Some(proposed));
}

#[test]
fn the_limit_message_names_the_cap_and_when_the_day_ends() {
    // Act
    let message = limit_message("2026-12-11T00:00:00Z");

    // Assert
    assert_eq!(
        message,
        "This project took 20 ideas today, the most it takes in a UTC day. It takes ideas again \
         at 2026-12-11T00:00:00Z"
    );
}
