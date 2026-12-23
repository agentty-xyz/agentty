//! Manifest inheritance and Tokio feature check unit tests.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use tempfile::tempdir;

use crate::check_manifest::{
    Dependency, ManifestCheck, MockWorkspace, Package, RealWorkspace, SourceFile, Workspace, run,
};

/// Member manifest that inherits every dependency, including target-specific
/// ones and dotted `name.workspace = true` keys.
const INHERITED_MANIFEST: &str = r#"
[package]
name = "example"

[dependencies]
serde.workspace = true
tokio = { workspace = true, features = ["net"] }

[dev-dependencies]
tempfile.workspace = true

[target.'cfg(unix)'.dependencies]
rustix.workspace = true
"#;

fn dependency(name: &str, features: &[&str]) -> Dependency {
    Dependency {
        features: features.iter().map(ToString::to_string).collect(),
        kind: None,
        name: name.to_string(),
        optional: false,
        target: None,
    }
}

fn package(manifest: &str, dependencies: Vec<Dependency>) -> Package {
    Package {
        dependencies,
        directory: PathBuf::from("/workspace/crates/example"),
        manifest: manifest.to_string(),
        manifest_path: PathBuf::from("crates/example/Cargo.toml"),
        name: "example".to_string(),
    }
}

fn source(path: &str, text: &str) -> SourceFile {
    SourceFile {
        path: PathBuf::from(path),
        text: text.to_string(),
    }
}

fn check_packages(packages: Vec<Package>) -> Result<(), String> {
    check_sources(packages, Ok(Vec::new()))
}

/// Checks `packages`, each with the same `sources`.
fn check_sources(
    packages: Vec<Package>,
    sources: Result<Vec<SourceFile>, String>,
) -> Result<(), String> {
    let mut workspace = MockWorkspace::new();
    workspace
        .expect_packages()
        .once()
        .return_once(move || Ok(packages));
    workspace
        .expect_sources()
        .returning(move |_| sources.clone());

    ManifestCheck {
        workspace: &workspace,
    }
    .run()
}

#[test]
fn inherited_dependencies_and_selected_tokio_features_pass() {
    // Arrange
    let packages = vec![package(
        INHERITED_MANIFEST,
        vec![dependency("tokio", &["net", "time"])],
    )];

    // Act
    let result = check_packages(packages);

    // Assert
    assert_eq!(result, Ok(()));
}

#[test]
fn uninherited_dependencies_and_full_tokio_are_reported_together() {
    // Arrange
    let manifest = r#"
[dependencies]
regex = "1"
serde = { version = "1", features = ["derive"] }

[build-dependencies]
cc = { workspace = false }

[target.'cfg(unix)'.dev-dependencies]
libc = "0.2"

[target.'cfg(windows)']
dependencies = "invalid"
"#;
    let packages = vec![package(
        manifest,
        vec![
            dependency("tokio", &["full"]),
            dependency("tokio-util", &["full"]),
        ],
    )];

    // Act
    let result = check_packages(packages);

    // Assert
    let fix = "must use `workspace = true`; declare it under `[workspace.dependencies]` in the \
               root `Cargo.toml`";
    assert_eq!(
        result,
        Err([
            "Manifest violations:".to_string(),
            format!("crates/example/Cargo.toml: [dependencies] `regex` {fix}"),
            format!("crates/example/Cargo.toml: [dependencies] `serde` {fix}"),
            format!("crates/example/Cargo.toml: [build-dependencies] `cc` {fix}"),
            format!("crates/example/Cargo.toml: [target.cfg(unix).dev-dependencies] `libc` {fix}"),
            "crates/example/Cargo.toml: [target.cfg(windows).dependencies] must be a table"
                .to_string(),
            "crates/example/Cargo.toml: `tokio` enables `full`; enable only the Tokio features \
             the crate uses"
                .to_string(),
        ]
        .join("\n"))
    );
}

#[test]
fn banned_dependencies_are_reported_only_for_their_package() {
    // Arrange
    let clipboard = Package {
        name: "ag-clipboard".to_string(),
        manifest_path: PathBuf::from("crates/ag-clipboard/Cargo.toml"),
        ..package(
            INHERITED_MANIFEST,
            vec![dependency("wayland-client", &[]), dependency("serde", &[])],
        )
    };
    let other = package(INHERITED_MANIFEST, vec![dependency("wayland-client", &[])]);

    // Act
    let result = check_packages(vec![clipboard, other]);

    // Assert
    assert_eq!(
        result,
        Err(
            "Manifest violations:\ncrates/ag-clipboard/Cargo.toml: `ag-clipboard` must not depend \
             on `wayland-client`; read the Wayland clipboard through the audited `wl-paste` \
             subprocess backend instead"
                .to_string()
        )
    );
}

