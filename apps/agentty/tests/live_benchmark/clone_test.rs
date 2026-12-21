//! Offline checks of the live benchmark's scratch clone: no file a session
//! can read there, in the checkout or through Git, spells out the answer a
//! case scores. They make no model or network call.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::time::Instant;

use tempfile::tempdir;

use super::answer;
use super::clone::{
    BASE_BRANCH, DynError, HIDDEN_PATHS, ORIGIN_MAIN_REF, UNPROTECTED_REVISION_VARIABLE,
    USER_EMAIL, clone_repository, git, git_in_environment,
};

/// Date of the fixture repository's commits.
const FIXTURE_DATE: &str = "2001-02-03T04:05:06+07:00";
/// Text of the hidden file in the fixture repository.
const HIDDEN_TEXT: &str = "the expected answer";

#[test]
fn scratch_clone_holds_no_hidden_file_in_its_checkout_or_history() -> Result<(), DynError> {
    // Arrange
    let directory = tempdir()?;
    let source = directory.path().canonicalize()?.join("source");
    let project = directory.path().join("project");
    let hidden_path = HIDDEN_PATHS[0];
    fixture_repository(&source, &["kept.txt", hidden_path])?;
    let hidden_blob = git(&source, &["rev-parse", &format!("HEAD:{hidden_path}")])?;
    let kept_blob = git(&source, &["rev-parse", "HEAD:kept.txt"])?;

    // Act
    let clone = clone_repository(&source, "HEAD", &project, false)?;
    let repeated = clone_repository(&source, "HEAD", &directory.path().join("repeated"), false)?;

    // Assert
    assert_eq!(
        fs::read_to_string(project.join("kept.txt"))?,
        format!("kept.txt: {HIDDEN_TEXT}")
    );
    assert!(!project.join(hidden_path).exists());
    assert_eq!(git(&project, &["status", "--porcelain"])?, "");
    assert_eq!(git(&project, &["branch", "--show-current"])?, BASE_BRANCH);
    assert_eq!(
        git(&project, &["rev-parse", ORIGIN_MAIN_REF])?,
        clone.revision
    );
    assert_eq!(git(&project, &["rev-parse", "HEAD"])?, clone.revision);
    assert_eq!(git(&project, &["remote"])?, "");
    assert_eq!(git(&project, &["rev-list", "--count", "--all"])?, "1");
    let objects = git(
        &project,
        &["cat-file", "--batch-all-objects", "--batch-check"],
    )?;
    assert!(objects.contains(&kept_blob), "{objects}");
    assert!(!objects.contains(&hidden_blob), "{objects}");
    assert!(git(&project, &["show", &format!("HEAD:{hidden_path}")]).is_err());
    assert!(clone.protected);
    assert_eq!(
        clone
            .answers
            .get("fixture")
            .map(|answer| answer.distinctive.join(",")),
        Some(HIDDEN_TEXT.to_string())
    );
    assert!(is_scratch_clone(&project)?);
    assert!(!is_scratch_clone(&source)?);
    assert_eq!(
        git(&project, &["show", "-s", "--format=%aI %cI", "HEAD"])?,
        format!("{FIXTURE_DATE} {FIXTURE_DATE}")
    );
    assert_eq!(repeated.revision, clone.revision);

    Ok(())
}

#[test]
fn revision_without_hidden_answers_is_cloned_only_when_allowed() -> Result<(), DynError> {
    // Arrange
    let directory = tempdir()?;
    let source = directory.path().canonicalize()?.join("source");
    fixture_repository(&source, &["kept.txt"])?;

    // Act
    let refused = clone_repository(&source, "HEAD", &directory.path().join("refused"), false);
    let allowed = clone_repository(&source, "HEAD", &directory.path().join("allowed"), true)?;

    // Assert
    let refusal = refused.err().map(|error| error.to_string());
    assert!(
        refusal
            .as_deref()
            .is_some_and(|refusal| refusal.contains(UNPROTECTED_REVISION_VARIABLE)),
        "{refusal:?}"
    );
    assert!(!allowed.protected);

    Ok(())
}

#[test]
fn expected_item_files_are_distinctive_and_item_names_common() -> Result<(), DynError> {
    // Arrange
    let contents = r#"{
        "fixture": {
            "common": ["word"],
            "items": [{"declaration": "struct FixtureItem", "file": "fixture/src/item.rs"}]
        }
    }"#;

    // Act
    let answers = answer::parse(contents)?;

    // Assert
    let fixture = answers.get("fixture").ok_or("no fixture answer")?;
    assert_eq!(fixture.distinctive, ["fixture/src/item.rs"]);
    assert_eq!(fixture.common, ["word", "FixtureItem"]);

    Ok(())
}

