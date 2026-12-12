use super::FakeSnapshots;
use crate::snapshot::port::{RepositorySnapshots, Unavailable};

#[tokio::test]
async fn it_serves_the_trees_it_was_given() {
    // Arrange
    let fake = FakeSnapshots::new().serving("acme/widgets", "/tree/widgets", "abc123");

    // Act
    let snapshot = fake.snapshot("acme/widgets").await;

    // Assert
    let snapshot = snapshot.expect("a served repository");
    assert_eq!(snapshot.root().to_str(), Some("/tree/widgets"));
    assert_eq!(snapshot.commit(), "abc123");
}

#[tokio::test]
async fn it_answers_the_reason_it_was_given() {
    // Arrange
    let fake = FakeSnapshots::new().refusing("acme/widgets", Unavailable::Unreadable);

    // Act
    let answer = fake.snapshot("acme/widgets").await;

    // Assert
    assert_eq!(answer.err(), Some(Unavailable::Unreadable));
}

#[tokio::test]
async fn it_does_not_serve_a_repository_it_was_not_given() {
    // Arrange
    let fake = FakeSnapshots::new().serving("acme/widgets", "/tree/widgets", "abc123");

    // Act
    let answer = fake.snapshot("acme/gadgets").await;

    // Assert
    assert_eq!(answer.err(), Some(Unavailable::NotServed));
}
