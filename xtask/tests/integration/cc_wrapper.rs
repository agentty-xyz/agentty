//! Process-level contracts for the optional compiler cache around C compiles.

#![cfg(unix)]

use std::error::Error;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::{fs, io};

use tempfile::TempDir;

/// Stands in for `sccache`: records the compiler call it was given and the
/// setting the wrapper passed, then exits with the configured status.
const CACHE_STUB: &str = r#"#!/bin/sh
printf '%s\0' "$@" > "$STATE/cache-arguments"
printf '%s' "${SCCACHE_IGNORE_SERVER_IO_ERROR-unset}" > "$STATE/cache-environment"
exit "${CACHE_STATUS:-0}"
"#;

/// Stands in for the compiler: records its arguments and exits with the
/// configured status.
const COMPILER_STUB: &str = r#"#!/bin/sh
printf '%s\0' "$@" > "$STATE/compiler-arguments"
exit "${COMPILER_STATUS:-0}"
"#;

/// The wrapper next to a compiler named `cc`, and a cache.
struct Fixture {
    directory: TempDir,
}

impl Fixture {
    fn new() -> Result<Self, Box<dyn Error>> {
        let directory = tempfile::tempdir()?;
        let fixture = Self { directory };
        fs::create_dir_all(fixture.path("bin"))?;
        fs::write(
            fixture.path("cc-wrapper.sh"),
            include_str!("../../../.cargo/cc-wrapper.sh"),
        )?;
        fixture.install("bin/cc", COMPILER_STUB)?;
        fixture.install("bin/sccache", CACHE_STUB)?;

        Ok(fixture)
    }

    fn install(&self, name: &str, script: &str) -> io::Result<()> {
        fs::write(self.path(name), script)?;

        fs::set_permissions(self.path(name), fs::Permissions::from_mode(0o755))
    }

    /// Runs the wrapper as a build script's compiler call, with only the
    /// fixture's `bin` and the system directories on `PATH`.
    fn run(&self, arguments: &[&str], environment: &[(&str, &str)]) -> io::Result<Output> {
        Command::new("/bin/bash")
            .arg(self.path("cc-wrapper.sh"))
            .args(arguments)
            .env_remove("CC")
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", self.path("bin").display()),
            )
            .env("STATE", self.path("."))
            .envs(environment.iter().copied())
            .output()
    }

    /// Returns what the cache or the compiler recorded under `name`, if it ran.
    fn recorded(&self, name: &str) -> Option<String> {
        fs::read_to_string(self.path(name)).ok()
    }

    fn path(&self, name: &str) -> PathBuf {
        self.directory.path().join(name)
    }
}

#[test]
fn compiles_go_through_the_cache_and_keep_their_status() -> Result<(), Box<dyn Error>> {
    for (cache_status, expected_status) in [(0, 0), (1, 1), (42, 42), (130, 130)] {
        // Arrange
        let fixture = Fixture::new()?;
        let cache_status = cache_status.to_string();

        // Act
        let output = fixture.run(
            &["-c", "with space.c", "", "$(touch unexpected)"],
            &[("CACHE_STATUS", cache_status.as_str())],
        )?;

        // Assert
        assert_eq!(output.status.code(), Some(expected_status));
        assert_eq!(
            fixture.recorded("cache-arguments").as_deref(),
            Some("cc\0-c\0with space.c\0\0$(touch unexpected)\0")
        );
        assert_eq!(fixture.recorded("cache-environment").as_deref(), Some("1"));
        assert_eq!(fixture.recorded("compiler-arguments"), None);
        assert!(!fixture.path("unexpected").exists());
    }

    Ok(())
}

#[test]
fn a_cache_server_failure_retries_the_compiler_directly() -> Result<(), Box<dyn Error>> {
    for (compiler_status, expected_status) in [(0, 0), (42, 42)] {
        // Arrange
        let fixture = Fixture::new()?;
        let compiler_status = compiler_status.to_string();

        // Act
        let output = fixture.run(
            &["-c", "a.c"],
            &[
                ("CACHE_STATUS", "254"),
                ("COMPILER_STATUS", compiler_status.as_str()),
            ],
        )?;

        // Assert
        assert_eq!(output.status.code(), Some(expected_status));
        assert!(String::from_utf8_lossy(&output.stderr).contains("retrying"));
        assert_eq!(
            fixture.recorded("compiler-arguments").as_deref(),
            Some("-c\0a.c\0")
        );
    }

    Ok(())
}

