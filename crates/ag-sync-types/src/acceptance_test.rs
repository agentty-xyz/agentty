use crate::acceptance::{Criteria, Work, confirm, confirm_closure, require};
use crate::model::{MilestoneStatus, TaskKind};

fn criteria(values: &[&str]) -> Result<Vec<String>, String> {
    let values: Vec<String> = values.iter().map(|value| (*value).to_owned()).collect();

    Criteria::new(&values).map(Criteria::into_vec)
}

#[test]
fn a_list_keeps_its_order_and_each_criterion_is_cleaned_as_a_line() {
    // Act
    let cleaned = criteria(&["  Tests\tpass \n", "The page\r\nshows it", "Docs match"]);
    let none = criteria(&[]);

    // Assert
    assert_eq!(
        cleaned,
        Ok(vec![
            "Tests pass".to_owned(),
            "The page shows it".to_owned(),
            "Docs match".to_owned(),
        ])
    );
    assert_eq!(none, Ok(Vec::new()));
    assert_eq!(Criteria::default().into_vec(), Vec::<String>::new());
}

#[test]
fn ten_criteria_of_200_characters_are_the_most_a_list_holds() {
    // Arrange
    let ten: Vec<String> = (1..=10).map(|number| format!("{number:x>200}")).collect();
    let eleven: Vec<String> = (1..=11)
        .map(|number| format!("Criterion {number}"))
        .collect();

    // Act
    let accepted = Criteria::new(&ten);
    let refused = Criteria::new(&eleven);

    // Assert
    assert!(accepted.is_ok());
    assert_eq!(
        refused,
        Err("acceptance_criteria must list at most 10 criteria".to_owned())
    );
}

#[test]
fn an_empty_or_too_long_criterion_is_refused_by_its_position() {
    // Arrange
    let too_long = "x".repeat(201);
    let message = |position: usize| {
        Err(format!(
            "acceptance_criteria: criterion {position} must be 1 to 200 characters"
        ))
    };

    // Act
    let empty = criteria(&["Fine", ""]);
    let blank = criteria(&["\u{200B} \t"]);
    let long = criteria(&["Fine", "Also fine", &too_long]);

    // Assert
    assert_eq!(empty, message(2));
    assert_eq!(blank, message(1));
    assert_eq!(long, message(3));
}

#[test]
fn a_criterion_that_repeats_an_earlier_one_once_cleaned_is_refused() {
    // Act
    let repeated = criteria(&["Tests pass", "Docs match", " Tests\tpass\n"]);

    // Assert
    assert_eq!(
        repeated,
        Err("acceptance_criteria: criterion 3 repeats criterion 1".to_owned())
    );
}

fn three() -> Vec<String> {
    ["Tests pass", "Docs match", "The page shows it"]
        .map(str::to_owned)
        .to_vec()
}

#[test]
fn leaving_criteria_met_out_confirms_nothing_and_never_refuses() {
    // Act
    let with = confirm(Work::Task(12), &three(), None);
    let without = confirm(Work::Milestone(3), &[], None);

    // Assert
    assert_eq!(with, Ok(false));
    assert_eq!(without, Ok(false));
}

#[test]
fn naming_every_criterion_once_in_any_order_confirms_them() {
    // Act
    let task = confirm(Work::Task(12), &three(), Some(&[3, 1, 2]));
    let milestone = confirm(Work::Milestone(3), &three()[..1], Some(&[1]));

    // Assert
    assert_eq!(task, Ok(true));
    assert_eq!(milestone, Ok(true));
}

#[test]
fn an_empty_list_for_no_criteria_confirms_nothing_and_passes() {
    // Act
    let confirmed = confirm(Work::Task(12), &[], Some(&[]));

    // Assert
    assert_eq!(confirmed, Ok(false));
}

#[test]
fn numbers_for_work_without_criteria_are_refused() {
    // Act
    let task = confirm(Work::Task(12), &[], Some(&[1]));
    let milestone = confirm(Work::Milestone(3), &[], Some(&[2, 1]));

    // Assert
    assert_eq!(
        task,
        Err("criteria_met must be empty: #12 has no acceptance criteria".to_owned())
    );
    assert_eq!(
        milestone,
        Err("criteria_met must be empty: M3 has no acceptance criteria".to_owned())
    );
}