#[test]
fn a_paused_clock_without_its_own_test_util_feature_is_reported_once() {
    // Arrange
    let sources = vec![
        source("src/lib.rs", "pub fn waits() {}"),
        source(
            "src/lib_test.rs",
            "#[tokio::test(start_paused = true)] async fn waits() {}",
        ),
        source(
            "tests/server/main.rs",
            "fn waits() { tokio::time::pause(); }",
        ),
    ];
    let undeclared = package(
        INHERITED_MANIFEST,
        vec![
            dependency("tokio", &["time"]),
            dependency("tokio-util", &["test-util"]),
        ],
    );
    let declared = package(
        INHERITED_MANIFEST,
        vec![
            dependency("tokio", &["time"]),
            dependency("tokio", &["test-util", "time"]),
        ],
    );

    // Act
    let result = check_sources(vec![undeclared, declared], Ok(sources));

    // Assert
    assert_eq!(
        result,
        Err(
            "Manifest violations:\ncrates/example/Cargo.toml: `example` uses Tokio's paused clock \
             in crates/example/src/lib_test.rs without the `test-util` feature; declare `tokio = \
             { workspace = true, features = [\"test-util\"] }` under `[dev-dependencies]`, or add \
             the feature to the entry there"
                .to_string()
        )
    );
}

#[test]
fn only_a_test_util_entry_that_every_test_build_has_declares_the_paused_clock() {
    // Arrange
    let entry = || dependency("tokio", &["test-util"]);
    let cases = [
        (entry(), true),
        (
            Dependency {
                kind: Some("dev".to_string()),
                ..entry()
            },
            true,
        ),
        (
            Dependency {
                kind: Some("build".to_string()),
                ..entry()
            },
            false,
        ),
        (
            Dependency {
                optional: true,
                ..entry()
            },
            false,
        ),
        (
            Dependency {
                kind: Some("dev".to_string()),
                target: Some("cfg(windows)".to_string()),
                ..entry()
            },
            false,
        ),
    ];

    for (dependency, is_accepted) in cases {
        let package = package(INHERITED_MANIFEST, vec![dependency.clone()]);
        let sources = vec![source("src/lib.rs", "fn waits() { tokio::time::pause(); }")];

        // Act
        let result = check_sources(vec![package], Ok(sources));

        // Assert
        assert_eq!(result.is_ok(), is_accepted, "{dependency:?}");
    }
}

#[test]
fn unreadable_and_unparsable_sources_fail_the_check() {
    // Arrange
    let packages = || vec![package(INHERITED_MANIFEST, Vec::new())];

    // Act
    let unreadable = check_sources(packages(), Err("Failed to read src".to_string()));
    let unparsable = check_sources(packages(), Ok(vec![source("src/lib.rs", "fn pause( {")]));

    // Assert
    assert_eq!(unreadable, Err("Failed to read src".to_string()));
    assert!(
        unparsable
            .expect_err("invalid source")
            .starts_with("Failed to parse crates/example/src/lib.rs:")
    );
}

#[test]
fn unparsable_manifests_and_workspace_errors_fail_the_check() {
    // Arrange
    let invalid = vec![package("[dependencies", Vec::new())];
    let mut unavailable = MockWorkspace::new();
    unavailable
        .expect_packages()
        .once()
        .return_once(|| Err("cargo metadata failed: offline".to_string()));

    // Act
    let parse_result = check_packages(invalid);
    let workspace_result = ManifestCheck {
        workspace: &unavailable,
    }
    .run();

    // Assert
    assert!(
        parse_result
            .expect_err("invalid manifest")
            .starts_with("Failed to parse crates/example/Cargo.toml:")
    );
    assert_eq!(
        workspace_result,
        Err("cargo metadata failed: offline".to_string())
    );
}

#[test]
fn real_workspace_reads_members_with_root_relative_manifest_paths() {
    // Arrange
    let workspace = RealWorkspace {
        cargo: OsString::from(env!("CARGO")),
    };

    // Act
    let packages = workspace.packages().expect("workspace metadata");

    // Assert
    let xtask = packages
        .iter()
        .find(|package| package.manifest_path == Path::new("xtask/Cargo.toml"))
        .expect("xtask member");
    assert!(xtask.manifest.contains("name = \"xtask\""));
    assert!(
        xtask
            .dependencies
            .iter()
            .any(|dependency| dependency.name == "toml")
    );
}

