//! Tests of attributing system notes and closings to the merge requests and
//! commits that caused them.

use std::collections::BTreeMap;

use crate::forge_text::gitlab::notes::{Events, Ledger, attribute};
use crate::forge_text::gitlab::state::{Closing, Merge, Note, Record};
use crate::forge_text::observation::Effects;
use crate::forge_text::state::Variant;

/// A merge request of a case, merged with a squash commit when `squash`.
fn record(id: &str, role: &str, number: u64, squash: Option<&str>) -> Record {
    Record {
        base: Some(format!("base-{number}")),
        id: id.to_string(),
        merge: Some(Merge {
            sha: format!("merge-{number}"),
            squash: squash.map(str::to_string),
        }),
        number: Some(number),
        oid: Some(format!("oid-{number}")),
        request_id: Some(number * 100),
        role: role.to_string(),
        variant: "cleaned".to_string(),
        ..Record::default()
    }
}

fn note(id: u64, body: &str, created_at: &str) -> (u64, Note) {
    (
        id,
        Note {
            body: body.to_string(),
            created_at: created_at.to_string(),
            id,
        },
    )
}

fn closing(
    id: u64,
    request: Option<u64>,
    commit: Option<&str>,
    created_at: &str,
) -> (u64, Closing) {
    (
        id,
        Closing {
            created_at: created_at.to_string(),
            id,
            source_commit: commit.map(str::to_string),
            source_merge_request_id: request,
        },
    )
}

/// Records of the three roles, one merge request each.
fn records() -> [Record; 3] {
    [
        record("title", "A", 1, Some("squash-1")),
        record("body", "B", 2, Some("squash-2")),
        record("commit", "C", 3, None),
    ]
}

#[test]
fn every_kind_of_cause_is_attributed_to_the_channel_it_came_through() -> Result<(), String> {
    // Arrange
    let records = records();
    let refs = records.iter().collect::<Vec<_>>();
    let ledger = Ledger::new(&refs, &[]);
    let notes = BTreeMap::from([
        note(1, "mentioned in merge request !1", "2026-12-04T10:00:01Z"),
        note(
            2,
            "mentioned in merge request other/project!2",
            "2026-12-04T10:00:02Z",
        ),
        note(3, "mentioned in commit oid-3", "2026-12-04T10:00:03Z"),
        note(4, "mentioned in commit squash-2", "2026-12-04T10:00:04Z"),
        note(
            5,
            "mentioned in commit other/project@merge-1",
            "2026-12-04T10:00:05Z",
        ),
        note(6, "mentioned in commit merge-3", "2026-12-04T10:00:06Z"),
    ]);
    let closings = BTreeMap::from([
        closing(10, Some(100), None, "2026-12-04T10:00:07Z"),
        closing(11, None, Some("squash-2"), "2026-12-04T10:00:08Z"),
        closing(12, Some(300), None, "2026-12-04T10:00:09Z"),
    ]);
    let mut effects = Effects::default();

    // Act
    attribute(
        &mut effects,
        &ledger,
        &Events {
            closings: &closings,
            notes: &notes,
            since: "2026-12-04T10:00:00Z",
        },
    )?;

    // Assert
    let of = |id: &str, channel: &'static str| effects.of(id, Variant::Cleaned, channel);
    assert_eq!(of("title", "mr_title"), ["issue_reference"]);
    assert_eq!(
        of("title", "squash_subject"),
        ["closes_issue", "issue_reference"]
    );
    assert_eq!(of("body", "mr_body"), ["issue_reference"]);
    assert_eq!(
        of("body", "squash_message"),
        ["closes_issue", "issue_reference"]
    );
    assert_eq!(
        of("commit", "commit_message"),
        ["closes_issue", "issue_reference"]
    );

    Ok(())
}

#[test]
fn events_before_the_run_began_are_ignored() {
    // Arrange
    let records = records();
    let refs = records.iter().collect::<Vec<_>>();
    let ledger = Ledger::new(&refs, &[]);
    let notes = BTreeMap::from([
        note(1, "mentioned in merge request !1", "2026-12-04T10:00:01Z"),
        note(2, "mentioned in merge request !99", "2026-12-03T10:00:00Z"),
    ]);
    let closings = BTreeMap::from([
        closing(10, Some(100), None, "2026-12-04T10:00:07Z"),
        closing(11, Some(9900), None, "2026-12-03T10:00:00Z"),
    ]);
    let mut effects = Effects::default();

    // Act
    let result = attribute(
        &mut effects,
        &ledger,
        &Events {
            closings: &closings,
            notes: &notes,
            since: "2026-12-04T10:00:00Z",
        },
    );

    // Assert
    assert_eq!(result, Ok(()));
}

#[test]
fn notes_that_name_no_cause_are_not_events() {
    // Arrange
    let records = records();
    let refs = records.iter().collect::<Vec<_>>();
    let ledger = Ledger::new(&refs, &[]);
    let notes = BTreeMap::from([
        note(1, "mentioned in merge request !1", "2026-12-04T10:00:01Z"),
        note(2, "added ~label", "2026-12-04T10:00:02Z"),
        note(3, "mentioned in merge request ", "2026-12-04T10:00:03Z"),
        note(4, "mentioned in merge request !x", "2026-12-04T10:00:04Z"),
        note(5, "mentioned in commit ", "2026-12-04T10:00:05Z"),
    ]);
    let closings = BTreeMap::from([closing(10, Some(100), None, "2026-12-04T10:00:07Z")]);
    let mut effects = Effects::default();

    // Act
    let result = attribute(
        &mut effects,
        &ledger,
        &Events {
            closings: &closings,
            notes: &notes,
            since: "2026-12-04T10:00:00Z",
        },
    );

    // Assert
    assert_eq!(result, Ok(()));
}

