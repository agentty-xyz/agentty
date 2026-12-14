use ag_sync_types::limit::{
    WORKER_DISK_GB_MAX, WORKER_OFFLINE_AFTER_MS, WORKER_SLOTS_MAX, WORKERS_MAX,
};
use ag_sync_types::worker::{MemoryPressure, WorkerReport};

use crate::domain::refusal::Refusal;
use crate::domain::worker::{Reported, check, check_removal, check_room, key, not_found};

fn report() -> WorkerReport {
    WorkerReport {
        free_disk_gb: 120,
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

#[test]
fn the_free_disk_is_at_most_the_limit() {
    // Arrange
    let refused = WorkerReport {
        free_disk_gb: WORKER_DISK_GB_MAX + 1,
        ..report()
    };
    let accepted = WorkerReport {
        free_disk_gb: WORKER_DISK_GB_MAX,
        ..report()
    };

    // Act
    let refusal = check(refused);

    // Assert
    let text = refusal.map_err(message).err().unwrap_or_default();
    assert!(text.starts_with("free_disk_gb must be at most"), "{text}");
    assert!(check(accepted).is_ok());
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
    let online = check_removal(&reported, 1_000 + WORKER_OFFLINE_AFTER_MS - 1);
    let offline = check_removal(&reported, 1_000 + WORKER_OFFLINE_AFTER_MS);

    // Assert
    assert!(
        matches!(online, Err(Refusal::Invalid(text)) if text.starts_with("name \"Studio-1\" is an online worker"))
    );
    assert_eq!(offline, Ok(()));
}

#[test]
fn a_missing_worker_names_the_field() {
    // Arrange
    let refusal = not_found();

    // Act
    let text = message(refusal);

    // Assert
    assert!(text.starts_with("name "));
}

#[test]
fn the_view_of_a_report_counts_its_free_slots_and_whether_it_is_online() {
    // Arrange
    let reported = Reported {
        report: report(),
        reported_at_ms: 1_000,
    };

    // Act
    let fresh = reported.view(1_000, 1);
    let silent = reported.view(1_000 + WORKER_OFFLINE_AFTER_MS, 4);

    // Assert
    assert_eq!(
        (fresh.free_slots, fresh.online, fresh.reported_at_ms),
        (3, true, 1_000)
    );
    assert_eq!(fresh.report, report());
    assert_eq!((silent.free_slots, silent.online), (0, false));
}
