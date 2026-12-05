//! Argument validation and wiring tests of the `forge-text` command.

use std::path::{Path, PathBuf};

use serde_json::json;

use crate::forge_text::scripted_test::{ScriptedHost, ok};
use crate::forge_text::state::State;
use crate::forge_text::task::{
    CORPUS, ClassifyOptions, CollectOptions, Forge, Options, REAL, RichOptions, STANDIN, Step,
    execute, run,
};

fn collect_options(directory: &Path) -> CollectOptions {
    CollectOptions {
        dir: directory.to_path_buf(),
        forge: Forge::Github,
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
        forge: Forge::Github,
        repo: "me/check".to_string(),
        slots: vec!["one".to_string()],
        only: Vec::new(),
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
            forge: Forge::Github,
            repo: "no-slash".to_string(),
            slots: vec!["one".to_string()],
            only: Vec::new(),
        }),
    };

    // Act
    let result = run(&options);

    // Assert
    assert!(result.is_err());
}

#[test]
fn forges_name_their_observations_and_parse_their_repositories() {
    // Assert
    assert_eq!(Forge::Github.name(), "github");
    assert_eq!(Forge::Gitlab.name(), "gitlab");
    assert!(Forge::Github.repository("my_group/check").is_err());
    assert!(Forge::Gitlab.repository("my_group/check").is_ok());
    assert!(Forge::Gitlab.repository("check").is_err());
}

#[test]
fn collect_on_gitlab_saves_the_notes_closings_and_pipelines()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let layout = Layout::new()?;
    let options = Options {
        step: Step::Collect(CollectOptions {
            forge: Forge::Gitlab,
            ..collect_options(layout.directory.path())
        }),
    };

    // Act
    execute(&options, &host(), layout.root.path())?;

    // Assert
    let saved = std::fs::read_to_string(layout.directory.path().join("state-one.json"))?;
    assert!(saved.contains("\"closings\":[]"));
    assert!(saved.contains("\"pipelines\":[]"));

    Ok(())
}

#[test]
fn classify_on_gitlab_reads_the_states_of_the_named_slots() -> Result<(), Box<dyn std::error::Error>>
{
    // Arrange
    let layout = Layout::new()?;
    std::fs::write(layout.directory.path().join("state-one.json"), "{}")?;
    let options = Options {
        step: Step::Classify(ClassifyOptions {
            forge: Forge::Gitlab,
            ..classify_options(layout.directory.path())
        }),
    };

    // Act
    let result = execute(&options, &host(), layout.root.path());

    // Assert
    assert_eq!(
        result,
        Err(
            "no state file holds the notes, closings, and pipelines: a run did not finish"
                .to_string()
        )
    );

    Ok(())
}

#[test]
fn rich_opens_the_merge_request_through_the_run_directory() -> Result<(), Box<dyn std::error::Error>>
{
    // Arrange
    let layout = Layout::new()?;
    let options = Options {
        step: Step::Rich(RichOptions {
            dir: layout.directory.path().to_path_buf(),
            repo: "me/check".to_string(),
            slot: "one".to_string(),
        }),
    };

    // Act
    let result = execute(&options, &host(), layout.root.path());

    // Assert
    assert_eq!(
        result,
        Err("The new merge request has no number".to_string())
    );

    Ok(())
}

#[test]
fn rich_rejects_what_cannot_be_a_project_or_a_slot() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let layout = Layout::new()?;

    for (repo, slot) in [("me", "one"), ("me/check", "../one")] {
        let options = Options {
            step: Step::Rich(RichOptions {
                dir: layout.directory.path().to_path_buf(),
                repo: repo.to_string(),
                slot: slot.to_string(),
            }),
        };

        // Act
        let result = execute(&options, &host(), layout.root.path());

        // Assert
        assert!(result.is_err());
    }

    Ok(())
}

/// A layout whose corpus holds one rendered case and one that is read from
/// timelines, and whose earlier observations are `{}`.
fn only_layout() -> Result<Layout, Box<dyn std::error::Error>> {
    let layout = Layout::new()?;
    std::fs::write(
        layout.root.path().join(CORPUS),
        json!({ "owner": "o--o", "repo": "r--r", "cases": [
            { "id": "shown", "category": "definition", "text": "x" },
            { "id": "closer", "category": "closing", "text": "y" },
        ] })
        .to_string(),
    )?;
    let observed = layout.root.path().join(super::OBSERVED);
    std::fs::create_dir_all(&observed)?;
    for forge in ["github", "gitlab"] {
        std::fs::write(observed.join(format!("{forge}.json")), "{}")?;
    }

    Ok(layout)
}

#[test]
fn classify_of_some_cases_refuses_what_a_partial_run_cannot_account_for()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let layout = only_layout()?;
    std::fs::remove_file(layout.root.path().join(super::OBSERVED).join("gitlab.json"))?;
    let only = |forge, ids: &[&str]| Options {
        step: Step::Classify(ClassifyOptions {
            forge,
            only: ids.iter().map(ToString::to_string).collect(),
            ..classify_options(layout.directory.path())
        }),
    };

    // Act
    let results = [
        execute(
            &only(Forge::Github, &["nothing"]),
            &host(),
            layout.root.path(),
        ),
        execute(
            &only(Forge::Github, &["closer"]),
            &host(),
            layout.root.path(),
        ),
        execute(
            &only(Forge::Gitlab, &["shown"]),
            &host(),
            layout.root.path(),
        ),
    ];

    // Assert
    assert_eq!(
        results[0],
        Err("nothing is not a case of the corpus".to_string())
    );
    assert!(
        results[1]
            .as_ref()
            .err()
            .is_some_and(|message| message.contains("closer is a closing case"))
    );
    assert!(results[2].as_ref().err().is_some_and(
        |message| message.starts_with("Cannot read ") && message.contains("gitlab.json")
    ));

    Ok(())
}

#[test]
fn classify_of_some_cases_keeps_the_earlier_document_and_reads_the_states_of_the_slots()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let layout = only_layout()?;
    std::fs::write(layout.directory.path().join("state-one.json"), "{}")?;

    for forge in [Forge::Github, Forge::Gitlab] {
        let options = Options {
            step: Step::Classify(ClassifyOptions {
                forge,
                only: vec!["shown".to_string()],
                ..classify_options(layout.directory.path())
            }),
        };

        // Act
        let result = execute(&options, &host(), layout.root.path());

        // Assert: it got as far as the states, which hold no run
        assert!(result.is_err());
        assert!(!result.err().unwrap_or_default().contains("is not a case"));
    }

    Ok(())
}
