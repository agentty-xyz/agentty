use serde_json::json;

use crate::limit::{
    REVIEW_COMMIT_MAX_CHARS, REVIEW_COMMITS_MAX, REVIEW_FINDINGS_MAX, REVIEW_SCOPE_MAX_CHARS,
    REVIEW_STILL_OPEN_MAX, TITLE_MAX_CHARS,
};
use crate::model::TaskKind;
use crate::review::{
    Commit, Finding, Lens, Outcome, ReviewRecord, ReviewSchedule, ReviewTask, Schedule,
    ScheduleEdit, Severity, check_finish, check_schedule, is_due, next_due, preset, sort,
};

/// Result type for tests.
type TestResult = Result<(), serde_json::Error>;

const DAY_MS: u64 = 86_400_000;
const PULL: &str = "https://github.com/octocat/hello/pull/12";

fn schedule() -> Schedule {
    Schedule {
        enabled: true,
        every_days: 14,
        lens: Lens::Security,
        milestone: 3,
        next_due_at_ms: None,
        on_dependency_change: false,
        scope: "Advisories and secrets".to_owned(),
        time_box_hours: 4,
    }
}

fn finding(title: &str) -> Finding {
    Finding {
        outcome: Outcome::Filed(30),
        severity: Severity::Medium,
        title: title.to_owned(),
    }
}

fn record() -> ReviewRecord {
    ReviewRecord {
        at_ms: 9_000,
        clean: false,
        commits: vec![Commit {
            commit: "4ba12ca42".to_owned(),
            repository: "octocat/hello".to_owned(),
        }],
        findings: vec![finding("An advisory affects the parser")],
        lens: Lens::Security,
        still_open: vec![12],
        task: 40,
    }
}

fn clean_record() -> ReviewRecord {
    ReviewRecord {
        clean: true,
        findings: Vec::new(),
        ..record()
    }
}

fn finish(record: &ReviewRecord) -> Result<Option<ReviewRecord>, String> {
    check_finish(40, TaskKind::Review, Some(record), None)
}

#[test]
fn lenses_and_severities_are_named_as_they_serialize() -> TestResult {
    // Act
    let lenses = serde_json::to_value(Lens::ALL)?;
    let severities = serde_json::to_value(Severity::ALL)?;

    // Assert
    assert_eq!(
        lenses,
        json!([
            "board",
            "security",
            "structure",
            "docs",
            "design",
            "delivery"
        ])
    );
    assert_eq!(lenses, json!(Lens::ALL.map(Lens::as_str)));
    assert_eq!(severities, json!(["high", "medium", "low"]));
    assert_eq!(severities, json!(Severity::ALL.map(Severity::as_str)));
    for lens in Lens::ALL {
        assert_eq!(Lens::parse(lens.as_str()), Some(lens));
        assert_ne!(lens.default_scope(), "");
    }
    for severity in Severity::ALL {
        assert_eq!(Severity::parse(severity.as_str()), Some(severity));
    }
    assert_eq!(Lens::parse("style"), None);
    assert_eq!(Severity::parse("urgent"), None);

    Ok(())
}

#[test]
fn the_preset_holds_the_six_lenses_at_their_agreed_cadences() {
    // Act
    let presets = preset();

    // Assert
    assert_eq!(presets.map(|preset| preset.lens), Lens::ALL);
    let cadence = presets.map(|preset| {
        (
            preset.every_days,
            preset.on_dependency_change,
            preset.time_box_hours,
        )
    });
    assert_eq!(
        cadence,
        [
            (1, false, 1),
            (14, true, 4),
            (30, false, 3),
            (30, false, 2),
            (90, false, 3),
            (90, false, 2),
        ]
    );
}

#[test]
fn a_preset_makes_an_enabled_valid_schedule_in_the_milestone() {
    for preset in preset() {
        // Act
        let made = preset.schedule(7);

        // Assert
        assert_eq!(
            made,
            Schedule {
                enabled: true,
                every_days: preset.every_days,
                lens: preset.lens,
                milestone: 7,
                next_due_at_ms: None,
                on_dependency_change: preset.on_dependency_change,
                scope: preset.lens.default_scope().to_owned(),
                time_box_hours: preset.time_box_hours,
            }
        );
        assert_eq!(check_schedule(&made), Ok(made));
    }
}

