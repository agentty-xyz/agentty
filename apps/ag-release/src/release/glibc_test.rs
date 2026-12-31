//! `glibc` unit tests with `readelf` output of real binaries.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use super::check;
use crate::release::config::GlibcVersion;
use crate::release::process::{MockProcessRunner, ProcessCommand};
use crate::release::target::Target;

/// Path of the checked binary.
const BINARY: &str = "/workspace/demo/target/demo-app";

/// Minimum glibc of the demo release.
const MINIMUM: GlibcVersion = GlibcVersion {
    major: 2,
    minor: 35,
};

/// Excerpt of a binary's version information: its symbols' versions, then
/// the versions it needs, whose lines `needs` completes.
fn version_info(needs: &str) -> String {
    format!(
        "
Version symbols section '.gnu.version' contains 251 entries:
 Addr: 0x0000000000001ac8  Offset: 0x00001ac8  Link: 4 (.dynsym)
  000:   0 (*local*)       2 (GLIBC_2.34)    3 (GLIBC_2.2.5)   4 (GLIBC_2.99)

Version needs section '.gnu.version_r' contains 2 entries:
 Addr: 0x0000000000001cc0  Offset: 0x00001cc0  Link: 8 (.dynstr)
  000000: Version: 1  File: libgcc_s.so.1  Cnt: 1
  0x0040:   Name: GCC_4.2.0  Flags: none  Version: 28
  0x0020: Version: 1  File: libc.so.6  Cnt: 22
  0x00b0:   Name: GLIBC_2.2.5  Flags: none  Version: 3
  0x01e0:   Name: GLIBC_2.34  Flags: none  Version: 2
{needs}"
    )
}

/// Runs `check` on [`BINARY`] with a `readelf` that answers `output`.
fn run(output: Result<String, String>) -> Result<(), String> {
    let mut process = MockProcessRunner::new();
    process
        .expect_output()
        .withf(|command| {
            *command
                == ProcessCommand {
                    args: ["--version-info", "--wide", BINARY]
                        .map(OsString::from)
                        .to_vec(),
                    current_dir: None::<PathBuf>,
                    program: OsString::from("readelf"),
                }
        })
        .once()
        .return_once(move |_| output.map(String::into_bytes));

    check(
        &process,
        Path::new(BINARY),
        Target::X8664UnknownLinuxGnu,
        MINIMUM,
    )
}

#[test]
fn check_accepts_versions_up_to_the_minimum_and_weak_ones() {
    // Arrange
    let accepted = [
        "",
        "  0x01f0:   Name: GLIBC_2.35  Flags: none  Version: 31\n",
        "  0x0200:   Name: GLIBC_2.39  Flags: WEAK  Version: 17\n",
        "  0x0200:   Name: GLIBC_PRIVATE  Flags: none  Version: 17\n",
    ];

    for needs in accepted {
        // Act
        let result = run(Ok(version_info(needs)));

        // Assert
        assert_eq!(result, Ok(()), "{needs}");
    }
    assert_eq!(
        run(Ok(
            "No version information found in this file.\n".to_string()
        )),
        Ok(())
    );
}

#[test]
fn check_names_each_newer_version_once_in_order() {
    // Arrange
    let needs = "  0x00a0:   Name: GLIBC_2.43  Flags: none  Version: 30
  0x01f0:   Name: GLIBC_2.38  Flags: none  Version: 31
  0x0200:   Name: GLIBC_2.39  Flags: WEAK  Version: 17
  0x0210:   Name: GLIBC_2.43.1  Flags: none  Version: 6
  0x0220:   Name: GLIBC_ABI_DT_RELR  Flags: none  Version: 7
";

    // Act
    let result = run(Ok(version_info(needs)));

    // Assert
    assert_eq!(
        result,
        Err(format!(
            "`{BINARY}` needs glibc 2.36, 2.38, 2.43, but `workspace.metadata.release.min-glibc` \
             is 2.35; build `x86_64-unknown-linux-gnu` on a system with glibc 2.35 or older, or \
             raise `min-glibc`"
        ))
    );
}

#[test]
fn check_reports_a_failed_readelf() {
    // Arrange
    let error = "failed to run `readelf`: entity not found";

    // Act
    let result = run(Err(error.to_string()));

    // Assert
    assert_eq!(result, Err(error.to_string()));
}

#[test]
fn check_rejects_loader_features_newer_than_the_minimum() {
    // Arrange
    let cases = [
        ("GLIBC_ABI_DT_RELR", "2.36"),
        ("GLIBC_ABI_DT_X86_64_PLT", "2.43"),
        ("GLIBC_ABI_GNU2_TLS", "2.43"),
    ];

    for (name, release) in cases {
        let needs = format!("  0x0220:   Name: {name}  Flags: none  Version: 7\n");

        // Act
        let error = run(Ok(version_info(&needs))).expect_err(name);

        // Assert
        let expected = format!("`{BINARY}` needs glibc {release}, but ");
        assert!(error.starts_with(&expected), "{error}");
    }
}
