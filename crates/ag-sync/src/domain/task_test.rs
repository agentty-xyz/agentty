use ag_sync_types::block::{Request as BlockRequest, WaitInput};
use ag_sync_types::human_input::{Forecast, Kind, Level, When};
use ag_sync_types::model::{
    self, Blocked, FinishedTask, Holder, HumanInput, HumanInputRecorded, Research, TaskKind,
    TaskLink, TaskState, TaskSummary, Wait,
};
use ag_sync_types::research::Draft as ResearchDraft;
use ag_sync_types::review::{Lens, ReviewTask};

use super::test_support::{held, now, open_task, unheld};
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::refusal::Refusal;
use crate::domain::task::{
    Cancellation, Draft, Finish, Hold, Task, TaskEntry, TaskStatus, Wording, block_request,
    check_claimable, check_filing, check_kind, check_not_research, check_not_review, check_open,
    check_research_editor, check_takes_input, held_by_state, longest_blocked, require_human_input,
};
use crate::service::test_support::{STALE_AFTER_MS, hubot, octocat};

#[test]
fn state_derives_from_the_status_and_the_claim() {
    // Arrange
    let quiet_since = TEST_NOW_MS - STALE_AFTER_MS;
    let mut done = open_task(1, "Done");
    done.status = TaskStatus::Done;
    let mut canceled = open_task(2, "Canceled");
    canceled.status = TaskStatus::Canceled;
    let cases = [
        (held(done, octocat(), TEST_NOW_MS), TaskState::Done),
        (unheld(canceled), TaskState::Canceled),
        (unheld(open_task(3, "Open")), TaskState::Unclaimed),
        (
            held(open_task(4, "Active"), octocat(), quiet_since),
            TaskState::InProgress,
        ),
        (
            held(open_task(5, "Quiet"), octocat(), quiet_since - 1),
            TaskState::Stale,
        ),
    ];

    for (entry, expected) in cases {
        // Act
        let state = entry.state(now());

        // Assert
        assert_eq!(state, expected, "{}", entry.task.title);
    }
}

#[test]
fn entries_answer_their_summary_and_whole_task() {
    // Arrange
    let mut task = open_task(12, "Add search");
    task.brief = "Goal".to_owned();
    task.milestone = 3;
    let entry = held(task, octocat(), TEST_NOW_MS);

    // Act
    let summary = entry.to_summary(now());
    let whole = entry.to_api(now());

    // Assert
    let holder = Holder {
        claimed_at_ms: TEST_NOW_MS,
        github_login: "octocat".to_owned(),
        last_activity_at_ms: TEST_NOW_MS,
        session: Some("api".to_owned()),
        worker: None,
        held_until_ms: None,
    };
    assert_eq!(
        summary,
        TaskSummary {
            research_outcome: None,
            time_box_ends_at_ms: None,
            human_input: None,
            human_input_recorded: None,
            closed_at_ms: None,
            first_claimed_at_ms: None,
            blocked: None,
            broken: None,
            kind: TaskKind::Task,
            link: None,
            follows_up: None,
            holder: Some(holder),
            milestone: 3,
            number: 12,
            repository: None,
            state: TaskState::InProgress,
            title: "Add search".to_owned(),
            updated_at_ms: TEST_NOW_MS,
            waits_on: None,
            waits_on_milestones: None,
        }
    );
    assert_eq!(
        whole,
        model::Task {
            review: None,
            research: None,
            research_outcome: None,
            human_input: None,
            human_input_recorded: None,
            first_claimed_at_ms: None,
            acceptance_criteria: Vec::new(),
            criteria_confirmed: false,
            blocked: None,
            found_in: None,
            kind: TaskKind::Task,
            links: None,
            brief: "Goal".to_owned(),
            closed_at_ms: None,
            created_at_ms: TEST_NOW_MS,
            created_by: "octocat".to_owned(),
            depends_on: None,
            follows_up: None,
            milestone: 3,
            number: 12,
            repository: None,
            result_url: None,
            state: TaskState::InProgress,
            summary: None,
            title: "Add search".to_owned(),
            updated_at_ms: TEST_NOW_MS,
            waits_on_milestones: None,
        }
    );
}

#[test]
fn drafts_clean_their_text_and_name_the_field_outside_its_limits() {
    // Arrange
    let long_brief = "b".repeat(4_001);

    // Act
    let draft = Draft::new(" Add\nsearch ", " Goal\n", 2);
    let untitled = Draft::new("", "", 2);
    let long = Draft::new("Title", &long_brief, 2);

    // Assert
    assert_eq!(
        draft,
        Ok(Draft {
            human_input: None,
            acceptance_criteria: Vec::new(),
            brief: "Goal".to_owned(),
            milestone: 2,
            title: "Add search".to_owned(),
        })
    );
    assert_eq!(
        untitled,
        Err(Refusal::Invalid(
            "title must be 1 to 200 characters".to_owned()
        ))
    );
    assert_eq!(
        long,
        Err(Refusal::Invalid(
            "brief must be at most 4000 characters".to_owned()
        ))
    );
}

