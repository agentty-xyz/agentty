//! Deterministic checks of the benchmark's pass counts.

use crate::summary::Tally;

#[test]
fn counts_repeated_runs_for_each_provider_and_case() {
    // Arrange
    let mut tally = Tally::default();

    // Act
    tally.record("muse", "code_search", true);
    tally.record("muse", "turn_trace", false);
    tally.record("kimi", "turn_trace", true);
    tally.record("muse", "code_search", false);
    tally.record("muse", "turn_trace", false);

    // Assert
    assert_eq!(
        tally.lines(),
        [
            "SUMMARY provider=muse case=code_search passed=1 total=2",
            "SUMMARY provider=muse case=turn_trace passed=0 total=2",
            "SUMMARY provider=kimi case=turn_trace passed=1 total=1",
        ]
    );
    assert_eq!((tally.passed(), tally.total()), (2, 5));
}
