use crate::human_input::{Forecast, Kind, Level, Topic, When};
use crate::person_input::{naming_a_person, unforecast};

fn criteria(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

#[test]
fn a_person_who_confirms_or_approves_is_named() {
    // Arrange
    let named = criteria(&[
        "The owner confirms the pin move",
        "The owner's confirmation is recorded",
        "A maintainer has approved the plan",
        "The owner must first approve the wording",
        "Owners will explicitly confirm the key",
        "A person gives approval",
        "Each human who approves the change is listed",
        "The plan is approved by the owner",
        "Approval from a maintainer is attached",
        "It is confirmed by your owner",
        "The plan gets approval by owners",
        "THE OWNER’S APPROVAL IS ON FILE",
        "Approved by the project owner",
        "The owner has given approval",
        "The owner gives their approval",
        "The owner's written approval is recorded",
        "The maintainer's agreement is recorded on the pull request",
        "The owner's confirmation is recorded on the pull request",
        "The maintainer has agreed to the wording",
        "The owners agree on the name",
        "Agreed with the maintainer",
        "The plan lands with the agreement of the project owner",
        "Agreement from a maintainer is attached",
        "The plan lands with the approval of the project owner",
        "The confirmation of the maintainer is recorded",
        "The owner, who approves the plan, is named",
    ]);

    // Act
    let numbers = naming_a_person(&named);

    // Assert
    assert_eq!(numbers, (1..=26).collect::<Vec<_>>());
}

#[test]
fn ordinary_text_that_only_shares_a_word_is_left_alone() {
    // Arrange
    let ordinary = criteria(&[
        "Tests confirm the owner field is set",
        "The owner field is confirmed by tests",
        "The confirmation email goes to the owner",
        "The owner can approve a membership request in settings",
        "The owner button is hidden from other accounts",
        "The relay confirms the connection to the person",
        "CI approves the build for the owner",
        "Approval from the review check is required",
        "Approved pull requests merge",
        "The user confirms the dialog",
        "The owner sees a banner and the dialog asks to confirm",
        "Confirmation by the check run",
        "The owner confirmation dialog shows the project name",
        "The owner's approval button is green",
        "The owner and confirmed members see the page",
        "The memory store agrees with the owner field",
        "The stores agree on the owner",
        "The owner agreement page loads",
        "Agreed with the design guide",
        "The approval of the plan is recorded",
        "Approved with the owner role",
        "Approved by the project",
        "Approved by",
        "The owner",
        "",
    ]);

    // Act
    let numbers = naming_a_person(&ordinary);

    // Assert
    assert_eq!(numbers, Vec::<usize>::new());
}

#[test]
fn a_negation_waives_the_person() {
    // Arrange
    let waived = criteria(&[
        "No owner confirmation is needed",
        "The task is finished without the owner's approval",
        "The owner never has to confirm it",
        "It doesn't need the maintainer to approve it",
        "Approval from the owner is not required",
        "The maintainer cannot approve it",
        "The owner's approval isn't needed",
        "No approval by the project owner is needed",
        "There is no need to wait for the owner's approval",
        "It ships without needing a maintainer to confirm it",
        "The maintainer's agreement is not required",
        "The approval of the owner is not required",
        "Tests pass, and it ships without the owner's approval.",
    ]);

    // Act
    let numbers = naming_a_person(&waived);

    // Assert
    assert_eq!(numbers, Vec::<usize>::new());
}

#[test]
fn a_negation_of_anything_else_waives_nothing() {
    // Arrange
    let gates = criteria(&[
        "The owner confirms that no native app is planned",
        "The owner confirms the page is not broken",
        "The owner confirms the old page is not needed",
        "The change does not land without the owner's approval",
        "Nothing merges without the project owner's approval",
        "Not merged until the owner approves",
        "It is not finished until approved by the owner",
        "No data is lost and the owner approves the plan",
        "The owner's approval is not a comment but a recorded answer",
        "The first page needs no owner approval; the maintainer approves the second",
        "The page lists none. The owner confirms the wording",
        "If not, the owner approves the exception",
        "Nothing merges, not even a fix, without the owner's approval",
        "The page has the owner's approval. No required field is empty",
    ]);

    // Act
    let numbers = naming_a_person(&gates);

    // Assert
    assert_eq!(numbers, (1..=14).collect::<Vec<_>>());
}

#[test]
fn the_numbers_count_from_one_and_skip_the_criteria_that_name_nobody() {
    // Arrange
    let mixed = criteria(&[
        "The work is merged",
        "The owner confirms the pin move",
        "Docs match",
        "Approved by the maintainer",
    ]);

    // Act
    let numbers = naming_a_person(&mixed);

    // Assert
    assert_eq!(numbers, vec![2, 4]);
}

#[test]
fn a_criterion_is_unforecast_unless_only_a_person_answers_the_forecast() {
    // Arrange
    let named = criteria(&["The owner confirms the pin move"]);
    let asking = |level, kind, topic| Forecast {
        kind: Some(kind),
        level,
        topic,
        what: Some("Confirm the pin move?".to_owned()),
        when: Some(When::AtLanding),
    };
    let decidable = [
        Forecast::none(),
        asking(Level::Likely, Kind::Approval, None),
        asking(Level::Certain, Kind::Decision, Some(Topic::Merge)),
    ];
    let a_persons = [
        asking(Level::Required, Kind::Approval, None),
        asking(Level::Certain, Kind::Access, None),
        asking(Level::Likely, Kind::Decision, Some(Topic::Release)),
    ];

    // Act
    let unset = unforecast(&named, None);
    let warned = decidable.map(|forecast| unforecast(&named, Some(&forecast)));
    let silent = a_persons.map(|forecast| unforecast(&named, Some(&forecast)));

    // Assert
    assert_eq!(unset, [1]);
    assert_eq!(warned, [[1], [1], [1]]);
    assert_eq!(silent, [Vec::<usize>::new(), Vec::new(), Vec::new()]);
}