#[test]
fn a_schedule_outside_its_limits_is_refused_naming_the_field() {
    // Arrange
    let long = "x".repeat(REVIEW_SCOPE_MAX_CHARS + 1);
    let cases = [
        (
            Schedule {
                every_days: 0,
                ..schedule()
            },
            "every_days must be 1 to 180 whole days",
        ),
        (
            Schedule {
                every_days: 181,
                ..schedule()
            },
            "every_days must be 1 to 180 whole days",
        ),
        (
            Schedule {
                time_box_hours: 0,
                ..schedule()
            },
            "time_box_hours must be 1 to 40 whole hours",
        ),
        (
            Schedule {
                time_box_hours: 41,
                ..schedule()
            },
            "time_box_hours must be 1 to 40 whole hours",
        ),
        (
            Schedule {
                milestone: 0,
                ..schedule()
            },
            "milestone must name a milestone: its number, from 1",
        ),
        (
            Schedule {
                scope: long,
                ..schedule()
            },
            "scope must be at most 1000 characters",
        ),
    ];

    for (case, expected) in cases {
        // Act
        let checked = check_schedule(&case);

        // Assert
        assert_eq!(checked, Err(expected.to_owned()));
    }
}

#[test]
fn a_schedule_at_its_limits_is_kept_with_its_scope_cleaned() {
    // Arrange
    let lowest = Schedule {
        every_days: 1,
        scope: String::new(),
        time_box_hours: 1,
        ..schedule()
    };
    let highest = Schedule {
        every_days: 180,
        scope: "x".repeat(REVIEW_SCOPE_MAX_CHARS),
        time_box_hours: 40,
        ..schedule()
    };
    let messy = Schedule {
        scope: "  First line\r\nSecond\u{200b} line \t".to_owned(),
        ..schedule()
    };

    // Act
    let checked = [&lowest, &highest, &messy].map(check_schedule);

    // Assert
    assert_eq!(checked[0], Ok(lowest));
    assert_eq!(checked[1], Ok(highest));
    assert_eq!(
        checked[2],
        Ok(Schedule {
            scope: "First line\nSecond line".to_owned(),
            ..schedule()
        })
    );
}

#[test]
fn a_review_is_due_when_enabled_and_its_time_came_or_was_never_set() {
    // Arrange
    let at = |next_due_at_ms, enabled, on_dependency_change| Schedule {
        enabled,
        next_due_at_ms,
        on_dependency_change,
        ..schedule()
    };
    let cases = [
        (at(Some(1_000), true, false), 999, false, false),
        (at(Some(1_000), true, false), 1_000, false, true),
        (at(Some(1_000), true, false), 5_000, false, true),
        (at(None, true, false), 0, false, true),
        (at(Some(1_000), false, false), 5_000, false, false),
        (at(None, false, true), 0, true, false),
        (at(Some(1_000), true, false), 999, true, false),
        (at(Some(1_000), true, true), 999, true, true),
        (at(Some(1_000), true, true), 999, false, false),
    ];

    for (case, now_ms, changed, expected) in cases {
        // Act
        let due = is_due(&case, now_ms, changed);

        // Assert
        assert_eq!(due, expected, "{case:?} {now_ms} {changed}");
    }
}

#[test]
fn the_next_review_counts_from_the_last_one_and_never_backfills() {
    // Act
    let after_a_week = next_due(7 * DAY_MS, 14);
    let late = next_due(40 * DAY_MS, 14);
    let daily = next_due(0, 1);
    let overflow = next_due(u64::MAX - 5, 1);
    let huge = next_due(1, u64::MAX);

    // Assert
    assert_eq!(after_a_week, 21 * DAY_MS);
    assert_eq!(late, 54 * DAY_MS);
    assert_eq!(daily, DAY_MS);
    assert_eq!(overflow, u64::MAX);
    assert_eq!(huge, u64::MAX);
}

