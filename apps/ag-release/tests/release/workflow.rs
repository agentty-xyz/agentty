//! `ag-release workflow` command-line contract.

use std::error::Error;
use std::path::Path;
use std::process::{Command, Output};
use std::{fs, io};

use serde_yaml_ng::Value;

use crate::support::{ag_release, committed_demo_workspace, demo_workspace, isolate_git, result};

/// Root manifest of a one-app demo workspace that installs `ag-release`
/// from Git.
const DEMO_MANIFEST: &str = r#"[workspace]
members = ["demo-app"]
resolver = "2"

[workspace.metadata.release]
installers = ["shell"]

[workspace.metadata.release.targets]
x86_64-unknown-linux-gnu = "ubuntu-22.04"

[workspace.metadata.release.apps.demo-app]

[workspace.metadata.release.workflow.tool]
git = "https://example.com/demo-org/ag-release"
rev = "0123456789abcdef0123456789abcdef01234567"
"#;

#[test]
fn workflow_writes_the_file_that_check_then_accepts_until_it_changes() -> Result<(), Box<dyn Error>>
{
    // Arrange
    let workspace = demo_workspace(DEMO_MANIFEST, &["demo-app"])?;
    let root = workspace.path();
    let path = root.join(".github/workflows/release.yml");

    // Act
    let missing = ag_release(root, &["workflow", "--check"]).output()?;
    let written = ag_release(root, &["workflow"]).output()?;
    let current = ag_release(root, &["workflow", "--check"]).output()?;
    fs::write(&path, format!("{}# edited\n", fs::read_to_string(&path)?))?;
    let edited = ag_release(root, &["workflow", "--check"]).output()?;

    // Assert
    assert_eq!(
        result(&missing),
        Err(
            "error: `.github/workflows/release.yml` is missing; run `ag-release workflow` and \
             commit the result\n"
                .to_string()
        )
    );
    let written_path = result(&written)?;
    assert_eq!(
        fs::canonicalize(written_path.trim_end())?,
        fs::canonicalize(&path)?
    );
    assert_eq!(
        result(&current),
        Ok("`.github/workflows/release.yml` is up to date\n".to_string())
    );
    assert!(!edited.status.success());
    assert!(
        String::from_utf8_lossy(&edited.stderr)
            .contains("`.github/workflows/release.yml` differs from the workflow")
    );

    Ok(())
}

#[test]
fn workflow_check_accepts_this_repository_workflow() -> io::Result<()> {
    // Act
    let checked = ag_release(
        Path::new(env!("CARGO_MANIFEST_DIR")),
        &["workflow", "--check"],
    )
    .output()?;

    // Assert
    assert_eq!(
        result(&checked),
        Ok("`.github/workflows/release.yml` is up to date\n".to_string())
    );

    Ok(())
}

#[test]
fn plan_accepts_only_a_tagged_commit_on_the_release_branch() -> Result<(), Box<dyn Error>> {
    // Arrange
    let manifest = format!(
        "{DEMO_MANIFEST}\n[workspace.metadata.release.workflow]\nrelease-branch = \"main\"\n"
    );
    let workspace = committed_demo_workspace(&manifest, &["demo-app"])?;
    let root = workspace.path();
    result(&ag_release(root, &["workflow"]).output()?)?;
    let script = release_branch_script(&root.join(".github/workflows/release.yml"))?;
    let git = |args: &[&str]| -> Result<String, Box<dyn Error>> {
        let output = isolate_git(Command::new("git").args(args).current_dir(root)).output()?;

        Ok(result(&output)?)
    };
    let check = || -> io::Result<Output> {
        isolate_git(
            Command::new("bash")
                .args(["--noprofile", "--norc", "-eo", "pipefail", "-c", &script])
                .env("RELEASE_BRANCH", "main")
                .current_dir(root),
        )
        .output()
    };
    let refused = "::error::the tagged commit is not on the release branch main\n";
    git(&[
        "commit",
        "--quiet",
        "--allow-empty",
        "--message",
        "Land more",
    ])?;
    git(&["update-ref", "refs/remotes/origin/main", "HEAD"])?;

    // Act
    let newest = check()?;
    git(&["checkout", "--quiet", "--detach", "HEAD^"])?;
    let older = check()?;
    git(&[
        "commit",
        "--quiet",
        "--allow-empty",
        "--message",
        "Stay off main",
    ])?;
    let elsewhere = check()?;
    git(&["update-ref", "-d", "refs/remotes/origin/main"])?;
    let unknown = check()?;

    // Assert
    assert_eq!(result(&newest), Ok(String::new()));
    assert_eq!(result(&older), Ok(String::new()));
    for output in [elsewhere, unknown] {
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(String::from_utf8(output.stdout)?, refused);
    }

    Ok(())
}

#[test]
fn every_publishing_job_of_this_repository_runs_in_the_release_environment()
-> Result<(), Box<dyn Error>> {
    // Arrange
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let release = read_workflow(&root.join(".github/workflows/release.yml"))?;
    let jobs = release["jobs"].as_mapping().ok_or("release jobs")?;

    // Act
    let mut called = Vec::new();
    for (id, job) in jobs {
        let id = id.as_str().ok_or("job id")?;
        if id.starts_with("publish-") {
            let path = job["uses"]
                .as_str()
                .and_then(|uses| uses.strip_prefix("$/"))
                .ok_or("a workflow of this repository")?;
            let workflow = read_workflow(&root.join(path))?;
            called.push((
                id.to_string(),
                workflow["jobs"]["publish"]["environment"].clone(),
            ));
        }
    }

    // Assert
    let environment = Value::from("release");
    assert_eq!(release["jobs"]["host"]["environment"], environment);
    assert_eq!(
        called,
        ["publish-npm", "publish-crates-io", "publish-homebrew"]
            .map(|id| (id.to_string(), environment.clone()))
    );

    Ok(())
}

/// Reads the workflow file at `path` as YAML.
fn read_workflow(path: &Path) -> Result<Value, Box<dyn Error>> {
    Ok(serde_yaml_ng::from_str(&fs::read_to_string(path)?)?)
}

/// Returns the script of the release branch check in the `plan` job of the
/// workflow at `path`.
fn release_branch_script(path: &Path) -> Result<String, Box<dyn Error>> {
    let workflow = read_workflow(path)?;
    let script = workflow["jobs"]["plan"]["steps"]
        .as_sequence()
        .into_iter()
        .flatten()
        .find(|step| step["name"] == "Check that the tagged commit is on the release branch")
        .and_then(|step| step["run"].as_str())
        .ok_or("the release branch check")?;

    Ok(script.to_string())
}
