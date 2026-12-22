use ag_sync_types::limit::{
    WORKER_CORES_MAX, WORKER_DISK_GB_MAX, WORKER_LOAD_MAX, WORKER_OFFLINE_AFTER_MS,
    WORKER_SLOTS_MAX, WORKERS_MAX,
};
use ag_sync_types::worker::{MemoryPressure, RunningTask, WorkerReport};

use crate::domain::account::Account;
use crate::domain::project::ProjectKey;
use crate::domain::refusal::Refusal;
use crate::domain::task::{Hold, Staleness};
use crate::domain::worker::{Reported, WorkerClaim, check, check_removal, check_room, key};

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
        name: "Studio-1".to_owned(),
        pool: "home.lab".to_owned(),
        repositories: vec!["octo/widgets".to_owned()],
    }
}

fn message(refusal: Refusal) -> String {
    match refusal {
        Refusal::Invalid(message) | Refusal::LimitReached(message) => message,
        other => format!("{other:?}"),
    }
}

#[test]
fn a_valid_report_is_kept_whole() {
    // Arrange
    let report = report();

    // Act
    let checked = check(report.clone());

    // Assert
    assert_eq!(checked, Ok(report));
}

#[test]
fn a_name_and_a_pool_are_plain_ascii_of_a_bounded_length() {
    // Arrange
    let long = "x".repeat(65);
    let refused = [
        "",
        "two words",
        "slash/name",
        "ålice",
        "tab\t",
        ".",
        "..",
        "...",
        long.as_str(),
    ];

    for value in refused {
        for field in ["name", "pool"] {
            let report = if field == "name" {
                WorkerReport {
                    name: value.to_owned(),
                    ..report()
                }
            } else {
                WorkerReport {
                    pool: value.to_owned(),
                    ..report()
                }
            };

            // Act
            let refusal = check(report);

            // Assert
            let text = refusal.map_err(message).err().unwrap_or_default();
            assert!(
                text.starts_with(&format!("{field} must be 1 to 64")),
                "{field} {value:?}: {text}"
            );
        }
    }
    let longest = WorkerReport {
        name: "x".repeat(64),
        ..report()
    };
    assert!(check(longest).is_ok());
}

#[test]
fn the_slots_are_one_to_the_limit() {
    // Arrange
    let refused = [0, WORKER_SLOTS_MAX + 1];
    let accepted = [1, WORKER_SLOTS_MAX];

    for slots in refused {
        // Act
        let refusal = check(WorkerReport {
            max_slots: slots,
            ..report()
        });

        // Assert
        let text = refusal.map_err(message).err().unwrap_or_default();
        assert!(text.starts_with("max_slots must be 1 to 32"), "{text}");
    }
    for slots in accepted {
        assert!(
            check(WorkerReport {
                max_slots: slots,
                ..report()
            })
            .is_ok()
        );
    }
}

fn refused(report: WorkerReport) -> String {
    check(report).map_err(message).err().unwrap_or_default()
}

#[test]
fn the_cores_are_one_to_the_limit() {
    // Arrange
    let refused_cores = [0, WORKER_CORES_MAX + 1];

    for cores in refused_cores {
        // Act
        let text = refused(WorkerReport { cores, ..report() });

        // Assert
        assert!(text.starts_with("cores must be 1 to 4096"), "{text}");
    }
    for cores in [1, WORKER_CORES_MAX] {
        assert!(check(WorkerReport { cores, ..report() }).is_ok());
    }
}

#[test]
fn each_load_average_is_zero_to_the_limit_and_named_when_it_is_not() {
    // Arrange
    let over = f64::from(WORKER_LOAD_MAX) + 1.0;
    let cases = [
        (
            "load_1m",
            WorkerReport {
                load_1m: -0.1,
                ..report()
            },
        ),
        (
            "load_5m",
            WorkerReport {
                load_5m: over,
                ..report()
            },
        ),
        (
            "load_15m",
            WorkerReport {
                load_15m: f64::NAN,
                ..report()
            },
        ),
    ];

    for (field, report) in cases {
        // Act
        let text = refused(report);

        // Assert
        assert!(
            text.starts_with(&format!("{field} must be 0 to 100000")),
            "{text}"
        );
    }
    let edges = WorkerReport {
        load_1m: 0.0,
        load_5m: f64::from(WORKER_LOAD_MAX),
        ..report()
    };
    assert!(check(edges).is_ok());
}

#[test]
fn the_disk_is_at_most_the_limit_and_its_free_part_at_most_its_size() {
    // Arrange
    let too_large = WorkerReport {
        disk_total_gb: WORKER_DISK_GB_MAX + 1,
        ..report()
    };
    let more_free_than_total = WorkerReport {
        disk_free_gb: 501,
        ..report()
    };
    let high_floor = WorkerReport {
        disk_floor_gb: Some(WORKER_DISK_GB_MAX + 1),
        ..report()
    };
    let largest = WorkerReport {
        disk_floor_gb: Some(WORKER_DISK_GB_MAX),
        disk_free_gb: WORKER_DISK_GB_MAX,
        disk_total_gb: WORKER_DISK_GB_MAX,
        ..report()
    };

    // Act
    let texts = [
        refused(too_large),
        refused(more_free_than_total),
        refused(high_floor),
    ];

    // Assert
    assert!(
        texts[0].starts_with("disk_total_gb must be at most 1000000"),
        "{}",
        texts[0]
    );
    assert!(
        texts[1].starts_with("disk_free_gb must be at most disk_total_gb"),
        "{}",
        texts[1]
    );
    assert!(
        texts[2].starts_with("disk_floor_gb must be at most 1000000"),
        "{}",
        texts[2]
    );
    assert!(check(largest).is_ok());
}

