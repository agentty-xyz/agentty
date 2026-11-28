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
            }),
        ),
        (
            30 * GIB,
            16 * GIB,
            Err(GraphBlockedReason::DiskSpace {
                free: 30 * GIB,
                needed: 32 * GIB,
            }),
        ),
        (40 * GIB, 16 * GIB, Ok(())),
    ];

    for (free, largest_sibling, expected) in cases {
        // Act
        let decision = floor.admit(free, largest_sibling);

        // Assert
        assert_eq!(decision, expected, "{free} free, {largest_sibling} sibling");
    }
    assert_eq!(DiskSpaceFloor::ALL[0].admit(0, 0), Ok(()));
    assert_eq!(
        DiskSpaceFloor::ALL[0].admit(GIB, u64::MAX),
        Err(GraphBlockedReason::DiskSpace {
            free: GIB,
            needed: u64::MAX,
        })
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
