//! `build` unit tests with mocked host boundaries.

use std::ffi::OsString;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use flate2::read::GzDecoder;

use super::profile_directory;
use crate::release::checksum;
use crate::release::cli::{BuildOptions, Host};
use crate::release::file_system::MockFileSystem;
use crate::release::process::{MockProcessRunner, ProcessCommand};
use crate::release::workspace::test_support::{
    MemoryFiles, demo_metadata, lock, memory_file_system, memory_files, metadata_process,
};

/// Directory the demo `dist` profile builds `x86_64-unknown-linux-gnu`
/// binaries into.
const BINARY_DIR: &str = "/workspace/demo/target/x86_64-unknown-linux-gnu/dist";

/// Returns the demo workspace's build inputs: every binary and include file.
fn demo_inputs() -> MemoryFiles {
    memory_files(&[
        ("/workspace/demo/README.md", b"# demo\n"),
        ("/workspace/demo/LICENSE", b"license\n"),
        (&format!("{BINARY_DIR}/demo-app"), b"demo-app binary"),
        (&format!("{BINARY_DIR}/demo-helper"), b"demo-helper binary"),
        (&format!("{BINARY_DIR}/demo-tool"), b"demo-tool binary"),
    ])
}

/// Returns build options for `target` with an optional output directory.
fn options(target: &str, out_dir: Option<&str>) -> BuildOptions {
    BuildOptions {
        out_dir: out_dir.map(PathBuf::from),
        profile: None,
        target: target.to_string(),
    }
}

/// Returns the `cargo build` call of the demo workspace's `app` with
/// `profile`.
fn cargo_build(app: &str, profile: &str) -> ProcessCommand {
    ProcessCommand {
        args: [
            "build",
            "--config",
            "resolver.feature-unification=\"selected\"",
            "--locked",
            "--profile",
            profile,
            "--target",
            "x86_64-unknown-linux-gnu",
            "--package",
            app,
            "--bins",
        ]
        .map(OsString::from)
        .to_vec(),
        current_dir: Some(PathBuf::from("/workspace/demo")),
        program: OsString::from("cargo"),
    }
}

/// Returns a process runner for the demo workspace that builds each app with
/// `profile`, and whose `readelf` lists no glibc versions.
fn build_process(profile: &'static str) -> MockProcessRunner {
    let mut process = metadata_process(&demo_metadata());
    expect_builds(&mut process, profile);
    process
        .expect_output()
        .withf(|command| command.program == "readelf")
        .times(3)
        .returning(|_| Ok(Vec::new()));

    process
}

/// Expects one successful `cargo build` call per demo app with `profile`.
fn expect_builds(process: &mut MockProcessRunner, profile: &'static str) {
    for app in ["demo-app", "demo-tool"] {
        process
            .expect_stream()
            .withf(move |command| *command == cargo_build(app, profile))
            .once()
            .return_once(|_| Ok(()));
    }
}

/// Runs `build` and returns its result with the captured output.
fn run(
    options: &BuildOptions,
    process: &MockProcessRunner,
    file_system: &MockFileSystem,
    source_date_epoch: Option<&str>,
) -> (Result<(), String>, String) {
    let host = Host {
        cargo: OsString::from("cargo"),
        file_system,
        process,
        source_date_epoch: source_date_epoch.map(OsString::from),
    };
    let mut stdout = Vec::new();
    let result = super::run(&host, options, &mut stdout);

    (result, String::from_utf8(stdout).expect("UTF-8 output"))
}

/// Returns the paths and modification times of a `.tar.gz` archive's entries.
fn entries(archive: &[u8]) -> Vec<(String, u64)> {
    let mut tar = tar::Archive::new(GzDecoder::new(archive));

    tar.entries()
        .expect("entries")
        .map(|entry| {
            let mut entry = entry.expect("entry");
            let mut contents = Vec::new();
            entry.read_to_end(&mut contents).expect("contents");
            let header = entry.header();

            (
                String::from_utf8_lossy(&header.path_bytes()).into_owned(),
                header.mtime().expect("mtime"),
            )
        })
        .collect()
}

/// Returns the contents of the file at `path` in a `.tar.gz` archive.
fn file(archive: &[u8], path: &str) -> Vec<u8> {
    let mut tar = tar::Archive::new(GzDecoder::new(archive));
    let mut entry = tar
        .entries()
        .expect("entries")
        .map(|entry| entry.expect("entry"))
        .find(|entry| entry.path_bytes().as_ref() == path.as_bytes())
        .expect("archive entry");
    let mut contents = Vec::new();
    entry.read_to_end(&mut contents).expect("contents");

    contents
}