#[test]
fn repositories_are_listed_once_and_each_names_a_repository() {
    // Arrange
    let repeated = WorkerReport {
        repositories: vec![
            " octo/widgets ".to_owned(),
            "OCTO/Widgets".to_owned(),
            "octo/gadgets".to_owned(),
        ],
        ..report()
    };
    let malformed = WorkerReport {
        repositories: vec!["widgets".to_owned()],
        ..report()
    };
    let many = WorkerReport {
        repositories: (0..21)
            .map(|number| format!("octo/repo-{number}"))
            .collect(),
        ..report()
    };

    // Act
    let collapsed = check(repeated).map(|checked| checked.repositories);
    let named = check(malformed).map_err(message);
    let counted = check(many).map_err(message);

    // Assert
    assert_eq!(
        collapsed,
        Ok(vec!["octo/widgets".to_owned(), "octo/gadgets".to_owned()])
    );
    assert!(
        named
            .err()
            .is_some_and(|text| text.starts_with("repositories must name"))
    );
    assert!(
        counted
            .err()
            .is_some_and(|text| text.starts_with("repositories names 21"))
    );
}

#[test]
fn a_name_is_kept_once_whatever_its_letter_case() {
    // Arrange
    let names = ["Studio", "STUDIO", "studio"];

    // Act
    let keys: Vec<String> = names.iter().map(|name| key(name)).collect();

    // Assert
    assert_eq!(keys, ["studio", "studio", "studio"]);
}

#[test]
fn an_account_takes_workers_up_to_its_limit() {
    // Arrange
    let held = [0, WORKERS_MAX - 1];

    // Act
    let full = check_room(WORKERS_MAX);
    let over = check_room(WORKERS_MAX + 1);

    // Assert
    for count in held {
        assert_eq!(check_room(count), Ok(()));
    }
    assert!(matches!(full, Err(Refusal::LimitReached(text)) if text.contains("50 workers")));
    assert!(matches!(over, Err(Refusal::LimitReached(_))));
}

#[test]
fn an_online_worker_is_not_removed_and_an_offline_one_is() {
    // Arrange
    let reported = Reported {
        report: report(),
        reported_at_ms: 1_000,
    };

    // Act
    let online = check_removal(&reported, 1_000 + WORKER_OFFLINE_AFTER_MS);
    let offline = check_removal(&reported, 1_000 + WORKER_OFFLINE_AFTER_MS + 1);

    // Assert
    assert_eq!(online, Err(Refusal::WorkerOnline("Studio-1".to_owned())));
    assert_eq!(offline, Ok(()));
}

#[test]
fn the_view_of_a_report_counts_its_free_slots_and_whether_it_is_online() {
    // Arrange
    let reported = Reported {
        report: report(),
        reported_at_ms: 1_000,
    };

    // Act
    let fresh = reported.view(at(1_000), &[claim(1, Some("studio-1"), 1_000)]);
    let silent = reported.view(at(1_000 + WORKER_OFFLINE_AFTER_MS + 1), &[]);

    // Assert
    assert_eq!(
        (fresh.free_slots, fresh.online, fresh.reported_at_ms),
        (3, true, 1_000)
    );
    assert_eq!(fresh.report, report());
    assert_eq!((silent.free_slots, silent.online), (4, false));
}

#[test]
fn a_worker_runs_the_live_claims_that_name_it_and_only_fresh_ones_use_a_slot() {
    // Arrange
    let reported = Reported {
        report: report(),
        reported_at_ms: 10_000,
    };
    let claims = [
        claim(1, Some("STUDIO-1"), 10_000),
        claim(2, Some("laptop"), 10_000),
        claim(3, None, 10_000),
        claim(4, Some("Studio-1"), 10_000 - STALE_AFTER_MS - 1),
    ];

    // Act
    let worker = reported.view(at(10_000), &claims);

    // Assert
    assert_eq!(
        worker.running,
        [
            RunningTask {
                number: 1,
                project: "acme".to_owned(),
                stale: false,
                title: "Task 1".to_owned(),
            },
            RunningTask {
                number: 4,
                project: "acme".to_owned(),
                stale: true,
                title: "Task 4".to_owned(),
            },
        ]
    );
    assert_eq!(worker.free_slots, 3);
}

/// The stale threshold of the views these tests read.
const STALE_AFTER_MS: u64 = 5_000;

/// Returns the staleness at `now_ms` with [`STALE_AFTER_MS`].
fn at(now_ms: u64) -> Staleness {
    Staleness {
        now_ms,
        stale_after_ms: STALE_AFTER_MS,
    }
}

/// Returns a live claim of task `number` of the project `acme`, for the
/// worker `worker`, last active at `active_at_ms`.
fn claim(number: u64, worker: Option<&str>, active_at_ms: u64) -> WorkerClaim {
    WorkerClaim {
        hold: Hold {
            account: Account {
                github_id: 7,
                github_login: "octocat".to_owned(),
            },
            claimed_at_ms: active_at_ms,
            last_activity_at_ms: active_at_ms,
            session: None,
            worker: worker.map(str::to_owned),
            held_until_ms: None,
        },
        number,
        project: ProjectKey::parse("acme").expect("a key"),
        title: format!("Task {number}"),
    }
}