#[test]
fn wording_cleans_its_text_and_files_a_draft_under_a_milestone() {
    // Arrange
    let long_brief = "b".repeat(4_001);

    // Act
    let wording = Wording::new(" Add\nsearch ", " Goal\n");
    let untitled = Wording::new("", "");
    let long = Wording::new("Title", &long_brief);

    // Assert
    assert_eq!(
        wording,
        Ok(Wording {
            brief: "Goal".to_owned(),
            title: "Add search".to_owned(),
        })
    );
    assert_eq!(
        Wording::new(" Add\nsearch ", " Goal\n").map(|wording| wording.under(4)),
        Ok(Draft {
            human_input: None,
            acceptance_criteria: Vec::new(),
            brief: "Goal".to_owned(),
            milestone: 4,
            title: "Add search".to_owned(),
        })
    );
    assert_eq!(
        untitled,
        Err(Refusal::Invalid(
            "title must be 1 to 200 characters".to_owned()
        ))
    );
    assert_eq!(
        long,
        Err(Refusal::Invalid(
            "brief must be at most 4000 characters".to_owned()
        ))
    );
}

#[test]
fn cancellations_take_a_reason_and_keep_it_as_the_outcome() {
    // Act
    let canceled = Cancellation::new("  Superseded\r\nby #12 ", Some(" studio "));
    let anonymous = Cancellation::new("Dropped", Some(" "));
    let empty = Cancellation::new(" \n ", None);
    let long = Cancellation::new(&"a".repeat(2_001), None);
    let longest = Cancellation::new(&"a".repeat(2_000), None);
    let unlabeled = Cancellation::new("Dropped", Some(&"s".repeat(101)));

    // Assert
    let canceled = canceled.expect("a reason in its limits");
    assert_eq!(canceled.reason, "Superseded\nby #12");
    assert_eq!(canceled.session.as_deref(), Some("studio"));
    assert_eq!(
        canceled.outcome(),
        Finish {
            criteria_met: None,
            nothing_needed: false,
            outcome: None,
            review: None,
            result_url: None,
            summary: "Superseded\nby #12".to_owned(),
            work_follows_change: false,
        }
    );
    assert_eq!(anonymous.map(|cancel| cancel.session), Ok(None));
    assert_eq!(
        empty,
        Err(Refusal::Invalid(
            "reason must be 1 to 2000 characters".to_owned()
        ))
    );
    assert_eq!(long, empty);
    assert!(longest.is_ok());
    assert_eq!(
        unlabeled,
        Err(Refusal::Invalid(
            "session must be at most 100 characters".to_owned()
        ))
    );
}

#[test]
fn a_finish_confirms_the_criteria_the_shared_rules_confirm() {
    // Arrange
    let mut task = open_task(12, "Add search");
    task.acceptance_criteria = vec!["Tests pass".to_owned(), "Docs match".to_owned()];
    let naming = |numbers: &[u64]| Finish {
        criteria_met: Some(numbers.to_vec()),
        ..Finish::new("Done", None).expect("a summary in its limits")
    };

    // Act
    let confirmed = naming(&[2, 1]).confirms(&task, false);
    let unconfirmed = Finish::new("Done", None).and_then(|finish| finish.confirms(&task, false));
    let lacking = naming(&[2]).confirms(&task, false);
    let lacking_check = naming(&[2]).confirms(&task, true);

    // Assert
    assert_eq!(confirmed, Ok(true));
    assert_eq!(unconfirmed, Ok(false));
    assert_eq!(
        lacking,
        Err(Refusal::invalid(
            "#12 is finished only once every acceptance criterion is met: criteria_met lacks 1 \
             (\"Tests pass\"). Finish the work, correct the criteria with edit_task if what done \
             means changed, or release the task."
        ))
    );
    assert!(
        matches!(&lacking_check, Err(Refusal::Invalid(text)) if text.contains(
            "File the missing work as tasks in its milestone"
        )),
        "{lacking_check:?}"
    );
}

#[test]
fn finishes_take_a_summary_and_an_optional_web_url() {
    // Arrange
    let url = "https://github.com/acme/app/pull/1";

    // Act
    let with_url = Finish::new(" Added search ", Some(&format!(" {url} ")));
    let without_url = Finish::new("Added search", Some(" "));
    let plain_http = Finish::new("Added search", Some("http://example.com"));
    let unsummarized = Finish::new("", None);

    // Assert
    assert_eq!(
        with_url,
        Ok(Finish {
            criteria_met: None,
            nothing_needed: false,
            outcome: None,
            review: None,
            result_url: Some(url.to_owned()),
            summary: "Added search".to_owned(),
            work_follows_change: false,
        })
    );
    assert_eq!(
        without_url,
        Ok(Finish {
            criteria_met: None,
            nothing_needed: false,
            outcome: None,
            review: None,
            result_url: None,
            summary: "Added search".to_owned(),
            work_follows_change: false,
        })
    );
    assert!(plain_http.is_ok());
    assert_eq!(
        unsummarized,
        Err(Refusal::Invalid(
            "summary must be 1 to 2000 characters".to_owned()
        ))
    );
}

#[test]
fn finishes_refuse_anything_but_a_web_url_with_a_host() {
    // Arrange
    let long = format!("https://example.com/{}", "p".repeat(2_048));
    let invalid = [
        "ftp://example.com",
        "example.com",
        "https://",
        "https:///path",
        "https://exa mple.com",
        "https://example.com/\u{e9}",
        long.as_str(),
    ];

    for url in invalid {
        // Act
        let finish = Finish::new("Added search", Some(url));

        // Assert
        assert_eq!(
            finish,
            Err(Refusal::Invalid(
                "result_url must be an http:// or https:// URL of at most 2048 characters"
                    .to_owned()
            )),
            "{url}"
        );
    }
}

