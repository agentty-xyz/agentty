//! Validation tests for names and paths taken from the command line.

use std::path::Path;

use crate::forge_text::confine::{Directory, Repository, branch, confined, word};

#[test]
fn repository_parses_owner_and_name() -> Result<(), String> {
    // Act
    let repository = Repository::parse("some-owner/check_repo.1")?;

    // Assert
    assert_eq!(repository.owner(), "some-owner");
    assert_eq!(repository.name(), "check_repo.1");
    assert_eq!(repository.slug(), "some-owner/check_repo.1");

    Ok(())
}

#[test]
fn repository_rejects_what_cannot_be_a_github_name() {
    for text in [
        "owner",
        "/name",
        "owner/",
        "owner/na me",
        "ow_ner/name",
        "owner/../x",
        "owner/name/more",
        "-owner/name",
        "owner/name?x=1",
        "owner/.hidden",
        "own\u{e9}r/name",
    ] {
        // Act
        let result = Repository::parse(text);

        // Assert
        assert!(result.is_err(), "{text} was accepted");
    }
}

#[test]
fn gitlab_namespaces_may_hold_underscores_and_dots() -> Result<(), String> {
    // Act
    let repository = Repository::parse_gitlab("my_group.sub-1/check_repo.1")?;

    // Assert
    assert_eq!(repository.owner(), "my_group.sub-1");
    assert_eq!(repository.name(), "check_repo.1");
    assert_eq!(repository.slug(), "my_group.sub-1/check_repo.1");

    Ok(())
}

#[test]
fn gitlab_repositories_reject_what_cannot_be_a_plain_name() {
    for text in [
        "owner",
        "/name",
        "owner/",
        "owner/na me",
        "owner/../x",
        "my..group/name",
        "-owner/name",
        "owner/name?x=1",
        "own\u{e9}r/name",
    ] {
        // Act
        let result = Repository::parse_gitlab(text);

        // Assert
        assert!(result.is_err(), "{text} was accepted");
    }
}

#[test]
fn word_accepts_only_listed_characters() {
    // Assert
    assert!(word("slot", "one-1", &['-']).is_ok());
    assert!(word("slot", "one_1", &['-']).is_err());
    assert!(word("slot", "", &['-']).is_err());
    assert!(word("slot", "a..b", &['.']).is_err());
}

#[test]
fn branch_rejects_flags_and_ranges() {
    // Assert
    assert!(branch("c-mention-user-cleaned-a").is_ok());
    assert!(branch("-force").is_err());
    assert!(branch("a/b").is_err());
    assert!(branch("a..b").is_err());
    assert!(branch("a b").is_err());
    assert!(branch("a.lock").is_err());
    assert!(branch("a.").is_err());
}

#[test]
fn confined_keeps_a_path_inside_its_root() -> Result<(), String> {
    // Act
    let path = confined(Path::new("/work"), "cases/one.txt")?;

    // Assert
    assert_eq!(path, Path::new("/work/cases/one.txt"));

    Ok(())
}

#[test]
fn confined_rejects_escapes() {
    for relative in ["", "/etc/passwd", "../outside", "a/../../b", "./a", "."] {
        // Act
        let result = confined(Path::new("/work"), relative);

        // Assert
        assert!(result.is_err(), "{relative} was accepted");
    }
}

#[test]
fn directory_opens_an_existing_directory_and_joins_inside_it()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let temporary = tempfile::tempdir()?;

    // Act
    let directory = Directory::open(temporary.path())?;

    // Assert
    assert_eq!(
        directory.join("state-one.json")?,
        temporary.path().canonicalize()?.join("state-one.json")
    );
    assert!(directory.join("../escape").is_err());

    Ok(())
}

#[test]
fn directory_rejects_a_missing_path_and_a_file() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let temporary = tempfile::tempdir()?;
    let file = temporary.path().join("file");
    std::fs::write(&file, "x")?;

    // Assert
    assert!(Directory::open(&temporary.path().join("missing")).is_err());
    assert!(Directory::open(&file).is_err());

    Ok(())
}
