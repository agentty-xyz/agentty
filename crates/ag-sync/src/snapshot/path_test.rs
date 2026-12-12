#[cfg(unix)]
use std::os::unix::fs::symlink;

use super::resolve;
use crate::snapshot::test_support::{Fixture, TestResult};

/// Returns what the model is told when `given` is refused.
fn refusal(fixture: &Fixture, given: &str) -> TestResult<String> {
    let root = fixture.root().canonicalize()?;
    let failure = resolve(&root, given)
        .err()
        .ok_or_else(|| format!("{given:?} was not refused"))?;

    assert!(failure.rejected, "{given:?}");

    Ok(failure.message)
}

#[test]
fn it_resolves_plain_relative_paths_below_the_root() -> TestResult {
    // Arrange
    let fixture = Fixture::new()?;
    let root = fixture.root().canonicalize()?;
    let cases = [
        ("", "", true),
        (".", "", true),
        ("src", "src", true),
        ("src/", "src", true),
        ("src/lib.rs", "src/lib.rs", false),
    ];

    for (given, relative, is_directory) in cases {
        // Act
        let resolved = resolve(&root, given).map_err(|failure| failure.message)?;

        // Assert
        assert_eq!(resolved.relative, relative);
        assert_eq!(resolved.path, root.join(relative));
        assert_eq!(resolved.metadata.is_dir(), is_directory);
    }

    Ok(())
}

#[test]
fn it_refuses_an_absolute_path() -> TestResult {
    // Arrange
    let fixture = Fixture::new()?;
    let outside = fixture.outside.path().join("secret.txt");

    for given in ["/etc/passwd", "/", &outside.to_string_lossy()] {
        // Act
        let message = refusal(&fixture, given)?;

        // Assert
        assert_eq!(message, "the path must be relative to the repository root");
    }

    Ok(())
}

#[test]
fn it_refuses_a_path_that_is_not_plain_names() -> TestResult {
    // Arrange
    let fixture = Fixture::new()?;
    let cases = [
        "..",
        "../secret.txt",
        "src/../README.md",
        "src/..",
        "./README.md",
        "src/./lib.rs",
        "src//lib.rs",
        "src\\lib.rs",
        "src/lib.rs\0",
        "src/lib.rs//",
    ];

    for given in cases {
        // Act
        let message = refusal(&fixture, given)?;

        // Assert
        assert!(
            message.starts_with("the path may hold only plain names"),
            "{given:?}"
        );
    }

    Ok(())
}

#[test]
fn it_refuses_the_git_directory_at_any_depth() -> TestResult {
    // Arrange
    let fixture = Fixture::new()?;
    fixture.write("src/.git/HEAD", "ref: refs/heads/main\n")?;

    for given in [
        ".git",
        ".git/HEAD",
        ".git/config",
        "src/.git",
        "src/.git/HEAD",
    ] {
        // Act
        let message = refusal(&fixture, given)?;

        // Assert
        assert_eq!(message, "`.git` is not one of the repository's files");
    }

    Ok(())
}

#[test]
fn it_refuses_a_path_that_names_nothing() -> TestResult {
    // Arrange
    let fixture = Fixture::new()?;

    for given in ["missing", "src/missing.rs", "README.md/inside"] {
        // Act
        let message = refusal(&fixture, given)?;

        // Assert
        assert_eq!(
            message,
            format!("no such file or directory in the repository: {given}")
        );
    }

    Ok(())
}

#[cfg(unix)]
#[test]
fn it_refuses_a_symbolic_link_at_any_component() -> TestResult {
    // Arrange
    let fixture = Fixture::new()?;
    symlink(fixture.path("README.md"), fixture.path("readme-link"))?;
    symlink(fixture.outside.path(), fixture.path("outside-link"))?;
    symlink(
        fixture.outside.path().join("secret.txt"),
        fixture.path("src/secret"),
    )?;
    symlink("missing", fixture.path("dangling"))?;

    for given in [
        "readme-link",
        "outside-link",
        "outside-link/secret.txt",
        "src/secret",
        "dangling",
    ] {
        // Act
        let message = refusal(&fixture, given)?;

        // Assert
        assert_eq!(
            message,
            "the path goes through a symbolic link, which is not followed"
        );
    }

    Ok(())
}

#[cfg(unix)]
#[test]
fn it_refuses_a_path_whose_canonical_form_leaves_the_root() -> TestResult {
    // Arrange
    let fixture = Fixture::new()?;
    let linked_root = fixture.outside.path().join("linked-root");
    symlink(fixture.root(), &linked_root)?;

    // Act
    let failure = resolve(&linked_root, "README.md").err();

    // Assert
    let failure = failure.ok_or("the path was served")?;
    assert!(failure.rejected);
    assert!(
        failure.message.starts_with("no such file or directory"),
        "{failure}"
    );

    Ok(())
}

#[test]
fn it_refuses_the_git_directory_in_any_letter_case() -> TestResult {
    // Arrange
    let fixture = Fixture::new()?;

    for given in [".GIT", ".Git/HEAD", "src/.GiT", ".gIt/config"] {
        // Act
        let message = refusal(&fixture, given)?;

        // Assert
        assert_eq!(message, "`.git` is not one of the repository's files");
    }

    Ok(())
}