#[test]
fn finishing_a_review_without_a_record_is_refused() {
    // Act
    let checked = check_finish(40, TaskKind::Review, None, None);

    // Assert
    assert_eq!(
        checked,
        Err(
            "record must be set to finish review #40: say what the review found, or that the lens \
             is clean"
                .to_owned()
        )
    );
}

#[test]
fn finishing_a_review_with_a_pull_request_is_refused() {
    // Act
    let checked = check_finish(40, TaskKind::Review, Some(&record()), Some(PULL));
    let report = check_finish(
        40,
        TaskKind::Review,
        Some(&record()),
        Some("https://example.com/report"),
    );

    // Assert
    assert_eq!(
        checked,
        Err(
            "result_url names a pull request, and review #40 leads to none: give a report or no \
             result_url"
                .to_owned()
        )
    );
    assert_eq!(report, Ok(Some(record())));
}

#[test]
fn only_a_review_takes_a_record() {
    // Arrange
    let kinds = [
        TaskKind::Task,
        TaskKind::Bug,
        TaskKind::Checkpoint,
        TaskKind::Spike,
    ];

    for kind in kinds {
        // Act
        let with = check_finish(40, kind, Some(&record()), None);
        let without = check_finish(40, kind, None, Some(PULL));

        // Assert
        assert_eq!(
            with,
            Err(format!(
                "record is for a review only, and #40 is a {}: finish it without record",
                kind.as_str()
            ))
        );
        assert_eq!(without, Ok(None));
    }
}

#[test]
fn a_clean_record_carries_no_findings_and_a_record_with_findings_is_not_clean() {
    // Arrange
    let dirty_and_clean = ReviewRecord {
        clean: true,
        ..record()
    };
    let empty_and_dirty = ReviewRecord {
        clean: false,
        findings: Vec::new(),
        ..record()
    };

    // Act
    let clean = finish(&clean_record());
    let contradicting = finish(&dirty_and_clean);
    let empty = finish(&empty_and_dirty);

    // Assert
    assert_eq!(clean, Ok(Some(clean_record())));
    assert_eq!(
        contradicting,
        Err(
            "record.clean must be false when the record lists findings: a clean review finds \
             nothing"
                .to_owned()
        )
    );
    assert_eq!(
        empty,
        Err(
            "record.clean must be true when the record lists no findings: record a clean lens as \
             clean"
                .to_owned()
        )
    );
}

#[test]
fn a_record_made_for_another_task_is_refused() {
    // Arrange
    let other = ReviewRecord {
        task: 41,
        ..record()
    };

    // Act
    let checked = finish(&other);

    // Assert
    assert_eq!(
        checked,
        Err("record.task must be 40, the review that finishes, and it is 41".to_owned())
    );
}

#[test]
fn a_record_outside_its_limits_is_refused_naming_the_field() {
    // Arrange
    let findings = (0..=REVIEW_FINDINGS_MAX)
        .map(|position| finding(&format!("Finding {position}")))
        .collect();
    let commit = |commit: &str, repository: &str| Commit {
        commit: commit.to_owned(),
        repository: repository.to_owned(),
    };
    let cases = [
        (
            ReviewRecord {
                findings,
                ..record()
            },
            "record.findings must list at most 50 entries".to_owned(),
        ),
        (
            ReviewRecord {
                still_open: vec![1; REVIEW_STILL_OPEN_MAX + 1],
                ..record()
            },
            "record.still_open must list at most 100 entries".to_owned(),
        ),
        (
            ReviewRecord {
                commits: vec![commit("abc", "octocat/hello"); REVIEW_COMMITS_MAX + 1],
                ..record()
            },
            "record.commits must list at most 20 entries".to_owned(),
        ),
        (
            ReviewRecord {
                findings: vec![finding(" \n ")],
                ..record()
            },
            "record.findings: title of finding 1 must be 1 to 200 characters".to_owned(),
        ),
        (
            ReviewRecord {
                findings: vec![finding("Fine"), finding(&"x".repeat(TITLE_MAX_CHARS + 1))],
                ..record()
            },
            "record.findings: title of finding 2 must be 1 to 200 characters".to_owned(),
        ),
        (
            ReviewRecord {
                commits: vec![commit("", "octocat/hello")],
                ..record()
            },
            "record.commits: commit 1 must be 1 to 64 characters".to_owned(),
        ),
        (
            ReviewRecord {
                commits: vec![commit(
                    &"a".repeat(REVIEW_COMMIT_MAX_CHARS + 1),
                    "octocat/hello",
                )],
                ..record()
            },
            "record.commits: commit 1 must be 1 to 64 characters".to_owned(),
        ),
        (
            ReviewRecord {
                commits: vec![commit("abc", " ")],
                ..record()
            },
            "record.commits: repository of commit 1 must be 1 to 200 characters".to_owned(),
        ),
    ];

    for (case, expected) in cases {
        // Act
        let checked = finish(&case);

        // Assert
        assert_eq!(checked, Err(expected));
    }
}