#[test]
fn build_builds_each_app_alone_and_writes_its_archive_with_its_checksum() {
    // Arrange
    let process = build_process("dist");
    let files = demo_inputs();
    lock(&files).insert(
        PathBuf::from("/workspace/demo/crates/demo-tool/README.md"),
        b"# demo-tool\n".to_vec(),
    );
    let file_system = memory_file_system(&files);

    // Act
    let (result, stdout) = run(
        &options("x86_64-unknown-linux-gnu", None),
        &process,
        &file_system,
        Some("1700000000"),
    );

    // Assert
    assert_eq!(result, Ok(()));
    let out = "/workspace/demo/target/ag-release.out";
    let archive = |app: &str| format!("{out}/{app}-x86_64-unknown-linux-gnu.tar.gz");
    assert_eq!(
        stdout,
        format!(
            "{0}\n{0}.sha256\n{1}\n{1}.sha256\n",
            archive("demo-app"),
            archive("demo-tool")
        )
    );
    let files = lock(&files);
    let demo_app = &files[Path::new(&archive("demo-app"))];
    assert_eq!(
        files[Path::new(&format!("{}.sha256", archive("demo-app")))],
        checksum::line(
            &checksum::sha256(demo_app),
            "demo-app-x86_64-unknown-linux-gnu.tar.gz"
        )
        .into_bytes()
    );
    let directory = "demo-app-x86_64-unknown-linux-gnu";
    assert_eq!(
        entries(demo_app),
        ["/", "/LICENSE", "/README.md", "/demo-app", "/demo-helper"]
            .map(|path| (format!("{directory}{path}"), 1_700_000_000))
    );
    assert_eq!(
        file(demo_app, &format!("{directory}/README.md")),
        b"# demo\n"
    );
    let demo_tool = &files[Path::new(&archive("demo-tool"))];
    assert_eq!(entries(demo_tool).len(), 4);
    let tool_directory = "demo-tool-x86_64-unknown-linux-gnu";
    assert_eq!(
        file(demo_tool, &format!("{tool_directory}/README.md")),
        b"# demo-tool\n"
    );
    assert_eq!(
        file(demo_tool, &format!("{tool_directory}/LICENSE")),
        b"license\n"
    );
}

#[test]
fn build_writes_into_the_requested_out_dir() {
    // Arrange
    let process = build_process("dist");
    let files = demo_inputs();
    let file_system = memory_file_system(&files);

    // Act
    let (result, stdout) = run(
        &options("x86_64-unknown-linux-gnu", Some("dist")),
        &process,
        &file_system,
        None,
    );

    // Assert
    assert_eq!(result, Ok(()));
    assert!(
        stdout.starts_with("dist/demo-app-x86_64-unknown-linux-gnu.tar.gz\n"),
        "{stdout}"
    );
    assert!(lock(&files).contains_key(Path::new("dist/demo-tool-x86_64-unknown-linux-gnu.tar.gz")));
}

#[test]
fn build_uses_the_requested_profile_and_its_output_directory() {
    // Arrange
    let process = build_process("dev");
    let debug_dir = "/workspace/demo/target/x86_64-unknown-linux-gnu/debug";
    let files = memory_files(&[
        ("/workspace/demo/README.md", b"# demo\n"),
        ("/workspace/demo/LICENSE", b"license\n"),
        (&format!("{debug_dir}/demo-app"), b"demo-app binary"),
        (&format!("{debug_dir}/demo-helper"), b"demo-helper binary"),
        (&format!("{debug_dir}/demo-tool"), b"demo-tool binary"),
    ]);
    let file_system = memory_file_system(&files);
    let options = BuildOptions {
        profile: Some("dev".to_string()),
        ..options("x86_64-unknown-linux-gnu", Some("dist"))
    };

    // Act
    let (result, _) = run(&options, &process, &file_system, None);

    // Assert
    assert_eq!(result, Ok(()));
    assert!(lock(&files).contains_key(Path::new("dist/demo-app-x86_64-unknown-linux-gnu.tar.gz")));
}

#[test]
fn build_rejects_invalid_inputs_before_running_cargo() {
    // Arrange
    let cases = [
        (
            "x86_64-apple-darwin",
            demo_inputs(),
            None,
            "target `x86_64-apple-darwin` is not configured in \
             `workspace.metadata.release.targets`; configured targets: aarch64-apple-darwin, \
             x86_64-unknown-linux-gnu",
        ),
        (
            "x86_64-unknown-linux-gnu",
            memory_files(&[]),
            None,
            "`workspace.metadata.release.include` entry `README.md` is not a file in the package \
             directory of app `demo-app` or in the workspace root",
        ),
        (
            "x86_64-unknown-linux-gnu",
            demo_inputs(),
            Some("soon"),
            "`SOURCE_DATE_EPOCH` must be a nonnegative integer number of seconds, found `soon`",
        ),
    ];

    for (target, files, source_date_epoch, expected) in cases {
        let process = metadata_process(&demo_metadata());
        let file_system = memory_file_system(&files);

        // Act
        let (result, stdout) = run(
            &options(target, None),
            &process,
            &file_system,
            source_date_epoch,
        );

        // Assert
        assert_eq!(result, Err(expected.to_string()));
        assert_eq!(stdout, "");
    }
}

