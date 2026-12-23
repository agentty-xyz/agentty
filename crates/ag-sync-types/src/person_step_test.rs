//! The criteria and forecasts that leave a person something to do, and the
//! wordings that only look like it.

use crate::human_input::{Forecast, Kind, Level, When};
use crate::person_input::{Findings, Steps, naming_a_person};

fn criteria(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

/// Returns the criteria of `values` in which a person performs an act.
fn steps_of<'value>(values: &[&'value str]) -> Vec<&'value str> {
    Steps::new(&criteria(values), None)
        .criteria
        .into_iter()
        .map(|number| values[number - 1])
        .collect()
}

/// Returns a certain forecast of `kind` due `when`.
fn forecast(kind: Kind, when: When) -> Forecast {
    Forecast {
        kind: Some(kind),
        level: Level::Certain,
        topic: None,
        what: Some("Run the migration".to_owned()),
        when: Some(when),
    }
}

#[test]
fn a_person_who_performs_an_act_leaves_a_step() {
    // Arrange
    let steps = [
        "The owner runs the migration",
        "The owner ran the migration in production",
        "A maintainer applies the stack after the deploy",
        "The owner applied the stack",
        "A human applied the stack and the next deploy succeeded",
        "The project owner dispatches the workflow",
        "The owner deletes the old bucket",
        "The owner enables Search reviews in the console",
        "The owner sets the token on the host",
        "The owner presses the button after the deploy",
        "The owner then turns it on",
        "The owner has run the migration",
        "The owner has set the token",
        "The owner must first apply the stack",
        "The owner needs to rotate the key",
        "The owner will explicitly trigger the job",
        "The owners set the token",
        "Tests pass, and then the owner publishes the package.",
        "The deploy is green and the owner deleted the old table",
        "The page answers once the owner has applied the stack",
        "Not finished until the owner runs the migration",
        "The job needs the owner to dispatch it",
        "The page waits for a maintainer to deploy the server",
        "The stack is applied by the owner",
        "The migration has been run by a person",
        "THE OWNER RUNS `migrate`",
        "The owner runs",
    ];

    // Act
    let named = steps_of(&steps);

    // Assert
    assert_eq!(named, steps);
}

#[test]
fn text_that_asks_no_person_for_an_act_leaves_no_step() {
    // Arrange
    let ordinary = [
        // A deploy that names no person.
        "The page loads after the deploy",
        "The migration ran in production",
        "The workflow runs on every push",
        // What a person may do in the product.
        "The owner can set a schedule",
        "The owner sets, edits, and revokes a decision on the page",
        "The owner sets a schedule",
        "The owner deletes schedules on the page",
        "Only the owner sets the schedule",
        "When the owner deletes the project, its tasks are gone",
        "If a key leaks and the owner rotates the key, the old one stops",
        "The banner stays until the owner clicks the button",
        "After the owner deletes the project its page answers 404",
        "The page lets the owner run the import",
        "The page has a button for the owner to run the import",
        "The stack can be applied by the owner",
        "A migration that is run by the owner is logged",
        "A person who runs the import sees its progress",
        // What a person did to a thing the criterion only mentions.
        "The list hides the keys the owner deleted",
        "The page shows the owner's set of keys",
        "The owner's run is listed",
        "Both owners' runs are listed",
        "The owner set is cached",
        // An approval, which only the forecast's warning is about.
        "The owner confirms the plan before it lands",
        "The owner approved the plan",
        "Brings no migration except the table the owner approved",
        // A negation.
        "No owner runs the migration",
        "The owner runs nothing by hand",
        "The owner never runs the migration",
        "The stack is not applied by the owner",
        "No stack is applied by a person",
        "The job does not need the owner to run it",
        // Words that only stand near one another.
        "The guide tells the owner to run the command",
        "The owner to run is named in the guide",
        "The owner field runs the check",
        "The owner gives their written explicit run",
        "The owner must applied",
        "The owner has applies",
        "The migration is run by the server",
        "The migration is run by",
        "Run by the owner",
        "The run is by the owner",
        "Set",
        "",
    ];

    // Act
    let named = steps_of(&ordinary);

    // Assert
    assert_eq!(named, Vec::<&str>::new());
}