#[test]
fn a_record_at_its_limits_is_kept_with_its_text_cleaned() {
    // Arrange
    let full = ReviewRecord {
        commits: vec![
            Commit {
                commit: "a".repeat(REVIEW_COMMIT_MAX_CHARS),
                repository: "octocat/hello".to_owned(),
            };
            REVIEW_COMMITS_MAX
        ],
        findings: vec![finding(&"x".repeat(TITLE_MAX_CHARS)); REVIEW_FINDINGS_MAX],
        still_open: vec![1; REVIEW_STILL_OPEN_MAX],
        ..record()
    };
    let messy = ReviewRecord {
        commits: vec![Commit {
            commit: " 4ba12ca42\n".to_owned(),
            repository: "\toctocat/hello ".to_owned(),
        }],
        findings: vec![finding("  An advisory\naffects the parser\t")],
        ..record()
    };

    // Act
    let kept = finish(&full);
    let cleaned = finish(&messy);

    // Assert
    assert_eq!(kept, Ok(Some(full)));
    assert_eq!(cleaned, Ok(Some(record())));
}

#[test]
fn a_record_leaves_out_what_it_does_not_hold() -> TestResult {
    // Arrange
    let bare = ReviewRecord {
        commits: Vec::new(),
        still_open: Vec::new(),
        ..clean_record()
    };

    // Act
    let full_json = serde_json::to_value(record())?;
    let bare_json = serde_json::to_value(&bare)?;
    let read: ReviewRecord = serde_json::from_value(json!({
        "at_ms": 9_000, "clean": true, "lens": "docs", "task": 40
    }))?;

    // Assert
    assert_eq!(
        full_json,
        json!({
            "at_ms": 9_000,
            "clean": false,
            "commits": [{ "commit": "4ba12ca42", "repository": "octocat/hello" }],
            "findings": [{
                "outcome": { "filed": 30 },
                "severity": "medium",
                "title": "An advisory affects the parser"
            }],
            "lens": "security",
            "still_open": [12],
            "task": 40
        })
    );
    assert_eq!(
        bare_json,
        json!({ "at_ms": 9_000, "clean": true, "lens": "security", "task": 40 })
    );
    assert_eq!(
        read,
        ReviewRecord {
            lens: Lens::Docs,
            ..bare
        }
    );
    assert_eq!(serde_json::from_value::<ReviewRecord>(full_json)?, record());

    Ok(())
}

#[test]
fn outcomes_name_the_task_that_carries_a_finding() -> TestResult {
    // Arrange
    let outcomes = [
        Outcome::Filed(1),
        Outcome::StillOpen(2),
        Outcome::Proposed(3),
    ];

    // Act
    let json = serde_json::to_value(outcomes)?;

    // Assert
    assert_eq!(
        json,
        json!([{ "filed": 1 }, { "still_open": 2 }, { "proposed": 3 }])
    );
    assert_eq!(serde_json::from_value::<[Outcome; 3]>(json)?, outcomes);

    Ok(())
}