#[test]
fn no_file_the_scratch_clone_exposes_spells_out_an_expected_answer() -> Result<(), DynError> {
    // Arrange
    let repository = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let Some(answers) = answer::load()? else {
        // Only a scratch clone may hold no expected answers to look for.
        assert!(
            is_scratch_clone(&repository)?,
            "this checkout holds no expected answers"
        );

        return Ok(());
    };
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
    // Each text with its case and whether it is distinctive. One set of them
    // all finds every text in a single pass over a file: searching for each
    // text alone neared the slow-test limit in CI's coverage run.
    let texts = answers
        .iter()
        .flat_map(|(case, answer)| {
            let distinctive = answer
                .distinctive
                .iter()
                .map(move |text| (case, text, true));
            let common = answer.common.iter().map(move |text| (case, text, false));

            distinctive.chain(common)
        })
        .collect::<Vec<_>>();
    let searcher = regex::RegexSet::new(texts.iter().map(|(_, text, _)| regex::escape(text)))?;

    // Act
    let mut leaks = Vec::new();
    let mut found_common = BTreeSet::new();
    for path in exposed {
        // A binary file or one deleted from the working tree holds no text.
        let Ok(contents) = fs::read_to_string(repository.join(path)) else {
            continue;
        };
        let matched = searcher.matches(&contents);
        let mut leaked_cases = BTreeSet::new();
        for (index, (case, text, distinctive)) in texts.iter().enumerate() {
            if !matched.matched(index) {
                continue;
            }
            if *distinctive {
                leaked_cases.insert(*case);
            } else {
                found_common.insert(*text);
            }
        }
        leaks.extend(
            leaked_cases
                .into_iter()
                .map(|case| format!("{path} gives away the answer of `{case}`")),
        );
    }
    let mislabeled = answers
        .values()
        .flat_map(|answer| &answer.common)
        .filter(|text| !found_common.contains(text))
        .collect::<Vec<_>>();

    // Assert
    assert!(
        listed.split('\0').any(is_hidden),
        "no hidden file is listed"
    );
    assert_eq!(leaks, Vec::<String>::new());
    assert!(
        mislabeled.is_empty(),
        "common texts no exposed file contains are distinctive: {mislabeled:?}"
    );

    Ok(())
}

/// Creates a repository at `source` with two commits on [`FIXTURE_DATE`]
/// that each write every path of `files`.
fn fixture_repository(source: &Path, files: &[&str]) -> Result<(), DynError> {
    fs::create_dir_all(source)?;
    git(source, &["init", "-q", "-b", "main"])?;
    for contents in ["an earlier answer", HIDDEN_TEXT] {
        for file in files {
            let path = source.join(file);
            fs::create_dir_all(path.parent().ok_or("fixture file has no parent")?)?;
            let text = if is_hidden(file) {
                format!(r#"{{"fixture": {{"distinctive": ["{contents}"]}}}}"#)
            } else {
                format!("{file}: {contents}")
            };
            fs::write(path, text)?;
        }
        git(source, &["add", "--all"])?;
        git_in_environment(
            source,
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
            &[
                ("GIT_AUTHOR_DATE", FIXTURE_DATE),
                ("GIT_COMMITTER_DATE", FIXTURE_DATE),
            ],
        )?;
    }

    Ok(())
}

/// Returns whether `repository` is a scratch clone or a worktree of one: its
/// history starts at the commit the clone step writes, whatever a session
/// committed on top.
fn is_scratch_clone(repository: &Path) -> Result<bool, DynError> {
    let root_authors = git(
        repository,
        &["log", "--max-parents=0", "--format=%ae", "HEAD"],
    )?;

    Ok(root_authors.lines().all(|author| author == USER_EMAIL))
}

/// Returns whether the scratch clone leaves the repository file `path` out.
fn is_hidden(path: &str) -> bool {
    HIDDEN_PATHS.iter().any(|hidden| {
        path.strip_prefix(hidden)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    })
}

/// Temporary CI diagnostic: reports where the exposed-file scan spends time.
#[test]
fn zz_ci_scan_phase_timings() -> Result<(), DynError> {
    // Arrange
    let repository = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let answers = answer::load()?.ok_or("no answers")?;

    // Act
    let start = Instant::now();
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
    let list = start.elapsed();
    let paths = listed
        .split('\0')
        .filter(|path| !is_hidden(path))
        .collect::<Vec<_>>();
    let start = Instant::now();
    let mut bytes = 0;
    for path in &paths {
        if let Ok(contents) = fs::read(repository.join(path)) {
            bytes += contents.len();
        }
    }
    let cold = start.elapsed();
    let start = Instant::now();
    let texts = paths
        .iter()
        .filter_map(|path| fs::read_to_string(repository.join(path)).ok())
        .collect::<Vec<_>>();
    let warm = start.elapsed();
    let threads = std::thread::available_parallelism()?.get();
    let start = Instant::now();
    std::thread::scope(|scope| {
        for part in paths.chunks(paths.len().div_ceil(threads)) {
            let repository = &repository;
            scope.spawn(move || {
                part.iter()
                    .filter_map(|path| fs::read_to_string(repository.join(path)).ok())
                    .count()
            });
        }
    });
    let parallel = start.elapsed();
    let needles = answers
        .values()
        .flat_map(|answer| answer.distinctive.iter().chain(&answer.common))
        .collect::<Vec<_>>();
    let searcher = regex::RegexSet::new(needles.iter().map(|text| regex::escape(text)))?;
    let start = Instant::now();
    let set_hits = texts
        .iter()
        .map(|text| searcher.matches(text).iter().count())
        .sum::<usize>();
    let set = start.elapsed();
    let start = Instant::now();
    let contains_hits = texts
        .iter()
        .map(|text| {
            needles
                .iter()
                .filter(|needle| text.contains(needle.as_str()))
                .count()
        })
        .sum::<usize>();
    let contains = start.elapsed();

    // Assert

    Err(format!(
        "files={} bytes={bytes} threads={threads} list={list:?} cold_read={cold:?} \
         warm_read={warm:?} parallel_read={parallel:?} set={set:?} hits={set_hits} \
         contains={contains:?} hits={contains_hits}",
        paths.len()
    )
    .into())
}