#[test]
fn a_persons_act_is_a_step_however_the_clause_words_it() {
    // Arrange
    let steps = [
        // A phrase before the person.
        "After the deploy the owner runs the migration",
        "After the deploy the owner ran the migration",
        "After the deploy the owner enables the API",
        "Once the deploy is done the owner applies the stack",
        "In production the owner runs the migration",
        "The deploy is done and in production the owner runs the migration",
        "After the deploy and the tests the owner runs the migration",
        "Finally, the owner deletes the old bucket",
        "Finally the owner deletes the old bucket",
        // An adverb or another helper beside the act.
        "The owner manually dispatches the workflow",
        "The owner must then manually run the job",
        "The owner should rotate the key",
        "The job needs the owner to manually run it",
        "The stack is manually applied by the owner",
        "The stack is applied manually by the owner",
        // An act on any thing of its kind.
        "The owner runs a migration in production",
        "The owner dispatches a deploy",
        "The owner applies migrations 11 and 12",
        "The owner runs DNS verification",
        // More than one person.
        "The owner or a maintainer runs the migration",
        "The owner and a maintainer run the migration",
        "The job needs the owner or a maintainer to run it",
        "The stack is applied by the owner or a maintainer",
        // An act that a product offers as well.
        "The old bucket is deleted by the owner",
        "The token is set by the owner",
        "The job needs the owner to enable the API",
        // A negation that denies no wait.
        "The page does not load until the owner runs the migration",
        "The page does not load without waiting until the owner runs the migration",
        "The deploy waits until the owner runs the migration",
    ];

    // Act
    let named = steps_of(&steps);

    // Assert
    assert_eq!(named, steps);
}

#[test]
fn a_wording_close_to_a_persons_act_leaves_no_step() {
    // Arrange
    let ordinary = [
        // A person or thing that the act only tells apart.
        "A person deleted from the project loses access",
        "An owner disabled by an admin cannot sign in",
        "In settings the list hides the keys the owner deleted",
        "On the first tab the keys the owner deletes are gone",
        "In the list the keys the owner deletes",
        // A wait that is denied.
        "The deploy does not wait until the owner runs the migration",
        "No task waits until the owner runs the migration",
        "The server starts without waiting until the owner has run the migration",
        // What a person does in the product.
        "On the settings page the owner sets the schedule",
        "In the app the page lets the owners run the import",
        "The form requires the owner to set the name",
        "A new schedule requires the owner to set a time",
        "Schedules are deleted by the owner",
        "After the project is deleted by the owner its page is gone",
        "Once the owner has deleted the project, its page is gone",
        // An act that is not only a person's, or that nobody is asked for.
        "An agent or the owner runs the migration",
        "The tests and a maintainer run the check",
        "In no case the owner runs the migration",
        "Before the owner runs the migration the tests pass",
        "To run the owner",
    ];

    // Act
    let named = steps_of(&ordinary);

    // Assert
    assert_eq!(named, Vec::<&str>::new());
}

#[test]
fn a_manual_action_due_after_the_start_leaves_a_step() {
    // Arrange
    let none = criteria(&["Tests pass"]);

    // Act
    let late = [When::MidWork, When::AtLanding]
        .map(|when| Steps::new(&none, Some(&forecast(Kind::ManualAction, when))));
    let others = [Kind::Access, Kind::Approval, Kind::Decision]
        .map(|kind| Steps::new(&none, Some(&forecast(kind, When::AtLanding))));
    let nothing = Steps::new(&none, Some(&Forecast::none()));

    // Assert
    for steps in late {
        assert!(steps.forecast && steps.criteria.is_empty(), "{steps:?}");
        assert!(!steps.is_empty());
    }
    for steps in others.iter().chain([&nothing]) {
        assert!(steps.is_empty(), "{steps:?}");
    }
}

#[test]
fn a_task_that_is_the_persons_step_leaves_none() {
    // Arrange
    let step = criteria(&["The owner runs the migration", "The table is gone"]);

    // Act
    let itself = Steps::new(
        &step,
        Some(&forecast(Kind::ManualAction, When::BeforeStart)),
    );
    let approved_first = Steps::new(&step, Some(&forecast(Kind::Approval, When::BeforeStart)));

    // Assert
    assert_eq!(itself, Steps::default());
    assert_eq!(approved_first.criteria, [1]);
    assert!(!approved_first.is_empty());
}

#[test]
fn a_criterion_that_both_rules_pick_is_only_a_step() {
    // Arrange
    let mixed = criteria(&[
        "The owner confirms the plan and the owner runs the migration",
        "The maintainer approves the wording",
        "Tests pass",
    ]);

    // Act
    let findings = Findings::new(&mixed, Some(&Forecast::none()));

    // Assert
    assert_eq!(findings.steps.criteria, [1]);
    assert_eq!(findings.unforecast, [2]);
}

#[test]
fn an_approval_is_no_step_and_a_merge_and_the_forecast_warning_pick_the_same_criteria() {
    // Arrange
    let approvals = criteria(&[
        "The page uses a design the owner approved",
        "The owner approved sending email",
        "Tests pass",
        "The plan is approved by the owner",
    ]);

    // Act
    let findings = Findings::new(&approvals, None);
    let merge = naming_a_person(&approvals);

    // Assert
    assert!(findings.steps.is_empty(), "{findings:?}");
    assert_eq!(findings.unforecast, [1, 2, 4]);
    assert_eq!(merge, [1, 2, 4]);
}
