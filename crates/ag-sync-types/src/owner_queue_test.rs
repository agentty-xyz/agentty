use crate::decision_record::Asked;
use crate::dependency::Edge;
use crate::human_input::{Kind, Level, Topic, When};
use crate::model::{HumanInput, HumanInputRecorded};
use crate::owner_queue::{
    Candidate, Gate, LOW_RUNWAY, Rank, Runway, gate_of, low_runway, queued, runway,
};

fn forecast(level: Level, when: When) -> HumanInput {
    HumanInput {
        topic: None,
        kind: Some(Kind::Decision),
        level,
        set_at_ms: 1,
        what: Some("pick the model".to_owned()),
        when: Some(when),
    }
}

fn none() -> HumanInput {
    HumanInput {
        topic: None,
        kind: None,
        level: Level::None,
        set_at_ms: 1,
        what: None,
        when: None,
    }
}

fn answer() -> HumanInputRecorded {
    HumanInputRecorded {
        at_ms: 2,
        by: "octocat".to_owned(),
        text: "the small one".to_owned(),
        topic: None,
    }
}

/// Returns the question of `forecast` in a project where agents decide when
/// `agents_decide` says so.
fn asked(forecast: Option<&HumanInput>, agents_decide: bool) -> Asked<'_> {
    Asked {
        agents_decide,
        forecast,
        recorded: None,
    }
}

/// Returns the numbers of `ranks` in queue order.
fn ordered(mut ranks: Vec<(u64, Rank)>) -> Vec<u64> {
    ranks.sort_by_key(|(_, rank)| *rank);

    ranks.into_iter().map(|(number, _)| number).collect()
}

fn rank(
    number: u64,
    milestone_position: u64,
    holds_up: Option<u64>,
    level: Level,
    when: When,
) -> (u64, Rank) {
    (
        number,
        Rank::of(
            number,
            milestone_position,
            holds_up,
            &forecast(level, when),
            None,
        ),
    )
}

#[test]
fn every_unanswered_question_is_queued_where_agents_do_not_decide() {
    // Arrange
    let answer = answer();
    let required = forecast(Level::Required, When::BeforeStart);
    let answered = Asked {
        recorded: Some(&answer),
        ..asked(Some(&required), false)
    };

    // Act
    let queued_levels = [Level::Likely, Level::Certain, Level::Required]
        .map(|level| queued(asked(Some(&forecast(level, When::MidWork)), false), None));
    let not_queued = [asked(Some(&none()), false), asked(None, false), answered]
        .map(|asked| queued(asked, None));

    // Assert
    assert_eq!(queued_levels, [true, true, true]);
    assert_eq!(not_queued, [false, false, false]);
}

#[test]
fn only_a_question_that_needs_a_person_is_queued_where_agents_decide() {
    // Arrange
    let likely = |kind, topic| HumanInput {
        kind: Some(kind),
        topic,
        ..forecast(Level::Likely, When::MidWork)
    };
    let cases = [
        (likely(Kind::Decision, None), false),
        (likely(Kind::Approval, Some(Topic::Merge)), false),
        (likely(Kind::Access, None), true),
        (likely(Kind::ManualAction, None), true),
        (likely(Kind::Decision, Some(Topic::Spending)), true),
        (forecast(Level::Required, When::AtLanding), true),
    ];

    for (forecast, expected) in cases {
        // Act
        let waits = queued(asked(Some(&forecast), true), None);

        // Assert
        assert_eq!(waits, expected, "{forecast:?}");
    }
}

#[test]
fn a_settled_question_stays_out_of_the_queue_when_agents_stop_deciding() {
    // Arrange
    let likely = forecast(Level::Likely, When::MidWork);

    // Act
    let waits = [true, false].map(|on| queued(asked(Some(&likely), on), Some(7)));

    // Assert
    assert_eq!(waits, [false, false]);
}

#[test]
fn the_effective_position_comes_before_everything_else() {
    // Arrange
    let ranks = vec![
        rank(1, 3, Some(9), Level::Required, When::BeforeStart),
        rank(2, 1, Some(0), Level::Likely, When::AtLanding),
        rank(3, 2, Some(5), Level::Required, When::BeforeStart),
    ];

    // Act
    let order = ordered(ranks);

    // Assert
    assert_eq!(order, [2, 3, 1]);
}

