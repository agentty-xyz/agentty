//! Deterministic checks of the benchmark's delegation modes and their pass
//! counts.

use crate::delegation::{DelegationMode, ModeTally};

#[test]
fn modes_default_to_off_and_keep_their_listed_order_once() {
    // Arrange
    let lists = [
        None,
        Some(""),
        Some("off"),
        Some("smaller, off,same,off"),
        Some("same,,"),
    ];

    // Act
    let modes = lists.map(DelegationMode::parse_list);

    // Assert
    assert_eq!(
        modes,
        [
            Ok(vec![DelegationMode::Off]),
            Ok(vec![DelegationMode::Off]),
            Ok(vec![DelegationMode::Off]),
            Ok(vec![
                DelegationMode::Smaller,
                DelegationMode::Off,
                DelegationMode::Same
            ]),
            Ok(vec![DelegationMode::Same]),
        ]
    );
}

#[test]
fn an_unknown_mode_is_named() {
    // Arrange, Act
    let modes = DelegationMode::parse_list(Some("off,tiny"));

    // Assert
    assert_eq!(
        modes,
        Err(
            "AGENTTY_BENCHMARK_DELEGATION names `tiny`; use `off`, `same`, or `smaller`"
                .to_string()
        )
    );
}

#[test]
fn a_mode_names_a_child_model_only_when_the_provider_has_a_smaller_one() {
    // Arrange
    let sonnet = "claude-sonnet-5-5";
    let haiku = Some("claude-haiku-5-5");
    let cases = [
        (DelegationMode::Off, false, sonnet, None, Ok(None)),
        (DelegationMode::Off, true, sonnet, haiku, Ok(None)),
        (DelegationMode::Same, true, sonnet, None, Ok(None)),
        (
            DelegationMode::Smaller,
            true,
            sonnet,
            haiku,
            Ok(Some("claude-haiku-5-5".to_string())),
        ),
        (
            DelegationMode::Same,
            false,
            sonnet,
            haiku,
            Err("an agent CLI cannot delegate".to_string()),
        ),
        (
            DelegationMode::Smaller,
            false,
            sonnet,
            haiku,
            Err("an agent CLI cannot delegate".to_string()),
        ),
        (
            DelegationMode::Smaller,
            true,
            "muse-spark-1.3",
            None,
            Err("the provider has no smaller catalog model".to_string()),
        ),
        (
            DelegationMode::Smaller,
            true,
            "claude-haiku-5-5",
            haiku,
            Err(
                "the run is already on `claude-haiku-5-5`, the provider's smaller model"
                    .to_string(),
            ),
        ),
    ];

    for (mode, on_harness, model, smaller_model, expected) in cases {
        // Act
        let child_model = mode.child_model(on_harness, model, smaller_model);

        // Assert
        assert_eq!(child_model, expected, "{mode:?} on {model}");
    }
}

#[test]
fn a_mode_selects_itself_through_the_run_flags() {
    // Arrange, Act
    let arguments = [
        DelegationMode::Off.run_arguments(None),
        DelegationMode::Same.run_arguments(None),
        DelegationMode::Smaller.run_arguments(Some("claude-haiku-5-5")),
    ];

    // Assert
    assert_eq!(
        arguments,
        [
            Vec::<String>::new(),
            vec!["--delegate".to_string()],
            vec![
                "--delegate".to_string(),
                "--delegate-model".to_string(),
                "claude-haiku-5-5".to_string()
            ],
        ]
    );
}

#[test]
fn a_run_line_names_its_mode_only_when_the_modes_were_selected() {
    // Arrange, Act
    let labels = [
        DelegationMode::Off.run_label(false),
        DelegationMode::Off.run_label(true),
        DelegationMode::Smaller.run_label(true),
    ];

    // Assert
    assert_eq!(labels, ["", " delegation=off", " delegation=smaller"]);
}

#[test]
fn pass_counts_are_kept_for_each_mode() {
    // Arrange
    let mut tally = ModeTally::default();

    // Act
    tally.record(DelegationMode::Off, true);
    tally.record(DelegationMode::Smaller, false);
    tally.record(DelegationMode::Off, false);
    tally.record(DelegationMode::Smaller, true);
    tally.record(DelegationMode::Smaller, true);

    // Assert
    assert_eq!(
        tally.lines(),
        [
            "SUMMARY delegation=off passed=1 total=2",
            "SUMMARY delegation=smaller passed=2 total=3",
        ]
    );
}
