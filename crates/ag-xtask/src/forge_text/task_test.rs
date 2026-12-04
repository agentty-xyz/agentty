//! Argument validation and wiring tests of the `forge-text` command.

use std::path::{Path, PathBuf};

use serde_json::json;

use crate::forge_text::scripted_test::{ScriptedHost, ok};
use crate::forge_text::state::State;
use crate::forge_text::task::{
    CORPUS, ClassifyOptions, CollectOptions, Options, REAL, STANDIN, Step, execute, run,
};

fn collect_options(directory: &Path) -> CollectOptions {
    CollectOptions {
        dir: directory.to_path_buf(),
        only: vec!["none".to_string()],
        repo: "me/check".to_string(),
        slot: "one".to_string(),
        suffix: String::new(),
        variants: Vec::new(),
    }
}

fn classify_options(directory: &Path) -> ClassifyOptions {
    ClassifyOptions {
        date: "2026-01-02".to_string(),
        dir: directory.to_path_buf(),
        repo: "me/check".to_string(),
        slots: vec!["one".to_string()],
    }
}

/// A repository root holding a corpus, and a run directory holding the
/// cleaned corpora.
struct Layout {
    directory: tempfile::TempDir,
    root: tempfile::TempDir,
}

impl Layout {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let directory = tempfile::tempdir()?;
        let corpus = root.path().join(CORPUS);
        std::fs::create_dir_all(corpus.parent().unwrap_or(root.path()))?;
        std::fs::write(
            &corpus,
            json!({ "owner": "o--o", "repo": "r--r", "cases": [] }).to_string(),
        )?;
        std::fs::write(directory.path().join(REAL), "{}")?;
        std::fs::write(directory.path().join(STANDIN), "{}")?;
        std::fs::create_dir(directory.path().join("clone-one"))?;

        Ok(Self { directory, root })
    }
}

fn host() -> ScriptedHost {
    ScriptedHost::new(Box::new(|_, arguments, _| {
        if arguments
            .iter()
            .any(|argument| argument.contains("actions/runs"))
        {
            return ok("{\"workflow_runs\":[]}");
        }

        if arguments
            .iter()
            .any(|argument| argument == "--show-toplevel")
        {
            return ok(&format!("{}\n", arguments[1]));
        }
        if arguments.iter().any(|argument| argument == "get-url") {
            return ok("https://github.com/me/check\n");
        }

        ok("[]")
    }))
}

#[test]
fn collect_reads_its_files_from_the_run_directory_and_the_corpus_from_the_root()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let layout = Layout::new()?;
    let options = Options {
        step: Step::Collect(collect_options(layout.directory.path())),
    };

    // Act
    execute(&options, &host(), layout.root.path())?;

    // Assert
    let state = State::load(&layout.directory.path().join("state-one.json"))?;
    assert!(state.timelines.is_some());

    Ok(())
}

#[test]
fn classify_reads_the_states_of_the_named_slots() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let layout = Layout::new()?;
    State::default().save(&layout.directory.path().join("state-one.json"))?;
    let options = Options {
        step: Step::Classify(classify_options(layout.directory.path())),
    };

    // Act
    let result = execute(&options, &host(), layout.root.path());

    // Assert
    assert_eq!(
        result,
        Err(
            "no state file holds the timelines and workflow runs: a run did not finish".to_string()
        )
    );

    Ok(())
}

#[test]
fn collect_rejects_what_cannot_be_a_repository_a_slot_or_a_directory()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let layout = Layout::new()?;
    let invalid = [
        CollectOptions {
            repo: "me/check; rm -rf /".to_string(),
            ..collect_options(layout.directory.path())
        },
        CollectOptions {
            slot: "../escape".to_string(),
            ..collect_options(layout.directory.path())
        },
        CollectOptions {
            slot: "a/b".to_string(),
            ..collect_options(layout.directory.path())
        },
        CollectOptions {
            dir: layout.directory.path().join("missing"),
            ..collect_options(layout.directory.path())
        },
    ];

    for options in invalid {
        // Act
        let result = execute(
            &Options {
                step: Step::Collect(options),
            },
            &host(),
            layout.root.path(),
        );

        // Assert
        assert!(result.is_err());
    }

    Ok(())
}

#[test]
fn classify_rejects_what_cannot_be_a_repository_a_date_or_a_slot()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let layout = Layout::new()?;
    let invalid = [
        ClassifyOptions {
            repo: "me".to_string(),
            ..classify_options(layout.directory.path())
        },
        ClassifyOptions {
            date: "yesterday".to_string(),
            ..classify_options(layout.directory.path())
        },
        ClassifyOptions {
            date: "2026-1-02".to_string(),
            ..classify_options(layout.directory.path())
        },
        ClassifyOptions {
            date: "2026-01-02-03".to_string(),
            ..classify_options(layout.directory.path())
        },
        ClassifyOptions {
            slots: vec!["../../etc".to_string()],
            ..classify_options(layout.directory.path())
        },
        ClassifyOptions {
            dir: PathBuf::from("/nonexistent-run-directory"),
            ..classify_options(layout.directory.path())
        },
    ];

    for options in invalid {
        // Act
        let result = execute(
            &Options {
                step: Step::Classify(options),
            },
            &host(),
            layout.root.path(),
        );

        // Assert
        assert!(result.is_err());
    }

    Ok(())
}

#[test]
fn missing_input_files_are_errors() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let layout = Layout::new()?;
    std::fs::remove_file(layout.directory.path().join(REAL))?;
    std::fs::remove_file(layout.directory.path().join(STANDIN))?;

    // Assert
    for step in [
        Step::Collect(collect_options(layout.directory.path())),
        Step::Classify(classify_options(layout.directory.path())),
    ] {
        assert!(execute(&Options { step }, &host(), layout.root.path()).is_err());
    }

    Ok(())
}

#[test]
fn run_stops_on_an_invalid_argument_before_any_process_starts() {
    // Arrange
    let options = Options {
        step: Step::Classify(ClassifyOptions {
            date: "2026-01-02".to_string(),
            dir: PathBuf::from("."),
            repo: "no-slash".to_string(),
            slots: vec!["one".to_string()],
        }),
    };

    // Act
    let result = run(&options);

    // Assert
    assert!(result.is_err());
}
