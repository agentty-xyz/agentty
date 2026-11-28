//! Build host fact tests.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::num::NonZeroUsize;
use std::os::unix::ffi::OsStringExt;

use crate::infra::build_host::BuildHost;

#[test]
fn build_host_keeps_its_cores_and_only_the_build_job_variables() {
    // Arrange
    let host = BuildHost::new(
        NonZeroUsize::new(6).expect("cores"),
        BTreeMap::from([
            ("CARGO_BUILD_JOBS".to_string(), "2".to_string()),
            ("GITHUB_TOKEN".to_string(), "secret".to_string()),
            ("PATH".to_string(), "/bin".to_string()),
        ]),
    );

    // Act, Assert
    assert_eq!(host.cores().get(), 6);
    assert_eq!(host.variable("CARGO_BUILD_JOBS").as_deref(), Some("2"));
    assert_eq!(host.variable("MAKEFLAGS"), None);
    assert_eq!(host.variable("GITHUB_TOKEN"), None);
    assert_eq!(host.variable("PATH"), None);
}

#[test]
fn looked_up_hosts_keep_set_build_job_values_and_mark_non_unicode_ones() {
    // Arrange
    let lookup = |name: &str| match name {
        "CARGO_BUILD_JOBS" => Some(OsString::from("6")),
        "MAKEFLAGS" => Some(OsString::from_vec(b"-j8 \xff".to_vec())),
        "PATH" => Some(OsString::from("/bin")),
        _ => None,
    };

    // Act
    let host = BuildHost::from_lookup(NonZeroUsize::MIN, lookup);

    // Assert
    assert_eq!(host.variable("CARGO_BUILD_JOBS").as_deref(), Some("6"));
    assert_eq!(host.variable("MAKEFLAGS").as_deref(), Some("-j8 \u{FFFD}"));
    assert_eq!(host.variable("RUST_TEST_THREADS"), None);
    assert_eq!(host.variable("PATH"), None);
}

#[test]
fn process_host_reads_this_process_build_job_variables_only() {
    // Arrange, Act
    let host = BuildHost::from_process();

    // Assert
    assert_eq!(
        host.cores(),
        std::thread::available_parallelism().unwrap_or(NonZeroUsize::MIN)
    );
    assert_eq!(host.variable("PATH"), None);
    for name in ag_contracts::BUILD_JOB_VARIABLES {
        assert_eq!(
            host.variable(name),
            std::env::var_os(name).map(|value| value.to_string_lossy().into_owned()),
            "{name}"
        );
    }
}
