//! Use cases that file and change spikes, over the in-memory store.

use ag_sync_types::human_input::Forecast;
use ag_sync_types::model::{MilestoneStatus, Spike, SpikeOutcome, TaskKind};
use ag_sync_types::spike::{Draft, Edit};

use super::test_support::{Harness, actor, hubot, octocat};
use super::{CONTEXT_GROUP_ROWS, CONTEXT_SPIKE_OUTCOMES, PlannedRequest, TaskRequest};
use crate::body::{CreateTask, FinishTask};
use crate::domain::refusal::{Refusal, SyncError};

/// Result type of the suite.
type TestResult = Result<(), SyncError>;

/// Returns the experiment the suite files.
fn experiment() -> Draft {
    Draft {
        hypothesis: Some("A fixed pool halves the build time".to_owned()),
        out_of_scope: vec!["Windows".to_owned()],
        signal: Some("The cold build takes under ten minutes".to_owned()),
        time_box_hours: Some(8),
    }
}

/// Returns the request that files an unclaimed spike titled `title` under
/// milestone 1.
fn spike_request(title: &str) -> TaskRequest {
    TaskRequest {
        acceptance_criteria: Vec::new(),
        brief: format!("Goal of {title}"),
        claim: false,
        depends_on: Vec::new(),
        follows_up: None,
        found_in: None,
        human_input: Some(Forecast::none()),
        kind: TaskKind::Spike,
        links: Vec::new(),
        milestone: 1,
        not_duplicates: Vec::new(),
        repository: None,
        session: Some("api".to_owned()),
        spike: experiment(),
        title: title.to_owned(),
        worker: None,
    }
}

/// Returns the message of the invalid-value refusal in `outcome`.
fn message<Value>(outcome: Result<Value, SyncError>) -> Option<String> {
    match outcome {
        Err(SyncError::Refused(Refusal::Invalid(message))) => Some(message),
        _ => None,
    }
}

#[tokio::test]
async fn a_spike_is_filed_with_its_experiment_alone_and_read_back() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    let project = &harness.project;
    let in_a_call = PlannedRequest {
        depends_on_new: Vec::new(),
        request: spike_request("Try the cache"),
    };

    // Act
    let created = service
        .create_task(project, &octocat(), &spike_request("Try the pool"))
        .await?;
    let called = service
        .create_tasks(project, &octocat(), &[in_a_call])
        .await?;
    let read = service.task(project, 1).await?.value.detail;
    let administrated = service
        .create_task_as_administrator(
            project,
            &CreateTask {
                spike: Some(experiment()),
                ..CreateTask {
                    actor: actor(),
                    acceptance_criteria: Vec::new(),
                    brief: String::new(),
                    depends_on: Vec::new(),
                    follows_up: None,
                    found_in: None,
                    human_input: None,
                    kind: TaskKind::Spike,
                    links: Vec::new(),
                    milestone: 1,
                    repository: None,
                    session: None,
                    spike: None,
                    title: "Try the queue".to_owned(),
                }
            },
        )
        .await?;

    // Assert
    assert_eq!(created.task.kind, TaskKind::Spike);
    assert_eq!(called[0].task.kind, TaskKind::Spike);
    assert_eq!(
        read.task.spike,
        Some(Spike {
            hypothesis: "A fixed pool halves the build time".to_owned(),
            out_of_scope: vec!["Windows".to_owned()],
            signal: "The cold build takes under ten minutes".to_owned(),
            time_box_hours: 8,
        })
    );
    assert_eq!(administrated.task.kind, TaskKind::Spike);

    Ok(())
}

#[tokio::test]
async fn a_spike_is_refused_by_the_field_it_lacks_and_a_task_by_a_spike_field() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    let project = &harness.project;
    let without = |draft: Draft| TaskRequest {
        spike: draft,
        ..spike_request("Try the pool")
    };

    // Act
    let no_hypothesis = service
        .create_task(
            project,
            &octocat(),
            &without(Draft {
                hypothesis: None,
                ..experiment()
            }),
        )
        .await;
    let no_signal = service
        .create_task(
            project,
            &octocat(),
            &without(Draft {
                signal: None,
                ..experiment()
            }),
        )
        .await;
    let no_time_box = service
        .create_task(
            project,
            &octocat(),
            &without(Draft {
                time_box_hours: None,
                ..experiment()
            }),
        )
        .await;
    let with_criteria = service
        .create_task(
            project,
            &octocat(),
            &TaskRequest {
                acceptance_criteria: vec!["It works".to_owned()],
                ..spike_request("Try the pool")
            },
        )
        .await;
    let task_with_spike = service
        .create_task(
            project,
            &octocat(),
            &TaskRequest {
                kind: TaskKind::Task,
                acceptance_criteria: vec!["It works".to_owned()],
                ..spike_request("Try the pool")
            },
        )
        .await;
    let in_a_call = service
        .create_tasks(
            project,
            &octocat(),
            &[
                PlannedRequest {
                    depends_on_new: Vec::new(),
                    request: spike_request("Try the cache"),
                },
                PlannedRequest {
                    depends_on_new: Vec::new(),
                    request: without(Draft {
                        hypothesis: None,
                        ..experiment()
                    }),
                },
            ],
        )
        .await;
    let none = service.task(project, 1).await;

    // Assert
    assert_eq!(
        message(no_hypothesis),
        Some("hypothesis must be set for a spike: one line, what the spike tests".to_owned())
    );
    assert!(message(no_signal).is_some_and(|text| text.starts_with("signal must be set")));
    assert!(
        message(no_time_box).is_some_and(|text| text.starts_with("time_box_hours must be set"))
    );
    assert!(
        message(with_criteria).is_some_and(|text| text.starts_with("acceptance_criteria must be"))
    );
    assert!(
        message(task_with_spike)
            .is_some_and(|text| text.starts_with("hypothesis, signal, time_box_hours"))
    );
    assert!(
        message(in_a_call).is_some_and(|text| text.starts_with("@2: hypothesis must be set")),
        "a call names the position of the task it refuses"
    );
    assert!(none.is_err(), "a refused call files nothing");

    Ok(())
}

