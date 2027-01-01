use crate::human_input::{Kind, Level, When};
use crate::limit::{DISK_FLOOR_GB, WORKER_OFFLINE_AFTER_MS};
use crate::model::{HumanInput, HumanInputRecorded, TaskKind, TaskState, TaskSummary};
use crate::worker::{
    MemoryPressure, NoSlots, RunningTask, Worker, WorkerReport, free_slots, is_name, is_online,
    no_slots, serves, slots_used, takes,
};

fn report() -> WorkerReport {
    WorkerReport {
        cores: 8,
        disk_floor_gb: None,
        disk_free_gb: 120,
        disk_total_gb: 500,
        load_1m: 2.5,
        load_5m: 2.0,
        load_15m: 1.5,
        max_slots: 4,
        memory_pressure: MemoryPressure::Normal,
        name: "studio".to_owned(),
        pool: "home".to_owned(),
        repositories: vec!["octo/widgets".to_owned()],
    }
}

#[test]
fn a_name_is_bounded_plain_ascii_not_made_only_of_dots() {
    // Arrange
    let longest = "x".repeat(64);
    let long = "x".repeat(65);
    let accepted = [
        "studio",
        "a.b",
        ".a",
        "a..",
        "_",
        "-",
        "M-1_x.y",
        longest.as_str(),
    ];
    let refused = [
        "",
        ".",
        "..",
        "...",
        "two words",
        "slash/name",
        "ålice",
        long.as_str(),
    ];

    // Act
    let accepted_results: Vec<bool> = accepted.iter().map(|name| is_name(name)).collect();
    let refused_results: Vec<bool> = refused.iter().map(|name| is_name(name)).collect();

    // Assert
    assert_eq!(accepted_results, vec![true; accepted.len()], "{accepted:?}");
    assert_eq!(refused_results, vec![false; refused.len()], "{refused:?}");
}

#[test]
fn a_machine_with_room_takes_its_slots_less_the_running_tasks() {
    // Arrange
    let report = report();

    // Act
    let free: Vec<u32> = (0..=4)
        .map(|running| free_slots(&report, running))
        .collect();
    let reasons: Vec<Option<NoSlots>> = (0..=4).map(|running| no_slots(&report, running)).collect();

    // Assert
    assert_eq!(free, [4, 3, 2, 1, 0]);
    assert_eq!(reasons, [None, None, None, None, Some(NoSlots::Busy)]);
}

#[test]
fn more_running_tasks_than_slots_leave_none_free() {
    // Arrange
    let report = report();

    // Act
    let free = free_slots(&report, 9);

    // Assert
    assert_eq!(free, 0);
    assert_eq!(no_slots(&report, 9), Some(NoSlots::Busy));
}

#[test]
fn a_load_at_the_cores_leaves_no_slot_before_any_other_reason() {
    // Arrange
    let saturated = WorkerReport {
        load_1m: 8.0,
        memory_pressure: MemoryPressure::Critical,
        disk_free_gb: 0,
        ..report()
    };
    let below = WorkerReport {
        load_1m: 7.99,
        ..report()
    };

    // Act
    let (saturated_free, below_free) = (free_slots(&saturated, 0), free_slots(&below, 0));

    // Assert
    assert_eq!(saturated_free, 0);
    assert_eq!(no_slots(&saturated, 4), Some(NoSlots::Load));
    assert_eq!(below_free, 4);
}

#[test]
fn memory_pressure_that_is_not_normal_leaves_no_slot_before_disk() {
    // Arrange
    let pressures = [MemoryPressure::Warn, MemoryPressure::Critical];

    for memory_pressure in pressures {
        let report = WorkerReport {
            disk_free_gb: 0,
            memory_pressure,
            ..report()
        };

        // Act
        let free = free_slots(&report, 0);

        // Assert
        assert_eq!(free, 0);
        assert_eq!(no_slots(&report, 4), Some(NoSlots::Memory));
    }
}

#[test]
fn disk_below_the_default_floor_leaves_no_slot_and_the_floor_itself_takes_work() {
    // Arrange
    let low = WorkerReport {
        disk_free_gb: DISK_FLOOR_GB - 1,
        ..report()
    };
    let floor = WorkerReport {
        disk_free_gb: DISK_FLOOR_GB,
        ..report()
    };

    // Act
    let (low_free, floor_free) = (free_slots(&low, 0), free_slots(&floor, 0));

    // Assert
    assert_eq!(low.floor_gb(), DISK_FLOOR_GB);
    assert_eq!(low_free, 0);
    assert_eq!(no_slots(&low, 4), Some(NoSlots::Disk));
    assert_eq!(floor_free, 4);
}

