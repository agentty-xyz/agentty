//! Clone tests: the origin check, the commits, and the pushes, over a
//! scripted host.

use std::cell::Cell;
use std::path::Path;

use crate::forge_text::checkout::{Checkout, tail};
use crate::forge_text::host::Output;
use crate::forge_text::scripted_test::{ScriptedHost, failed, ok};

/// A host whose clone is `path` and whose origin is `origin`.
fn host(path: &Path, origin: &'static str) -> ScriptedHost {
    let top = path.display().to_string();

    ScriptedHost::new(Box::new(move |_, arguments, _| {
        if arguments
            .iter()
            .any(|argument| argument == "--show-toplevel")
        {
            return ok(&format!("{top}\n"));
        }
        if arguments.iter().any(|argument| argument == "get-url") {
            return ok(&format!("{origin}\n"));
        }
        if arguments.iter().any(|argument| argument == "HEAD") {
            return ok("abc123\n");
        }

        ok("")
    }))
}

#[test]
fn a_clone_whose_origin_is_the_project_passes_in_every_spelling()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let directory = tempfile::tempdir()?;

    for origin in [
        "https://gitlab.com/me/check",
        "https://gitlab.com/me/check.git",
        "git@gitlab.com:me/check.git",
        "git@gitlab.com:me/check",
    ] {
        let host = host(directory.path(), origin);
        let checkout = Checkout::new(
            &host,
            directory.path().to_path_buf(),
            "me/check".to_string(),
        );

        // Act
        let result = checkout.check();

        // Assert
        assert_eq!(result, Ok(()), "{origin}");
    }

    Ok(())
}

#[test]
fn a_clone_of_another_project_or_a_longer_name_is_refused() -> Result<(), Box<dyn std::error::Error>>
{
    // Arrange
    let directory = tempfile::tempdir()?;

    for origin in [
        "https://gitlab.com/me/other",
        "https://gitlab.com/me/check-more",
    ] {
        let host = host(directory.path(), origin);
        let checkout = Checkout::new(
            &host,
            directory.path().to_path_buf(),
            "me/check".to_string(),
        );

        // Act
        let result = checkout.check();

        // Assert
        assert_eq!(
            result,
            Err("The origin of the clone is not me/check".to_string()),
            "{origin}"
        );
    }

    Ok(())
}

#[test]
fn a_directory_inside_another_repository_is_refused() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let directory = tempfile::tempdir()?;
    let other = tempfile::tempdir()?;
    let host = host(other.path(), "https://gitlab.com/me/check");
    let checkout = Checkout::new(
        &host,
        directory.path().to_path_buf(),
        "me/check".to_string(),
    );

    // Act
    let result = checkout.check();

    // Assert
    assert!(result.is_err_and(|message| message.contains("is not a repository of its own")));

    Ok(())
}

#[test]
fn a_missing_clone_is_an_error() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let directory = tempfile::tempdir()?;
    let missing = directory.path().join("missing");
    let host = host(directory.path(), "https://gitlab.com/me/check");
    let checkout = Checkout::new(&host, missing, "me/check".to_string());

    // Act
    let result = checkout.check();

    // Assert
    assert!(result.is_err());

    Ok(())
}

#[test]
fn a_commit_is_made_on_its_own_branch_and_pushed() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let directory = tempfile::tempdir()?;
    let host = host(directory.path(), "https://gitlab.com/me/check");
    let checkout = Checkout::new(
        &host,
        directory.path().to_path_buf(),
        "me/check".to_string(),
    );

    // Act
    let oid = checkout.commit_case("c-one", "parent", "cases", ("key", "the message"))?;

    // Assert
    assert_eq!(oid, "abc123");
    assert_eq!(
        std::fs::read_to_string(directory.path().join("cases/c-one.txt"))?,
        "key\n"
    );
    assert_eq!(host.lines("checkout -q -B c-one parent").len(), 1);
    assert_eq!(host.lines("add -- cases/c-one.txt").len(), 1);
    assert_eq!(
        host.inputs("commit -q --cleanup=verbatim -F -"),
        ["the message"]
    );
    assert_eq!(host.lines("push -q origin c-one:refs/heads/c-one").len(), 1);

    Ok(())
}

#[test]
fn a_branch_that_is_not_plain_is_refused_before_anything_runs()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let directory = tempfile::tempdir()?;
    let host = host(directory.path(), "https://gitlab.com/me/check");
    let checkout = Checkout::new(
        &host,
        directory.path().to_path_buf(),
        "me/check".to_string(),
    );

    // Act
    let result = checkout.commit_case("../escape", "parent", "cases", ("key", "message"));

    // Assert
    assert!(result.is_err());
    assert_eq!(host.lines("git"), Vec::<String>::new());

    Ok(())
}

