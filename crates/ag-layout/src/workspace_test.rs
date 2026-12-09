//! Workspace metadata adapter unit tests.

use std::ffi::OsString;

use crate::workspace::{MockWorkspace, RealWorkspace, Workspace, check, check_workspace};

#[test]
fn metadata_from_the_workspace_is_checked() {
    // Arrange
    let mut workspace = MockWorkspace::new();
    workspace.expect_metadata().once().return_once(|| {
        Ok(br#"{"metadata": null, "packages": [], "workspace_root": "/repo"}"#.to_vec())
    });
    let mut unreadable = MockWorkspace::new();
    unreadable
        .expect_metadata()
        .once()
        .return_once(|| Ok(b"{}".to_vec()));

    // Act
    let valid = check(&workspace);
    let invalid = check(&unreadable);

    // Assert
    assert_eq!(valid, Ok(()));
    assert!(
        invalid
            .expect_err("invalid metadata")
            .starts_with("Failed to parse cargo metadata:")
    );
}

#[test]
fn a_workspace_that_cannot_report_metadata_fails_the_check() {
    // Arrange
    let mut workspace = MockWorkspace::new();
    workspace
        .expect_metadata()
        .once()
        .return_once(|| Err("no cargo".to_string()));

    // Act
    let result = check(&workspace);

    // Assert
    assert_eq!(result, Err("no cargo".to_string()));
}

#[test]
fn real_workspace_reports_cargo_metadata_failures() {
    // Arrange
    let failing = RealWorkspace {
        cargo: OsString::from("false"),
    };
    let missing = RealWorkspace {
        cargo: OsString::from("layout-missing-cargo"),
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
    let result = check_workspace();

    // Assert
    assert_eq!(result, Ok(()));
}
