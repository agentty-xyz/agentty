use std::collections::BTreeMap;
use std::num::NonZeroUsize;

use super::{BUILD_JOB_VARIABLES, BUILD_JOBS_VARIABLE, ToolEnvironment};

fn jobs(count: usize) -> NonZeroUsize {
    NonZeroUsize::new(count).expect("job count is positive")
}

fn build_jobs(count: usize, inherited: &[(&str, &str)]) -> ToolEnvironment {
    let inherited = inherited
        .iter()
        .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
        .collect::<BTreeMap<_, _>>();

    ToolEnvironment::with_build_jobs(jobs(count), |name| inherited.get(name).cloned())
}

#[test]
fn unset_counts_get_the_cap_and_make_stays_serial() {
    // Arrange, Act
    let environment = build_jobs(4, &[]);

    // Assert
    assert_eq!(
        environment.iter().collect::<Vec<_>>(),
        [
            (BUILD_JOBS_VARIABLE, "4"),
            ("CARGO_BUILD_JOBS", "4"),
            ("NEXTEST_TEST_THREADS", "4"),
            ("RUST_TEST_THREADS", "4"),
        ]
    );
    assert!(!environment.is_empty());
    assert!(BUILD_JOB_VARIABLES.contains(&"MAKEFLAGS"));
}

#[test]
fn counts_are_only_ever_lowered() {
    // Arrange
    let cases = [
        ("2", None),
        ("4", None),
        (" 8 ", Some("4")),
        ("16", Some("4")),
        ("0", None),
        ("-6", None),
        ("num-cpus", None),
        ("", None),
    ];

    for (inherited, expected) in cases {
        // Act
        let environment = build_jobs(4, &[("CARGO_BUILD_JOBS", inherited)]);

        // Assert
        assert_eq!(
            environment.get("CARGO_BUILD_JOBS"),
            expected,
            "inherited {inherited:?}"
        );
        assert_eq!(environment.get("RUST_TEST_THREADS"), Some("4"));
    }
}

#[test]
fn make_flags_change_only_when_they_ask_for_more_jobs_than_the_cap() {
    // Arrange
    let cases = [
        // Serial `make`, and limits at or below the cap, stay as they are.
        ("", None),
        ("  ", None),
        ("-k", None),
        ("-j2", None),
        ("-j4", None),
        ("-j 3 -k", None),
        ("--jobs=2", None),
        ("-j8 -j2", None),
        // Combined letters and the first word without a dash.
        ("-kj2", None),
        ("kj2", None),
        ("-kj8", Some("-kj8 -j4")),
        ("j8", Some("j8 -j4")),
        ("kj", Some("kj -j4")),
        // Higher or unlimited requests get the cap after them.
        ("-j8", Some("-j8 -j4")),
        ("-k -j8 ", Some("-k -j8 -j4")),
        ("-j", Some("-j -j4")),
        ("-j -k", Some("-j -k -j4")),
        ("-j0", Some("-j0 -j4")),
        ("-j 8 -k", Some("-j 8 -k -j4")),
        ("--jobs", Some("--jobs -j4")),
        ("--jobs=16", Some("--jobs=16 -j4")),
        ("-j2 -j8", Some("-j2 -j8 -j4")),
        // Option arguments are not job limits.
        ("-Cj8", None),
        ("-C dir -j8", Some("-C dir -j8 -j4")),
        ("-C -j8", None),
        ("-Ej8", None),
        ("-E -j8", None),
        ("-E x -j8", Some("-E x -j8 -j4")),
        ("--eval -j8", None),
        ("--directory -j8", None),
        ("--directory=d -j8", Some("--directory=d -j8 -j4")),
        ("-l8 -k", None),
        // `-l` takes the next word only when it is a number; the long load
        // options take theirs only after `=`.
        ("-l 2.5 -j8", Some("-l 2.5 -j8 -j4")),
        ("-l -j8", Some("-l -j8 -j4")),
        ("-kl -j2", None),
        ("-j16 --max-load -j2", None),
        ("-j16 --load-average -j2", None),
        ("--max-load=2.5 -j8", Some("--max-load=2.5 -j8 -j4")),
        ("--load-average -j8", Some("--load-average -j8 -j4")),
        // A long option followed by a separate number is left alone: the
        // manual documents only the `=` form.
        ("--jobs 16", None),
        ("-j16 --max-load 2", None),
        ("--load-average 2.5 -j8", None),
        ("--jobsx=2", None),
        ("V=-j8", None),
        // Nothing after `--` is an option; the cap goes before it.
        ("-j1 -- V=1 -j4", None),
        ("-j8 -- V=1", Some("-j8 -j4 -- V=1")),
        ("-j -- V=-j1", Some("-j -j4 -- V=-j1")),
        // A parent's jobserver wins over any limit.
        ("-j8 --jobserver-auth=fifo:/tmp/make", None),
        ("--jobserver-fds=3,4 -j", None),
        // A value that was not valid Unicode is left alone.
        ("-j8 \u{FFFD}", None),
        // So is one with escapes, which word splitting here would misread.
        ("-j2 CFLAGS=-O2\\ -j16", None),
        ("-j16 V=a\\ b", None),
    ];

    for (inherited, expected) in cases {
        // Act
        let environment = build_jobs(4, &[("MAKEFLAGS", inherited)]);

        // Assert
        assert_eq!(
            environment.get("MAKEFLAGS"),
            expected,
            "inherited {inherited:?}"
        );
    }
}

#[test]
fn default_environment_adds_nothing() {
    // Arrange, Act
    let environment = ToolEnvironment::default();

    // Assert
    assert_eq!(environment.iter().count(), 0);
    assert_eq!(environment.get("MAKEFLAGS"), None);
}
