//! `agentty self update`: the built binary against fake package managers,
//! its output and exit codes for each way an update can end.

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Output;

use assert_cmd::cargo::cargo_bin;
use tempfile::TempDir;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

/// Version of the binary under test.
const CURRENT: &str = env!("CARGO_PKG_VERSION");
/// A release newer than any the binary under test can be.
const NEWER: &str = "999.0.0";

/// What the fake `npm` does when asked to install the latest release.
#[derive(Clone, Copy)]
enum Install {
    /// Succeeds and leaves a marker file.
    Succeeds,
    /// Prints a reason and exits with status 1.
    Fails,
}

/// An isolated home and `PATH` whose only package manager is a fake `npm`
/// that serves one latest release and records its installs.
struct Fixture {
    bin: PathBuf,
    home: PathBuf,
    installed: PathBuf,
    /// Keeps the fixture's directories until the test ends.
    _root: TempDir,
}

impl Fixture {
    /// Creates a fake `npm` that reports `latest` as the newest release
    /// (nothing when `None`), and installs as `install` says. The binary
    /// under test is its global installation when `owned` is set.
    fn new(latest: Option<&str>, install: Install, owned: bool) -> TestResult<Self> {
        let root = tempfile::tempdir()?;
        let base = root.path().canonicalize()?;
        let bin = base.join("bin");
        let global = base.join("global");
        let home = base.join("home");
        let installed = base.join("installed");
        std::fs::create_dir_all(&bin)?;
        std::fs::create_dir_all(&global)?;
        std::fs::create_dir_all(&home)?;
        if owned {
            let launcher = global.join("agentty/node_modules/.bin_real");
            std::fs::create_dir_all(&launcher)?;
            std::os::unix::fs::symlink(cargo_bin("agentty"), launcher.join("agentty"))?;
        }
        let view = match latest {
            Some(latest) => format!("printf '\"%s\"' '{latest}'"),
            None => "exit 1".to_string(),
        };
        let install = match install {
            Install::Succeeds => format!(": > '{}'", installed.display()),
            Install::Fails => "printf 'registry unreachable\\n' >&2; exit 1".to_string(),
        };
        let npm = format!(
            "#!/bin/sh\ncase \"$1\" in\n  view) {view} ;;\n  root) printf '%s' '{}' ;;\n  i) \
             {install} ;;\n  *) exit 1 ;;\nesac\n",
            global.display()
        );
        for (name, script) in [
            ("npm", npm.as_str()),
            ("bun", "#!/bin/sh\nexit 1\n"),
            ("pnpm", "#!/bin/sh\nexit 1\n"),
        ] {
            let path = bin.join(name);
            std::fs::write(&path, script)?;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
        }

        Ok(Self {
            bin,
            home,
            installed,
            _root: root,
        })
    }

    /// Runs `agentty self update`.
    async fn update(&self) -> TestResult<Output> {
        let output = tokio::process::Command::new(cargo_bin("agentty"))
            .args(["self", "update"])
            .env("HOME", &self.home)
            .env("XDG_CONFIG_HOME", self.home.join(".config"))
            .env("PATH", &self.bin)
            .kill_on_drop(true)
            .output()
            .await?;

        Ok(output)
    }

    /// Returns whether the fake `npm` installed a release.
    fn installed(&self) -> bool {
        Path::new(&self.installed).exists()
    }
}

/// Returns the text of one output stream.
fn text(stream: &[u8]) -> String {
    String::from_utf8_lossy(stream).into_owned()
}

#[tokio::test]
/// A newer release is installed through the package manager that owns the
/// binary, and both versions are printed.
async fn updates_through_the_package_manager_that_installed_it() -> TestResult {
    // Arrange
    let fixture = Fixture::new(Some(NEWER), Install::Succeeds, true)?;

    // Act
    let output = fixture.update().await?;

    // Assert
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    assert_eq!(
        text(&output.stdout),
        format!(
            "Updating Agentty from v{CURRENT} to v{NEWER}...\nUpdated Agentty from v{CURRENT} to \
             v{NEWER}. Restart Agentty to use it.\n"
        )
    );
    assert!(fixture.installed());

    Ok(())
}

#[tokio::test]
/// The latest release installs nothing and exits 0.
async fn reports_the_latest_release_without_installing() -> TestResult {
    // Arrange
    let fixture = Fixture::new(Some(CURRENT), Install::Succeeds, true)?;

    // Act
    let output = fixture.update().await?;

    // Assert
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    assert_eq!(
        text(&output.stdout),
        format!("Agentty v{CURRENT} is already the latest version.\n")
    );
    assert!(!fixture.installed());

    Ok(())
}

#[tokio::test]
/// An installation no installer owns exits 3 and installs nothing.
async fn leaves_an_installation_it_cannot_update() -> TestResult {
    // Arrange
    let fixture = Fixture::new(Some(NEWER), Install::Succeeds, false)?;

    // Act
    let output = fixture.update().await?;

    // Assert
    assert_eq!(output.status.code(), Some(3), "{}", text(&output.stderr));
    assert!(
        text(&output.stderr).contains("update it manually with the method that installed it"),
        "{}",
        text(&output.stderr)
    );
    assert!(!fixture.installed());

    Ok(())
}

#[tokio::test]
/// An installer that fails exits 4 and shows its reason.
async fn reports_an_installer_that_failed() -> TestResult {
    // Arrange
    let fixture = Fixture::new(Some(NEWER), Install::Fails, true)?;

    // Act
    let output = fixture.update().await?;

    // Assert
    assert_eq!(output.status.code(), Some(4), "{}", text(&output.stderr));
    assert!(
        text(&output.stderr).contains("registry unreachable"),
        "{}",
        text(&output.stderr)
    );
    assert!(!text(&output.stdout).contains("Updated Agentty"));

    Ok(())
}

#[tokio::test]
/// A latest release that cannot be looked up exits 1.
async fn reports_a_latest_release_that_cannot_be_looked_up() -> TestResult {
    // Arrange
    let fixture = Fixture::new(None, Install::Succeeds, true)?;

    // Act
    let output = fixture.update().await?;

    // Assert
    assert_eq!(output.status.code(), Some(1), "{}", text(&output.stdout));
    assert!(
        text(&output.stderr).starts_with("Could not look up the latest Agentty version: "),
        "{}",
        text(&output.stderr)
    );
    assert!(!fixture.installed());

    Ok(())
}