#[test]
fn real_workspace_reads_only_the_sources_of_the_package() {
    // Arrange
    let directory = tempdir().expect("package");
    for (path, text) in [
        ("Cargo.toml", ""),
        ("src/lib.rs", "library"),
        ("src/target/mod.rs", "module"),
        ("src/notes.md", "notes"),
        ("tests/server/main.rs", "test"),
        (".cache/hidden.rs", "hidden"),
        ("target/generated.rs", "output"),
        ("nested/Cargo.toml", ""),
        ("nested/src/lib.rs", "other package"),
    ] {
        let path = directory.path().join(path);
        fs::create_dir_all(path.parent().expect("parent")).expect("source directory");
        fs::write(path, text).expect("source file");
    }
    let workspace = RealWorkspace {
        cargo: OsString::from("unused"),
    };
    let package = Package {
        directory: directory.path().to_path_buf(),
        ..package("", Vec::new())
    };

    // Act
    let sources = workspace.sources(&package);

    // Assert
    assert_eq!(
        sources,
        Ok(vec![
            source("src/lib.rs", "library"),
            source("src/target/mod.rs", "module"),
            source("tests/server/main.rs", "test"),
        ])
    );
}

#[test]
fn real_workspace_reports_unreadable_sources() {
    // Arrange
    let directory = tempdir().expect("package");
    let binary = directory.path().join("binary.rs");
    fs::write(&binary, [0xff]).expect("source file");
    let missing = directory.path().join("missing");
    let workspace = RealWorkspace {
        cargo: OsString::from("unused"),
    };
    let sources = |directory: &Path| {
        workspace.sources(&Package {
            directory: directory.to_path_buf(),
            ..package("", Vec::new())
        })
    };

    // Act
    let unreadable_file = sources(directory.path());
    let missing_directory = sources(&missing);

    // Assert
    for (result, path) in [(unreadable_file, &binary), (missing_directory, &missing)] {
        assert!(
            result
                .expect_err("unreadable source")
                .starts_with(&format!("Failed to read {}:", path.display()))
        );
    }
}

#[test]
fn real_workspace_reports_cargo_metadata_failures() {
    // Arrange
    let failing = RealWorkspace {
        cargo: OsString::from("false"),
    };
    let missing = RealWorkspace {
        cargo: OsString::from("xtask-missing-cargo"),
    };

    // Act
    let failing_result = failing.packages();
    let missing_result = missing.packages();

    // Assert
    assert_eq!(failing_result, Err("cargo metadata failed: ".to_string()));
    assert!(
        missing_result
            .expect_err("missing cargo")
            .starts_with("Failed to run cargo metadata:")
    );
}

#[test]
fn metadata_parsing_keeps_outside_paths_and_rejects_unreadable_inputs() {
    // Arrange
    let directory = tempdir().expect("workspace");
    let manifest_path = directory.path().join("Cargo.toml");
    fs::write(&manifest_path, "[package]\n").expect("manifest");
    let metadata = |path: &Path| {
        serde_json::json!({
            "packages": [{
                "dependencies": [{
                    "features": ["time"],
                    "kind": null,
                    "name": "tokio",
                    "optional": false,
                    "target": null,
                }],
                "manifest_path": path,
                "name": "example",
            }],
            "workspace_root": "/elsewhere",
        })
        .to_string()
    };
    let missing_path = directory.path().join("missing/Cargo.toml");

    // Act
    let packages = RealWorkspace::parse_packages(metadata(&manifest_path).as_bytes());
    let missing = RealWorkspace::parse_packages(metadata(&missing_path).as_bytes());
    let invalid = RealWorkspace::parse_packages(b"{}");

    // Assert
    assert_eq!(
        packages,
        Ok(vec![Package {
            dependencies: vec![dependency("tokio", &["time"])],
            directory: directory.path().join(""),
            manifest: "[package]\n".to_string(),
            manifest_path,
            name: "example".to_string(),
        }])
    );
    assert!(
        missing
            .expect_err("missing manifest")
            .starts_with(&format!("Failed to read {}:", missing_path.display()))
    );
    assert!(
        invalid
            .expect_err("invalid metadata")
            .starts_with("Failed to parse cargo metadata:")
    );
}

#[test]
fn production_composition_passes_on_this_workspace() {
    // Act
    let result = run();

    // Assert
    assert_eq!(result, Ok(()));
}
