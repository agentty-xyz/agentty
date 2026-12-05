//! State merging and event attribution tests.

use std::collections::BTreeMap;

use serde_json::{Value, json};

use crate::forge_text::observation::Effects;
use crate::forge_text::state::{
    CommitSnapshot, PullSnapshot, Record, Role, State, Variant, WorkflowRun,
};
use crate::forge_text::timeline::{Events, Landed, Ledger, Merged, attribute, closed_at};

fn events(values: Vec<(&str, Vec<Value>)>) -> Events {
    values
        .into_iter()
        .map(|(issue, events)| {
            let by_key = events
                .into_iter()
                .enumerate()
                .map(|(index, event)| (index.to_string(), event))
                .collect();

            (issue.to_string(), by_key)
        })
        .collect()
}

fn snapshots() -> Result<(PullSnapshot, CommitSnapshot), serde_json::Error> {
    let pre = serde_json::from_value(json!({
        "titleHTML": "",
        "bodyHTML": "",
        "closingIssuesReferences": { "nodes": [] },
        "commits": { "nodes": [] },
    }))?;
    let post = serde_json::from_value(json!({
        "messageHeadlineHTML": "",
        "messageBodyHTML": "",
    }))?;

    Ok((pre, post))
}

#[test]
fn an_issue_is_closed_when_its_last_event_before_the_moment_closed_it() {
    // Arrange
    let timeline = events(vec![(
        "1",
        vec![
            json!({ "event": "reopened", "created_at": "2026-01-01T00:00:03Z" }),
            json!({ "event": "closed", "created_at": "2026-01-01T00:00:01Z" }),
            json!({ "event": "labeled", "created_at": "2026-01-01T00:00:02Z" }),
        ],
    )]);

    // Assert
    assert!(!closed_at(&timeline, "1", "2026-01-01T00:00:01Z"));
    assert!(closed_at(&timeline, "1", "2026-01-01T00:00:02Z"));
    assert!(!closed_at(&timeline, "1", "2026-01-01T00:00:09Z"));
    assert!(!closed_at(&timeline, "2", "2026-01-01T00:00:09Z"));
}

#[test]
fn states_merge_with_later_files_replacing_records_and_events_deduplicated()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let directory = tempfile::tempdir()?;
    let mut first = State::default();
    first.prs.insert(
        "a:cleaned:A".to_string(),
        Record::new("a", "cleaned", Role::Title),
    );
    first.timelines = Some(BTreeMap::from([(
        "1".to_string(),
        vec![
            json!({ "id": 7, "event": "x" }),
            json!({ "event": "no-id" }),
        ],
    )]));
    first.runs = Some(vec![WorkflowRun {
        head_sha: "one".to_string(),
        id: 1,
    }]);
    let mut second = State::default();
    let mut replacement = Record::new("a", "cleaned", Role::Title);
    replacement.number = Some(9);
    second.prs.insert("a:cleaned:A".to_string(), replacement);
    second.prs.insert(
        "b:cleaned:A".to_string(),
        Record::new("b", "cleaned", Role::Title),
    );
    second.timelines = Some(BTreeMap::from([(
        "1".to_string(),
        vec![
            json!({ "id": 7, "event": "x" }),
            json!({ "event": "no-id" }),
            json!({ "id": null, "event": "no-id" }),
        ],
    )]));
    second.runs = Some(vec![WorkflowRun {
        head_sha: "two".to_string(),
        id: 2,
    }]);
    let paths = [
        directory.path().join("one.json"),
        directory.path().join("two.json"),
    ];
    first.save(&paths[0])?;
    second.save(&paths[1])?;

    // Act
    let merged = Merged::load(&paths)?;

    // Assert
    assert_eq!(merged.prs.len(), 2);
    assert_eq!(merged.prs["a:cleaned:A"].number, Some(9));
    assert_eq!(merged.superseded.len(), 1);
    assert_eq!(merged.events["1"].len(), 3);
    assert_eq!(merged.run_commits.len(), 2);

    Ok(())
}

#[test]
fn states_without_timelines_and_runs_mean_an_unfinished_run()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("one.json");
    State::default().save(&path)?;
    let only_runs = State {
        runs: Some(Vec::new()),
        ..State::default()
    };
    let runs_path = directory.path().join("two.json");
    only_runs.save(&runs_path)?;

    // Assert
    assert!(Merged::load(std::slice::from_ref(&path)).is_err());
    assert!(Merged::load(&[runs_path]).is_err());
    assert!(Merged::load(&[directory.path().join("missing.json")]).is_err());

    Ok(())
}

fn landed<'record>(
    record: &'record Record,
    number: u64,
    pre: &'record PullSnapshot,
    post: &'record CommitSnapshot,
    merged_at: &'record str,
) -> Landed<'record> {
    Landed {
        category: "closing",
        merge_sha: record.merge.as_ref().map_or("", |merge| merge.sha.as_str()),
        merged_at,
        number,
        oid: record.oid.as_deref().unwrap_or_default(),
        post,
        pre,
        record,
        role: Role::parse(&record.role).unwrap_or(Role::Title),
    }
}

fn pull_requests() -> Result<Vec<Record>, serde_json::Error> {
    let mut records = Vec::new();
    for (role, number) in [(Role::Title, 1), (Role::Body, 2), (Role::Commit, 3)] {
        let mut record = Record::new("a", "control", role);
        record.number = Some(number);
        record.oid = Some(format!("oid{number}"));
        record.merge = Some(serde_json::from_value(
            json!({ "sha": format!("sha{number}") }),
        )?);
        records.push(record);
    }

    Ok(records)
}