#[tokio::test]
async fn a_spikes_time_box_is_edited_and_its_kind_is_not() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    let project = &harness.project;
    service
        .create_task(project, &octocat(), &spike_request("Try the pool"))
        .await?;

    // Act
    let edited = service
        .edit_task(
            project,
            &octocat(),
            1,
            (None, None, None),
            (
                None,
                Some(Edit {
                    time_box_hours: Some(16),
                    ..Edit::default()
                }),
            ),
            Some("api"),
        )
        .await?;
    let by_a_stranger = service
        .edit_task(
            project,
            &hubot(),
            1,
            (None, None, None),
            (
                None,
                Some(Edit {
                    time_box_hours: Some(24),
                    ..Edit::default()
                }),
            ),
            None,
        )
        .await;
    let to_a_task = service
        .change_task_kind(project, &octocat(), 1, (TaskKind::Task, None), None)
        .await;
    let to_a_spike = service
        .change_task_kind(project, &octocat(), 1, (TaskKind::Spike, None), None)
        .await;

    // Assert
    assert_eq!(
        edited.detail.task.spike.map(|spike| spike.time_box_hours),
        Some(16)
    );
    assert!(
        message(by_a_stranger).is_some_and(|text| text.starts_with("spike of #1 can change only"))
    );
    assert!(
        message(to_a_task)
            .is_some_and(|text| text.starts_with("kind of spike #1 cannot be changed"))
    );
    assert!(
        message(to_a_spike).is_some_and(|text| text.starts_with("kind cannot be changed to spike"))
    );

    Ok(())
}

#[tokio::test]
async fn a_spike_is_finished_with_its_outcome_and_findings_after_its_follow_ups() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    let project = &harness.project;
    service
        .create_task(project, &octocat(), &spike_request("Try the pool"))
        .await?;
    let first = service
        .claim_task(project, &octocat(), 1, Some("api"), false, None)
        .await?
        .claim_id;
    let follow_up = TaskRequest {
        acceptance_criteria: vec!["It works".to_owned()],
        follows_up: Some(1),
        human_input: Some(Forecast::none()),
        kind: TaskKind::Task,
        spike: Draft::default(),
        ..spike_request("Adopt the pool")
    };
    service.create_task(project, &octocat(), &follow_up).await?;

    // Act
    let without = service
        .finish_task(
            project,
            &octocat(),
            1,
            &first,
            ("Tried it", None, false, None),
            None,
        )
        .await;
    let pull_request = service
        .finish_task(
            project,
            &octocat(),
            1,
            &first,
            (
                "Tried it",
                Some("https://github.com/acme/app/pull/9"),
                false,
                Some(SpikeOutcome::Confirmed),
            ),
            None,
        )
        .await;
    let finished = service
        .finish_task(
            project,
            &octocat(),
            1,
            &first,
            (
                "Tried it: 7 minutes",
                Some("https://github.com/acme/app/tree/spike-pool"),
                false,
                Some(SpikeOutcome::Confirmed),
            ),
            None,
        )
        .await?;

    // Assert
    assert!(message(without).is_some_and(|text| text.starts_with("outcome must be confirmed")));
    assert!(
        message(pull_request)
            .is_some_and(|text| text.starts_with("result_url names a pull request"))
    );
    assert_eq!(finished.task.spike_outcome, Some(SpikeOutcome::Confirmed));
    assert_eq!(
        finished
            .produced
            .iter()
            .map(|task| task.number)
            .collect::<Vec<_>>(),
        [2]
    );
    assert_eq!(
        finished.settled, None,
        "the follow-up it filed keeps the milestone open"
    );
    assert_eq!(
        service
            .read_milestone(project, 1)
            .await?
            .detail
            .milestone
            .status,
        MilestoneStatus::Open
    );

    Ok(())
}

