//! Contracts of the check of packages with only their own features: which
//! packages it builds and how, and when the merge queue runs it.

#![cfg(unix)]

use std::error::Error;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Output};

use regex::Regex;
use serde_yaml_ng::Value;
use tempfile::TempDir;

use crate::support::hook_catalog;

const HOOK: &str = "cargo-check-own-features";

/// Answers `cargo metadata`, runs `xtask` for cataloged `cargo run` entries,
/// and logs every other call with its feature unification. A call that names
/// the package in `FAILING_PACKAGE` fails.
const CARGO_STUB: &str = r#"#!/bin/sh
case "$1" in
metadata) cat metadata.json ;;
run)
    while [ "$1" != -- ]; do shift; done
    shift
    exec "$AGENTTY_XTASK" "$@"
    ;;
*)
    echo "${CARGO_RESOLVER_FEATURE_UNIFICATION-unset} $*" >> calls
    case " $* " in *" -p ${FAILING_PACKAGE:-none} "*) exit 101 ;; esac
    ;;
esac
"#;

struct Fixture {
    directory: TempDir,
}

impl Fixture {
    /// Creates a workspace where `app` has a development dependency on `core`,
    /// which declares a feature, while `other` stands alone. `app` has a test
    /// target and an example that Cargo builds only by name.
    fn new() -> Result<Self, Box<dyn Error>> {
        let directory = tempfile::tempdir()?;
        let root = directory.path().canonicalize()?;
        let package = |name: &str| {
            serde_json::json!({
                "id": name,
                "name": name,
                "manifest_path": root.join(name).join("Cargo.toml"),
                "dependencies": [],
                "features": {},
                "targets": [{"name": name, "kind": ["lib"], "test": true}],
            })
        };
        let mut core = package("core");
        core["features"] = serde_json::json!({"test-utils": []});
        let mut app = package("app");
        app["dependencies"] = serde_json::json!([{"name": "core", "path": root.join("core")}]);
        app["targets"] = serde_json::json!([
            {"name": "contract", "kind": ["test"], "test": true},
            {"name": "demo", "kind": ["example"], "test": false},
            {"name": "e2e", "kind": ["test"], "test": false},
        ]);
        let metadata = serde_json::json!({
            "target_directory": "target",
            "workspace_members": ["core", "app", "other"],
            "packages": [core, app, package("other"), package("outside")],
        });
        fs::write(root.join("metadata.json"), metadata.to_string())?;
        let cargo = root.join("cargo");
        fs::write(&cargo, CARGO_STUB)?;
        fs::set_permissions(cargo, fs::Permissions::from_mode(0o755))?;

        Ok(Self { directory })
    }

    /// Prepares the cataloged hook as `prek` runs it for changed `files`.
    fn hook(&self, files: &[&str]) -> Result<Command, Box<dyn Error>> {
        let mut command = Command::new("sh");
        command
            .args([
                "-c",
                &format!("{} \"$@\"", hook_catalog::entry(HOOK)?),
                "sh",
            ])
            .args(files)
            .current_dir(self.directory.path().canonicalize()?)
            .env_clear()
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", self.directory.path().display()),
            )
            .env("AGENTTY_XTASK", env!("CARGO_BIN_EXE_xtask"))
            .env("CARGO_RESOLVER_FEATURE_UNIFICATION", "workspace");
        if let Some(profile) = std::env::var_os("LLVM_PROFILE_FILE") {
            command.env("LLVM_PROFILE_FILE", profile);
        }

        Ok(command)
    }

    fn calls(&self) -> Result<Vec<String>, Box<dyn Error>> {
        Ok(fs::read_to_string(self.directory.path().join("calls"))?
            .lines()
            .map(str::to_string)
            .collect())
    }
}

/// Returns what the command reported on its standard output.
fn report(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn a_changed_package_and_its_dependents_build_alone_with_their_own_features()
-> Result<(), Box<dyn Error>> {
    // Arrange
    let fixture = Fixture::new()?;

    // Act
    let output = fixture.hook(&["core/src/lib.rs"])?.output()?;

    // Assert
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        fixture.calls()?,
        [
            "selected check -q --locked -p core --tests",
            "selected check -q --locked -p core --tests --all-features",
            "selected check -q --locked -p app --tests",
            "selected check -q --locked -p app --all-features --test e2e",
        ]
    );

    Ok(())
}

