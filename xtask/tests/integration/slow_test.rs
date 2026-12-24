//! Public slow-test report and ratchet CLI contract.

use std::error::Error;
use std::fs;
use std::process::{Command, Output};

const JUNIT: &str = r#"<testsuites tests="2" failures="0" errors="0" time="7.5"><testsuite>
<testcase name="app::tests::quick" classname="agentty" time="0.004"/>
<testcase name="app::tests::slow" classname="agentty" time="7"/>
</testsuite></testsuites>"#;

const ALLOWLIST: &str = "- binary: agentty
  test: app::tests::slow
  reason: Fixture offender.
";

#[test]
fn reports_checks_and_fails_on_new_offenders_or_unreadable_input() -> Result<(), Box<dyn Error>> {
    // Arrange
    let directory = tempfile::tempdir()?;
    fs::write(directory.path().join("junit.xml"), JUNIT)?;
    fs::write(directory.path().join("allowlist.yaml"), ALLOWLIST)?;
    let run = |arguments: &[&str]| -> Result<Output, Box<dyn Error>> {
        Ok(Command::new(env!("CARGO_BIN_EXE_xtask"))
            .current_dir(directory.path())
            .arg("slow-tests")
            .args(arguments)
            .output()?)
    };

    // Act
    let report = run(&["junit.xml", "--top", "1", "--module-depth", "1"])?;
    let allowed = run(&[
        "junit.xml",
        "--max-seconds",
        "5",
        "--allowlist",
        "allowlist.yaml",
    ])?;
    let rejected = run(&["junit.xml", "--max-seconds", "5"])?;
    let missing = run(&["absent.xml"])?;
    let unpaired = run(&["junit.xml", "--allowlist", "allowlist.yaml"])?;
    let negative = run(&["junit.xml", "--max-seconds", "-1"])?;

    // Assert
    assert!(report.status.success());
    let report = String::from_utf8(report.stdout)?;
    assert!(
        report.contains("Slowest tests (top 1 of 2):\n    7.000 s  agentty  app::tests::slow\n")
    );
    assert!(report.contains("Modules at depth 1"));
    assert!(allowed.status.success());
    assert!(String::from_utf8(allowed.stdout)?.contains("1 over, 1 allowlisted, 0 new"));
    assert!(!rejected.status.success());
    assert!(String::from_utf8(rejected.stdout)?.contains("agentty  app::tests::slow"));
    assert!(!missing.status.success());
    assert!(String::from_utf8(missing.stdout)?.contains("absent.xml"));
    assert!(!unpaired.status.success());
    assert!(!negative.status.success());

    Ok(())
}

/// A rerun command that writes a report timing the slow test at `$0` seconds
/// and keeps the arguments the ratchet appended.
#[cfg(unix)]
const RERUN: &str = r#"
[ "$0" = fail ] && exit 3
[ "$0" = silent ] && exit 0
printf '%s\n' "$@" > arguments
printf '<testsuites tests="1" failures="0" errors="0" time="1"><testsuite>
<testcase name="app::tests::slow" classname="agentty" time="%s"/>
</testsuite></testsuites>' "$0" > again.xml
"#;

#[cfg(unix)]
#[test]
fn a_new_offender_fails_only_when_its_rerun_is_slow_too() -> Result<(), Box<dyn Error>> {
    for (seconds, passes, expected) in [
        ("0.4", true, "slow runner, not counted"),
        ("5.1", false, "slow twice"),
        (
            "fail",
            false,
            "The rerun command failed with exit status: 3",
        ),
        ("silent", false, "again.xml"),
    ] {
        // Arrange
        let directory = tempfile::tempdir()?;
        fs::write(directory.path().join("junit.xml"), JUNIT)?;
        // A report an earlier rerun left must never answer for this one.
        fs::write(
            directory.path().join("again.xml"),
            JUNIT.replace(r#"time="7""#, r#"time="0.1""#),
        )?;

        // Act
        let output = Command::new(env!("CARGO_BIN_EXE_xtask"))
            .current_dir(directory.path())
            .args(["slow-tests", "junit.xml", "--max-seconds", "5"])
            .args(["--rerun-report", "again.xml", "--", "sh", "-c", RERUN])
            .arg(seconds)
            .output()?;

        // Assert
        let text = String::from_utf8(output.stdout)?;
        assert_eq!(output.status.success(), passes, "{seconds}: {text}");
        assert!(text.contains(expected), "{seconds}: {text}");
        if let Ok(arguments) = fs::read_to_string(directory.path().join("arguments")) {
            assert_eq!(
                arguments,
                "-E\n(binary_id(=agentty) and test(=app::tests::slow))\n"
            );
        }
    }

    Ok(())
}

#[test]
fn a_rerun_needs_a_command_that_starts_and_a_replaceable_report() -> Result<(), Box<dyn Error>> {
    // Arrange
    let directory = tempfile::tempdir()?;
    fs::write(directory.path().join("junit.xml"), JUNIT)?;
    fs::create_dir(directory.path().join("again.xml"))?;
    for (report, expected) in [
        ("missing.xml", "Could not execute ./absent-program"),
        ("again.xml", "again.xml: "),
    ] {
        // Act
        let output = Command::new(env!("CARGO_BIN_EXE_xtask"))
            .current_dir(directory.path())
            .args(["slow-tests", "junit.xml", "--max-seconds", "5"])
            .args(["--rerun-report", report, "--", "./absent-program"])
            .output()?;

        // Assert
        let text = String::from_utf8(output.stdout)?;
        assert!(!output.status.success());
        assert!(text.contains(expected), "{text}");
    }

    Ok(())
}