#[test]
fn a_number_outside_the_criteria_or_named_twice_is_refused() {
    // Act
    let zero = confirm(Work::Task(12), &three(), Some(&[0]));
    let past = confirm(Work::Task(12), &three(), Some(&[1, 4]));
    let huge = confirm(Work::Task(12), &three(), Some(&[u64::MAX]));
    let twice = confirm(Work::Task(12), &three(), Some(&[1, 2, 1]));

    // Assert
    let outside = |number: &str| {
        Err(format!(
            "criteria_met: {number} is not one of the 3 acceptance criteria of #12"
        ))
    };
    assert_eq!(zero, outside("0"));
    assert_eq!(past, outside("4"));
    assert_eq!(huge, outside(&u64::MAX.to_string()));
    assert_eq!(twice, Err("criteria_met: 1 is named twice".to_owned()));
}

#[test]
fn a_missing_number_is_refused_quoting_its_criterion() {
    // Act
    let task = confirm(Work::Task(12), &three(), Some(&[1, 3]));
    let milestone = confirm(Work::Milestone(3), &three(), Some(&[]));

    // Assert
    assert_eq!(
        task,
        Err(
            "#12 is finished only once every acceptance criterion is met: criteria_met lacks 2 \
             (\"Docs match\"). Finish the work, correct the criteria with edit_task if what done \
             means changed, or release the task."
                .to_owned()
        )
    );
    assert_eq!(
        milestone,
        Err(
            "M3 is done only once every acceptance criterion is met: criteria_met lacks 1 \
             (\"Tests pass\"), 2 (\"Docs match\"), 3 (\"The page shows it\"). Finish the work, \
             correct the criteria with edit_milestone if what done means changed, or leave the \
             milestone open."
                .to_owned()
        )
    );
}

#[test]
fn a_milestone_closed_as_done_confirms_and_one_closed_as_canceled_takes_no_numbers() {
    // Act
    let done = confirm_closure(3, MilestoneStatus::Done, &three(), Some(&[1, 2, 3]));
    let unconfirmed = confirm_closure(3, MilestoneStatus::Done, &three(), None);
    let refused = confirm_closure(3, MilestoneStatus::Done, &three(), Some(&[1]));
    let canceled = confirm_closure(3, MilestoneStatus::Canceled, &three(), None);
    let numbered = confirm_closure(3, MilestoneStatus::Canceled, &three(), Some(&[]));
    let open = confirm_closure(3, MilestoneStatus::Open, &three(), Some(&[1, 2, 3]));

    // Assert
    assert_eq!(done, Ok(true));
    assert_eq!(unconfirmed, Ok(false));
    assert!(refused.is_err_and(|text| text.starts_with("M3 is done only once")));
    assert_eq!(canceled, Ok(false));
    assert_eq!(
        numbered,
        Err("criteria_met applies only to a milestone closed as done".to_owned())
    );
    assert_eq!(open, Ok(false));
}

#[test]
fn a_task_or_bug_needs_criteria_and_a_checkpoint_research_task_or_review_does_not() {
    // Arrange
    let one = vec!["It works".to_owned()];

    // Act
    let task = require(TaskKind::Task, &[]);
    let bug = require(TaskKind::Bug, &[]);
    let checkpoint = require(TaskKind::Checkpoint, &[]);
    let research = require(TaskKind::Research, &[]);
    let review = require(TaskKind::Review, &[]);
    let listed = require(TaskKind::Task, &one);

    // Assert
    let refusal = "acceptance_criteria must list 1 to 10 criteria for a task or bug: what must be \
                   true for it to count as done";
    assert_eq!(task, Err(refusal.to_owned()));
    assert_eq!(bug, Err(refusal.to_owned()));
    assert_eq!(checkpoint, Ok(()));
    assert_eq!(research, Ok(()));
    assert_eq!(review, Ok(()));
    assert_eq!(listed, Ok(()));
}

#[test]
fn a_closing_check_with_a_gap_is_told_to_file_the_missing_work() {
    // Act
    let gap = confirm(Work::ClosingCheck(12), &three(), Some(&[1, 3]));
    let whole = confirm(Work::ClosingCheck(12), &three(), Some(&[1, 2, 3]));

    // Assert
    assert_eq!(
        gap,
        Err(
            "#12 is finished only once every acceptance criterion is met: criteria_met lacks 2 \
             (\"Docs match\"). File the missing work as tasks in its milestone, make this task \
             depend on them with edit_task_dependencies, and release it: it is ready again once \
             they close. Do not edit its criteria or cancel it to get past the gap; if the \
             milestone's criteria are wrong, tell the user."
                .to_owned()
        )
    );
    assert_eq!(whole, Ok(true));
}
