//! Offline checks of the live benchmark's scratch clone: no file a session
//! can read there, in the checkout or through Git, spells out the answer a
//! case scores. They make no model or network call.

#[path = "live_benchmark/answer.rs"]
mod answer;
#[path = "live_benchmark/clone.rs"]
mod clone;

use std::fs;
use std::path::Path;

use tempfile::tempdir;

use crate::clone::{BASE_BRANCH, DynError, HIDDEN_PATHS, ORIGIN_MAIN_REF, clone_repository, git};

/// Text of the hidden file in the fixture repository.
const HIDDEN_TEXT: &str = "the expected answer";

#[test]
fn scratch_clone_holds_no_hidden_file_in_its_checkout_or_history() -> Result<(), DynError> {
    // Arrange
    let directory = tempdir()?;
    let source = directory.path().canonicalize()?.join("source");
    let project = directory.path().join("project");
    let hidden_path = HIDDEN_PATHS[0];
    let hidden_file = source.join(hidden_path);
    fs::create_dir_all(hidden_file.parent().ok_or("hidden path has no parent")?)?;
    git(&source, &["init", "-q", "-b", "main"])?;
    for contents in ["an earlier answer", HIDDEN_TEXT] {
        fs::write(&hidden_file, contents)?;
        fs::write(source.join("kept.txt"), format!("beside {contents}"))?;
        git(&source, &["add", "--all"])?;
        git(
            &source,
            &[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@agentty.invalid",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.hooksPath=/dev/null",
                "commit",
                "-q",
                "-m",
                "Fixture",
            ],
        )?;
    }
    let hidden_blob = git(&source, &["rev-parse", &format!("HEAD:{hidden_path}")])?;
    let kept_blob = git(&source, &["rev-parse", "HEAD:kept.txt"])?;

    // Act
    clone_repository(&source, "HEAD", &project)?;

    // Assert
    assert_eq!(
        fs::read_to_string(project.join("kept.txt"))?,
        format!("beside {HIDDEN_TEXT}")
    );
    assert!(!project.join(hidden_path).exists());
    assert_eq!(git(&project, &["status", "--porcelain"])?, "");
    assert_eq!(git(&project, &["branch", "--show-current"])?, BASE_BRANCH);
    assert_eq!(
        git(&project, &["rev-parse", ORIGIN_MAIN_REF])?,
        git(&project, &["rev-parse", "HEAD"])?
    );
    assert_eq!(git(&project, &["remote"])?, "");
    assert_eq!(git(&project, &["rev-list", "--count", "--all"])?, "1");
    let objects = git(
        &project,
        &["cat-file", "--batch-all-objects", "--batch-check"],
    )?;
    assert!(objects.contains(&kept_blob), "{objects}");
    assert!(!objects.contains(&hidden_blob), "{objects}");
    assert!(git(&project, &["show", &format!("HEAD:{hidden_path}")]).is_err());

    Ok(())
}

#[test]
fn no_file_the_scratch_clone_exposes_spells_out_an_expected_answer() -> Result<(), DynError> {
    // Arrange
    let repository = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let answers = answer::load()?;
    let listed = git(
        &repository,
        &[
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ],
    )?;
    let exposed = listed.split('\0').filter(|path| !is_hidden(path));

    // Act
    let mut leaks = Vec::new();
    for path in exposed {
        // A binary file or one deleted from the working tree holds no text.
        let Ok(contents) = fs::read_to_string(repository.join(path)) else {
            continue;
        };
        for (case, texts) in &answers {
            if texts.iter().all(|text| contents.contains(text.as_str())) {
                leaks.push(format!("{path} gives away the answer of `{case}`"));
            }
        }
    }

    // Assert
    assert!(
        listed.split('\0').any(is_hidden),
        "no hidden file is listed"
    );
    assert_eq!(leaks, Vec::<String>::new());

    Ok(())
}

/// Returns whether the scratch clone leaves the repository file `path` out.
fn is_hidden(path: &str) -> bool {
    HIDDEN_PATHS.iter().any(|hidden| {
        path.strip_prefix(hidden)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    })
}
