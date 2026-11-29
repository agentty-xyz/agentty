//! Graph writer limit, disk space floor, and disk admission tests.

use std::num::NonZeroUsize;

use ag_session::GraphBlockedReason;

use crate::domain::graph_resource::{
    DiskSpaceFloor, GRAPH_DISPATCH_CAPACITY, GraphWriterLimit, format_gib,
};

const GIB: u64 = 1 << 30;

fn count(value: usize) -> NonZeroUsize {
    NonZeroUsize::new(value).expect("positive count")
}

#[test]
fn automatic_writer_limit_is_half_the_cores_from_two_to_the_dispatch_capacity() {
    // Arrange
    let cases = [
        (1, 2),
        (3, 2),
        (4, 2),
        (5, 2),
        (8, 4),
        (13, 6),
        (16, 8),
        (32, 8),
    ];

    for (cores, expected) in cases {
        // Act
        let limit = GraphWriterLimit::Automatic.resolve(count(cores));

        // Assert
        assert_eq!(limit, count(expected), "{cores} cores");
    }
    assert_eq!(GraphWriterLimit::default(), GraphWriterLimit::Automatic);
    assert_eq!(GraphWriterLimit::Automatic.label(), "Auto");
    assert_eq!(
        GraphWriterLimit::Fixed(count(3)).resolve(count(12)),
        count(3)
    );
    assert_eq!(GraphWriterLimit::Fixed(count(3)).label(), "3");
    assert_eq!(
        GraphWriterLimit::Fixed(count(12)).resolve(count(12)),
        GRAPH_DISPATCH_CAPACITY
    );
}

#[test]
fn writer_limits_round_trip_and_reject_values_outside_one_to_the_dispatch_capacity() {
    // Arrange, Act, Assert
    for limit in GraphWriterLimit::ALL {
        assert_eq!(
            GraphWriterLimit::parse_persisted(&limit.to_persisted()),
            Some(limit)
        );
    }
    assert_eq!(
        GraphWriterLimit::parse_persisted("3"),
        Some(GraphWriterLimit::Fixed(count(3)))
    );
    assert_eq!(
        GraphWriterLimit::parse_persisted("8"),
        Some(GraphWriterLimit::Fixed(GRAPH_DISPATCH_CAPACITY))
    );
    for invalid in ["0", "9", "-1", "", "two", "Auto", "18446744073709551616"] {
        assert_eq!(
            GraphWriterLimit::parse_persisted(invalid),
            None,
            "{invalid}"
        );
    }
}

#[test]
fn disk_floors_round_trip_and_reject_values_outside_zero_to_the_maximum() {
    // Arrange, Act, Assert
    for floor in DiskSpaceFloor::ALL {
        assert_eq!(
            DiskSpaceFloor::parse_persisted(&floor.to_persisted()),
            Some(floor)
        );
    }
    assert_eq!(DiskSpaceFloor::default().gib(), 20);
    assert_eq!(
        DiskSpaceFloor::parse_persisted("0").map(DiskSpaceFloor::gib),
        Some(0)
    );
    assert_eq!(
        DiskSpaceFloor::parse_persisted("1024").map(DiskSpaceFloor::gib),
        Some(DiskSpaceFloor::MAX_GIB)
    );
    for invalid in ["-5", "", "1.5", "lots", "1025", "18446744073709551615"] {
        assert_eq!(DiskSpaceFloor::parse_persisted(invalid), None, "{invalid}");
    }
}

#[test]
fn disk_admission_needs_the_floor_or_twice_the_largest_sibling() {
    // Arrange
    let floor = DiskSpaceFloor::default();
    let cases = [
        (30 * GIB, 0, Ok(())),
        (20 * GIB, 10 * GIB, Ok(())),
        (
            19 * GIB,
            0,
            Err(GraphBlockedReason::DiskSpace {
                free: 19 * GIB,
                needed: 20 * GIB,
                unmeasured: 0,
            }),
        ),
        (
            30 * GIB,
            16 * GIB,
            Err(GraphBlockedReason::DiskSpace {
                free: 30 * GIB,
                needed: 32 * GIB,
                unmeasured: 0,
            }),
        ),
        (40 * GIB, 16 * GIB, Ok(())),
    ];

    for (free, largest_sibling, expected) in cases {
        // Act
        let decision = floor.admit(free, largest_sibling, 0);

        // Assert
        assert_eq!(decision, expected, "{free} free, {largest_sibling} sibling");
    }
    assert_eq!(DiskSpaceFloor::ALL[0].admit(0, 0, 0), Ok(()));
    assert_eq!(
        DiskSpaceFloor::ALL[0].admit(GIB, u64::MAX, usize::MAX),
        Err(GraphBlockedReason::DiskSpace {
            free: GIB,
            needed: u64::MAX,
            unmeasured: usize::MAX,
        })
    );
}

