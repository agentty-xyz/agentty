//! A workspace that includes the exported compiler-cache settings keeps the
//! Cargo settings of its own and builds through the exported wrapper.

#![cfg(unix)]

use std::error::Error;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::{fs, io};

use tempfile::TempDir;

/// The exported settings, as a consumer copies them.
const EXPORTED_SETTINGS: &str = include_str!("../../../.cargo/compiler-cache.toml");

/// The consumer's own config: it includes the export and sets a table the
/// export must not touch.
const CONSUMER_CONFIG: &str =
    "include = [\"compiler-cache.toml\"]\n\n[resolver]\nfeature-unification = \"workspace\"\n";

/// A wrapper that records its call, then runs the compiler it was given.
const WRAPPER_STUB: &str = "#!/bin/sh\necho called >\"$WRAPPER_MARKER\"\nexec \"$@\"\n";

/// A build script that records the `HOST_CC` Cargo gives it.
const HOST_CC_RECORDER: &str = "fn main() {\n    let host = \
                                std::env::var(\"HOST_CC\").unwrap_or_default();\n    \
                                std::fs::write(std::env::var(\"WRAPPER_MARKER\").unwrap() + \
                                \"-host-cc\", host).unwrap();\n}\n";

/// A consumer checkout with a one-file package.
struct Consumer {
    directory: TempDir,
}

impl Consumer {
    fn new() -> Result<Self, Box<dyn Error>> {
        // Cargo names the checkout by its real path.
        let directory = tempfile::tempdir_in(std::env::temp_dir().canonicalize()?)?;
        let consumer = Self { directory };
        fs::create_dir_all(consumer.path(".cargo"))?;
        fs::create_dir_all(consumer.path("src"))?;
        fs::write(
            consumer.path("Cargo.toml"),
            "[package]\nname = \"consumer\"\nversion = \"0.0.0\"\nedition = \
             \"2024\"\n\n[workspace]\n",
        )?;
        fs::write(consumer.path("src/lib.rs"), "")?;
        fs::write(consumer.path(".cargo/config.toml"), CONSUMER_CONFIG)?;
        fs::write(
            consumer.path(".cargo/compiler-cache.toml"),
            EXPORTED_SETTINGS,
        )?;
        fs::write(consumer.path(".cargo/rustc-wrapper.sh"), WRAPPER_STUB)?;
        fs::set_permissions(
            consumer.path(".cargo/rustc-wrapper.sh"),
            fs::Permissions::from_mode(0o755),
        )?;

        Ok(consumer)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.directory.path().join(name)
    }

    /// Runs Cargo in the consumer, away from the test runner's own
    /// configuration and the user's.
    fn cargo(&self, arguments: &[&str]) -> io::Result<Output> {
        Command::new(env!("CARGO"))
            .args(arguments)
            .current_dir(self.directory.path())
            .env("CARGO_HOME", self.path("home"))
            .env("WRAPPER_MARKER", self.path("marker"))
            .env_remove("CARGO_BUILD_RUSTC_WRAPPER")
            .env_remove("CARGO_BUILD_TARGET_DIR")
            .env_remove("CARGO_TARGET_DIR")
            .env_remove("HOST_CC")
            .env_remove("RUSTC_WRAPPER")
            .output()
    }
}

fn text(output: &[u8]) -> String {
    String::from_utf8_lossy(output).into_owned()
}

#[test]
fn a_consumer_keeps_its_own_tables_and_gains_the_exported_settings() -> Result<(), Box<dyn Error>> {
    // Arrange
    let consumer = Consumer::new()?;

    // Act
    let output = consumer.cargo(&["config", "get", "-Zunstable-options", "--format", "json"])?;

    // Assert
    assert!(output.status.success(), "{}", text(&output.stderr));
    let config: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(config["resolver"]["feature-unification"], "workspace");
    assert_eq!(config["build"]["rustc-wrapper"], ".cargo/rustc-wrapper.sh");
    assert_eq!(config["profile"]["dev"]["trim-paths"], "object");
    assert_eq!(
        config["profile"]["dev"]["package"]["rustversion"]["trim-paths"],
        "all"
    );

    Ok(())
}

#[test]
fn a_consumers_build_scripts_get_the_c_wrapper_beside_its_own_config() -> Result<(), Box<dyn Error>>
{
    // Arrange
    let consumer = Consumer::new()?;
    fs::write(consumer.path("build.rs"), HOST_CC_RECORDER)?;

    // Act
    let output = consumer.cargo(&["check", "--offline"])?;

    // Assert
    assert!(output.status.success(), "{}", text(&output.stderr));
    let host = fs::read_to_string(consumer.path("marker-host-cc"))?;
    assert_eq!(PathBuf::from(host), consumer.path(".cargo/cc-wrapper.sh"));

    Ok(())
}

#[test]
fn a_consumer_builds_through_the_wrapper_beside_its_own_config() -> Result<(), Box<dyn Error>> {
    // Arrange
    let consumer = Consumer::new()?;

    // Act
    let output = consumer.cargo(&["check", "--offline"])?;

    // Assert
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert!(
        Path::new(&consumer.path("marker")).exists(),
        "the included settings did not reach the wrapper"
    );

    Ok(())
}