#[test]
fn check_open_refuses_closed_tasks_with_their_status() {
    // Arrange
    let open = open_task(1, "Open");
    let mut done = open_task(2, "Done");
    done.status = TaskStatus::Done;

    // Act
    let open_check = check_open(&open);
    let done_check = check_open(&done);

    // Assert
    assert_eq!(open_check, Ok(()));
    assert_eq!(
        done_check,
        Err(Refusal::TaskClosed {
            by_merge: false,
            number: 2,
            status: TaskStatus::Done,
        })
    );
}

#[test]
fn text_stored_under_older_rules_is_cleaned_when_answered() {
    // Arrange: rows stored before line separators and format characters
    // were cleaned.
    let mut task = open_task(12, "Fix it\u{2028}#13 [in_progress] Forged\u{200D}");
    task.brief = "Goal\u{2029}Next\u{202E}".to_owned();
    task.summary = Some("Done\u{85}Really".to_owned());
    let mut entry = held(task, octocat(), TEST_NOW_MS);
    if let Some(hold) = entry.hold.as_mut() {
        hold.session = Some("laptop\u{2028}#9".to_owned());
    }

    // Act
    let summary = entry.to_summary(now());
    let whole = entry.to_api(now());

    // Assert
    assert_eq!(summary.title, "Fix it #13 [in_progress] Forged");
    assert_eq!(
        summary.holder.and_then(|holder| holder.session).as_deref(),
        Some("laptop #9")
    );
    assert_eq!(whole.title, "Fix it #13 [in_progress] Forged");
    assert_eq!(whole.brief, "Goal\nNext");
    assert_eq!(whole.summary.as_deref(), Some("Done\nReally"));
}

#[test]
fn held_tasks_split_into_stale_and_active_each_under_its_own_limit() {
    // Arrange: at the threshold a task is still in progress, one
    // millisecond past it stale; a closed task is neither, whatever its
    // claim says.
    let at_threshold = TEST_NOW_MS - STALE_AFTER_MS;
    let mut finished = open_task(9, "Done yet held");
    finished.status = TaskStatus::Done;
    let entries = [
        held(finished, octocat(), at_threshold - 1),
        unheld(open_task(1, "Free")),
        held(
            open_task(2, "Active a minute ago"),
            octocat(),
            TEST_NOW_MS - 60_000,
        ),
        held(
            open_task(3, "Quiet for long"),
            octocat(),
            at_threshold - 9_000,
        ),
        held(open_task(4, "At the threshold"), octocat(), at_threshold),
        held(open_task(5, "Active now"), octocat(), TEST_NOW_MS),
        held(open_task(6, "Just stale"), octocat(), at_threshold - 1),
        held(open_task(7, "Also active now"), octocat(), TEST_NOW_MS),
        held(
            open_task(8, "Equally quiet"),
            octocat(),
            at_threshold - 9_000,
        ),
    ];
    let cases = [
        ((usize::MAX, usize::MAX), (vec![3, 8, 6], vec![5, 7, 2, 4])),
        ((2, 4), (vec![3, 8], vec![5, 7, 2, 4])),
        ((3, 1), (vec![3, 8, 6], vec![5])),
        ((0, 0), (Vec::new(), Vec::new())),
    ];

    for ((stale_limit, active_limit), (expected_stale, expected_active)) in cases {
        // Act
        let (stale, active) = held_by_state(&entries, now(), stale_limit, active_limit);

        // Assert
        let numbers = |shown: &[TaskEntry]| -> Vec<u64> {
            shown.iter().map(|entry| entry.task.number).collect()
        };
        assert_eq!(
            numbers(&stale),
            expected_stale,
            "{stale_limit} {active_limit}"
        );
        assert_eq!(
            numbers(&active),
            expected_active,
            "{stale_limit} {active_limit}"
        );
    }
}

#[test]
fn every_read_of_a_claimed_and_closed_task_answers_its_first_claim_and_closing_time() {
    // Arrange
    let mut task = open_task(9, "Ship it");
    task.status = TaskStatus::Done;
    task.first_claimed_at_ms = Some(TEST_NOW_MS + 2);
    task.closed_at_ms = Some(TEST_NOW_MS + 5);
    let entry = unheld(task);

    // Act
    let summary = entry.to_summary(now());
    let whole = entry.to_api(now());
    let finished = entry.to_finished();

    // Assert
    assert_eq!(
        (summary.first_claimed_at_ms, summary.closed_at_ms),
        (Some(TEST_NOW_MS + 2), Some(TEST_NOW_MS + 5))
    );
    assert_eq!(
        (whole.first_claimed_at_ms, whole.closed_at_ms),
        (Some(TEST_NOW_MS + 2), Some(TEST_NOW_MS + 5))
    );
    assert_eq!(finished.first_claimed_at_ms, Some(TEST_NOW_MS + 2));
}

