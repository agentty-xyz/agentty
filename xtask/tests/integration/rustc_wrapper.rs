//! Process-level contracts for the optional compiler cache wrapper.

#![cfg(unix)]

use std::error::Error;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::PathBuf;
use std::process::{Command, Output};
use std::time::{Duration, SystemTime};
use std::{env, fs, io};

use tempfile::TempDir;

/// Stands in for `sccache`: reports the base directories its last start
/// registered, logs every server command, and records each compiler call
/// with the settings the wrapper passed.
const CACHE_STUB: &str = r#"#!/bin/sh
case "$1" in
--show-stats)
  if [ -n "${CACHE_WITHOUT_BASE_DIRECTORIES:-}" ]; then
    printf '{"stats":{},"cache_location":"Local disk: \\"%s\\"","version":"0.13.0"}' \
      "${CACHE_LOCATION:-$CACHE_STATE}"
  else
    printf '{"stats":{},"cache_location":"Local disk: \\"%s\\"","basedirs":[%s],"version":"%s"}' \
      "${CACHE_LOCATION:-$CACHE_STATE}" "$(cat "$CACHE_STATE/directories")" \
      "${CACHE_SERVER_VERSION:-${CACHE_VERSION:-0.20.1}}"
  fi
  exit 0;;
--version) echo "sccache ${CACHE_VERSION:-0.20.1}"; exit 0;;
--stop-server) echo stop >> "$CACHE_STATE/server-log"; exit 0;;
--start-server)
  echo "start $SCCACHE_BASEDIRS" >> "$CACHE_STATE/server-log"
  if [ -z "${CACHE_KEEPS_DIRECTORIES:-}" ]; then
    printf '"%s/"' "$(printf '%s' "$SCCACHE_BASEDIRS" | sed 's|:|/","|g')" \
      > "$CACHE_STATE/directories"
  fi
  exit 0;;
--dist-status) echo status >> "$CACHE_STATE/server-log"; exit "${CACHE_SERVER_STATUS:-0}";;
esac
printf '%s\0' "$@" > "$CACHE_STATE/cache-arguments"
printf '%s\n' "${SCCACHE_ALLOW_INCREMENTAL-unset}" "${SCCACHE_BASEDIRS_VERBATIM_ENV_DEPS-unset}" \
  "${SCCACHE_IGNORE_SERVER_IO_ERROR-unset}" > "$CACHE_STATE/cache-environment"
printf '%s' "${AGENTTY_CRATE_FILES-unset}" > "$CACHE_STATE/crate-files"
exit "${CACHE_STATUS:-0}"
"#;

/// Records its arguments and exits with the configured status.
const COMPILER_STUB: &str = r#"#!/bin/sh
printf '%s\0' "$@" > "$CACHE_STATE/compiler-arguments"
exit "${COMPILER_STATUS:-0}"
"#;

/// Stands in for `sleep` while the wrapper waits for the lock: the compiler
/// call holding it records that its restarts failed and releases it.
const WAITING_STUB: &str = r#"#!/bin/sh
: > "$TMPDIR/sccache-base-directories.failed"
rmdir "$TMPDIR/sccache-base-directories.lock"
"#;

const LOCK: &str = "temporary/sccache-base-directories.lock";

const FAILED_RESTART: &str = "temporary/sccache-base-directories.failed";

/// A checkout holding the wrapper, next to a compiler, a cache whose server
/// lists that checkout, and a dependency's source directory.
struct Fixture {
    directory: TempDir,
    parent: &'static str,
}

impl Fixture {
    fn new() -> Result<Self, Box<dyn Error>> {
        Self::under("")
    }

    /// Places every path of the fixture in the directory `parent`.
    fn under(parent: &'static str) -> Result<Self, Box<dyn Error>> {
        // Cargo names the wrapper and the working directory by their real
        // paths.
        let directory = tempfile::tempdir_in(env::temp_dir().canonicalize()?)?;
        let fixture = Self { directory, parent };
        for name in ["bin", "cache", "checkout/.cargo", "dependency", "temporary"] {
            fs::create_dir_all(fixture.path(name))?;
        }
        fs::write(
            fixture.path("checkout/.cargo/rustc-wrapper.sh"),
            include_str!("../../../.cargo/rustc-wrapper.sh"),
        )?;
        fixture.install("bin/sccache", CACHE_STUB)?;
        fixture.install("compiler with spaces", COMPILER_STUB)?;
        fixture.list(&["checkout"])?;

        Ok(fixture)
    }

