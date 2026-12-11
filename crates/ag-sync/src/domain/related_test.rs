//! Which open tasks a new task lists as possibly related.

use std::collections::BTreeSet;

use super::{Embedded, FLOOR, LIMIT, Related, closest};

/// An open task whose vector points at `angle` radians in a plane.
fn at(number: u64, angle: f32) -> Embedded {
    Embedded {
        number,
        title: format!("Task {number}"),
        vector: vec![angle.cos(), angle.sin()],
    }
}

/// An open task whose cosine similarity to [`NEW`] is `cosine`.
fn with_cosine(number: u64, cosine: f32) -> Embedded {
    Embedded {
        number,
        title: format!("Task {number}"),
        vector: vec![cosine, (1.0 - cosine * cosine).sqrt()],
    }
}

/// The numbers of `related`.
fn numbers(related: &[Related]) -> Vec<u64> {
    related.iter().map(|task| task.number).collect()
}

/// The vector the tests compare with.
const NEW: [f32; 2] = [1.0, 0.0];

#[test]
fn the_floor_and_the_cut_are_the_values_the_evaluation_set_chose() {
    // Arrange
    let floor = FLOOR;

    // Act
    let cut = LIMIT;

    // Assert
    assert!((floor - 0.65).abs() < f64::EPSILON);
    assert_eq!(cut, 3);
}

#[test]
fn only_tasks_at_or_above_the_floor_are_close() {
    // Arrange
    let open = [with_cosine(1, 0.66), with_cosine(2, 0.64), at(3, 1.5)];

    // Act
    let related = closest(&NEW, &open, &BTreeSet::new());

    // Assert
    assert_eq!(numbers(&related), [1]);
}

#[test]
fn the_most_similar_come_first_then_the_newer_and_at_most_three_are_kept() {
    // Arrange
    let open = [at(1, 0.3), at(2, 0.1), at(3, 0.1), at(4, 0.2), at(5, 0.0)];

    // Act
    let related = closest(&NEW, &open, &BTreeSet::new());

    // Assert
    assert_eq!(numbers(&related), [5, 3, 2]);
    assert_eq!(related[0].title, "Task 5");
}

#[test]
fn excluded_tasks_are_never_listed_and_the_next_close_one_takes_their_place() {
    // Arrange
    let open = [at(1, 0.0), at(2, 0.1), at(3, 0.2), at(4, 0.3)];
    let excluded: BTreeSet<u64> = [1, 3].into_iter().collect();

    // Act
    let related = closest(&NEW, &open, &excluded);

    // Assert
    assert_eq!(numbers(&related), [2, 4]);
}

#[test]
fn a_vector_of_another_length_or_without_length_is_never_close() {
    // Arrange
    let open = [
        Embedded {
            number: 1,
            title: "Longer".to_owned(),
            vector: vec![1.0, 0.0, 0.0],
        },
        Embedded {
            number: 2,
            title: "Empty".to_owned(),
            vector: Vec::new(),
        },
        Embedded {
            number: 3,
            title: "Zero".to_owned(),
            vector: vec![0.0, 0.0],
        },
    ];

    // Act
    let related = closest(&NEW, &open, &BTreeSet::new());
    let none = closest(&NEW, &[], &BTreeSet::new());

    // Assert
    assert_eq!(related, Vec::new());
    assert_eq!(none, Vec::new());
}