#[test]
fn build_reports_cargo_read_and_write_failures() {
    // Arrange
    let mut failed_build = metadata_process(&demo_metadata());
    failed_build
        .expect_stream()
        .once()
        .return_once(|_| Err("`cargo build` failed".to_string()));
    let missing_binary = build_process("dist");
    let unwritable = build_process("dist");
    let inputs = demo_inputs();
    let without_binary = demo_inputs();
    lock(&without_binary).remove(Path::new(&format!("{BINARY_DIR}/demo-helper")));
    let mut read_only = MockFileSystem::new();
    read_only.expect_is_file().returning(|_| Ok(true));
    read_only.expect_read().returning(|_| Ok(Vec::new()));
    read_only
        .expect_write()
        .returning(|_, _| Err(io::Error::from(io::ErrorKind::PermissionDenied)));
    let options = options("x86_64-unknown-linux-gnu", Some("dist"));

    // Act
    let build = run(&options, &failed_build, &memory_file_system(&inputs), None);
    let read = run(
        &options,
        &missing_binary,
        &memory_file_system(&without_binary),
        None,
    );
    let write = run(&options, &unwritable, &read_only, None);

    // Assert
    assert_eq!(build.0, Err("`cargo build` failed".to_string()));
    assert_eq!(
        read.0,
        Err(format!(
            "failed to read `{BINARY_DIR}/demo-helper`: entity not found"
        ))
    );
    assert_eq!(
        write.0,
        Err(
            "failed to write `dist/demo-app-x86_64-unknown-linux-gnu.tar.gz`: permission denied"
                .to_string()
        )
    );
}

#[test]
fn build_rejects_every_binary_that_needs_a_newer_glibc_and_writes_nothing() {
    // Arrange
    let mut process = metadata_process(&demo_metadata());
    expect_builds(&mut process, "dist");
    process
        .expect_output()
        .withf(|command| command.program == "readelf")
        .times(3)
        .returning(|command| {
            let binary = command.args.last().expect("binary path").to_string_lossy();
            let version = if binary.ends_with("/demo-app") {
                "2.34"
            } else {
                "2.38"
            };

            Ok(
                format!("  0x01f0:   Name: GLIBC_{version}  Flags: none  Version: 31\n")
                    .into_bytes(),
            )
        });
    let files = demo_inputs();
    let inputs = lock(&files).clone();

    // Act
    let (result, stdout) = run(
        &options("x86_64-unknown-linux-gnu", None),
        &process,
        &memory_file_system(&files),
        None,
    );

    // Assert
    let error = result.expect_err("newer glibc");
    let binaries = error
        .lines()
        .map(|line| line.split_once(" needs glibc 2.38, but ").expect(line).0)
        .collect::<Vec<_>>();
    assert_eq!(
        binaries,
        ["demo-helper", "demo-tool"].map(|binary| format!("`{BINARY_DIR}/{binary}`"))
    );
    assert_eq!(stdout, "");
    assert_eq!(*lock(&files), inputs);
}

#[test]
fn build_checks_no_glibc_without_a_minimum_or_on_another_libc() {
    // Arrange
    let mut without_minimum = demo_metadata();
    without_minimum["metadata"]["release"]
        .as_object_mut()
        .expect("release table")
        .remove("min-glibc");
    let cases = [
        (without_minimum, "x86_64-unknown-linux-gnu"),
        (demo_metadata(), "aarch64-apple-darwin"),
    ];

    for (metadata, target) in cases {
        let mut process = metadata_process(&metadata);
        process.expect_stream().times(2).returning(|_| Ok(()));
        let binaries = ["demo-app", "demo-helper", "demo-tool"]
            .map(|binary| format!("/workspace/demo/target/{target}/dist/{binary}"));
        let files = demo_inputs();
        for binary in binaries {
            lock(&files).insert(PathBuf::from(binary), b"binary".to_vec());
        }

        // Act
        let (result, _) = run(
            &options(target, None),
            &process,
            &memory_file_system(&files),
            None,
        );

        // Assert
        assert_eq!(result, Ok(()), "{target}");
    }
}

#[test]
fn profile_directory_follows_cargo_output_layout() {
    // Arrange
    let profiles = ["dev", "test", "release", "bench", "dist"];

    // Act
    let directories = profiles.map(profile_directory);

    // Assert
    assert_eq!(
        directories,
        ["debug", "debug", "release", "release", "dist"]
    );
}