    fn install(&self, name: &str, script: &str) -> io::Result<()> {
        fs::write(self.path(name), script)?;

        fs::set_permissions(self.path(name), fs::Permissions::from_mode(0o755))
    }

    /// Makes the cache server report `names` as its base directories.
    fn list(&self, names: &[&str]) -> io::Result<()> {
        let directories: Vec<_> = names
            .iter()
            .map(|name| format!("\"{}/\"", self.path(name).display()))
            .collect();

        fs::write(self.path("cache/directories"), directories.join(","))
    }

    /// Leaves a lock whose holder died three minutes ago.
    fn abandon_lock(&self) -> io::Result<()> {
        fs::create_dir_all(self.path(LOCK))?;

        fs::File::open(self.path(LOCK))?.set_modified(SystemTime::now() - Duration::from_secs(180))
    }

    /// Runs the wrapper as Cargo does, from `working_directory`.
    fn run(
        &self,
        working_directory: &str,
        arguments: &[&str],
        environment: &[(&str, &str)],
    ) -> io::Result<Output> {
        Command::new("/bin/bash")
            .arg(self.path("checkout/.cargo/rustc-wrapper.sh"))
            .arg(self.path("compiler with spaces"))
            .args(arguments)
            .current_dir(self.path(working_directory))
            // The test runner's own Cargo variables name another crate.
            .env_remove("AGENTTY_CRATE_FILES")
            .env_remove("CARGO_MANIFEST_DIR")
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", self.path("bin").display()),
            )
            .env("TMPDIR", self.path("temporary"))
            .env("CACHE_STATE", self.path("cache"))
            .envs(environment.iter().copied())
            .output()
    }

    /// Returns what the cache or the compiler recorded under `name`, if it ran.
    fn recorded(&self, name: &str) -> Option<String> {
        fs::read_to_string(self.path("cache").join(name)).ok()
    }

    fn server_log(&self) -> Vec<String> {
        self.recorded("server-log")
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn path(&self, name: &str) -> PathBuf {
        self.directory.path().join(self.parent).join(name)
    }
}

#[test]
fn cache_failures_fall_back_without_masking_compiler_results() -> Result<(), Box<dyn Error>> {
    for (cache_status, compiler_status, expected_status, compiler_runs) in [
        (0, 42, 0, false),
        (1, 0, 1, false),
        (2, 0, 2, false),
        (101, 0, 101, false),
        (130, 0, 130, false),
        (254, 0, 0, true),
        (254, 42, 42, true),
    ] {
        // Arrange
        let fixture = Fixture::new()?;
        let arguments = [
            "--cfg",
            "feature=\"with spaces\"",
            "",
            "$(touch unexpected)",
        ];
        let cache_status = cache_status.to_string();
        let compiler_status = compiler_status.to_string();

        // Act
        let output = fixture.run(
            "dependency",
            &arguments,
            &[
                ("CACHE_STATUS", cache_status.as_str()),
                ("COMPILER_STATUS", compiler_status.as_str()),
            ],
        )?;

        // Assert
        assert_eq!(output.status.code(), Some(expected_status));
        let expected_arguments = format!("{}\0", arguments.join("\0"));
        assert_eq!(
            fixture.recorded("cache-arguments"),
            Some(format!(
                "{}\0{expected_arguments}",
                fixture.path("compiler with spaces").display()
            ))
        );
        assert_eq!(
            fixture.recorded("compiler-arguments"),
            compiler_runs.then_some(expected_arguments)
        );
        if compiler_runs {
            assert!(String::from_utf8_lossy(&output.stderr).contains("retrying"));
        }
        assert_eq!(fixture.server_log(), Vec::<String>::new());
        assert!(!fixture.path("dependency/unexpected").exists());
    }

    Ok(())
}

#[test]
fn cached_calls_share_workspace_crates_and_tolerate_a_restarting_server()
-> Result<(), Box<dyn Error>> {
    // Arrange
    let fixture = Fixture::new()?;

    // Act
    let output = fixture.run("dependency", &["--crate-name", "dependency"], &[])?;

    // Assert
    assert!(output.status.success());
    assert_eq!(
        fixture.recorded("cache-environment").as_deref(),
        Some("cache\nCARGO_MANIFEST_DIR,CARGO_MANIFEST_PATH\n1\n")
    );

    Ok(())
}