#[test]
fn a_report_sets_its_own_disk_floor() {
    // Arrange
    let lower = WorkerReport {
        disk_floor_gb: Some(20),
        disk_free_gb: 30,
        ..report()
    };
    let higher = WorkerReport {
        disk_floor_gb: Some(200),
        ..report()
    };

    // Act
    let (lower_free, higher_free) = (free_slots(&lower, 0), free_slots(&higher, 0));

    // Assert
    assert_eq!(lower.floor_gb(), 20);
    assert_eq!(lower_free, 4);
    assert_eq!(higher_free, 0);
    assert_eq!(no_slots(&higher, 0), Some(NoSlots::Disk));
}

#[test]
fn a_worker_is_online_until_the_offline_window_has_passed() {
    // Arrange
    let reported_at_ms = 1_000_000;

    // Act
    let fresh = is_online(reported_at_ms, reported_at_ms);
    let last_moment = is_online(reported_at_ms, reported_at_ms + WORKER_OFFLINE_AFTER_MS);
    let offline = is_online(reported_at_ms, reported_at_ms + WORKER_OFFLINE_AFTER_MS + 1);

    // Assert
    assert!(fresh);
    assert!(last_moment);
    assert!(!offline);
}

#[test]
fn a_report_from_the_future_reads_online() {
    // Arrange
    let now_ms = 5;

    // Act
    let online = is_online(now_ms + 10, now_ms);

    // Assert
    assert!(online);
}

#[test]
fn a_worker_is_its_report_beside_what_follows_from_it() -> Result<(), serde_json::Error> {
    // Arrange
    let worker = Worker {
        free_slots: 3,
        online: true,
        reported_at_ms: 42,
        report: report(),
        running: vec![RunningTask {
            number: 7,
            project: "widgets".to_owned(),
            stale: false,
            title: "Ship the widget".to_owned(),
        }],
    };

    // Act
    let json = serde_json::to_string(&worker)?;
    let back: Worker = serde_json::from_str(&json)?;

    // Assert
    assert_eq!(
        json,
        r#"{"free_slots":3,"online":true,"report":{"cores":8,"disk_free_gb":120,"disk_total_gb":500,"load_1m":2.5,"load_5m":2.0,"load_15m":1.5,"max_slots":4,"memory_pressure":"normal","name":"studio","pool":"home","repositories":["octo/widgets"]},"reported_at_ms":42,"running":[{"number":7,"project":"widgets","stale":false,"title":"Ship the widget"}]}"#
    );
    assert_eq!(back, worker);

    Ok(())
}

#[test]
fn a_worker_read_without_running_tasks_runs_none() -> Result<(), serde_json::Error> {
    // Arrange
    let json = r#"{"free_slots":4,"online":false,"report":{"cores":8,"disk_free_gb":120,"disk_total_gb":500,"load_1m":2.5,"load_5m":2.0,"load_15m":1.5,"max_slots":4,"memory_pressure":"normal","name":"studio","pool":"home"},"reported_at_ms":42}"#;

    // Act
    let worker: Worker = serde_json::from_str(json)?;

    // Assert
    assert_eq!(worker.running, Vec::new());

    Ok(())
}

#[test]
fn only_running_tasks_that_are_not_stale_use_a_slot() {
    // Arrange
    let task = |number: u64, stale: bool| RunningTask {
        number,
        project: "widgets".to_owned(),
        stale,
        title: format!("Task {number}"),
    };
    let running = [task(1, false), task(2, true), task(3, false)];

    // Act
    let used = slots_used(&running);
    let free = free_slots(&report(), used);

    // Assert
    assert_eq!(used, 2);
    assert_eq!(free, 2);
}

