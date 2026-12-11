//! Reading memory figures from `/proc`-shaped files.

use std::path::Path;

use super::Memory;

/// Result type of the suite.
type TestResult = Result<(), std::io::Error>;

#[test]
fn the_figures_are_read_from_the_status_and_meminfo_files() -> TestResult {
    // Arrange
    let directory = tempfile::tempdir()?;
    let status = directory.path().join("status");
    let meminfo = directory.path().join("meminfo");
    std::fs::write(
        &status,
        "Name:\tsync\nVmPeak:\t  999 kB\nVmHWM:\t   81234 kB\nVmRSS:\t   70000 kB\nThreads:\t4\n",
    )?;
    std::fs::write(
        &meminfo,
        "MemTotal:         232000 kB\nMemFree:  1 kB\nMemAvailable:     150000 kB\n",
    )?;

    // Act
    let memory = Memory::from_files(&status, &meminfo);

    // Assert
    assert_eq!(
        memory,
        Memory {
            mem_available: Some(150_000),
            mem_total: Some(232_000),
            vm_hwm: Some(81_234),
            vm_rss: Some(70_000),
        }
    );

    Ok(())
}

#[test]
fn missing_files_and_lines_without_a_kb_number_report_nothing() -> TestResult {
    // Arrange
    let directory = tempfile::tempdir()?;
    let status = directory.path().join("status");
    std::fs::write(&status, "VmHWM: lots\nVmRSS: 12 pages\nVmHWMX: 5 kB\n")?;

    // Act
    let memory = Memory::from_files(&status, Path::new("/no/such/meminfo"));

    // Assert
    assert_eq!(memory, Memory::default());

    Ok(())
}

#[test]
fn this_process_reports_its_peak_where_proc_exists() {
    // Act
    let memory = Memory::read();

    // Assert
    assert_eq!(
        memory.vm_hwm.is_some(),
        Path::new("/proc/self/status").exists()
    );
}