#[test]
fn ten_nodes_ready_together_are_admitted_one_at_a_time_on_one_reading() {
    // Arrange: 21 GiB free, none of the project's worktrees measured yet;
    // each admitted node leaves one more worktree being created.
    let floor = DiskSpaceFloor::default();
    let measured = |unmeasured| floor.admit(21 * GIB, 8 * GIB, unmeasured);

    // Act
    let admitted = (0..10)
        .take_while(|unmeasured| floor.admit(21 * GIB, 0, *unmeasured).is_ok())
        .count();
    let after_measuring = [measured(0), measured(1)];

    // Assert
    assert_eq!(admitted, 1, "the second waits for the first to fill");
    assert_eq!(
        after_measuring,
        [
            Ok(()),
            Err(GraphBlockedReason::DiskSpace {
                free: 21 * GIB,
                needed: 28 * GIB,
                unmeasured: 1,
            })
        ]
    );
}

#[test]
fn unmeasured_worktrees_count_as_the_lower_of_floor_and_default() {
    // Arrange: per selectable floor, what one unmeasured worktree reserves
    // while none of the project's worktrees is measured.
    let cases = [(0, 0), (10, 10), (20, 20), (50, 20), (100, 20)];

    for (floor, reserved) in cases {
        let floor = DiskSpaceFloor::parse_persisted(&floor.to_string()).expect("selectable");

        // Act
        let decision = floor.admit(0, 0, 1);

        // Assert
        let needed = (floor.gib() + reserved) * GIB;
        assert_eq!(
            decision,
            if needed == 0 {
                Ok(())
            } else {
                Err(GraphBlockedReason::DiskSpace {
                    free: 0,
                    needed,
                    unmeasured: 1,
                })
            },
            "{} GiB floor reserves {reserved} GiB",
            floor.gib()
        );
    }
}

#[test]
fn a_measured_sibling_sets_what_an_unmeasured_worktree_counts() {
    // Arrange: 5 GiB free and three worktrees being created.
    let measured = DiskSpaceFloor::ALL[0].admit(5 * GIB, 2 * GIB, 3);

    // Assert
    assert_eq!(
        measured,
        Err(GraphBlockedReason::DiskSpace {
            free: 5 * GIB,
            needed: 10 * GIB,
            unmeasured: 3,
        }),
        "a measured sibling sets what each counts, whatever the floor"
    );
}

#[test]
fn gib_amounts_show_one_decimal_below_ten() {
    // Arrange, Act, Assert
    assert_eq!(format_gib(0), "0.0 GiB");
    assert_eq!(format_gib(GIB / 2), "0.5 GiB");
    assert_eq!(format_gib(9 * GIB + GIB / 2), "9.5 GiB");
    assert_eq!(format_gib(12 * GIB + GIB / 2), "12 GiB");
    assert_eq!(format_gib(20 * GIB), "20 GiB");
    assert_eq!(format_gib(u64::MAX), "17179869183 GiB");
}

#[test]
fn an_offer_keeps_only_what_its_listing_shows_and_counts_the_rest() {
    // Arrange: two worktrees of four directories each, nine listing lines
    // with the total, and one more.
    let directory = |index: u64| super::ReclaimDirectory {
        path: format!("cache-{index}/"),
        size: super::MeasuredSize {
            bytes: index << 20,
            is_lower_bound: false,
        },
    };
    let target = |name: &str| super::ReclaimTarget {
        directories: (1..=4).map(directory).collect(),
        worktree: ag_session::TaskWorktreeId::for_node(&"sess".into(), "graph", name),
    };
    let offer = super::ReclaimOffer {
        omitted: 0,
        targets: vec![target("api"), target("ui")],
    };

    // Act
    let whole = offer.clone().fit(11);
    let cut = offer.clone().fit(10);
    let tiny = offer.fit(3);

    // Assert
    assert_eq!((whole.directory_count(), whole.omitted), (8, 0));
    assert_eq!(
        (cut.targets.len(), cut.directory_count(), cut.omitted),
        (2, 6, 2)
    );
    assert!(
        cut.listing()
            .ends_with("2 more not included; reclaim again for more")
    );
    assert_eq!(cut.listing().lines().count(), 10);
    assert_eq!(
        (tiny.targets.len(), tiny.directory_count(), tiny.omitted),
        (0, 0, 8)
    );
    assert!(tiny.is_empty());
}
