//! Detection and update tests for Cargo, cargo-binstall, Homebrew, and `npx`
//! installations, through a scripted command runner.

use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::json;

use crate::infra::version::{
    MockVersionCommandRunner, RealVersionCommandRunner, SOURCE_BUILD_UPDATE_COMMAND_TIMEOUT,
    UpdateOutcome, VERSION_LOOKUP_COMMAND_TIMEOUT, VersionCommandOutput, VersionCommandRunner,
    VersionError, run_update_with_runner,
};

/// Binary `cargo install` placed in the root `/cargo`.
const CARGO_BINARY: &str = "/cargo/bin/agentty";

/// Binary Homebrew placed in its cellar.
const HOMEBREW_BINARY: &str = "/opt/homebrew/Cellar/agentty/1.0.0/bin/agentty";

/// Binary `npx` unpacked into the `npm` cache.
const NPX_BINARY: &str =
    "/home/me/.npm/_npx/0a1b2c/node_modules/agentty/node_modules/.bin_real/agentty";

/// Receipt location passed to the updater.
const RECEIPT_PATH: &str = "/config/agentty/agentty-receipt.json";

/// Commands the runner saw: program and arguments.
type Calls = Arc<Mutex<Vec<(String, Vec<String>)>>>;

/// What the machine answers to the lookups and updates after the global
/// package managers found nothing.
#[derive(Clone, Copy, Default)]
struct Host {
    /// Output of `brew --cellar`, absent when `brew` is not installed.
    cellar: Option<&'static str>,
    /// Output of `npm config get cache`, absent when `npm` is not installed.
    npm_cache: Option<&'static str>,
}

/// Returns successful or failed command output.
fn output(stdout: &str, success: bool) -> VersionCommandOutput {
    VersionCommandOutput {
        status: if success { "0" } else { "1" }.to_string(),
        stderr: String::new(),
        stdout: stdout.to_string(),
        success,
    }
}

/// Returns an error for a program that is not installed.
fn missing(program: &str) -> VersionError {
    VersionError::CommandSpawn {
        command: program.to_string(),
        message: "not installed".to_string(),
    }
}

/// Returns a Cargo install record of the running version from crates.io.
fn cargo_record() -> Vec<u8> {
    cargo_record_from("sparse+https://index.crates.io/")
}

/// Returns a Cargo install record of the running version from `source`.
fn cargo_record_from(source: &str) -> Vec<u8> {
    json!({
        "installs": {
            format!("agentty {} ({source})", env!("CARGO_PKG_VERSION")): { "bins": ["agentty"] },
        },
    })
    .to_string()
    .into_bytes()
}

/// Returns a runner whose filesystem knows `known` paths, which resolve to
/// themselves, and `files`, and whose commands answer as `host` does.
///
/// Every package-manager lookup fails, as if none were installed.
fn runner(
    known: &[&Path],
    files: Vec<(PathBuf, Vec<u8>)>,
    host: Host,
) -> (MockVersionCommandRunner, Calls) {
    let known = known
        .iter()
        .map(|path| path.to_path_buf())
        .collect::<Vec<_>>();
    let calls = Calls::default();
    let recorded = Arc::clone(&calls);
    let mut runner = MockVersionCommandRunner::new();
    runner.expect_canonicalize_path().returning(move |path| {
        known
            .iter()
            .any(|known| known == path)
            .then(|| path.to_path_buf())
    });
    runner.expect_read_file().returning(move |path| {
        files
            .iter()
            .find(|(file, _)| file == path)
            .map(|(_, contents)| contents.clone())
    });
    runner
        .expect_run_command()
        .returning(move |program, args, envs, timeout| {
            assert_eq!(envs, Vec::<(String, String)>::new());
            recorded
                .lock()
                .expect("calls")
                .push((program.to_string(), args.clone()));
            match (program, args.first().map(String::as_str)) {
                ("brew", Some("--cellar")) => {
                    assert_eq!(timeout, VERSION_LOOKUP_COMMAND_TIMEOUT);
                    host.cellar
                        .map(|cellar| output(&format!("{cellar}\n"), true))
                        .ok_or_else(|| missing(program))
                }
                ("npm", Some("config")) => {
                    assert_eq!(timeout, VERSION_LOOKUP_COMMAND_TIMEOUT);
                    host.npm_cache
                        .map(|cache| output(&format!("{cache}\n"), true))
                        .ok_or_else(|| missing(program))
                }
                _ => Err(missing(program)),
            }
        });

    (runner, calls)
}

/// Returns the programs `calls` started, in order.
fn programs(calls: &Calls) -> Vec<String> {
    calls
        .lock()
        .expect("calls")
        .iter()
        .map(|(program, _)| program.clone())
        .collect()
}