#[test]
fn a_new_file_in_a_workspace_crate_changes_what_the_cache_is_told_it_holds()
-> Result<(), Box<dyn Error>> {
    // Arrange
    let fixture = Fixture::new()?;
    fs::create_dir_all(fixture.path("checkout/member/migrations"))?;
    fs::write(fixture.path("checkout/member/migrations/001_first.sql"), "")?;
    let remap = format!(
        "--remap-path-prefix={}=.",
        fixture.path("checkout").display()
    );
    let manifest = fixture.path("checkout/member");
    let manifest = manifest.to_str().ok_or("temporary path is not UTF-8")?;
    let compile = |manifest_directory: &str| -> Result<Option<String>, Box<dyn Error>> {
        let output = fixture.run(
            "checkout",
            &["--crate-name", "member", remap.as_str()],
            &[("CARGO_MANIFEST_DIR", manifest_directory)],
        )?;
        assert!(output.status.success());

        Ok(fixture.recorded("crate-files"))
    };

    // Act
    let first = compile(manifest)?;
    fs::write(
        fixture.path("checkout/member/migrations/001_first.sql"),
        "edited",
    )?;
    let edited = compile(manifest)?;
    fs::write(
        fixture.path("checkout/member/migrations/002_second.sql"),
        "",
    )?;
    let added = compile(manifest)?;
    let dependency = fixture.path("dependency");
    let outside = compile(dependency.to_str().ok_or("temporary path is not UTF-8")?)?;

    // Assert
    assert!(first.as_deref().is_some_and(|files| !files.is_empty()));
    assert_eq!(edited, first);
    assert_ne!(added, first);
    assert_eq!(outside.as_deref(), Some(""));

    Ok(())
}

#[test]
fn checkout_sources_use_the_cache_only_when_cargo_remaps_the_root() -> Result<(), Box<dyn Error>> {
    for (working_directory, remapped, cached) in [
        ("checkout", None, false),
        ("checkout", Some("checkout"), true),
        ("checkout", Some("checkout/target"), false),
        ("checkout/target/package/member", None, false),
        ("dependency", None, true),
    ] {
        // Arrange
        let fixture = Fixture::new()?;
        fs::create_dir_all(fixture.path(working_directory))?;
        let remap = remapped
            .map(|prefix| format!("--remap-path-prefix={}=.", fixture.path(prefix).display()));
        let mut arguments = vec!["--crate-name", "member"];
        arguments.extend(remap.as_deref());

        // Act
        let output = fixture.run(working_directory, &arguments, &[])?;

        // Assert
        assert!(output.status.success(), "{working_directory}");
        assert_eq!(
            fixture.recorded("cache-arguments").is_some(),
            cached,
            "{working_directory} {remapped:?}"
        );
        assert_eq!(
            fixture.recorded("compiler-arguments").is_some(),
            !cached,
            "{working_directory} {remapped:?}"
        );
    }

    Ok(())
}

#[test]
fn a_checkout_entered_through_a_symbolic_link_is_still_inside_it() -> Result<(), Box<dyn Error>> {
    // Arrange
    let fixture = Fixture::new()?;
    symlink(fixture.path("checkout"), fixture.path("linked"))?;
    let linked = fixture.path("linked");

    // Act
    let output = fixture.run(
        "linked",
        &["--crate-name", "member"],
        &[("PWD", linked.to_str().ok_or("temporary path is not UTF-8")?)],
    )?;

    // Assert
    assert!(output.status.success());
    assert_eq!(fixture.recorded("cache-arguments"), None);
    assert!(fixture.recorded("compiler-arguments").is_some());

    Ok(())
}

#[test]
fn an_unlisted_checkout_restarts_the_server_with_its_root_and_the_listed_directories_that_remain()
-> Result<(), Box<dyn Error>> {
    for (abandoned_lock, version, server_version) in [
        (false, "0.20.1", "0.20.1"),
        (true, "0.20.1", "0.20.1"),
        (false, "1.0.0", "1.0.0"),
        // A server that outlived an upgrade is replaced by the new version.
        (false, "0.20.1", "0.19.0"),
    ] {
        // Arrange
        let fixture = Fixture::new()?;
        fs::create_dir(fixture.path("other"))?;
        fixture.list(&["other", "removed"])?;
        if abandoned_lock {
            fixture.abandon_lock()?;
        }

        // Act
        let output = fixture.run(
            "dependency",
            &["--crate-name", "dependency"],
            &[
                ("CACHE_VERSION", version),
                ("CACHE_SERVER_VERSION", server_version),
            ],
        )?;

        // Assert
        assert!(output.status.success(), "{version}");
        assert_eq!(
            fixture.server_log(),
            [
                "stop".to_string(),
                format!(
                    "start {}:{}",
                    fixture.path("checkout").display(),
                    fixture.path("other").display()
                )
            ]
        );
        assert!(fixture.recorded("cache-arguments").is_some());
        assert!(!fixture.path(LOCK).exists());
        assert!(!fixture.path(FAILED_RESTART).exists());
    }

    Ok(())
}

