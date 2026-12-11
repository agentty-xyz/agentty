use super::test_support::{CountingEntropy, FailingEntropy};
use super::{Entropy, OsEntropy};
use crate::BoxError;

#[test]
fn os_entropy_fills_every_byte() -> Result<(), BoxError> {
    // Arrange
    let mut first = [0_u8; 32];
    let mut second = [0_u8; 32];

    // Act
    OsEntropy.fill(&mut first)?;
    OsEntropy.fill(&mut second)?;

    // Assert
    assert_ne!(first, second);

    Ok(())
}

#[test]
fn test_sources_count_up_or_fail() -> Result<(), BoxError> {
    // Arrange
    let counting = CountingEntropy::default();
    let mut first = [0_u8; 2];
    let mut second = [0_u8; 2];

    // Act
    counting.fill(&mut first)?;
    counting.fill(&mut second)?;
    let failure = FailingEntropy.fill(&mut first);

    // Assert
    assert_eq!((first, second), ([1, 1], [2, 2]));
    assert!(failure.is_err());

    Ok(())
}