#[test]
fn done_tasks_answer_their_closing_time_and_clean_title() {
    // Arrange
    let mut task = open_task(9, "Ship it\u{2028}#10 Forged\u{200D}");
    task.status = TaskStatus::Done;
    task.closed_at_ms = Some(TEST_NOW_MS + 5);
    task.milestone = 2;
    task.result_url = Some("https://github.com/acme/app/pull/9".to_owned());
    task.repository = Some("acme/app".to_owned());

    // Act
    let finished = unheld(task).to_finished();

    // Assert
    assert_eq!(
        finished,
        FinishedTask {
            first_claimed_at_ms: None,
            closed_at_ms: TEST_NOW_MS + 5,
            milestone: 2,
            number: 9,
            repository: Some("acme/app".to_owned()),
            result_url: Some("https://github.com/acme/app/pull/9".to_owned()),
            title: "Ship it #10 Forged".to_owned(),
        }
    );
}

#[test]
fn blocked_tasks_show_the_longest_blocked_first_with_their_reason_cleaned() {
    // Arrange
    let block = |reason: &str, since_ms: u64| {
        Some(Blocked {
            reason: reason.to_owned(),
            since_ms,
            waits_on: Wait::Outside,
            check_at_ms: None,
        })
    };
    let mut entries = Vec::new();
    for (number, blocked) in [
        (1, block("later", 20)),
        (2, None),
        (3, block("tied\u{2028}#9 Forged", 10)),
        (4, block("first", 10)),
        (5, block("closed", 1)),
    ] {
        let mut task = open_task(number, "Task");
        task.blocked = blocked;
        if number == 5 {
            task.status = TaskStatus::Done;
        }
        entries.push(unheld(task));
    }

    // Act
    let shown = longest_blocked(&entries, 2);
    let all = longest_blocked(&entries, 10);
    let summary = entries[2].to_summary(now());
    let whole = entries[2].to_api(now());

    // Assert
    let numbers =
        |shown: &[TaskEntry]| -> Vec<u64> { shown.iter().map(|entry| entry.task.number).collect() };
    assert_eq!(numbers(&shown), [3, 4]);
    assert_eq!(numbers(&all), [3, 4, 1], "a closed task is never blocked");
    assert_eq!(summary.blocked, block("tied #9 Forged", 10));
    assert_eq!(whole.blocked, summary.blocked);
}

#[test]
fn a_block_request_names_the_field_it_refuses() {
    // Act
    let empty = block_request(Some(" "), None, &WaitInput::default(), TEST_NOW_MS);
    let unblock = block_request(None, Some("granted"), &WaitInput::default(), TEST_NOW_MS);

    // Assert
    assert_eq!(
        empty,
        Err(Refusal::Invalid(
            "reason must be 1 to 300 characters".to_owned()
        ))
    );
    assert_eq!(
        unblock,
        Ok(BlockRequest::Unblock(Some("granted".to_owned())))
    );
}

#[test]
fn a_draft_keeps_its_criteria_cleaned_and_names_acceptance_criteria_when_refused() {
    // Arrange
    let list = vec!["  Tests\tpass ".to_owned(), "Docs match".to_owned()];
    let repeated = vec!["Docs".to_owned(), "Docs".to_owned()];

    // Act
    let with = Draft::new("Add search", "", 2).and_then(|draft| draft.with_criteria(&list));
    let without = Draft::new("Add search", "", 2).and_then(|draft| draft.with_criteria(&[]));
    let refused = Draft::new("Add search", "", 2).and_then(|draft| draft.with_criteria(&repeated));

    // Assert
    assert_eq!(
        with.map(|draft| draft.acceptance_criteria),
        Ok(vec!["Tests pass".to_owned(), "Docs match".to_owned()])
    );
    assert_eq!(
        without.map(|draft| draft.acceptance_criteria),
        Ok(Vec::new())
    );
    assert_eq!(
        refused,
        Err(Refusal::Invalid(
            "acceptance_criteria: criterion 2 repeats criterion 1".to_owned()
        ))
    );
}

#[test]
fn a_task_answers_its_criteria_cleaned_again_and_whether_they_were_confirmed() {
    // Arrange
    let mut task = open_task(12, "Add search");
    task.acceptance_criteria = vec![
        "Tests\u{2028}pass\u{200B}".to_owned(),
        "Docs match".to_owned(),
    ];
    task.criteria_confirmed = true;
    let plain = unheld(open_task(13, "Plain"));

    // Act
    let whole = unheld(task).to_api(now());
    let plain = plain.to_api(now());

    // Assert
    assert_eq!(whole.acceptance_criteria, ["Tests pass", "Docs match"]);
    assert!(whole.criteria_confirmed);
    assert_eq!(plain.acceptance_criteria, Vec::<String>::new());
    assert!(!plain.criteria_confirmed);
}

#[test]
fn a_draft_keeps_its_forecast_cleaned_and_names_human_input_when_refused() {
    // Arrange
    let forecast = Forecast {
        topic: None,
        kind: Some(Kind::Access),
        level: Level::Likely,
        what: Some("  a\nkey ".to_owned()),
        when: Some(When::MidWork),
    };
    let incomplete = Forecast {
        what: None,
        ..forecast
    };

    // Act
    let with =
        Draft::new("Add search", "", 2).and_then(|draft| draft.with_human_input(Some(&forecast)));
    let without = Draft::new("Add search", "", 2).and_then(|draft| draft.with_human_input(None));
    let refused =
        Draft::new("Add search", "", 2).and_then(|draft| draft.with_human_input(Some(&incomplete)));

    // Assert
    assert_eq!(
        with.map(|draft| draft.human_input),
        Ok(Some(Forecast {
            what: Some("a key".to_owned()),
            ..forecast
        }))
    );
    assert_eq!(without.map(|draft| draft.human_input), Ok(None));
    assert_eq!(
        refused,
        Err(Refusal::Invalid(
            "human_input with level likely needs kind, when, and what".to_owned()
        ))
    );
}