#[test]
fn a_shared_file_checks_every_member_and_a_coordinated_selection_replaces_it()
-> Result<(), Box<dyn Error>> {
    // Arrange
    let shared = Fixture::new()?;
    let coordinated = Fixture::new()?;

    // Act
    let shared_output = shared.hook(&["Cargo.lock"])?.output()?;
    let coordinated_output = coordinated
        .hook(&["Cargo.lock"])?
        .env("AGENTTY_CLIPPY_PACKAGES", "other")
        .output()?;

    // Assert
    assert!(shared_output.status.success(), "{shared_output:?}");
    assert!(
        coordinated_output.status.success(),
        "{coordinated_output:?}"
    );
    let calls = shared.calls()?;
    for package in ["core", "app", "other"] {
        assert!(calls.contains(&format!("selected check -q --locked -p {package} --tests")));
    }
    assert!(!calls.iter().any(|call| call.contains("outside")));
    assert_eq!(
        coordinated.calls()?,
        ["selected check -q --locked -p other --tests"]
    );

    Ok(())
}

#[test]
fn a_failing_package_is_named_after_the_others_were_checked() -> Result<(), Box<dyn Error>> {
    // Arrange
    let fixture = Fixture::new()?;

    // Act
    let output = fixture
        .hook(&["core/src/lib.rs"])?
        .env("FAILING_PACKAGE", "core")
        .output()?;

    // Assert
    assert!(!output.status.success());
    assert!(report(&output).contains("select: core\n"), "{output:?}");
    assert_eq!(fixture.calls()?.len(), 4);

    Ok(())
}

#[test]
fn a_run_that_selects_no_package_fails_instead_of_checking_nothing() -> Result<(), Box<dyn Error>> {
    // Arrange
    let fixture = Fixture::new()?;

    // Act
    let output = fixture.hook(&[])?.output()?;

    // Assert
    assert!(!output.status.success());
    assert!(
        report(&output).contains("No package to check"),
        "{output:?}"
    );
    assert!(!fixture.directory.path().join("calls").exists());

    Ok(())
}

#[test]
fn an_empty_selection_and_a_missing_cargo_fail_the_check() -> Result<(), Box<dyn Error>> {
    // Arrange
    let fixture = Fixture::new()?;
    let vanishing = Fixture::new()?;
    fs::write(
        vanishing.directory.path().join("cargo"),
        "#!/bin/sh\n/bin/cat metadata.json\n/bin/rm \"$0\"\n",
    )?;

    // Act
    let empty = fixture
        .hook(&["core/src/lib.rs"])?
        .env("AGENTTY_CLIPPY_PACKAGES", " ")
        .output()?;
    let missing = Command::new(env!("CARGO_BIN_EXE_xtask"))
        .args(["check-own-features", "core/src/lib.rs"])
        .current_dir(vanishing.directory.path().canonicalize()?)
        .env("PATH", vanishing.directory.path())
        .output()?;

    // Assert
    assert!(!empty.status.success());
    assert!(report(&empty).contains("must contain package names"));
    assert!(!missing.status.success());
    assert!(report(&missing).contains("Could not execute cargo"));

    Ok(())
}

/// `prek` skips a hook when no changed file matches, unless it always runs.
#[test]
fn only_a_change_to_rust_sources_or_manifests_starts_the_check() -> Result<(), Box<dyn Error>> {
    // Arrange
    let hook = hook_catalog::hook(HOOK)?;

    // Act
    let files = Regex::new(hook["files"].as_str().ok_or("files pattern")?)?;

    // Assert
    for path in [
        "Cargo.toml",
        "Cargo.lock",
        "crates/core/Cargo.toml",
        "crates/core/src/lib.rs",
    ] {
        assert!(files.is_match(path), "{path}");
    }
    for path in [
        "README.md",
        "docs/site/content/docs/usage.md",
        ".github/workflows/workspace-validation.yml",
        "design/web/theme.css",
        "crates/core/README.md",
    ] {
        assert!(!files.is_match(path), "{path}");
    }
    assert!(hook["always_run"].is_null());
    assert!(hook["pass_filenames"].is_null());

    Ok(())
}

/// A job of its own would not be a required check, so its failure would not
/// stop a merge.
#[test]
fn the_merge_queue_checks_the_candidate_in_the_required_job() -> Result<(), Box<dyn Error>> {
    // Arrange
    let workflow: Value = serde_yaml_ng::from_str(include_str!(
        "../../../.github/workflows/workspace-validation.yml"
    ))?;

    // Act
    let step = workflow["jobs"]["validate"]["steps"]
        .as_sequence()
        .ok_or("steps")?
        .iter()
        .find(|step| step["run"].as_str().is_some_and(|run| run.contains(HOOK)))
        .ok_or("no step runs the check")?;

    // Assert
    assert_eq!(
        step["if"].as_str(),
        Some("${{ github.event_name == 'merge_group' }}")
    );
    assert_eq!(
        step["run"].as_str(),
        Some("prek run cargo-check-own-features --hook-stage manual --last-commit")
    );

    Ok(())
}