#[tokio::test]
async fn a_claimed_spike_is_finished_over_the_internal_api_and_may_produce_nothing() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    let project = &harness.project;
    service
        .create_task(project, &octocat(), &spike_request("Try the pool"))
        .await?;
    let claim = service
        .claim_task(project, &octocat(), 1, Some("api"), false, None)
        .await?
        .claim_id;
    let finish = |outcome| FinishTask {
        actor: actor(),
        claim_id: claim.clone(),
        criteria_met: None,
        outcome,
        review: None,
        result_url: None,
        summary: "Tried it: no change".to_owned(),
        work_follows_change: false,
    };

    // Act
    let without = service.finish_claimed_task(project, 1, &finish(None)).await;
    let finished = service
        .finish_claimed_task(project, 1, &finish(Some(SpikeOutcome::Refuted)))
        .await?;
    let milestone = service.read_milestone(project, 1).await?;

    // Assert
    assert!(message(without).is_some_and(|text| text.starts_with("outcome must be confirmed")));
    assert_eq!(finished.task.spike_outcome, Some(SpikeOutcome::Refuted));
    assert_eq!(
        finished.task.summary.as_deref(),
        Some("Tried it: no change")
    );
    assert_eq!(
        milestone.detail.milestone.status,
        MilestoneStatus::Done,
        "a spike that filed no follow-up closes its milestone"
    );

    Ok(())
}

#[tokio::test]
async fn the_context_lists_open_spikes_with_their_boxes_and_finished_ones_with_their_outcomes()
-> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    let project = &harness.project;
    for title in ["Try the pool", "Try the cache", "Try the index"] {
        service
            .create_task(project, &octocat(), &spike_request(title))
            .await?;
    }
    let before = service.context(project, "octocat").await?;
    let first = service
        .claim_task(project, &octocat(), 1, Some("api"), false, None)
        .await?
        .claim_id;
    service
        .claim_task(project, &octocat(), 2, Some("api"), false, None)
        .await?;
    let follow_up = TaskRequest {
        acceptance_criteria: vec!["It works".to_owned()],
        follows_up: Some(1),
        kind: TaskKind::Task,
        spike: Draft::default(),
        ..spike_request("Adopt the pool")
    };
    service.create_task(project, &octocat(), &follow_up).await?;
    harness.clock.advance(60_000);

    // Act
    let open = service.context(project, "octocat").await?;
    service
        .finish_task(
            project,
            &octocat(),
            1,
            &first,
            ("Tried it", None, false, Some(SpikeOutcome::Confirmed)),
            None,
        )
        .await?;
    let finished = service.context(project, "octocat").await?;

    // Assert
    assert_eq!(before.spike_findings, Vec::new());
    assert_eq!(
        before
            .spikes
            .iter()
            .map(|spike| (
                spike.task.number,
                spike.time_box_hours,
                spike.task.time_box_ends_at_ms
            ))
            .collect::<Vec<_>>(),
        [(1, 8, None), (2, 8, None), (3, 8, None)]
    );
    assert_eq!(
        open.spikes
            .iter()
            .map(|spike| spike.task.number)
            .collect::<Vec<_>>(),
        [1, 2, 3],
        "the adopted task is no spike"
    );
    assert!(open.spikes[0].task.time_box_ends_at_ms.is_some());
    assert_eq!(open.spikes[2].task.time_box_ends_at_ms, None);
    assert_eq!(
        finished
            .spikes
            .iter()
            .map(|spike| spike.task.number)
            .collect::<Vec<_>>(),
        [2, 3]
    );
    assert_eq!(finished.spike_findings.len(), 1);
    assert_eq!(finished.spike_findings[0].task.number, 1);
    assert_eq!(
        finished.spike_findings[0].task.spike_outcome,
        Some(SpikeOutcome::Confirmed)
    );
    assert_eq!(finished.spike_findings[0].follow_ups, 1);

    Ok(())
}

#[tokio::test]
async fn the_context_cuts_open_spikes_and_keeps_the_latest_finished_ones() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    let project = &harness.project;
    let finished = CONTEXT_SPIKE_OUTCOMES + 1;
    let open = CONTEXT_GROUP_ROWS + 1;
    for index in 0..finished + open {
        service
            .create_task(
                project,
                &octocat(),
                &spike_request(&format!("Spike w{index:04}")),
            )
            .await?;
    }
    for number in 1..=finished {
        let number = u64::try_from(number).unwrap_or_default();
        let claim = service
            .claim_task(project, &octocat(), number, Some("api"), false, None)
            .await?
            .claim_id;
        harness.clock.advance(1);
        service
            .finish_task(
                project,
                &octocat(),
                number,
                &claim,
                ("Tried it", None, false, Some(SpikeOutcome::Refuted)),
                None,
            )
            .await?;
    }

    // Act
    let context = service.context(project, "octocat").await?;

    // Assert
    assert_eq!(context.spikes.len(), CONTEXT_GROUP_ROWS);
    assert_eq!(context.more_spikes, 1);
    assert_eq!(
        context
            .spike_findings
            .iter()
            .map(|finding| finding.task.number)
            .collect::<Vec<_>>(),
        [6, 5, 4, 3, 2]
    );

    Ok(())
}
