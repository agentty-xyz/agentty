//! Repository layout check unit tests.

use std::ffi::OsString;

use serde_json::{Value, json};

use crate::check_layout::{LayoutCheck, MockWorkspace, RealWorkspace, Workspace, run};

const ROOT: &str = "/repo";

/// Returns one `cargo metadata` package at `directory`/`name` with the given
/// binary targets, path dependencies, and `[package.metadata]`.
fn package(
    directory: &str,
    name: &str,
    binaries: &[&str],
    dependencies: &[(&str, Option<&str>)],
    metadata: &Value,
) -> Value {
    let mut targets = vec![json!({"kind": ["lib"], "name": name})];
    targets.extend(
        binaries
            .iter()
            .map(|binary| json!({"kind": ["bin"], "name": binary})),
    );

    json!({
        "dependencies": dependencies
            .iter()
            .map(|(name, path)| json!({"name": name, "path": path}))
            .collect::<Vec<_>>(),
        "manifest_path": format!("{ROOT}/{directory}/{name}/Cargo.toml"),
        "metadata": metadata,
        "name": name,
        "targets": targets,
    })
}

fn check(packages: &[Value], workspace_metadata: &Value) -> Result<(), String> {
    let metadata = json!({
        "metadata": workspace_metadata,
        "packages": packages,
        "workspace_root": ROOT,
    })
    .to_string()
    .into_bytes();
    let mut workspace = MockWorkspace::new();
    workspace
        .expect_metadata()
        .once()
        .return_once(move || Ok(metadata));

    LayoutCheck {
        workspace: &workspace,
    }
    .run()
}

#[test]
fn apps_with_binaries_and_libraries_without_them_pass() {
    // Arrange
    let packages = [
        package(
            "apps",
            "tool",
            &["tool"],
            &[("core", Some("/repo/crates/core"))],
            &Value::Null,
        ),
        package("crates", "core", &[], &[("serde", None)], &Value::Null),
        package("xtask", "xtask", &["xtask"], &[], &Value::Null),
        package("elsewhere", "other", &["other"], &[], &Value::Null),
    ];
    let release = json!({"release": {"apps": {"tool": {}}}});

    // Act
    let result = check(&packages, &release);

    // Assert
    assert_eq!(result, Ok(()));
}

#[test]
fn an_app_without_a_binary_is_reported() {
    // Arrange
    let packages = [package("apps", "tool", &[], &[], &Value::Null)];

    // Act
    let result = check(&packages, &Value::Null);

    // Assert
    assert_eq!(
        result,
        Err(
            "Layout violations:\napps/tool: builds no binary; a package without one is a library \
             and belongs in `crates/`"
                .to_string()
        )
    );
}

#[test]
fn a_library_binary_needs_a_declared_helper() {
    // Arrange
    let helpers = json!({"layout": {"helpers": ["launcher", "stale", 7]}});
    let packages = [
        package("crates", "bare", &["cli"], &[], &Value::Null),
        package("crates", "helped", &["launcher"], &[], &helpers),
    ];

    // Act
    let result = check(&packages, &Value::Null).expect_err("undeclared binary");

    // Assert
    assert_eq!(
        result.lines().collect::<Vec<_>>(),
        [
            "Layout violations:",
            "crates/bare: builds binary `cli`; move the package to `apps/`, or list `cli` under \
             `[package.metadata.layout] helpers` when only the library launches it",
            "crates/helped: `[package.metadata.layout] helpers` lists `stale`, which the package \
             does not build",
        ]
    );
}

#[test]
fn a_crates_package_without_a_library_is_reported_even_with_a_declared_helper() {
    // Arrange
    let helpers = json!({"layout": {"helpers": ["cli"]}});
    let mut binary_only = package("crates", "cli", &["cli"], &[], &helpers);
    binary_only["targets"] = json!([{"kind": ["bin"], "name": "cli"}]);
    let mut dynamic = package("crates", "plugin", &[], &[], &Value::Null);
    dynamic["targets"] = json!([{"kind": ["cdylib"], "name": "plugin"}]);

    // Act
    let result = check(&[binary_only, dynamic], &Value::Null);

    // Assert
    assert_eq!(
        result,
        Err(
            "Layout violations:\ncrates/cli: builds no library; a package that only builds \
             binaries belongs in `apps/`"
                .to_string()
        )
    );
}

#[test]
fn a_released_library_and_a_library_depending_on_an_app_are_reported() {
    // Arrange
    let helpers = json!({"layout": {"helpers": ["launcher"]}});
    let packages = [
        package("apps", "tool", &["tool"], &[], &Value::Null),
        package(
            "crates",
            "core",
            &["launcher"],
            &[
                ("tool", Some("/repo/apps/tool")),
                ("tool", None),
                ("serde", None),
            ],
            &helpers,
        ),
    ];
    let release = json!({"release": {"apps": {"core": {}, "tool": {}}}});

    // Act
    let result = check(&packages, &release).expect_err("released library");

    // Assert
    assert_eq!(
        result.lines().collect::<Vec<_>>(),
        [
            "Layout violations:",
            "crates/core: is released under `[workspace.metadata.release.apps]`; move it to \
             `apps/`",
            "crates/core: depends on `apps/` package `tool`; logic that a library reuses belongs \
             in `crates/`",
        ]
    );
}

#[test]
fn unreadable_metadata_fails_the_check() {
    // Arrange
    let mut workspace = MockWorkspace::new();
    workspace
        .expect_metadata()
        .once()
        .return_once(|| Ok(b"{}".to_vec()));
    let mut failing = MockWorkspace::new();
    failing
        .expect_metadata()
        .once()
        .return_once(|| Err("no cargo".to_string()));

    // Act
    let invalid = LayoutCheck {
        workspace: &workspace,
    }
    .run();
    let failed = LayoutCheck {
        workspace: &failing,
    }
    .run();

    // Assert
    assert!(
        invalid
            .expect_err("invalid metadata")
            .starts_with("Failed to parse cargo metadata:")
    );
    assert_eq!(failed, Err("no cargo".to_string()));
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
    let failing_result = failing.metadata();
    let missing_result = missing.metadata();

    // Assert
    assert_eq!(failing_result, Err("cargo metadata failed: ".to_string()));
    assert!(
        missing_result
            .expect_err("missing cargo")
            .starts_with("Failed to run cargo metadata:")
    );
}

#[test]
fn production_composition_passes_on_this_workspace() {
    // Act
    let result = run();

    // Assert
    assert_eq!(result, Ok(()));
}
