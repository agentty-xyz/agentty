//! Worktree collection report unit tests.

use std::io::{self, Write};

use crate::worktree_gc::{Options, write_report};

/// A writer that accepts nothing.
struct Closed;

impl Write for Closed {
    fn write(&mut self, _bytes: &[u8]) -> io::Result<usize> {
        Err(io::Error::other("closed"))
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn each_option_reaches_the_collection_with_the_restorable_entries_of_this_repository() {
    // Arrange
    let options = [
        (false, false, false),
        (true, false, false),
        (false, true, false),
        (false, false, true),
    ]
    .map(|(build_output, dry_run, offline)| Options {
        build_output,
        dry_run,
        offline,
    });

    // Act
    let collections = options.map(|options| options.collection());

    // Assert
    assert_eq!(
        collections.each_ref().map(|collection| (
            collection.build_output,
            collection.dry_run,
            collection.offline
        )),
        [
            (false, false, false),
            (true, false, false),
            (false, true, false),
            (false, false, true),
        ]
    );
    for collection in &collections {
        assert_eq!(collection.directory.to_str(), Some("."));
        assert!(collection.restorable.contains(&"coverage.lcov".to_owned()));
        assert!(
            collection
                .restorable
                .contains(&"docs/site/public".to_owned())
        );
    }
}

#[test]
fn writes_the_report_and_names_a_writer_that_fails() {
    // Arrange
    let mut written = Vec::new();

    // Act
    let report = write_report("Kept a.\nFreed 0.0 MiB.", &mut written);
    let failure = write_report("Kept a.", &mut Closed);

    // Assert
    assert_eq!(report, Ok(()));
    assert_eq!(written, b"Kept a.\nFreed 0.0 MiB.\n");
    assert_eq!(
        failure,
        Err("Failed to write the report: closed".to_owned())
    );
}