#[test]
fn a_schedule_reads_without_the_fields_a_sync_older_than_them_leaves_out() -> TestResult {
    // Arrange
    let stored = json!({
        "enabled": true, "every_days": 30, "lens": "docs", "milestone": 2, "time_box_hours": 2
    });

    // Act
    let read: Schedule = serde_json::from_value(stored)?;
    let written = serde_json::to_value(&read)?;
    let set = serde_json::to_value(Schedule {
        next_due_at_ms: Some(5),
        ..read.clone()
    })?;

    // Assert
    assert_eq!(read.scope, "");
    assert!(!read.on_dependency_change);
    assert_eq!(read.next_due_at_ms, None);
    assert!(written.get("next_due_at_ms").is_none(), "{written}");
    assert_eq!(set["next_due_at_ms"], json!(5));

    Ok(())
}

#[test]
fn a_review_task_serializes_to_exact_bytes() -> TestResult {
    // Arrange
    let task = ReviewTask {
        lens: Lens::Delivery,
        since_seq: 7,
        since_ms: 9,
        time_box_hours: 2,
    };

    // Act
    let bytes = serde_json::to_string(&task)?;

    // Assert
    assert_eq!(
        bytes,
        r#"{"lens":"delivery","since_seq":7,"since_ms":9,"time_box_hours":2}"#
    );

    Ok(())
}

#[test]
fn schedules_are_sorted_by_the_order_of_the_lenses() {
    // Arrange
    let kept = |lens| ReviewSchedule {
        schedule: Schedule { lens, ..schedule() },
        updated_at_ms: 7,
        updated_by: "octocat".to_owned(),
    };
    let mut schedules = vec![
        kept(Lens::Delivery),
        kept(Lens::Board),
        kept(Lens::Structure),
    ];

    // Act
    sort(&mut schedules);

    // Assert
    let lenses: Vec<Lens> = schedules.iter().map(|kept| kept.schedule.lens).collect();
    assert_eq!(lenses, [Lens::Board, Lens::Structure, Lens::Delivery]);
}

#[test]
fn an_edit_changes_the_fields_it_names_of_the_schedule_a_lens_has() {
    // Arrange
    let current = schedule();
    let edit = ScheduleEdit {
        enabled: Some(false),
        every_days: Some(30),
        milestone: Some(9),
        on_dependency_change: Some(true),
        scope: Some("Secrets".to_owned()),
        time_box_hours: Some(2),
    };

    // Act
    let all = edit.apply(Lens::Security, Some(&current));
    let none = ScheduleEdit::default().apply(Lens::Security, Some(&current));

    // Assert
    assert_eq!(
        all,
        Ok(Schedule {
            enabled: false,
            every_days: 30,
            milestone: 9,
            on_dependency_change: true,
            scope: "Secrets".to_owned(),
            time_box_hours: 2,
            ..current
        })
    );
    assert_eq!(none, Ok(current));
}

#[test]
fn an_edit_of_a_lens_without_a_schedule_starts_from_its_preset() {
    // Arrange
    let edit = ScheduleEdit {
        every_days: Some(7),
        milestone: Some(4),
        ..ScheduleEdit::default()
    };

    // Act
    let started = edit.apply(Lens::Security, None);
    let without_milestone = ScheduleEdit::default().apply(Lens::Docs, None);

    // Assert
    assert_eq!(
        started,
        Ok(Schedule {
            every_days: 7,
            ..Lens::Security.preset().schedule(4)
        })
    );
    assert_eq!(
        without_milestone,
        Err(
            "milestone must be set: the docs lens has no schedule yet, so name the milestone that \
             holds its reviews"
                .to_owned()
        )
    );
}

#[test]
fn an_edit_serializes_only_the_fields_it_names() -> TestResult {
    // Arrange
    let edit = ScheduleEdit {
        every_days: Some(7),
        ..ScheduleEdit::default()
    };

    // Act
    let json = serde_json::to_string(&edit)?;
    let read: ScheduleEdit = serde_json::from_str("{}")?;

    // Assert
    assert_eq!(json, r#"{"every_days":7}"#);
    assert_eq!(read, ScheduleEdit::default());

    Ok(())
}