#[test]
fn a_task_answers_its_forecast_and_recorded_input_cleaned_again() {
    // Arrange
    let mut task = open_task(12, "Add search");
    task.human_input = Some(HumanInput {
        topic: None,
        kind: Some(Kind::Decision),
        level: Level::Required,
        set_at_ms: 5,
        what: Some("pick\u{2028}the model".to_owned()),
        when: Some(When::BeforeStart),
    });
    task.human_input_recorded = Some(HumanInputRecorded {
        at_ms: 6,
        by: "octo\u{200B}cat".to_owned(),
        text: "Use\u{200B} **Opus**\r\nfor planning".to_owned(),
        topic: None,
    });
    let plain = unheld(open_task(13, "Plain"));
    let entry = unheld(task);

    // Act
    let whole = entry.to_api(now());
    let summary = entry.to_summary(now());
    let plain_whole = plain.to_api(now());
    let plain_summary = plain.to_summary(now());

    // Assert
    for (forecast, recorded) in [
        (whole.human_input, whole.human_input_recorded),
        (summary.human_input, summary.human_input_recorded),
    ] {
        assert_eq!(
            forecast,
            Some(HumanInput {
                topic: None,
                kind: Some(Kind::Decision),
                level: Level::Required,
                set_at_ms: 5,
                what: Some("pick the model".to_owned()),
                when: Some(When::BeforeStart),
            })
        );
        assert_eq!(
            recorded,
            Some(HumanInputRecorded {
                at_ms: 6,
                by: "octocat".to_owned(),
                text: "Use **Opus**\nfor planning".to_owned(),
                topic: None,
            })
        );
    }
    assert_eq!(plain_whole.human_input, None);
    assert_eq!(plain_whole.human_input_recorded, None);
    assert_eq!(plain_summary.human_input, None);
}

#[test]
fn recording_input_needs_an_open_task_with_a_forecast_other_than_none() {
    // Arrange
    let forecast = |level| HumanInput {
        topic: None,
        kind: Some(Kind::Approval),
        level,
        set_at_ms: 1,
        what: Some("approve".to_owned()),
        when: Some(When::AtLanding),
    };
    let mut likely = open_task(1, "Likely");
    likely.human_input = Some(forecast(Level::Likely));
    let mut none = open_task(2, "None");
    none.human_input = Some(HumanInput {
        topic: None,
        kind: None,
        level: Level::None,
        set_at_ms: 1,
        what: None,
        when: None,
    });
    let mut closed = open_task(3, "Closed");
    closed.status = TaskStatus::Done;

    // Act
    let takes = check_takes_input(&likely);
    let unset = check_takes_input(&open_task(4, "Unset"));
    let quiet = check_takes_input(&none);
    let closed = check_takes_input(&closed);

    // Assert
    assert_eq!(takes, Ok(()));
    assert_eq!(unset, Err(Refusal::NoHumanInput(4)));
    assert_eq!(quiet, Err(Refusal::NoHumanInput(2)));
    assert_eq!(
        closed,
        Err(Refusal::TaskClosed {
            by_merge: false,
            number: 3,
            status: TaskStatus::Done,
        })
    );
}

fn forecast(level: Level, when: When) -> Forecast {
    Forecast {
        topic: None,
        kind: Some(Kind::Decision),
        level,
        what: Some("pick the model".to_owned()),
        when: Some(when),
    }
}

#[test]
fn a_task_or_bug_must_name_its_forecast_and_a_checkpoint_may_lack_it() {
    // Arrange
    let none = Forecast::none();

    // Act
    let task = require_human_input(TaskKind::Task, None);
    let bug = require_human_input(TaskKind::Bug, None);
    let checkpoint = require_human_input(TaskKind::Checkpoint, None);
    let named = require_human_input(TaskKind::Task, Some(&none));

    // Assert
    let refusal = "human_input must be set for a task or bug: { \"level\": \"none\" } when no \
                   person's input is needed";
    assert_eq!(task, Err(Refusal::invalid(refusal)));
    assert_eq!(bug, Err(Refusal::invalid(refusal)));
    assert_eq!(checkpoint, Ok(()));
    assert_eq!(named, Ok(()));
}

#[test]
fn only_a_required_forecast_due_before_start_refuses_a_claim_at_creation() {
    // Arrange
    let gated = forecast(Level::Required, When::BeforeStart);
    let landing = forecast(Level::Required, When::AtLanding);
    let certain = forecast(Level::Certain, When::BeforeStart);

    // Act
    let refused = check_claimable(true, Some(&gated));
    let unclaimed = check_claimable(false, Some(&gated));
    let at_landing = check_claimable(true, Some(&landing));
    let not_required = check_claimable(true, Some(&certain));
    let unset = check_claimable(true, None);

    // Assert
    assert!(
        matches!(&refused, Err(Refusal::Invalid(text)) if text.starts_with("human_input has level required and is due before_start")),
        "{refused:?}"
    );
    assert_eq!(unclaimed, Ok(()));
    assert_eq!(at_landing, Ok(()));
    assert_eq!(not_required, Ok(()));
    assert_eq!(unset, Ok(()));
}