#[test]
fn what_a_task_holds_up_breaks_a_tie_of_position_most_first() {
    // Arrange
    let ranks = vec![
        rank(1, 2, Some(0), Level::Required, When::BeforeStart),
        rank(2, 2, Some(6), Level::Likely, When::AtLanding),
        rank(3, 2, Some(2), Level::Required, When::BeforeStart),
    ];

    // Act
    let order = ordered(ranks);

    // Assert
    assert_eq!(order, [2, 3, 1]);
}

#[test]
fn the_level_breaks_a_tie_of_what_is_held_up_required_first() {
    // Arrange
    let ranks = vec![
        rank(1, 2, Some(3), Level::Likely, When::BeforeStart),
        rank(2, 2, Some(3), Level::Certain, When::BeforeStart),
        rank(3, 2, Some(3), Level::Required, When::AtLanding),
    ];

    // Act
    let order = ordered(ranks);

    // Assert
    assert_eq!(order, [3, 2, 1]);
}

#[test]
fn when_breaks_a_tie_of_level_before_start_first() {
    // Arrange
    let ranks = vec![
        rank(1, 2, Some(3), Level::Certain, When::AtLanding),
        rank(2, 2, Some(3), Level::Certain, When::MidWork),
        rank(3, 2, Some(3), Level::Certain, When::BeforeStart),
    ];

    // Act
    let order = ordered(ranks);

    // Assert
    assert_eq!(order, [3, 2, 1]);
}

#[test]
fn the_number_breaks_the_last_tie() {
    // Arrange
    let ranks = vec![
        rank(7, 2, Some(3), Level::Certain, When::MidWork),
        rank(4, 2, Some(3), Level::Certain, When::MidWork),
    ];

    // Act
    let order = ordered(ranks);

    // Assert
    assert_eq!(order, [4, 7]);
}

#[test]
fn without_what_is_held_up_position_level_and_number_decide() {
    // Arrange
    let ranks = vec![
        rank(5, 2, None, Level::Certain, When::BeforeStart),
        rank(2, 2, None, Level::Certain, When::AtLanding),
        rank(9, 2, None, Level::Required, When::AtLanding),
        rank(1, 3, None, Level::Required, When::BeforeStart),
    ];

    // Act
    let order = ordered(ranks);

    // Assert
    assert_eq!(order, [9, 2, 5, 1]);
}

#[test]
fn a_forecast_without_input_to_give_ranks_with_the_least_urgent_level() {
    // Arrange
    let likely = Rank::of(
        3,
        2,
        Some(0),
        &forecast(Level::Likely, When::BeforeStart),
        None,
    );
    let unset = Rank::of(3, 2, Some(0), &none(), None);

    // Assert
    assert_eq!(likely, unset);
    assert_eq!(likely.partial_cmp(&unset), Some(std::cmp::Ordering::Equal));
}

fn open(number: u64, position: u64) -> Candidate {
    Candidate {
        gate: None,
        held: false,
        number,
        position,
        stalled: false,
    }
}

fn gated(number: u64, position: u64, when: When) -> Candidate {
    Candidate {
        gate: Some(when),
        ..open(number, position)
    }
}

fn edge(depends_on: u64, task: u64) -> Edge {
    Edge { depends_on, task }
}

fn ranked_with(number: u64, gate: Option<Gate>) -> (u64, Rank) {
    (
        number,
        Rank::of(
            number,
            1,
            Some(0),
            &forecast(Level::Required, When::BeforeStart),
            gate.as_ref(),
        ),
    )
}

fn stops(question: u64, first: (u64, u64), blocks: u64) -> Gate {
    Gate {
        blocks,
        first,
        question,
        runway: 0,
        stops_next: false,
    }
}

#[test]
fn only_an_unanswered_required_forecast_gates() {
    // Act
    let gates = [
        gate_of(Some(&forecast(Level::Required, When::BeforeStart)), None),
        gate_of(Some(&forecast(Level::Required, When::AtLanding)), None),
        gate_of(
            Some(&forecast(Level::Required, When::BeforeStart)),
            Some(&answer()),
        ),
        gate_of(Some(&forecast(Level::Certain, When::MidWork)), None),
        gate_of(None, None),
    ];

    // Assert
    assert_eq!(
        gates,
        [
            Some(When::BeforeStart),
            Some(When::AtLanding),
            None,
            None,
            None
        ]
    );
}

