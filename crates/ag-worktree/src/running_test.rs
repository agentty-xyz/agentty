//! Process listing unit tests.

use std::os::unix::process::parent_id;
use std::path::Path;
use std::{env, process};

use crate::host::SystemHost;
use crate::running::Running;
use crate::support::Machine;

/// Reads the processes a machine lists with `ps` as `processes`.
fn running(processes: &str) -> Running {
    let machine = Machine::idle().script("ps ", Ok(processes.to_owned()));

    Running::read(&machine, Path::new(".")).expect("processes")
}

#[test]
fn reads_this_process_its_parent_and_its_working_directory_from_the_real_machine() {
    // Arrange
    let directory = env::current_dir()
        .expect("working directory")
        .canonicalize()
        .expect("real path");

    // Act
    let running = Running::read(&SystemHost, &directory).expect("ps and lsof");

    // Assert
    assert_eq!(running.parents.get(&process::id()), Some(&parent_id()));
    assert!(running.directories.contains(&directory));
    assert!(running.uses(&directory));
    assert!(!running.runs_apart_from(process::id(), process::id()));
}

#[test]
fn a_process_runs_apart_unless_it_is_the_collector_or_an_ancestor() {
    // Arrange
    let running = running("  1  0 /sbin/launchd\n 20  1 harness\n 30 20 collector\n 40  1 other\n");

    // Act
    let apart = [40, 30, 20, 1, 99].map(|pid| running.runs_apart_from(pid, 30));

    // Assert
    assert_eq!(apart, [true, false, false, false, false]);
}

#[test]
fn a_listing_with_a_loop_or_unreadable_lines_still_answers() {
    // Arrange
    let running =
        running("garbage\n12\n 5 x command\n 7 8\n 50 60 first\n 60 50 second\n 70 1 /repo/a\n");

    // Act
    let apart = [70, 7, 50, 12, 5].map(|pid| running.runs_apart_from(pid, 60));

    // Assert
    assert_eq!(apart, [true, true, false, false, false]);
    assert!(running.uses(Path::new("/repo/a")));
    assert!(!running.uses(Path::new("/rep")));
}