#[test]
fn a_directory_that_leaves_the_clone_is_refused() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let directory = tempfile::tempdir()?;
    let host = host(directory.path(), "https://gitlab.com/me/check");
    let checkout = Checkout::new(
        &host,
        directory.path().to_path_buf(),
        "me/check".to_string(),
    );

    // Act
    let result = checkout.commit_case("c-one", "parent", "../cases", ("key", "message"));

    // Assert
    assert!(result.is_err());
    assert_eq!(host.lines("checkout"), Vec::<String>::new());

    Ok(())
}

#[test]
fn a_directory_that_cannot_be_made_is_an_error() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let directory = tempfile::tempdir()?;
    std::fs::write(directory.path().join("cases"), "a file, not a directory")?;
    let host = host(directory.path(), "https://gitlab.com/me/check");
    let checkout = Checkout::new(
        &host,
        directory.path().to_path_buf(),
        "me/check".to_string(),
    );

    // Act
    let result = checkout.commit_case("c-one", "parent", "cases", ("key", "message"));

    // Assert
    assert!(result.is_err());

    Ok(())
}

#[test]
fn a_file_that_cannot_be_written_is_an_error() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let directory = tempfile::tempdir()?;
    std::fs::create_dir_all(directory.path().join("cases/c-one.txt"))?;
    let host = host(directory.path(), "https://gitlab.com/me/check");
    let checkout = Checkout::new(
        &host,
        directory.path().to_path_buf(),
        "me/check".to_string(),
    );

    // Act
    let result = checkout.commit_case("c-one", "parent", "cases", ("key", "message"));

    // Assert
    assert!(result.is_err());

    Ok(())
}

#[test]
fn a_push_is_repeated_after_a_pause_until_it_works() {
    // Arrange
    let refused = Cell::new(0);
    let host = ScriptedHost::new(Box::new(move |_, arguments, _| {
        if arguments.iter().any(|argument| argument == "push") {
            refused.set(refused.get() + 1);
            if refused.get() < 3 {
                return failed("remote busy");
            }
        }

        ok("")
    }));
    let checkout = Checkout::new(&host, "clone".into(), "me/check".to_string());

    // Act
    let result = checkout.push_branch("c-one");

    // Assert
    assert_eq!(result, Ok(()));
    assert_eq!(host.lines("push").len(), 3);
    assert_eq!(host.sleeps(), [5, 10]);
}

#[test]
fn a_push_that_keeps_failing_reports_the_end_of_what_git_said() {
    // Arrange
    let long = format!("{}the end", "x".repeat(400));
    let host = ScriptedHost::new(Box::new(move |_, _, _| failed(&long)));
    let checkout = Checkout::new(&host, "clone".into(), "me/check".to_string());

    // Act
    let result = checkout.push_branch("c-one");

    // Assert
    let message = result.err().unwrap_or_default();
    assert!(message.starts_with("push kept failing: "));
    assert!(message.ends_with("the end"));
    assert!(message.len() < 400);
    assert_eq!(host.sleeps(), [5, 10, 15, 20, 25]);
}

#[test]
fn a_failed_git_command_names_its_subcommand_and_what_it_said() {
    // Arrange
    let host = ScriptedHost::new(Box::new(|_, _, _| failed("fatal: nope")));
    let checkout = Checkout::new(&host, "clone".into(), "me/check".to_string());

    // Act
    let result = checkout.git(&["fetch", "-q"], "");

    // Assert
    assert_eq!(result, Err("git fetch failed: fatal: nope".to_string()));
}

#[test]
fn git_returns_its_trimmed_output_and_gets_the_path_and_input_as_arguments() {
    // Arrange
    let host = ScriptedHost::new(Box::new(|_, _, _| Output {
        stderr: String::new(),
        stdout: "  value\n".to_string(),
        success: true,
    }));
    let checkout = Checkout::new(&host, "clone".into(), "me/check".to_string());

    // Act
    let result = checkout.git(&["rev-parse", "HEAD"], "input");

    // Assert
    assert_eq!(result, Ok("value".to_string()));
    assert_eq!(
        host.arguments("rev-parse"),
        [["-C", "clone", "rev-parse", "HEAD"]]
    );
    assert_eq!(host.inputs("rev-parse"), ["input"]);
}

#[test]
fn a_git_command_without_arguments_still_reports_its_failure() {
    // Arrange
    let host = ScriptedHost::new(Box::new(|_, _, _| failed("broken")));
    let checkout = Checkout::new(&host, "clone".into(), "me/check".to_string());

    // Act
    let result = checkout.git(&[], "");

    // Assert
    assert_eq!(result, Err("git  failed: broken".to_string()));
}

#[test]
fn the_tail_keeps_the_last_characters_trimmed() {
    // Assert
    assert_eq!(tail("  short  ", 300), "short");
    assert_eq!(tail("abcdef", 3), "def");
    assert_eq!(tail("", 3), "");
}