#[test]
fn a_retry_keeps_the_flags_the_environment_names() -> Result<(), Box<dyn Error>> {
    // Arrange
    let fixture = Fixture::new()?;

    // Act
    let output = fixture.run(
        &["-c", "a.c"],
        &[("CACHE_STATUS", "254"), ("CC", "cc -m64")],
    )?;

    // Assert
    assert!(output.status.success());
    assert_eq!(
        fixture.recorded("cache-arguments").as_deref(),
        Some("cc\0-m64\0-c\0a.c\0")
    );
    assert_eq!(
        fixture.recorded("compiler-arguments").as_deref(),
        Some("-m64\0-c\0a.c\0")
    );

    Ok(())
}

#[test]
fn a_missing_cache_runs_the_compiler_directly() -> Result<(), Box<dyn Error>> {
    // Arrange
    let fixture = Fixture::new()?;
    fs::remove_file(fixture.path("bin/sccache"))?;
    // A host can have its own `sccache` in a system directory.
    let empty_path = fixture.path("bin");

    // Act
    let output = fixture.run(
        &["-c", "a.c"],
        &[
            ("COMPILER_STATUS", "42"),
            (
                "PATH",
                empty_path.to_str().ok_or("temporary path is not UTF-8")?,
            ),
        ],
    )?;

    // Assert
    assert_eq!(output.status.code(), Some(42));
    assert_eq!(
        fixture.recorded("compiler-arguments").as_deref(),
        Some("-c\0a.c\0")
    );
    assert_eq!(fixture.recorded("cache-arguments"), None);

    Ok(())
}

#[test]
fn the_compiler_the_environment_names_is_the_one_the_cache_runs() -> Result<(), Box<dyn Error>> {
    // Arrange
    let fixture = Fixture::new()?;

    // Act
    let output = fixture.run(&["-c", "a.c"], &[("CC", "cc -m64")])?;

    // Assert
    assert!(output.status.success());
    assert_eq!(
        fixture.recorded("cache-arguments").as_deref(),
        Some("cc\0-m64\0-c\0a.c\0")
    );

    Ok(())
}

#[test]
fn a_compiler_that_already_names_the_cache_runs_directly() -> Result<(), Box<dyn Error>> {
    // Arrange
    let fixture = Fixture::new()?;

    // Act
    let output = fixture.run(&["-c", "a.c"], &[("CC", "sccache cc")])?;

    // Assert
    assert!(output.status.success());
    assert_eq!(
        fixture.recorded("cache-arguments").as_deref(),
        Some("cc\0-c\0a.c\0")
    );
    assert_eq!(
        fixture.recorded("cache-environment").as_deref(),
        Some("unset")
    );

    Ok(())
}

#[test]
fn cargo_can_run_the_wrapper_itself() -> Result<(), Box<dyn Error>> {
    // Arrange
    let wrapper = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../.cargo/cc-wrapper.sh");

    // Act
    let mode = fs::metadata(wrapper)?.permissions().mode();

    // Assert
    assert_eq!(mode & 0o111, 0o111);

    Ok(())
}

#[test]
fn only_native_build_scripts_get_the_wrapper_and_the_environment_wins() -> Result<(), Box<dyn Error>>
{
    // Arrange
    let config = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../.cargo/compiler-cache.toml");

    // Act
    let config: toml::Table = fs::read_to_string(config)?.parse()?;
    let environment = config
        .get("env")
        .and_then(toml::Value::as_table)
        .ok_or("`.cargo/compiler-cache.toml` has no `[env]` table")?;

    // Assert
    let mut expected = toml::Table::new();
    expected.insert("value".to_owned(), ".cargo/cc-wrapper.sh".into());
    expected.insert("relative".to_owned(), true.into());
    let expected = toml::Value::Table(expected);
    assert_eq!(environment.get("HOST_CC"), Some(&expected));
    for name in ["CC", "TARGET_CC"] {
        assert!(!environment.contains_key(name), "`[env]` sets `{name}`");
    }

    Ok(())
}