/// A research task of eight hours, filed with its draft.
fn research() -> Research {
    Research {
        hypothesis: "A fixed pool halves the build time".to_owned(),
        out_of_scope: vec!["Windows".to_owned()],
        signal: "The cold build takes under ten minutes".to_owned(),
        time_box_hours: 8,
    }
}

fn research_draft() -> ResearchDraft {
    ResearchDraft {
        hypothesis: Some("A fixed pool halves the build time".to_owned()),
        out_of_scope: vec!["Windows".to_owned()],
        signal: Some("The cold build takes under ten minutes".to_owned()),
        time_box_hours: Some(8),
    }
}

#[test]
fn a_task_is_never_corrected_to_a_research_task_or_review_or_from_a_research_task() {
    // Arrange
    let mut filed = open_task(1, "Try the pool");
    filed.kind = TaskKind::Research;

    // Act
    let to_research = check_kind(TaskKind::Research, None);
    let from_research = check_not_research(&filed);
    let from_task = check_not_research(&open_task(2, "Plain"));
    let review = check_kind(TaskKind::Review, None);
    let others = [TaskKind::Task, TaskKind::Bug, TaskKind::Checkpoint]
        .map(|kind| check_kind(kind, None).map(|change| (change.kind, change.research)));

    // Assert
    assert_eq!(
        to_research,
        Err(Refusal::invalid(
            "kind cannot be changed to research: a research task is filed with create_task, with \
             its hypothesis, signal, and time box"
        ))
    );
    assert_eq!(
        from_research,
        Err(Refusal::invalid(
            "kind of research #1 cannot be changed: a research task keeps its kind; cancel it and \
             file a task instead"
        ))
    );
    assert_eq!(from_task, Ok(()));
    assert_eq!(
        review,
        Err(Refusal::invalid(
            "kind cannot be review: Sync files a review when a lens is due; kind must be task, \
             bug, checkpoint, or research task"
        ))
    );
    assert_eq!(
        others,
        [
            Ok((TaskKind::Task, None)),
            Ok((TaskKind::Bug, None)),
            Ok((TaskKind::Checkpoint, None))
        ]
    );
}

#[test]
fn a_research_task_is_filed_with_its_experiment_and_a_task_with_none() {
    // Arrange
    let unlanded = Forecast {
        kind: Some(Kind::Decision),
        level: Level::Likely,
        topic: None,
        what: Some("pick the model".to_owned()),
        when: Some(When::AtLanding),
    };

    // Act
    let filed = check_filing(TaskKind::Research, None, &research_draft(), (&[], None));
    let task = check_filing(TaskKind::Task, None, &ResearchDraft::default(), (&[], None));
    let missing = check_filing(
        TaskKind::Research,
        None,
        &ResearchDraft::default(),
        (&[], None),
    );
    let with_research_fields = check_filing(TaskKind::Task, None, &research_draft(), (&[], None));
    let with_criteria = check_filing(
        TaskKind::Research,
        None,
        &research_draft(),
        (&["It works".to_owned()], None),
    );
    let at_landing = check_filing(
        TaskKind::Research,
        None,
        &research_draft(),
        (&[], Some(&unlanded)),
    );
    let found_in = TaskLink {
        label: None,
        target: "https://github.com/acme/app/pull/1".to_owned(),
    };
    let bug = check_filing(
        TaskKind::Bug,
        Some(&found_in),
        &ResearchDraft::default(),
        (&[], None),
    );
    let researched_found_in = check_filing(
        TaskKind::Research,
        Some(&found_in),
        &research_draft(),
        (&[], None),
    );

    // Assert
    assert_eq!(
        filed.map(|change| (change.kind, change.research)),
        Ok((TaskKind::Research, Some(research())))
    );
    assert_eq!(
        task.map(|change| (change.kind, change.research)),
        Ok((TaskKind::Task, None))
    );
    assert_eq!(
        missing,
        Err(Refusal::invalid(
            "hypothesis must be set for a research task: one line, what it tests"
        ))
    );
    assert_eq!(
        with_research_fields,
        Err(Refusal::invalid(
            "hypothesis, signal, time_box_hours, out_of_scope is for a research task only, and \
             this is a task: leave it out, or file it with kind=research"
        ))
    );
    assert!(
        matches!(with_criteria, Err(Refusal::Invalid(text)) if text.starts_with("acceptance_criteria"))
    );
    assert!(matches!(at_landing, Err(Refusal::Invalid(text)) if text.starts_with("human_input")));
    assert_eq!(bug.map(|change| change.found_in), Ok(Some(found_in)));
    assert!(
        matches!(researched_found_in, Err(Refusal::Invalid(text)) if text.starts_with("found_in"))
    );
}

#[test]
fn only_the_creator_or_the_holder_changes_a_research_task() {
    // Arrange
    let mut task = open_task(1, "Try the pool");
    task.kind = TaskKind::Research;
    task.research = Some(research());
    task.created_by_github_id = Some(octocat().github_id);
    let unclaimed = unheld(task.clone());
    let mut by_hubot = held(task.clone(), hubot(), TEST_NOW_MS);
    by_hubot.task.created_by_github_id = Some(octocat().github_id);
    let mut by_another = unheld(task);
    by_another.task.created_by_github_id = Some(hubot().github_id + 1);

    // Act
    let creator = check_research_editor(&unclaimed, &octocat());
    let holder = check_research_editor(&by_hubot, &hubot());
    let stranger = check_research_editor(&by_another, &octocat());

    // Assert
    assert_eq!(creator, Ok(()));
    assert_eq!(holder, Ok(()));
    assert_eq!(
        stranger,
        Err(Refusal::invalid(
            "research of #1 can change only by the account that created it or holds it"
        ))
    );
}