#[test]
fn what_a_replaced_merge_request_caused_is_skipped_without_error() {
    // Arrange
    let records = records();
    let refs = records.iter().collect::<Vec<_>>();
    let superseded = [record("old", "A", 8, Some("squash-8"))];
    let ledger = Ledger::new(&refs, &superseded);
    let notes = BTreeMap::from([
        note(1, "mentioned in merge request !1", "2026-12-04T10:00:01Z"),
        note(2, "mentioned in merge request !8", "2026-12-04T10:00:02Z"),
        note(3, "mentioned in commit squash-8", "2026-12-04T10:00:03Z"),
        note(4, "mentioned in commit oid-8", "2026-12-04T10:00:04Z"),
        note(5, "mentioned in commit base-8", "2026-12-04T10:00:05Z"),
    ]);
    let closings = BTreeMap::from([
        closing(10, Some(100), None, "2026-12-04T10:00:07Z"),
        closing(11, Some(800), None, "2026-12-04T10:00:08Z"),
    ]);
    let mut effects = Effects::default();

    // Act
    let result = attribute(
        &mut effects,
        &ledger,
        &Events {
            closings: &closings,
            notes: &notes,
            since: "2026-12-04T10:00:00Z",
        },
    );

    // Assert
    assert_eq!(result, Ok(()));
    assert_eq!(
        effects.of("old", Variant::Cleaned, "mr_title"),
        Vec::<&str>::new()
    );
}

#[test]
fn an_event_no_merge_request_owns_is_an_error() {
    // Arrange
    let records = records();
    let refs = records.iter().collect::<Vec<_>>();
    let ledger = Ledger::new(&refs, &[]);
    let notes = BTreeMap::from([
        note(1, "mentioned in merge request !1", "2026-12-04T10:00:01Z"),
        note(2, "mentioned in merge request !77", "2026-12-04T10:00:02Z"),
        note(3, "mentioned in commit unknown-sha", "2026-12-04T10:00:03Z"),
    ]);
    let closings = BTreeMap::from([
        closing(10, Some(100), None, "2026-12-04T10:00:07Z"),
        closing(11, Some(7700), None, "2026-12-04T10:00:08Z"),
        closing(12, None, Some("unknown-sha"), "2026-12-04T10:00:09Z"),
        closing(13, None, None, "2026-12-04T10:00:10Z"),
    ]);
    let mut effects = Effects::default();

    // Act
    let result = attribute(
        &mut effects,
        &ledger,
        &Events {
            closings: &closings,
            notes: &notes,
            since: "2026-12-04T10:00:00Z",
        },
    );

    // Assert
    let message = result.err().unwrap_or_default();
    assert!(message.contains("events no merge request owns"));
    for cause in ["Number(77)", "unknown-sha", "Request(7700)", "Unknown"] {
        assert!(message.contains(cause), "{cause} in {message}");
    }
}

#[test]
fn a_run_that_never_showed_a_closing_or_a_reference_is_an_error() {
    // Arrange
    let records = records();
    let refs = records.iter().collect::<Vec<_>>();
    let ledger = Ledger::new(&refs, &[]);
    let mentions = BTreeMap::from([note(
        1,
        "mentioned in merge request !1",
        "2026-12-04T10:00:01Z",
    )]);
    let closings = BTreeMap::from([closing(10, Some(100), None, "2026-12-04T10:00:07Z")]);
    let nothing = BTreeMap::new();
    let nobody = BTreeMap::new();

    for (notes, closings) in [(&mentions, &nobody), (&nothing, &closings)] {
        let mut effects = Effects::default();

        // Act
        let result = attribute(
            &mut effects,
            &ledger,
            &Events {
                closings,
                notes,
                since: "2026-12-04T10:00:00Z",
            },
        );

        // Assert
        assert!(result.is_err_and(|message| message.contains("attributed")));
    }
}

#[test]
fn a_record_with_an_unknown_role_is_left_out_of_the_ledger() {
    // Arrange
    let broken = record("broken", "Z", 4, Some("squash-4"));
    let title = record("title", "A", 1, Some("squash-1"));
    let ledger = Ledger::new(&[&broken, &title], &[]);
    let notes = BTreeMap::from([
        note(1, "mentioned in merge request !1", "2026-12-04T10:00:01Z"),
        note(2, "mentioned in merge request !4", "2026-12-04T10:00:02Z"),
    ]);
    let closings = BTreeMap::from([closing(10, Some(100), None, "2026-12-04T10:00:07Z")]);
    let mut effects = Effects::default();

    // Act
    let result = attribute(
        &mut effects,
        &ledger,
        &Events {
            closings: &closings,
            notes: &notes,
            since: "2026-12-04T10:00:00Z",
        },
    );

    // Assert
    assert!(result.is_err_and(|message| message.contains("Number(4)")));
}

#[test]
fn a_record_that_did_not_get_far_owns_only_what_it_has() {
    // Arrange
    let opened = Record {
        id: "opened".to_string(),
        role: "C".to_string(),
        variant: "cleaned".to_string(),
        ..Record::default()
    };
    let ledger = Ledger::new(&[&opened], &[]);
    let notes = BTreeMap::from([note(
        1,
        "mentioned in merge request !1",
        "2026-12-04T10:00:01Z",
    )]);
    let closings = BTreeMap::new();
    let mut effects = Effects::default();

    // Act
    let result = attribute(
        &mut effects,
        &ledger,
        &Events {
            closings: &closings,
            notes: &notes,
            since: "2026-12-04T10:00:00Z",
        },
    );

    // Assert
    assert!(result.is_err_and(|message| message.contains("Number(1)")));
}
