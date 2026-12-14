use crate::limit::{DISK_FLOOR_GB, WORKER_OFFLINE_AFTER_MS};
use crate::worker::{
    MemoryPressure, NoSlots, Worker, WorkerReport, free_slots, is_online, no_slots,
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
    };

    // Act
    let json = serde_json::to_string(&worker)?;
    let back: Worker = serde_json::from_str(&json)?;

    // Assert
    assert_eq!(
        json,
        r#"{"free_slots":3,"online":true,"report":{"cores":8,"disk_free_gb":120,"disk_total_gb":500,"load_1m":2.5,"load_5m":2.0,"load_15m":1.5,"max_slots":4,"memory_pressure":"normal","name":"studio","pool":"home","repositories":["octo/widgets"]},"reported_at_ms":42}"#
    );
    assert_eq!(back, worker);

    Ok(())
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
