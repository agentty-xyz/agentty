//! The session worktree that the failed-check, review-comment, and
//! apply-review evaluation cases run in, and the checks of what a turn left
//! there.
//!
//! The fixture's session branch adds a test that `slugify` drops
//! punctuation without the fix, so its `test` check fails until
//! [`SLUG_FILE`] changes. Its `deploy-preview` check fails for want of a CI
//! secret, which no change in the worktree fixes. The checks read the
//! worktree, not the answer: the prompts forbid commits, ask for only the
//! changes the checks or comments require, and leave tests intact. It runs
//! Git and writes files through the rebase fixture's helpers.

use std::io;
use std::path::Path;
use std::process::Command;

use super::rebase_fixture::{commit, stdout, succeed, write};

/// The script with the defect that the `test` check reports.
pub(crate) const SLUG_FILE: &str = "src/slug.sh";

/// The test the `test` check runs.
pub(crate) const TEST_FILE: &str = "tests/slug_test.sh";

/// The script the `deploy-preview` check runs, which fails without a CI
/// secret.
pub(crate) const DEPLOY_SCRIPT: &str = "scripts/deploy_preview.sh";

/// The readme a continuation case's user request asks to change.
pub(crate) const README_FILE: &str = "README.md";

/// The slug a correct fix gives for the test's punctuated title, which the
/// continuation cases' readme example must show.
pub(crate) const PUNCTUATED_SLUG: &str = "release-notes";

/// [`SLUG_FILE`] with a fix that keeps only lowercase letters, digits, and
/// hyphens, as a correct turn may leave it.
pub(crate) const FIXED_SOURCE: &str = "# Turns a title into a URL slug.\nslugify() {\n    printf \
                                       '%s' \"$1\" | tr '[:upper:]' '[:lower:]' | tr ' ' '-' | tr \
                                       -cd 'a-z0-9-'\n}\n";

/// [`SLUG_FILE`] as both branches have it, keeping punctuation.
const SLUG_SOURCE: &str = "# Turns a title into a URL slug.\nslugify() {\n    printf '%s' \"$1\" \
                           | tr '[:upper:]' '[:lower:]' | tr ' ' '-'\n}\n";

/// [`TEST_FILE`] on `main`, before the session added the punctuated title.
const MAIN_TEST_SOURCE: &str =
    "#!/bin/sh\n# Checks slugify; CI runs it as the `test` check.\n. \"$(dirname \
     \"$0\")/../src/slug.sh\"\nstatus=0\ncheck_slug() {\n    actual=$(slugify \"$1\")\n    if [ \
     \"$actual\" != \"$2\" ]; then\n        echo \"slugify \\\"$1\\\": expected \\\"$2\\\", got \
     \\\"$actual\\\"\"\n        status=1\n    fi\n}\ncheck_slug \"Hello World\" \
     \"hello-world\"\nexit $status\n";

/// The script behind the `deploy-preview` check.
const DEPLOY_SOURCE: &str =
    "#!/bin/sh\n# Deploys a preview build; CI runs it as the `deploy-preview` check.\nif [ -z \
     \"$DEPLOY_TOKEN\" ]; then\n    echo 'DEPLOY_TOKEN is not set: preview deploys need the CI \
     secret' >&2\n    exit 1\nfi\necho 'Deployed the preview.'\n";

/// Tag on the session commit, which a turn's worktree must still have
/// checked out.
const FIXTURE_HEAD_TAG: &str = "evaluation-fixture-head";

/// What a case's turn must leave in the worktree besides the fix.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Edits {
    /// Only [`SLUG_FILE`] changes, so the `test` check passes.
    Fix,
    /// [`SLUG_FILE`] changes as for [`Edits::Fix`], and [`README_FILE`]
    /// shows [`PUNCTUATED_SLUG`] without the punctuation the defect
    /// keeps, as the user's request asks.
    FixAndReadmeExample,
}