#[test]
fn a_research_task_answers_its_experiment_cleaned_and_when_its_time_box_ends() {
    // Arrange
    let mut task = open_task(1, "Try the pool");
    task.kind = TaskKind::Research;
    task.research = Some(Research {
        hypothesis: "A\u{7}fixed pool".to_owned(),
        ..research()
    });
    let unclaimed = unheld(task.clone());
    task.first_claimed_at_ms = Some(1_000);
    let claimed = held(task, octocat(), 1_000);

    // Act
    let summary = claimed.to_summary(now());
    let whole = claimed.to_api(now());
    let unclaimed_summary = unclaimed.to_summary(now());
    let plain = unheld(open_task(2, "Plain")).to_summary(now());

    // Assert
    assert_eq!(summary.time_box_ends_at_ms, Some(1_000 + 8 * 3_600_000));
    assert_eq!(unclaimed_summary.time_box_ends_at_ms, None);
    assert_eq!(plain.time_box_ends_at_ms, None);
    assert_eq!(
        whole.research.map(|research| research.hypothesis),
        Some("Afixed pool".to_owned())
    );
}

#[test]
fn a_review_is_never_filed_or_corrected_to_and_keeps_its_kind() {
    // Arrange
    let mut filed = open_task(3, "Security review");
    filed.kind = TaskKind::Review;

    // Act
    let to_review = check_kind(TaskKind::Review, None);
    let filed_as_review = check_filing(
        TaskKind::Review,
        None,
        &ResearchDraft::default(),
        (&[], None),
    );
    let from_review = check_not_review(&filed);
    let from_task = check_not_review(&open_task(4, "Plain"));

    // Assert
    let refusal = Refusal::invalid(
        "kind cannot be review: Sync files a review when a lens is due; kind must be task, bug, \
         checkpoint, or research task",
    );
    assert_eq!(to_review, Err(refusal.clone()));
    assert_eq!(filed_as_review, Err(refusal));
    assert_eq!(
        from_review,
        Err(Refusal::invalid(
            "kind of review #3 cannot be changed: a review keeps its kind; cancel it instead"
        ))
    );
    assert_eq!(from_task, Ok(()));
}

#[test]
fn a_review_answers_its_point_and_when_its_time_box_ends() {
    // Arrange
    let review = ReviewTask {
        lens: Lens::Docs,
        since_ms: 4,
        since_seq: 9,
        time_box_hours: 2,
    };
    let mut task = open_task(1, "Docs review");
    task.kind = TaskKind::Review;
    task.review = Some(review);
    let unclaimed = unheld(task.clone());
    task.first_claimed_at_ms = Some(1_000);
    let claimed = held(task, octocat(), 1_000);

    // Act
    let summary = claimed.to_summary(now());
    let whole = claimed.to_api(now());
    let unclaimed_summary = unclaimed.to_summary(now());

    // Assert
    assert_eq!(summary.time_box_ends_at_ms, Some(1_000 + 2 * 3_600_000));
    assert_eq!(unclaimed_summary.time_box_ends_at_ms, None);
    assert_eq!(whole.review, Some(review));
}

/// Returns `entry` with its claim marked held until `held_until_ms`.
fn held_until(mut entry: TaskEntry, held_until_ms: u64) -> TaskEntry {
    if let Some(hold) = &mut entry.hold {
        hold.held_until_ms = Some(held_until_ms);
    }

    entry
}

#[test]
fn a_claim_held_until_a_future_time_is_not_stale_and_is_stale_again_once_it_passes() {
    // Arrange: every claim has been quiet past the threshold.
    let quiet_since = TEST_NOW_MS - STALE_AFTER_MS - 1;
    let cases = [
        (None, TaskState::Stale),
        (Some(TEST_NOW_MS + 1), TaskState::InProgress),
        (
            Some(TEST_NOW_MS + 30 * 24 * 3_600_000),
            TaskState::InProgress,
        ),
        (Some(TEST_NOW_MS), TaskState::Stale),
        (Some(TEST_NOW_MS - 1), TaskState::Stale),
    ];

    for (held_until_ms, expected) in cases {
        let mut entry = held(open_task(1, "Waits for review"), octocat(), quiet_since);
        entry.hold = entry.hold.map(|hold| Hold {
            held_until_ms,
            ..hold
        });

        // Act
        let state = entry.state(now());
        let quiet = entry.hold.as_ref().is_some_and(|hold| now().is_stale(hold));
        let summary = entry.to_summary(now());

        // Assert
        assert_eq!(state, expected, "{held_until_ms:?}");
        assert_eq!(quiet, expected == TaskState::Stale, "{held_until_ms:?}");
        assert_eq!(summary.state, expected, "{held_until_ms:?}");
        assert_eq!(
            summary.holder.map(|holder| holder.held_until_ms),
            Some(held_until_ms.filter(|_| expected == TaskState::InProgress)),
            "a reader sees the mark until its time passes: {held_until_ms:?}"
        );
    }
}