#[test]
fn a_project_with_no_question_that_stops_work_has_the_whole_runway() {
    // Arrange
    let tasks = [open(1, 1), open(2, 1), gated(3, 1, When::AtLanding)];

    // Act
    let runway = runway(&tasks, &[edge(1, 2)]);

    // Assert
    assert_eq!(runway.gates, []);
    assert_eq!(runway.remaining, 3);
    assert_eq!(runway.gate(3), None);
}

#[test]
fn a_before_start_question_stops_its_task_and_what_waits_on_it_through_others() {
    // Arrange
    let tasks = [
        gated(1, 1, When::BeforeStart),
        open(2, 1),
        open(3, 2),
        open(4, 1),
        open(5, 1),
    ];
    let edges = [edge(1, 2), edge(2, 3), edge(9, 4), edge(1, 8)];

    // Act
    let runway = runway(&tasks, &edges);

    // Assert
    assert_eq!(
        runway.gates,
        [Gate {
            blocks: 3,
            first: (1, 1),
            question: 1,
            runway: 2,
            stops_next: true,
        }]
    );
    assert_eq!(runway.remaining, 2);
    assert_eq!(runway.gate(1).map(|gate| gate.blocks), Some(3));
}

#[test]
fn an_at_landing_question_stops_only_what_waits_on_it() {
    // Arrange
    let tasks = [gated(1, 1, When::AtLanding), open(2, 3), open(3, 1)];

    // Act
    let runway = runway(&tasks, &[edge(1, 2)]);

    // Assert
    assert_eq!(
        runway.gates,
        [Gate {
            blocks: 1,
            first: (3, 2),
            question: 1,
            runway: 2,
            stops_next: false,
        }]
    );
    assert_eq!(runway.remaining, 2);
}

#[test]
fn a_question_on_a_task_a_session_holds_stops_what_waits_on_it_not_the_task() {
    // Arrange
    let held = Candidate {
        held: true,
        ..gated(1, 1, When::BeforeStart)
    };
    let tasks = [held, open(2, 1)];

    // Act
    let lone = runway(&tasks[..1], &[]);
    let with_dependent = runway(&tasks, &[edge(1, 2)]);

    // Assert
    assert_eq!(lone.gates, []);
    assert_eq!(lone.remaining, 0);
    assert_eq!(with_dependent.gates.len(), 1);
    assert_eq!(with_dependent.remaining, 0);
}

#[test]
fn held_and_stalled_tasks_are_no_runway() {
    // Arrange
    let tasks = [
        gated(1, 1, When::BeforeStart),
        Candidate {
            held: true,
            ..open(2, 1)
        },
        Candidate {
            stalled: true,
            ..open(3, 1)
        },
        open(4, 1),
    ];

    // Act
    let runway = runway(&tasks, &[]);

    // Assert
    assert_eq!(runway.gate(1).map(|gate| gate.runway), Some(1));
    assert_eq!(runway.remaining, 1);
}

#[test]
fn several_questions_order_by_the_first_task_each_stops_then_by_how_many() {
    // Arrange
    let tasks = [
        gated(1, 4, When::BeforeStart),
        gated(2, 2, When::BeforeStart),
        gated(3, 2, When::BeforeStart),
        open(4, 2),
        open(5, 2),
        open(6, 9),
    ];
    let edges = [edge(3, 4), edge(3, 5), edge(2, 4), edge(3, 2), edge(2, 3)];

    // Act
    let runway = runway(&tasks, &edges);

    // Assert
    let questions: Vec<u64> = runway.gates.iter().map(|gate| gate.question).collect();
    assert_eq!(questions, [2, 3, 1]);
    assert_eq!(runway.gate(2).map(|gate| gate.blocks), Some(4));
    assert_eq!(runway.gate(2).map(|gate| gate.runway), Some(2));
    assert_eq!(runway.gate(1).map(|gate| gate.runway), Some(5));
    assert_eq!(runway.remaining, 1);
}

