//! Cargo install record and cargo-binstall manifest matching tests.

use std::path::{Path, PathBuf};

use semver::Version;
use serde_json::json;

use super::CargoInstall;

/// Binary the record below `/cargo` provides.
const EXECUTABLE: &str = "/cargo/bin/agentty";

/// Source of the crates.io registry in the sparse protocol.
const SPARSE_SOURCE: &str = "sparse+https://index.crates.io/";

/// Returns a version newer than the running build.
fn newer_version() -> String {
    let running = Version::parse(env!("CARGO_PKG_VERSION")).expect("running version");

    Version::new(running.major, running.minor + 1, 0).to_string()
}

/// Returns Cargo's record with one `install` key and its binaries.
fn record(install: &str, bins: Option<&[&str]>) -> Vec<u8> {
    json!({ "installs": { install: { "bins": bins } } })
        .to_string()
        .into_bytes()
}

/// Returns the record key `cargo install` writes for `version` and `source`.
fn install_key(version: &str, source: &str) -> String {
    format!("agentty {version} ({source})")
}

/// Returns a reader serving `files` and nothing else.
fn files(files: Vec<(&'static str, Vec<u8>)>) -> impl Fn(&Path) -> Option<Vec<u8>> {
    move |path| {
        files
            .iter()
            .find(|(name, _)| Path::new(name) == path)
            .map(|(_, contents)| contents.clone())
    }
}

/// Returns the record of a crates.io install of the running version.
fn current_record() -> Vec<u8> {
    record(
        &install_key(env!("CARGO_PKG_VERSION"), SPARSE_SOURCE),
        Some(&["agentty"]),
    )
}

#[test]
fn crates_io_install_below_the_root_is_detected_for_every_registry_protocol() {
    for source in [
        SPARSE_SOURCE,
        "registry+https://github.com/rust-lang/crates.io-index",
    ] {
        // Arrange
        let read = files(vec![(
            "/cargo/.crates2.json",
            record(
                &install_key(env!("CARGO_PKG_VERSION"), source),
                Some(&["agentty"]),
            ),
        )]);

        // Act
        let install = CargoInstall::for_update(Path::new(EXECUTABLE), read);

        // Assert
        let install = install.expect("crates.io install");
        assert_eq!(install.root(), Path::new("/cargo"));
        assert!(!install.is_binstall(), "{source}");
    }
}

#[test]
fn newer_recorded_version_still_updates() {
    // Arrange
    let read = files(vec![(
        "/cargo/.crates2.json",
        record(
            &install_key(&newer_version(), SPARSE_SOURCE),
            Some(&["agentty"]),
        ),
    )]);

    // Act
    let install = CargoInstall::for_update(Path::new(EXECUTABLE), read);

    // Assert
    assert_eq!(
        install,
        Some(CargoInstall {
            binstall: false,
            root: PathBuf::from("/cargo"),
        })
    );
}

#[test]
fn binstall_manifest_below_the_root_selects_cargo_binstall() {
    // Arrange
    let manifest = [
        r#"{"name":"other","bins":["other"]}"#,
        r#"{"name":"agentty","current_version":"1.0.0","bins":["agentty"]}"#,
    ]
    .concat()
    .into_bytes();
    let read = files(vec![
        ("/cargo/.crates2.json", current_record()),
        ("/cargo/binstall/crates-v1.json", manifest),
    ]);

    // Act
    let install = CargoInstall::for_update(Path::new(EXECUTABLE), read);

    // Assert
    assert!(install.expect("binstall install").is_binstall());
}

#[test]
fn binstall_manifest_without_agentty_or_unreadable_leaves_cargo_install() {
    for manifest in [
        r#"{"name":"other","bins":["other"]}"#,
        r#"{"name":"agentty","bins":["other"]}"#,
        "not json",
        "",
    ] {
        // Arrange
        let read = files(vec![
            ("/cargo/.crates2.json", current_record()),
            (
                "/cargo/binstall/crates-v1.json",
                manifest.as_bytes().to_vec(),
            ),
        ]);

        // Act
        let install = CargoInstall::for_update(Path::new(EXECUTABLE), read);

        // Assert
        assert!(!install.expect("cargo install").is_binstall(), "{manifest}");
    }
}

#[test]
fn binary_outside_a_cargo_bin_directory_is_never_detected() {
    for executable in [
        "/cargo/bin/other",
        "/cargo/sbin/agentty",
        "/cargo/target/release/agentty",
        "/agentty",
        "/",
        "/cargo/bin",
    ] {
        // Arrange
        let read = files(vec![
            ("/cargo/.crates2.json", current_record()),
            (".crates2.json", current_record()),
        ]);

        // Act
        let install = CargoInstall::for_update(Path::new(executable), read);

        // Assert
        assert_eq!(install, None, "{executable}");
    }
}

#[test]
fn record_that_does_not_prove_a_current_crates_io_install_is_rejected() {
    let other_registry = install_key(
        env!("CARGO_PKG_VERSION"),
        "registry+https://example.test/index",
    );
    let path_install = install_key(env!("CARGO_PKG_VERSION"), "path+file:///src/agentty");
    let git_install = install_key(
        env!("CARGO_PKG_VERSION"),
        "git+https://example.test/agentty",
    );
    let sparse_other = install_key(env!("CARGO_PKG_VERSION"), "sparse+https://example.test/");
    let older = install_key("0.0.1", SPARSE_SOURCE);
    let unparsable = install_key("not-a-version", SPARSE_SOURCE);
    let other_crate = format!(
        "agentty-extra {} ({SPARSE_SOURCE})",
        env!("CARGO_PKG_VERSION")
    );
    let unbracketed = format!("agentty {} {SPARSE_SOURCE}", env!("CARGO_PKG_VERSION"));
    let short = "agentty".to_string();
    let valid = install_key(env!("CARGO_PKG_VERSION"), SPARSE_SOURCE);
    for (case, contents) in [
        (
            "other registry",
            record(&other_registry, Some(&["agentty"])),
        ),
        ("path", record(&path_install, Some(&["agentty"]))),
        ("git", record(&git_install, Some(&["agentty"]))),
        ("other sparse", record(&sparse_other, Some(&["agentty"]))),
        ("older", record(&older, Some(&["agentty"]))),
        (
            "unparsable version",
            record(&unparsable, Some(&["agentty"])),
        ),
        ("other crate", record(&other_crate, Some(&["agentty"]))),
        ("no brackets", record(&unbracketed, Some(&["agentty"]))),
        ("no version", record(&short, Some(&["agentty"]))),
        ("other binary", record(&valid, Some(&["other"]))),
        ("no binaries", record(&valid, None)),
        ("no installs", b"{}".to_vec()),
        ("not json", b"not json".to_vec()),
    ] {
        // Arrange
        let read = files(vec![("/cargo/.crates2.json", contents)]);

        // Act
        let install = CargoInstall::for_update(Path::new(EXECUTABLE), read);

        // Assert
        assert_eq!(install, None, "{case}");
    }
}

#[test]
fn missing_record_is_never_detected() {
    // Arrange
    let read = files(Vec::new());

    // Act
    let install = CargoInstall::for_update(Path::new(EXECUTABLE), read);

    // Assert
    assert_eq!(install, None);
}