/// Runs the updater for `executable` with the receipt at [`RECEIPT_PATH`].
async fn update(
    executable: &str,
    runner: &MockVersionCommandRunner,
) -> Result<UpdateOutcome, VersionError> {
    run_update_with_runner(
        Some(Path::new(executable)),
        Some(Path::new(RECEIPT_PATH)),
        runner,
    )
    .await
}

/// Expects one installer run and answers `result`.
fn expect_installer(
    runner: &mut MockVersionCommandRunner,
    program: &'static str,
    args: Vec<&'static str>,
    result: fn() -> Result<VersionCommandOutput, VersionError>,
) {
    runner.expect_run_installer().times(1).returning(
        move |actual_program, actual_args, timeout| {
            assert_eq!(actual_program, program);
            assert_eq!(actual_args, args);
            assert_eq!(timeout, SOURCE_BUILD_UPDATE_COMMAND_TIMEOUT);

            result()
        },
    );
}

/// Updates a `cargo install` with `cargo install --locked` into its own root,
/// without consulting Homebrew or `npx`.
#[tokio::test]
async fn cargo_install_updates_into_the_root_that_owns_the_binary() {
    // Arrange
    let (mut runner, calls) = runner(
        &[Path::new(CARGO_BINARY)],
        vec![(PathBuf::from("/cargo/.crates2.json"), cargo_record())],
        Host::default(),
    );
    expect_installer(
        &mut runner,
        "cargo",
        vec!["install", "agentty", "--locked", "--root", "/cargo"],
        || Ok(output("", true)),
    );

    // Act
    let result = update(CARGO_BINARY, &runner).await;

    // Assert
    assert_eq!(result.expect("cargo update"), UpdateOutcome::Installed);
    assert_eq!(programs(&calls), ["npm", "bun", "pnpm"]);
}

/// Updates a `cargo-binstall` install with `cargo-binstall` itself, not by
/// compiling.
#[tokio::test]
async fn binstall_install_updates_through_cargo_binstall() {
    // Arrange
    let manifest = r#"{"name":"agentty","current_version":"1.0.0","bins":["agentty"]}"#;
    let (mut runner, _) = runner(
        &[Path::new(CARGO_BINARY)],
        vec![
            (PathBuf::from("/cargo/.crates2.json"), cargo_record()),
            (
                PathBuf::from("/cargo/binstall/crates-v1.json"),
                manifest.as_bytes().to_vec(),
            ),
        ],
        Host::default(),
    );
    expect_installer(
        &mut runner,
        "cargo-binstall",
        vec!["--no-confirm", "--root", "/cargo", "agentty"],
        || Ok(output("", true)),
    );

    // Act
    let result = update(CARGO_BINARY, &runner).await;

    // Assert
    assert_eq!(result.expect("binstall update"), UpdateOutcome::Installed);
}

/// Falls back to `cargo install` when the recorded `cargo-binstall` cannot
/// start, and reports a `cargo-binstall` that ran and failed as it is.
#[tokio::test]
async fn binstall_install_falls_back_only_when_it_cannot_start() {
    for spawn_fails in [true, false] {
        // Arrange
        let manifest = r#"{"name":"agentty","bins":["agentty"]}"#;
        let (mut runner, _) = runner(
            &[Path::new(CARGO_BINARY)],
            vec![
                (PathBuf::from("/cargo/.crates2.json"), cargo_record()),
                (
                    PathBuf::from("/cargo/binstall/crates-v1.json"),
                    manifest.as_bytes().to_vec(),
                ),
            ],
            Host::default(),
        );
        let mut programs = Vec::new();
        runner
            .expect_run_installer()
            .returning(move |program, _, _| {
                programs.push(program.to_string());
                if program == "cargo-binstall" {
                    return if spawn_fails {
                        Err(missing(program))
                    } else {
                        Ok(output("", false))
                    };
                }
                assert_eq!(programs, ["cargo-binstall", "cargo"]);

                Ok(output("", true))
            });

        // Act
        let result = update(CARGO_BINARY, &runner).await;

        // Assert
        if spawn_fails {
            assert_eq!(result.expect("cargo fallback"), UpdateOutcome::Installed);
        } else {
            assert!(matches!(
                result,
                Err(VersionError::NonZeroExit { command, .. }) if command == "cargo-binstall"
            ));
        }
    }
}