#[test]
fn a_report_without_repositories_or_floor_lists_none_and_pressure_is_snake_case()
-> Result<(), serde_json::Error> {
    // Arrange
    let json = r#"{"cores":2,"disk_free_gb":50,"disk_total_gb":60,"load_1m":0,"load_5m":0,"load_15m":0,"max_slots":2,"memory_pressure":"critical","name":"a","pool":"b"}"#;
    let floored = r#"{"cores":2,"disk_floor_gb":5,"disk_free_gb":50,"disk_total_gb":60,"load_1m":0,"load_5m":0,"load_15m":0,"max_slots":2,"memory_pressure":"normal","name":"a","pool":"b"}"#;

    // Act
    let report: WorkerReport = serde_json::from_str(json)?;
    let floored: WorkerReport = serde_json::from_str(floored)?;

    // Assert
    assert_eq!(report.repositories, Vec::<String>::new());
    assert_eq!(report.disk_floor_gb, None);
    assert_eq!(floored.disk_floor_gb, Some(5));
    assert!(serde_json::to_string(&floored)?.contains(r#""disk_floor_gb":5"#));
    assert_eq!(serde_json::to_string(&NoSlots::Load)?, r#""load""#);
    assert_eq!(report.memory_pressure, MemoryPressure::Critical);
    assert_eq!(serde_json::to_string(&NoSlots::Disk)?, r#""disk""#);
    assert_eq!(serde_json::to_string(&MemoryPressure::Warn)?, r#""warn""#);

    Ok(())
}

#[test]
fn a_pressure_is_kept_by_the_name_its_json_form_uses_and_read_back() -> Result<(), serde_json::Error>
{
    // Arrange
    let pressures = [
        MemoryPressure::Normal,
        MemoryPressure::Warn,
        MemoryPressure::Critical,
    ];

    for pressure in pressures {
        // Act
        let json = serde_json::to_string(&pressure)?;
        let parsed = MemoryPressure::parse(pressure.as_str());

        // Assert
        assert_eq!(json, format!("\"{}\"", pressure.as_str()));
        assert_eq!(parsed, Some(pressure));
    }
    assert_eq!(MemoryPressure::parse("Normal"), None);

    Ok(())
}

/// Returns a ready task done in `repository`, with no forecast.
fn ready(repository: Option<&str>) -> TaskSummary {
    TaskSummary {
        research_outcome: None,
        time_box_ends_at_ms: None,
        blocked: None,
        broken: None,
        closed_at_ms: None,
        first_claimed_at_ms: None,
        follows_up: None,
        holder: None,
        human_input: None,
        human_input_recorded: None,
        kind: TaskKind::Task,
        link: None,
        milestone: 1,
        number: 3,
        repository: repository.map(str::to_owned),
        state: TaskState::Unclaimed,
        title: "Fix the relay reconnect".to_owned(),
        updated_at_ms: 0,
        waits_on: None,
        waits_on_milestones: None,
    }
}

/// Returns a forecast of `level` due `when`.
fn forecast(level: Level, when: When) -> HumanInput {
    HumanInput {
        kind: Some(Kind::Decision),
        level,
        set_at_ms: 0,
        topic: None,
        what: Some("Which flag name?".to_owned()),
        when: Some(when),
    }
}

#[test]
fn a_worker_serves_a_project_that_lists_a_repository_it_has_whatever_its_case() {
    // Arrange
    let report = report();

    // Act
    let listed = serves(&report, &["acme/app".to_owned(), "Octo/Widgets".to_owned()]);
    let other = serves(&report, &["acme/app".to_owned()]);
    let none = serves(&report, &[]);

    // Assert
    assert!(listed);
    assert!(!other);
    assert!(!none);
}

#[test]
fn a_worker_takes_tasks_and_bugs_of_its_repositories_only() {
    // Arrange
    let report = report();
    let bug = TaskSummary {
        kind: TaskKind::Bug,
        ..ready(Some("OCTO/widgets"))
    };
    let checkpoint = TaskSummary {
        kind: TaskKind::Checkpoint,
        ..ready(Some("octo/widgets"))
    };

    // Act
    let taken = [
        takes(&report, &ready(Some("octo/widgets"))),
        takes(&report, &bug),
        takes(&report, &checkpoint),
        takes(&report, &ready(Some("acme/app"))),
        takes(&report, &ready(None)),
    ];

    // Assert
    assert_eq!(taken, [true, true, false, false, false]);
}

#[test]
fn a_worker_leaves_a_task_that_waits_for_an_answer_before_it_starts_or_while_it_runs() {
    // Arrange
    let report = report();
    let with = |level, when| TaskSummary {
        human_input: Some(forecast(level, when)),
        ..ready(Some("octo/widgets"))
    };
    let answered = TaskSummary {
        human_input_recorded: Some(HumanInputRecorded {
            at_ms: 1,
            by: "octocat".to_owned(),
            text: "Call it relay-keepalive.".to_owned(),
            topic: None,
        }),
        ..with(Level::Required, When::MidWork)
    };

    // Act
    let taken = [
        takes(&report, &with(Level::Required, When::BeforeStart)),
        takes(&report, &with(Level::Required, When::MidWork)),
        takes(&report, &with(Level::Required, When::AtLanding)),
        takes(&report, &with(Level::Certain, When::MidWork)),
        takes(&report, &answered),
    ];

    // Assert
    assert_eq!(taken, [false, false, true, true, true]);
}
