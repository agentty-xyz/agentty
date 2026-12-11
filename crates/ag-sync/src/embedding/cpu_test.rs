//! Reading processor time from `/proc/stat`- and `/proc/vmstat`-shaped files.

use std::path::Path;

use super::{Cpu, Spent};

/// Result type of the suite.
type TestResult = Result<(), std::io::Error>;

#[test]
fn busy_system_and_steal_time_and_page_faults_are_read_in_milliseconds() -> TestResult {
    // Arrange
    let directory = tempfile::tempdir()?;
    let stat = directory.path().join("stat");
    let vmstat = directory.path().join("vmstat");
    std::fs::write(
        &stat,
        "cpu  100 2 30 9000 7 4 5 1200 0 0\ncpu0 100 2 30 9000 7 4 5 1200 0 0\nctxt 42\n",
    )?;
    std::fs::write(&vmstat, "pgfree 9\npgfault 812\npgmajfault 3\n")?;

    // Act
    let cpu = Cpu::from_files(&stat, &vmstat);

    // Assert
    assert_eq!(
        cpu,
        Some(Cpu {
            busy_ms: 1_410,
            system_ms: 390,
            steal_ms: 12_000,
            page_faults: Some(812),
        })
    );

    Ok(())
}

#[test]
fn page_faults_are_unknown_without_a_readable_count() -> TestResult {
    // Arrange
    let directory = tempfile::tempdir()?;
    let stat = directory.path().join("stat");
    let unparsed = directory.path().join("vmstat");
    std::fs::write(&stat, "cpu  1 0 0 0 0 0 0 0\n")?;
    std::fs::write(&unparsed, "pgfault many\n")?;

    // Act
    let missing = Cpu::from_files(&stat, Path::new("/no/such/vmstat"));
    let garbled = Cpu::from_files(&stat, &unparsed);

    // Assert
    let expected = Some(Cpu {
        busy_ms: 10,
        ..Cpu::default()
    });
    assert_eq!((missing, garbled), (expected, expected));

    Ok(())
}

#[test]
fn a_missing_file_a_missing_line_or_a_short_line_reports_nothing() -> TestResult {
    // Arrange
    let directory = tempfile::tempdir()?;
    let without = directory.path().join("without");
    let short = directory.path().join("short");
    let vmstat = directory.path().join("vmstat");
    std::fs::write(&without, "cpu0 1 2 3 4 5 6 7 8\n")?;
    std::fs::write(&short, "cpu  1 2 3 4 5 6 seven 8\n")?;
    std::fs::write(&vmstat, "pgfault 1\n")?;

    // Act
    let missing = Cpu::from_files(Path::new("/no/such/stat"), &vmstat);
    let no_line = Cpu::from_files(&without, &vmstat);
    let too_short = Cpu::from_files(&short, &vmstat);

    // Assert
    assert_eq!((missing, no_line, too_short), (None, None, None));

    Ok(())
}

#[test]
fn what_was_spent_between_two_readings_never_goes_below_zero() {
    // Arrange
    let before = Cpu {
        busy_ms: 1_000,
        system_ms: 300,
        steal_ms: 500,
        page_faults: Some(90),
    };
    let after = Cpu {
        busy_ms: 1_250,
        system_ms: 340,
        steal_ms: 400,
        page_faults: Some(100),
    };

    // Act
    let spent = Cpu::spent(Some(before), Some(after));

    // Assert
    assert_eq!(
        spent,
        Spent {
            busy_ms: Some(250),
            system_ms: Some(40),
            steal_ms: Some(0),
            page_faults: Some(10),
        }
    );
}

#[test]
fn what_was_spent_is_unknown_without_both_readings() {
    // Arrange
    let counted = Cpu {
        page_faults: Some(5),
        ..Cpu::default()
    };
    let uncounted = Cpu::default();

    // Act
    let without_before = Cpu::spent(None, Some(counted));
    let without_after = Cpu::spent(Some(counted), None);
    let without_faults = Cpu::spent(Some(uncounted), Some(counted));

    // Assert
    assert_eq!(
        (without_before, without_after, without_faults),
        (
            Spent::default(),
            Spent::default(),
            Spent {
                busy_ms: Some(0),
                system_ms: Some(0),
                steal_ms: Some(0),
                page_faults: None,
            }
        )
    );
}

#[test]
fn this_machine_reports_its_time_where_proc_exists() {
    // Act
    let cpu = Cpu::read();

    // Assert
    assert_eq!(cpu.is_some(), Path::new("/proc/stat").exists());
}