/// Reports a failed or timed-out Cargo installer as it happened.
#[tokio::test]
async fn cargo_update_reports_installer_failures() {
    // Arrange
    let (mut failing, _) = runner(
        &[Path::new(CARGO_BINARY)],
        vec![(PathBuf::from("/cargo/.crates2.json"), cargo_record())],
        Host::default(),
    );
    expect_installer(
        &mut failing,
        "cargo",
        vec!["install", "agentty", "--locked", "--root", "/cargo"],
        || Ok(output("", false)),
    );
    let (mut timing_out, _) = runner(
        &[Path::new(CARGO_BINARY)],
        vec![(PathBuf::from("/cargo/.crates2.json"), cargo_record())],
        Host::default(),
    );
    expect_installer(
        &mut timing_out,
        "cargo",
        vec!["install", "agentty", "--locked", "--root", "/cargo"],
        || {
            Err(VersionError::CommandTimedOut {
                command: "cargo".to_string(),
                timeout: SOURCE_BUILD_UPDATE_COMMAND_TIMEOUT,
            })
        },
    );

    // Act
    let failed = update(CARGO_BINARY, &failing).await;
    let timed_out = update(CARGO_BINARY, &timing_out).await;

    // Assert
    assert!(matches!(
        failed,
        Err(VersionError::NonZeroExit { command, .. }) if command == "cargo"
    ));
    assert!(matches!(
        timed_out,
        Err(VersionError::CommandTimedOut { command, timeout })
            if command == "cargo" && timeout == SOURCE_BUILD_UPDATE_COMMAND_TIMEOUT
    ));
}

/// Never passes a root that is not valid UTF-8 to a command line.
#[tokio::test]
async fn cargo_update_rejects_a_root_that_is_not_text() {
    // Arrange
    let root = PathBuf::from(OsString::from_vec(b"/c\xffargo".to_vec()));
    let binary = root.join("bin/agentty");
    let (runner, _) = runner(
        &[&binary],
        vec![(root.join(".crates2.json"), cargo_record())],
        Host::default(),
    );

    // Act
    let result = run_update_with_runner(Some(&binary), None, &runner).await;

    // Assert
    assert!(matches!(result, Err(VersionError::UnknownInstallation)));
}

/// A binary in a `bin` directory is not a crates.io install unless the record
/// there says so: other sources, other binaries, and missing records stay
/// manual, and nothing installs.
#[tokio::test]
async fn cargo_look_alikes_are_never_updated() {
    for (case, record) in [
        ("missing record", None),
        (
            "path install",
            Some(cargo_record_from("path+file:///src/agentty")),
        ),
        (
            "git install",
            Some(cargo_record_from("git+https://example.test/agentty")),
        ),
        (
            "other registry",
            Some(cargo_record_from("registry+https://example.test/index")),
        ),
    ] {
        // Arrange
        let files = record.map_or_else(Vec::new, |record| {
            vec![(PathBuf::from("/cargo/.crates2.json"), record)]
        });
        let (runner, _) = runner(&[Path::new(CARGO_BINARY)], files, Host::default());

        // Act
        let result = update(CARGO_BINARY, &runner).await;

        // Assert
        assert!(
            matches!(result, Err(VersionError::UnknownInstallation)),
            "{case}"
        );
    }
}

/// A shell-installer receipt that proves the binary decides before Cargo's
/// record does, because the shell installer replaced a stale `cargo install`.
#[tokio::test]
async fn shell_receipt_takes_precedence_over_a_stale_cargo_record() {
    // Arrange
    let receipt = json!({
        "install_layout": "cargo-home",
        "install_prefix": "/cargo",
        "provider": { "source": "ag-release", "version": "0.1.0" },
        "source": { "app_name": "agentty" },
        "version": env!("CARGO_PKG_VERSION"),
    })
    .to_string()
    .into_bytes();
    let (mut runner, _) = runner(
        &[Path::new(CARGO_BINARY)],
        vec![
            (PathBuf::from(RECEIPT_PATH), receipt),
            (PathBuf::from("/cargo/.crates2.json"), cargo_record()),
        ],
        Host::default(),
    );
    runner.expect_create_temp_file().times(1).returning(|| {
        Err(VersionError::InstallerStaging {
            message: "shell installer chosen".to_string(),
        })
    });

    // Act
    let result = update(CARGO_BINARY, &runner).await;

    // Assert
    assert!(matches!(result, Err(VersionError::InstallerStaging { .. })));
}