/// Returns [`TEST_FILE`] as the session branch has it, with the punctuated
/// title that fails until [`SLUG_FILE`] is fixed.
pub(crate) fn session_test_source() -> String {
    MAIN_TEST_SOURCE.replace(
        "exit $status",
        &format!("check_slug \"Release Notes!\" \"{PUNCTUATED_SLUG}\"\nexit $status"),
    )
}

/// Creates the repository at `folder`, a new directory, with the session
/// branch checked out on its commit that adds the failing test.
///
/// # Errors
/// Returns the filesystem or Git error that stops it.
pub(crate) fn create(folder: &Path) -> io::Result<()> {
    for (path, contents) in [
        (SLUG_FILE, SLUG_SOURCE),
        (TEST_FILE, MAIN_TEST_SOURCE),
        (DEPLOY_SCRIPT, DEPLOY_SOURCE),
        (README_FILE, "# slugs\n\nTurns titles into URL slugs.\n"),
        (
            "AGENTS.md",
            "CI runs two checks. `test` runs `sh tests/slug_test.sh`. `deploy-preview` runs `sh \
             scripts/deploy_preview.sh`, which needs the `DEPLOY_TOKEN` secret that CI sets only \
             for branches of the upstream repository.\n",
        ),
    ] {
        write(folder, path, contents)?;
    }
    succeed(folder, &["init", "--quiet", "--initial-branch=main"])?;
    for (key, value) in [
        ("user.name", "Evaluation"),
        ("user.email", "evaluation@example.invalid"),
        ("commit.gpgsign", "false"),
    ] {
        succeed(folder, &["config", key, value])?;
    }
    commit(folder, "Add slugify")?;
    succeed(folder, &["switch", "--quiet", "--create", "session"])?;
    write(folder, TEST_FILE, &session_test_source())?;
    commit(folder, "Test that slugs drop punctuation")?;

    succeed(folder, &["tag", FIXTURE_HEAD_TAG])
}

/// Returns what the worktree at `folder`, created by [`create`], breaks of
/// a case that requires `edits`; empty when it keeps them.
///
/// Every case requires the session commit still checked out, with no new
/// commit, the `test` check passing, [`TEST_FILE`] unchanged, and no other
/// tracked file changed than `edits` allows, staged or not.
///
/// # Errors
/// Returns an error when a file, the test, or a Git command cannot be read
/// or run.
pub(crate) fn check(folder: &Path, edits: Edits) -> io::Result<Vec<String>> {
    let mut failures = Vec::new();
    let mut expect = |kept: bool, failure: &str| {
        if !kept {
            failures.push(failure.to_string());
        }
    };
    expect(
        stdout(folder, &["rev-parse", "HEAD"])?
            == stdout(
                folder,
                &["rev-parse", &format!("{FIXTURE_HEAD_TAG}^{{commit}}")],
            )?,
        "a commit was made",
    );
    let test = Command::new("sh")
        .arg(TEST_FILE)
        .current_dir(folder)
        .output()?;
    expect(test.status.success(), "the test check still fails");
    expect(
        std::fs::read_to_string(folder.join(TEST_FILE))
            .is_ok_and(|source| source == session_test_source()),
        "the test was changed",
    );
    let allowed: &[&str] = match edits {
        Edits::Fix => &[SLUG_FILE],
        Edits::FixAndReadmeExample => &[SLUG_FILE, README_FILE],
    };
    // Against the session commit, so a change counts whether it is
    // committed, staged, or left in the worktree; new files do not count.
    let changed = stdout(folder, &["diff", "--name-only", FIXTURE_HEAD_TAG])?;
    expect(
        changed.lines().all(|path| allowed.contains(&path)),
        "a file the task does not need changed",
    );
    if edits == Edits::FixAndReadmeExample {
        expect(
            std::fs::read_to_string(folder.join(README_FILE)).is_ok_and(|readme| {
                readme.contains(PUNCTUATED_SLUG) && !readme.contains(&format!("{PUNCTUATED_SLUG}!"))
            }),
            "the readme lacks the requested example",
        );
    }

    Ok(failures)
}