#[test]
fn restarts_that_do_not_list_the_checkout_are_not_repeated() -> Result<(), Box<dyn Error>> {
    // Arrange
    let fixture = Fixture::new()?;
    fixture.list(&[])?;
    let environment = [("CACHE_KEEPS_DIRECTORIES", "1")];
    let start = format!("start {}", fixture.path("checkout").display());
    let mut expected_log = ["stop", start.as_str()].repeat(3);
    expected_log.push("status");

    // Act
    let first = fixture.run("dependency", &["--crate-name", "dependency"], &environment)?;
    let first_log = fixture.server_log();
    let second = fixture.run("dependency", &["--crate-name", "dependency"], &environment)?;

    // Assert
    assert!(first.status.success() && second.status.success());
    assert_eq!(first_log, expected_log);
    expected_log.push("status");
    assert_eq!(fixture.server_log(), expected_log);
    assert!(fixture.recorded("cache-arguments").is_some());
    assert!(fixture.path(FAILED_RESTART).exists());
    assert!(!fixture.path(LOCK).exists());

    Ok(())
}

#[test]
fn a_call_that_waited_through_failed_restarts_does_not_repeat_them() -> Result<(), Box<dyn Error>> {
    // Arrange
    let fixture = Fixture::new()?;
    fixture.list(&[])?;
    fs::create_dir(fixture.path(LOCK))?;
    fixture.install("bin/sleep", WAITING_STUB)?;

    // Act
    let output = fixture.run(
        "dependency",
        &["--crate-name", "dependency"],
        &[("CACHE_KEEPS_DIRECTORIES", "1")],
    )?;

    // Assert
    assert!(output.status.success());
    assert_eq!(fixture.server_log(), ["status"]);
    assert!(fixture.recorded("cache-arguments").is_some());
    assert!(!fixture.path(LOCK).exists());

    Ok(())
}

#[test]
fn an_abandoned_lock_that_cannot_be_removed_leaves_the_server_alone() -> Result<(), Box<dyn Error>>
{
    // Arrange
    let fixture = Fixture::new()?;
    fixture.list(&[])?;
    fs::create_dir(fixture.path(LOCK))?;
    fs::write(fixture.path(LOCK).join("occupied"), "")?;
    fixture.abandon_lock()?;

    // Act
    let output = fixture.run("dependency", &["--crate-name", "dependency"], &[])?;

    // Assert
    assert!(output.status.success());
    assert_eq!(fixture.server_log(), ["status"]);
    assert!(fixture.recorded("cache-arguments").is_some());

    Ok(())
}

#[test]
fn a_checkout_that_cannot_be_registered_uses_the_cache_as_it_is() -> Result<(), Box<dyn Error>> {
    for (parent, obstacle, server_status, cached) in [
        // A server that does not report its base directories.
        ("", ("CACHE_WITHOUT_BASE_DIRECTORIES", "1"), "0", true),
        ("", ("CACHE_WITHOUT_BASE_DIRECTORIES", "1"), "1", false),
        // Servers that report base directories but key Rust results on
        // absolute paths.
        ("", ("CACHE_VERSION", "0.14.0"), "0", true),
        ("", ("CACHE_VERSION", "0.19.0"), "0", true),
        ("", ("CACHE_VERSION", "unknown"), "0", true),
        // A cache this process cannot write, as in a sandboxed session.
        ("", ("CACHE_LOCATION", "/nonexistent/cache"), "0", true),
        // A root that the server's list of base directories cannot hold.
        ("list]end", ("CACHE_VERSION", "0.20.1"), "0", true),
    ] {
        // Arrange
        let fixture = Fixture::under(parent)?;
        fixture.list(&[])?;

        // Act
        let output = fixture.run(
            "dependency",
            &["--crate-name", "dependency"],
            &[obstacle, ("CACHE_SERVER_STATUS", server_status)],
        )?;

        // Assert
        let case = format!("{parent} {obstacle:?}");
        assert!(output.status.success(), "{case}");
        assert_eq!(fixture.server_log(), ["status"], "{case}");
        assert_eq!(
            fixture.recorded("cache-arguments").is_some(),
            cached,
            "{case}"
        );
        assert_eq!(
            fixture.recorded("compiler-arguments").is_some(),
            !cached,
            "{case}"
        );
    }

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
        "dependency",
        &["--crate-name", "dependency"],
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
        Some("--crate-name\0dependency\0")
    );

    Ok(())
}