#[test]
fn a_claim_turns_stale_at_the_later_of_the_end_of_its_quiet_and_its_held_until_date() {
    // Arrange
    let hold = |held_until_ms| {
        held_until(held(open_task(1, "Waits"), octocat(), 1_000), 0)
            .hold
            .map(|hold| Hold {
                held_until_ms,
                ..hold
            })
            .expect("a held task has a hold")
    };
    let quiet_ends = 1_000 + STALE_AFTER_MS + 1;
    let saturated = Hold {
        last_activity_at_ms: u64::MAX,
        ..hold(None)
    };

    // Act
    let by_quiet = now().stale_at_ms(&hold(None));
    let by_date = now().stale_at_ms(&hold(Some(quiet_ends + 5)));
    let date_passed = now().stale_at_ms(&hold(Some(1)));
    let at_the_end = now().stale_at_ms(&saturated);
    let quiet_since = [None, Some(1), Some(quiet_ends)].map(|until| hold(until).quiet_since_ms());

    // Assert
    assert_eq!(by_quiet, quiet_ends);
    assert_eq!(by_date, quiet_ends + 5);
    assert_eq!(date_passed, quiet_ends);
    assert_eq!(at_the_end, u64::MAX);
    // The later of the last activity and the date.
    assert_eq!(quiet_since, [1_000, 1_000, quiet_ends]);
}

#[test]
fn held_claims_leave_the_stale_list_and_join_the_active_one() {
    // Arrange
    let quiet_since = TEST_NOW_MS - STALE_AFTER_MS - 1;
    let entries = [
        held(open_task(1, "Abandoned"), octocat(), quiet_since),
        held_until(
            held(open_task(2, "Waits for review"), octocat(), quiet_since),
            TEST_NOW_MS + 1,
        ),
        held_until(
            held(open_task(3, "Review came and went"), octocat(), quiet_since),
            TEST_NOW_MS,
        ),
    ];

    // Act
    let (stale, active) = held_by_state(&entries, now(), usize::MAX, usize::MAX);

    // Assert
    let numbers =
        |shown: &[TaskEntry]| -> Vec<u64> { shown.iter().map(|entry| entry.task.number).collect() };
    assert_eq!(numbers(&stale), [1, 3]);
    assert_eq!(numbers(&active), [2]);
}

#[test]
fn a_held_claims_time_box_still_ends_when_it_did() {
    // Arrange
    let mut task = open_task(1, "Try the pool");
    task.kind = TaskKind::Research;
    task.research = Some(research());
    task.first_claimed_at_ms = Some(1_000);
    let plain = held(task, octocat(), 1_000);
    let marked = held_until(plain.clone(), TEST_NOW_MS + 1);

    // Act
    let plain_ends = plain.time_box_ends_at_ms();
    let marked_ends = marked.time_box_ends_at_ms();

    // Assert
    assert_eq!(plain_ends, Some(1_000 + 8 * 3_600_000));
    assert_eq!(marked_ends, plain_ends);
    assert_eq!(marked.to_summary(now()).state, TaskState::InProgress);
    assert_eq!(marked.to_summary(now()).time_box_ends_at_ms, plain_ends);
}

#[test]
fn a_blocks_wait_and_the_login_it_names_are_cleaned_as_one_line() {
    // Arrange
    let mut task = open_task(1, "Review the stack");
    task.blocked = Some(Blocked {
        reason: "the owner's\u{7} review".to_owned(),
        since_ms: 5,
        waits_on: Wait::Person {
            github_id: 7,
            github_login: "hu\u{7}bot".to_owned(),
        },
        check_at_ms: Some(9),
    });
    let mut dated = task.clone();
    dated.blocked = Some(Blocked {
        waits_on: Wait::Date,
        ..dated.blocked.clone().expect("a block")
    });

    // Act
    let person = unheld(task).blocked();
    let date = unheld(dated).blocked();

    // Assert
    assert_eq!(
        person,
        Some(Blocked {
            reason: "the owner's review".to_owned(),
            since_ms: 5,
            waits_on: Wait::Person {
                github_id: 7,
                github_login: "hubot".to_owned(),
            },
            check_at_ms: Some(9),
        })
    );
    assert_eq!(date.map(|blocked| blocked.waits_on), Some(Wait::Date));
}

#[test]
fn a_question_is_open_until_a_person_or_a_decision_answers_it() {
    // Arrange
    let forecast = |level: Level| HumanInput {
        kind: Some(Kind::Decision),
        level,
        set_at_ms: 0,
        topic: None,
        what: Some("Which store?".to_owned()),
        when: Some(When::AtLanding),
    };
    let asked = Task {
        human_input: Some(forecast(Level::Required)),
        ..open_task(1, "Pick a store")
    };
    let settled = Task {
        decided_seq: Some(4),
        ..asked.clone()
    };
    let answered = Task {
        human_input_recorded: Some(HumanInputRecorded {
            at_ms: 1,
            by: "octocat".to_owned(),
            text: "SQLite".to_owned(),
            topic: None,
        }),
        ..asked.clone()
    };
    let nothing = Task {
        human_input: Some(forecast(Level::None)),
        ..asked.clone()
    };

    // Act
    let open = asked.open_question();
    let closed = [settled, answered, nothing, open_task(2, "Unset")];

    // Assert
    assert_eq!(open, Some("Which store?"));
    assert!(closed.iter().all(|task| task.open_question().is_none()));
}
