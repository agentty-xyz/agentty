//! Release plan unit tests.

use serde_json::{Value, json};

use crate::release::plan::ReleasePlan;
use crate::release::tag::ReleaseTag;
use crate::release::workspace::Workspace;
use crate::release::workspace::test_support::{demo_metadata, metadata_bytes};

fn workspace(metadata: &Value) -> Workspace {
    Workspace::from_metadata(&metadata_bytes(metadata)).expect("demo workspace")
}

fn tag(name: &str) -> ReleaseTag {
    ReleaseTag::parse(name).expect("release tag")
}

/// Returns the serialized plan of the demo workspace for `tag`.
fn plan_json(metadata: &Value, tag: Option<&ReleaseTag>) -> Value {
    let plan = ReleasePlan::new(&workspace(metadata), tag).expect("release plan");

    serde_json::to_value(plan).expect("serialize plan")
}

#[test]
fn plan_serializes_the_documented_contract() {
    // Arrange
    let mut metadata = demo_metadata();
    metadata["metadata"]["release"]["installers"] = json!(["npm", "shell", "homebrew"]);
    metadata["metadata"]["release"]["homebrew-tap"] = json!("demo-org/tap");
    let tag = tag("v1.2.3");

    // Act
    let plan = plan_json(&metadata, Some(&tag));

    // Assert
    let archive = |app: &str, target: &str| {
        json!({
            "checksum": format!("{app}-{target}.tar.gz.sha256"),
            "directory": format!("{app}-{target}"),
            "name": format!("{app}-{target}.tar.gz"),
            "target": target,
        })
    };
    let app = |name: &str, binaries: &[&str], npm_package: &str| {
        json!({
            "archives": [
                archive(name, "aarch64-apple-darwin"),
                archive(name, "x86_64-unknown-linux-gnu"),
            ],
            "authors": ["Demo Author <demo@example.com>"],
            "binaries": binaries,
            "description": "Demo package",
            "homebrew_description": "Demo package",
            "homebrew_formula": format!("{name}.rb"),
            "installers": ["shell", "homebrew", "npm"],
            "license": "Apache-2.0",
            "name": name,
            "npm_package": npm_package,
            "npm_tarball": format!("{name}-npm-package.tar.gz"),
            "shell_installer": format!("{name}-installer.sh"),
        })
    };
    assert_eq!(
        plan,
        json!({
            "apps": [
                app("demo-app", &["demo-app", "demo-helper"], "demo-app"),
                app("demo-tool", &["demo-tool"], "@demo-org/demo-tool"),
            ],
            "artifacts": {
                "checksums": "sha256.sum",
                "manifest": "release-manifest.json",
                "source_archive": "source.tar.gz",
                "source_checksum": "source.tar.gz.sha256",
            },
            "homebrew_tap": {"name": "demo-org/tap", "repository": "demo-org/homebrew-tap"},
            "include": ["README.md", "LICENSE"],
            "installers": ["shell", "homebrew", "npm"],
            "matrix": {
                "include": [
                    {"container": null, "runner": "macos-latest", "target": "aarch64-apple-darwin"},
                    {"container": null, "runner": "ubuntu-22.04", "target": "x86_64-unknown-linux-gnu"},
                ],
            },
            "min_glibc": "2.35",
            "prerelease": false,
            "profile": "dist",
            "repository": {
                "name": "demo-app",
                "owner": "demo-org",
                "url": "https://github.com/demo-org/demo-app",
            },
            "tag": "v1.2.3",
            "version": "1.2.3",
        })
    );
}

#[test]
fn plan_without_tag_or_installers_omits_installer_artifacts() {
    // Arrange
    let mut metadata = demo_metadata();
    let release = metadata
        .pointer_mut("/metadata/release")
        .and_then(Value::as_object_mut)
        .expect("release table");
    release.remove("installers");
    release.remove("min-glibc");

    // Act
    let plan = plan_json(&metadata, None);

    // Assert
    assert_eq!(plan["tag"], Value::Null);
    assert_eq!(plan["min_glibc"], Value::Null);
    assert_eq!(plan["installers"], json!([]));
    assert_eq!(plan["homebrew_tap"], Value::Null);
    for app in plan["apps"].as_array().expect("apps") {
        assert_eq!(app["homebrew_description"], Value::Null);
        assert_eq!(app["homebrew_formula"], Value::Null);
        assert_eq!(app["npm_package"], Value::Null);
        assert_eq!(app["npm_tarball"], Value::Null);
        assert_eq!(app["shell_installer"], Value::Null);
    }
}

#[test]
fn plan_omits_installer_artifacts_an_app_opts_out_of() {
    // Arrange
    let mut metadata = demo_metadata();
    metadata["metadata"]["release"]["installers"] = json!(["shell", "homebrew", "npm"]);
    metadata["metadata"]["release"]["homebrew-tap"] = json!("demo-org/tap");
    metadata["metadata"]["release"]["apps"]["demo-tool"]["installers"] = json!(["shell"]);

    // Act
    let plan = plan_json(&metadata, None);

    // Assert
    let (demo_app, demo_tool) = (&plan["apps"][0], &plan["apps"][1]);
    assert_eq!(plan["installers"], json!(["shell", "homebrew", "npm"]));
    assert_eq!(demo_app["installers"], json!(["shell", "homebrew", "npm"]));
    assert_eq!(demo_app["homebrew_formula"], json!("demo-app.rb"));
    assert_eq!(
        demo_app["npm_tarball"],
        json!("demo-app-npm-package.tar.gz")
    );
    assert_eq!(demo_tool["installers"], json!(["shell"]));
    assert_eq!(
        demo_tool["shell_installer"],
        json!("demo-tool-installer.sh")
    );
    assert_eq!(demo_tool["homebrew_description"], Value::Null);
    assert_eq!(demo_tool["homebrew_formula"], Value::Null);
    assert_eq!(demo_tool["npm_package"], Value::Null);
    assert_eq!(demo_tool["npm_tarball"], Value::Null);
}

#[test]
fn plan_marks_semver_prereleases() {
    // Arrange
    let mut metadata = demo_metadata();
    for index in 0..3 {
        metadata["packages"][index]["version"] = json!("2.0.0-rc.1");
    }
    let tag = tag("2.0.0-rc.1");

    // Act
    let plan = plan_json(&metadata, Some(&tag));

    // Assert
    assert_eq!(plan["prerelease"], json!(true));
    assert_eq!(plan["tag"], json!("2.0.0-rc.1"));
    assert_eq!(plan["version"], json!("2.0.0-rc.1"));
}

#[test]
fn plan_rejects_a_tag_for_another_version() {
    // Arrange
    let workspace = workspace(&demo_metadata());
    let tag = tag("v1.2.4");

    // Act
    let plan = ReleasePlan::new(&workspace, Some(&tag));

    // Assert
    assert_eq!(
        plan,
        Err(
            "release tag `v1.2.4` names version 1.2.4, but the apps have version 1.2.3".to_string()
        )
    );
}