#[test]
fn a_tie_of_the_first_task_goes_to_the_gate_that_stops_more() {
    // Arrange
    let tasks = [
        gated(1, 1, When::BeforeStart),
        gated(2, 1, When::BeforeStart),
        gated(3, 1, When::BeforeStart),
        open(4, 5),
    ];
    let edges = [edge(1, 4), edge(2, 4), edge(3, 4), edge(3, 2)];

    // Act
    let questions: Vec<u64> = runway(&tasks, &edges)
        .gates
        .iter()
        .map(|gate| gate.question)
        .collect();

    // Assert
    assert_eq!(questions, [1, 3, 2]);
}

#[test]
fn a_gate_ranks_before_a_question_that_stops_no_work_and_the_soonest_first() {
    // Arrange
    let ranks = vec![
        ranked_with(1, None),
        ranked_with(2, Some(stops(2, (2, 7), 9))),
        ranked_with(3, Some(stops(3, (1, 9), 1))),
        ranked_with(4, Some(stops(4, (1, 9), 4))),
    ];

    // Act
    let order = ordered(ranks);

    // Assert
    assert_eq!(order, [4, 3, 2, 1]);
}

fn gate(question: u64, runway: u64, stops_next: bool) -> Gate {
    Gate {
        runway,
        stops_next,
        ..stops(question, (1, question), 1)
    }
}

fn with(gates: &[Gate]) -> Runway {
    Runway {
        gates: gates.to_vec(),
        remaining: 0,
    }
}

#[test]
fn the_next_task_is_the_first_one_no_session_holds_and_nothing_stalls() {
    // Arrange
    let tasks = [
        Candidate {
            held: true,
            ..open(1, 1)
        },
        Candidate {
            stalled: true,
            ..open(2, 1)
        },
        open(3, 2),
        open(4, 3),
        gated(5, 4, When::AtLanding),
    ];

    // Act
    let held_and_stalled = runway(&tasks, &[edge(5, 1), edge(5, 2)]);
    let next = runway(&tasks, &[edge(5, 3)]);
    let later = runway(&tasks, &[edge(5, 4)]);

    // Assert
    assert_eq!(
        held_and_stalled.gate(5).map(|gate| gate.stops_next),
        Some(false)
    );
    assert_eq!(next.gate(5).map(|gate| gate.stops_next), Some(true));
    assert_eq!(later.gate(5).map(|gate| gate.stops_next), Some(false));
}

#[test]
fn a_gate_stopping_the_next_task_through_others_stops_it() {
    // Arrange
    let tasks = [open(1, 1), open(2, 2), gated(3, 2, When::AtLanding)];

    // Act
    let runway = runway(&tasks, &[edge(3, 2), edge(2, 1)]);

    // Assert
    assert_eq!(runway.gate(3).map(|gate| gate.stops_next), Some(true));
}

#[test]
fn a_project_with_no_gate_has_no_low_runway() {
    // Act
    let low = low_runway(&with(&[]));

    // Assert
    assert_eq!(low, []);
}

#[test]
fn one_gate_is_low_at_the_threshold_and_below_it() {
    // Arrange
    let at = gate(1, LOW_RUNWAY, false);
    let below = gate(2, 0, false);
    let above = gate(3, LOW_RUNWAY + 1, false);

    // Act
    let low_at = low_runway(&with(&[at]));
    let low_below = low_runway(&with(&[below]));
    let low_above = low_runway(&with(&[above]));

    // Assert
    assert_eq!(LOW_RUNWAY, 2);
    assert_eq!(low_at, [at]);
    assert_eq!(low_below, [below]);
    assert_eq!(low_above, []);
}

#[test]
fn one_gate_stopping_the_next_task_is_low_whatever_the_runway() {
    // Arrange
    let far = gate(1, 40, true);

    // Act
    let low = low_runway(&with(&[far]));

    // Assert
    assert_eq!(low, [far]);
}

#[test]
fn several_gates_keep_the_low_ones_in_the_runways_order() {
    // Arrange
    let gates = [
        gate(7, 9, false),
        gate(3, 2, false),
        gate(5, 8, true),
        gate(4, 3, false),
        gate(9, 0, true),
    ];

    // Act
    let low = low_runway(&with(&gates));

    // Assert
    let questions: Vec<u64> = low.iter().map(|gate| gate.question).collect();
    assert_eq!(questions, [3, 5, 9]);
}
