use crate::funnel::{MAX_WINDOW_MS, OnboardingFunnel, Reached, Step, reached, window_refusal};
use crate::model::{Event, EventKind};

const CREATED_AT_MS: u64 = 1_000;

fn event(kind: EventKind, task: Option<u64>, session: Option<&str>, at_ms: u64) -> Event {
    Event {
        actor: String::from("octocat"),
        at_ms,
        body: None,
        kind,
        milestone: None,
        seq: 1,
        session: session.map(str::to_owned),
        task,
    }
}

fn seeded(task: u64) -> Event {
    event(EventKind::TaskCreated, Some(task), None, CREATED_AT_MS)
}

#[test]
fn a_project_nobody_touched_reaches_no_step() {
    // Arrange
    let events = [
        event(EventKind::MilestoneCreated, None, None, CREATED_AT_MS),
        seeded(1),
    ];

    // Act
    let steps = reached(CREATED_AT_MS, &events);

    // Assert
    assert_eq!(steps, Reached::new());
}

#[test]
fn a_claim_connects_an_agent() {
    // Arrange
    let events = [
        seeded(1),
        event(EventKind::TaskClaimed, Some(1), None, 2_000),
    ];

    // Act
    let steps = reached(CREATED_AT_MS, &events);

    // Assert
    assert_eq!(steps, Reached::from([Step::AgentConnected]));
}

#[test]
fn a_takeover_connects_an_agent() {
    // Arrange
    let events = [
        seeded(1),
        event(EventKind::ClaimTakenOver, Some(1), None, 2_000),
    ];

    // Act
    let steps = reached(CREATED_AT_MS, &events);

    // Assert
    assert!(steps.contains(&Step::AgentConnected));
    assert!(!steps.contains(&Step::TaskClaimed));
}

#[test]
fn a_session_label_connects_an_agent_without_a_claim() {
    // Arrange
    let events = [
        seeded(1),
        event(EventKind::TaskCreated, Some(2), Some("studio"), 2_000),
    ];

    // Act
    let steps = reached(CREATED_AT_MS, &events);

    // Assert
    assert!(steps.contains(&Step::AgentConnected));
    assert!(!steps.contains(&Step::TaskClaimed));
    assert!(!steps.contains(&Step::TaskDone));
}

#[test]
fn finishing_a_seeded_task_sets_up_the_repository_only() {
    // Arrange
    let events = [
        seeded(1),
        event(EventKind::TaskClaimed, Some(1), None, 2_000),
        event(EventKind::TaskFinished, Some(1), None, 3_000),
    ];

    // Act
    let steps = reached(CREATED_AT_MS, &events);

    // Assert
    assert_eq!(
        steps,
        Reached::from([Step::AgentConnected, Step::RepositorySetUp])
    );
}

#[test]
fn claiming_and_finishing_another_task_reach_the_last_steps() {
    // Arrange
    let events = [
        seeded(1),
        event(EventKind::TaskCreated, Some(2), None, 1_500),
        event(EventKind::TaskClaimed, Some(2), None, 2_000),
        event(EventKind::TaskFinished, Some(2), None, 3_000),
    ];

    // Act
    let steps = reached(CREATED_AT_MS, &events);

    // Assert
    assert_eq!(
        steps,
        Reached::from([Step::AgentConnected, Step::TaskClaimed, Step::TaskDone])
    );
}

#[test]
fn a_task_created_after_the_project_is_not_seeded() {
    // Arrange
    let events = [
        seeded(1),
        event(EventKind::TaskCreated, Some(2), None, CREATED_AT_MS + 1),
        event(EventKind::TaskFinished, Some(2), None, 3_000),
    ];

    // Act
    let steps = reached(CREATED_AT_MS, &events);

    // Assert
    assert!(steps.contains(&Step::TaskDone));
    assert!(!steps.contains(&Step::RepositorySetUp));
}

#[test]
fn a_project_without_seeded_tasks_counts_every_task_as_another() {
    // Arrange
    let events = [
        event(EventKind::TaskCreated, Some(1), None, 1_500),
        event(EventKind::TaskClaimed, Some(1), None, 2_000),
        event(EventKind::TaskFinished, Some(1), None, 3_000),
    ];

    // Act
    let steps = reached(CREATED_AT_MS, &events);

    // Assert
    assert!(steps.contains(&Step::TaskClaimed));
    assert!(steps.contains(&Step::TaskDone));
    assert!(!steps.contains(&Step::RepositorySetUp));
}

#[test]
fn counting_adds_each_reached_step() {
    // Arrange
    let mut funnel = OnboardingFunnel::new(10, 20);

    // Act
    funnel.count(&Reached::new());
    funnel.count(&Reached::from([
        Step::AgentConnected,
        Step::RepositorySetUp,
    ]));

    // Assert
    assert_eq!(
        funnel,
        OnboardingFunnel {
            agent_connected: 1,
            created: 2,
            from_ms: 10,
            repository_set_up: 1,
            task_claimed: 0,
            task_done: 0,
            to_ms: 20,
        }
    );
}

#[test]
fn the_funnel_is_the_json_the_contract_names() {
    // Arrange
    let funnel = OnboardingFunnel {
        agent_connected: 3,
        created: 5,
        from_ms: 1,
        repository_set_up: 2,
        task_claimed: 2,
        task_done: 1,
        to_ms: 9,
    };

    // Act
    let json = serde_json::to_string(&funnel).expect("the funnel serializes");

    // Assert
    assert_eq!(
        json,
        r#"{"agent_connected":3,"created":5,"from_ms":1,"repository_set_up":2,"task_claimed":2,"task_done":1,"to_ms":9}"#
    );
}

#[test]
fn a_window_must_run_forward_and_stay_within_the_limit() {
    // Arrange
    let from_ms = 100;

    // Act
    let empty = window_refusal(from_ms, from_ms);
    let backwards = window_refusal(from_ms, from_ms - 1);
    let longest = window_refusal(from_ms, from_ms + MAX_WINDOW_MS);
    let too_long = window_refusal(from_ms, from_ms + MAX_WINDOW_MS + 1);

    // Assert
    assert_eq!(empty, Some("from_ms must be less than to_ms"));
    assert_eq!(backwards, Some("from_ms must be less than to_ms"));
    assert_eq!(longest, None);
    assert_eq!(too_long, Some("the window must span at most 3650 days"));
}