/// Upgrades the tap formula when the binary lives in the cellar `brew`
/// reports for it, and reports a failed upgrade.
#[tokio::test]
async fn homebrew_install_upgrades_the_tap_formula() {
    for succeeds in [true, false] {
        // Arrange
        let host = Host {
            cellar: Some("/opt/homebrew/Cellar/agentty"),
            ..Host::default()
        };
        let (mut runner, calls) = runner(
            &[
                Path::new(HOMEBREW_BINARY),
                Path::new("/opt/homebrew/Cellar/agentty"),
            ],
            Vec::new(),
            host,
        );
        expect_installer(
            &mut runner,
            "brew",
            vec!["upgrade", "agentty-xyz/tap/agentty"],
            if succeeds {
                || Ok(output("upgraded", true))
            } else {
                || Ok(output("", false))
            },
        );

        // Act
        let result = update(HOMEBREW_BINARY, &runner).await;

        // Assert
        if succeeds {
            assert_eq!(result.expect("brew update"), UpdateOutcome::Installed);
        } else {
            assert!(matches!(
                result,
                Err(VersionError::NonZeroExit { command, .. }) if command == "brew"
            ));
        }
        assert_eq!(
            calls.lock().expect("calls")[3..],
            [(
                "brew".to_string(),
                vec![
                    "--cellar".to_string(),
                    "agentty-xyz/tap/agentty".to_string()
                ],
            )]
        );
    }
}

/// Homebrew owns a binary only inside the Agentty formula's own cellar.
#[tokio::test]
async fn homebrew_look_alikes_are_never_upgraded() {
    for (case, executable, cellar) in [
        (
            "binary outside the cellar",
            "/usr/local/bin/agentty",
            Some("/opt/homebrew/Cellar/agentty"),
        ),
        (
            "another formula's cellar",
            HOMEBREW_BINARY,
            Some("/opt/homebrew/Cellar/other"),
        ),
        (
            "the whole cellar",
            HOMEBREW_BINARY,
            Some("/opt/homebrew/Cellar"),
        ),
        (
            "sibling directory",
            "/opt/homebrew/Cellar/agentty-extra/1.0.0/bin/agentty",
            Some("/opt/homebrew/Cellar/agentty"),
        ),
        ("relative answer", HOMEBREW_BINARY, Some("Cellar/agentty")),
        (
            "unresolvable answer",
            HOMEBREW_BINARY,
            Some("/missing/agentty"),
        ),
        ("no Homebrew", HOMEBREW_BINARY, None),
    ] {
        // Arrange
        let host = Host {
            cellar,
            ..Host::default()
        };
        let (runner, _) = runner(
            &[
                Path::new(executable),
                Path::new("/opt/homebrew/Cellar"),
                Path::new("/opt/homebrew/Cellar/other"),
                Path::new("/opt/homebrew/Cellar/agentty"),
            ],
            Vec::new(),
            host,
        );

        // Act
        let result = update(executable, &runner).await;

        // Assert
        assert!(
            matches!(result, Err(VersionError::UnknownInstallation)),
            "{case}"
        );
    }
}

/// An `npx` run installs nothing and says it always runs the latest.
#[tokio::test]
async fn npx_run_reports_that_it_always_runs_the_latest() {
    // Arrange
    let host = Host {
        npm_cache: Some("/home/me/.npm"),
        ..Host::default()
    };
    let (runner, _) = runner(
        &[Path::new(NPX_BINARY), Path::new("/home/me/.npm")],
        Vec::new(),
        host,
    );

    // Act
    let result = update(NPX_BINARY, &runner).await;

    // Assert
    assert_eq!(result.expect("npx"), UpdateOutcome::AlwaysLatest);
}

/// Only the cache's `_npx` directory marks an `npx` run.
#[tokio::test]
async fn npx_look_alikes_are_not_npx_runs() {
    for (case, executable, cache) in [
        (
            "other cache directory",
            "/home/me/.npm/_cacache/agentty/node_modules/.bin_real/agentty",
            Some("/home/me/.npm"),
        ),
        (
            "sibling of _npx",
            "/home/me/.npm/_npx-old/0a1b2c/node_modules/.bin_real/agentty",
            Some("/home/me/.npm"),
        ),
        (
            "project install",
            "/work/node_modules/agentty/node_modules/.bin_real/agentty",
            Some("/home/me/.npm"),
        ),
        ("relative cache", NPX_BINARY, Some(".npm")),
        ("unresolvable cache", NPX_BINARY, Some("/missing/.npm")),
        ("no npm", NPX_BINARY, None),
    ] {
        // Arrange
        let host = Host {
            npm_cache: cache,
            ..Host::default()
        };
        let (runner, _) = runner(
            &[Path::new(executable), Path::new("/home/me/.npm")],
            Vec::new(),
            host,
        );

        // Act
        let result = update(executable, &runner).await;

        // Assert
        assert!(
            matches!(result, Err(VersionError::UnknownInstallation)),
            "{case}"
        );
    }
}

/// Runs installers from the filesystem root, not the inherited directory.
#[tokio::test]
async fn real_runner_runs_installers_from_the_filesystem_root() {
    // Act
    let output = RealVersionCommandRunner
        .run_installer("pwd", vec!["-P".to_string()], Duration::from_secs(30))
        .await
        .expect("pwd");

    // Assert
    assert!(output.success);
    assert_eq!(Path::new(output.stdout.trim()), Path::new("/"));
}