fn attributed(timeline: &Events) -> Result<Effects, String> {
    let records = pull_requests().map_err(|error| error.to_string())?;
    let (pre, post) = snapshots().map_err(|error| error.to_string())?;
    let pulls = vec![
        landed(&records[0], 1, &pre, &post, "t1"),
        landed(&records[1], 2, &pre, &post, "t2"),
        landed(&records[2], 3, &pre, &post, "t3"),
    ];
    let mut old = Record::new("a", "control", Role::Title);
    old.number = Some(50);
    old.oid = Some("oldoid".to_string());
    old.merge = serde_json::from_value(json!({ "sha": "oldsha" })).ok();
    let superseded = [old];
    let mut effects = Effects::default();
    attribute(&mut effects, &Ledger::new(&pulls, &superseded), timeline)?;

    Ok(effects)
}

fn complete(extra: Vec<Value>) -> Events {
    let mut all = vec![
        json!({ "event": "cross-referenced", "source": { "issue": { "number": 1 } } }),
        json!({ "event": "referenced", "commit_id": "oid3" }),
        json!({ "event": "closed", "commit_id": "sha1" }),
        json!({ "event": "closed", "created_at": "t2" }),
        json!({ "event": "labeled" }),
    ];
    all.extend(extra);

    events(vec![("1", all)])
}

#[test]
fn every_kind_of_event_is_attributed_to_the_pull_request_that_caused_it() -> Result<(), String> {
    // Act
    let effects = attributed(&complete(vec![
        json!({ "event": "cross-referenced", "source": { "issue": { "number": 50 } } }),
        json!({ "event": "referenced", "commit_id": "oldoid" }),
        json!({ "event": "closed", "commit_id": "oldsha" }),
    ]))?;

    // Assert
    assert_eq!(
        effects.of("a", Variant::Control, "pr_title"),
        ["issue_reference"]
    );
    assert_eq!(
        effects.of("a", Variant::Control, "squash_subject"),
        ["closes_issue"]
    );
    assert_eq!(
        effects.of("a", Variant::Control, "squash_message"),
        ["closes_issue"]
    );
    assert_eq!(
        effects.of("a", Variant::Control, "commit_message"),
        ["issue_reference"]
    );

    Ok(())
}

#[test]
fn an_event_no_pull_request_owns_is_an_error() {
    for extra in [
        json!({ "event": "cross-referenced", "source": { "issue": { "number": 99 } } }),
        json!({ "event": "cross-referenced" }),
        json!({ "event": "referenced", "commit_id": "unknown-commit" }),
        json!({ "event": "closed", "commit_id": "unknown-commit" }),
        json!({ "event": "closed", "created_at": "t0" }),
    ] {
        // Act
        let result = attributed(&complete(vec![extra.clone()]));

        // Assert
        let message = result.err().unwrap_or_default();
        assert!(
            message.starts_with("events no pull request owns: [("),
            "{extra}: {message}"
        );
    }
}

#[test]
fn a_closing_before_every_kept_body_belongs_to_a_replaced_one() -> Result<(), String> {
    // Arrange
    let records = pull_requests().map_err(|error| error.to_string())?;
    let (pre, post) = snapshots().map_err(|error| error.to_string())?;
    let pulls = vec![landed(&records[1], 2, &pre, &post, "t5")];
    let mut replaced = Record::new("a", "control", Role::Body);
    replaced.number = Some(50);
    replaced.merge = serde_json::from_value(json!({ "sha": "oldsha" })).ok();
    let unmerged = Record::new("a", "control", Role::Body);
    let timeline = events(vec![(
        "1",
        vec![json!({ "event": "closed", "created_at": "t1" })],
    )]);

    // Act
    let mut effects = Effects::default();
    let replaced_result = attribute(&mut effects, &Ledger::new(&pulls, &[replaced]), &timeline);
    let unmerged_result = attribute(&mut effects, &Ledger::new(&pulls, &[unmerged]), &timeline);

    // Assert: only the closing's own kind is missing, not an owner.
    assert!(
        replaced_result
            .err()
            .unwrap_or_default()
            .contains("events no pull request owns: []")
    );
    assert!(
        unmerged_result
            .err()
            .unwrap_or_default()
            .contains("events no pull request owns: [(")
    );

    Ok(())
}

#[test]
fn a_kind_of_event_that_never_showed_is_an_error() {
    // Act
    let result = attributed(&events(vec![("1", vec![json!({ "event": "labeled" })])]));

    // Assert
    assert!(
        result
            .err()
            .unwrap_or_default()
            .contains("attributed: Attributed { closed: 0, cross_referenced: 0, referenced: 0 }")
    );
}

#[test]
fn a_closing_with_two_candidates_of_the_same_second_goes_to_the_first() -> Result<(), String> {
    // Arrange
    let records = pull_requests().map_err(|error| error.to_string())?;
    let other = Record::new("b", "control", Role::Body);
    let (pre, post) = snapshots().map_err(|error| error.to_string())?;
    let pulls = vec![
        landed(&records[1], 2, &pre, &post, "t2"),
        landed(&other, 1, &pre, &post, "t2"),
    ];
    let mut effects = Effects::default();
    let timeline = events(vec![(
        "1",
        vec![json!({ "event": "closed", "created_at": "t9" })],
    )]);

    // Act
    let result = attribute(&mut effects, &Ledger::new(&pulls, &[]), &timeline);

    // Assert
    assert!(result.is_err());
    assert_eq!(
        effects.of("a", Variant::Control, "squash_message"),
        ["closes_issue"]
    );
    assert_eq!(
        effects.of("b", Variant::Control, "squash_message"),
        Vec::<&str>::new()
    );

    Ok(())
}
