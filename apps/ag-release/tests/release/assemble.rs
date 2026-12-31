//! `ag-release build` and `ag-release assemble` command-line contract,
//! exercised for real against a temporary workspace and Git repository, and
//! `build` with a `cargo` that compiles nothing.

use std::error::Error;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::Path;
use std::process::{Command, Output};

use flate2::read::GzDecoder;
use serde_json::Value;
use tempfile::tempdir;

use crate::support::{
    HOST_TARGET, ag_release, committed_demo_workspace, demo_workspace, isolate_git,
    write_executable,
};

/// Members of the demo workspace, each a released app.
const DEMO_APPS: [&str; 2] = ["demo-app", "demo-tool"];

/// Package-local `README.md` of `demo-tool`, which takes precedence over the
/// workspace root's.
const DEMO_TOOL_README: &str = "# demo-tool\n";

/// Returns the root manifest of a two-app demo workspace released for the
/// host target only, with npm packages.
fn demo_manifest() -> String {
    format!(
        r#"[workspace]
members = ["demo-app", "demo-tool"]
resolver = "2"

[workspace.metadata.release]
include = ["README.md"]
installers = ["npm"]

[workspace.metadata.release.targets]
{HOST_TARGET} = "demo-runner"

[workspace.metadata.release.apps.demo-app]
[workspace.metadata.release.apps.demo-tool]
"#
    )
}

/// Runs `ag-release` with `args` in `workspace`, building into `target_dir`.
fn run(workspace: &Path, target_dir: &Path, args: &[&str]) -> io::Result<Output> {
    isolate_git(&mut ag_release(workspace, args))
        .env("CARGO_TARGET_DIR", target_dir)
        .env("SOURCE_DATE_EPOCH", "1700000000")
        .output()
}

/// Returns the standard output of a successful run, or its standard error.
fn stdout(output: Output) -> Result<String, String> {
    let text = |bytes: Vec<u8>| String::from_utf8_lossy(&bytes).into_owned();
    if output.status.success() {
        return Ok(text(output.stdout));
    }

    Err(text(output.stderr))
}

/// Returns the path and mode of every entry in the `.tar.gz` at `path`.
fn archive_entries(path: &Path) -> io::Result<Vec<(String, u32)>> {
    let mut archive = tar::Archive::new(GzDecoder::new(File::open(path)?));

    archive
        .entries()?
        .map(|entry| {
            let entry = entry?;
            let path = String::from_utf8_lossy(&entry.path_bytes()).into_owned();

            Ok((path, entry.header().mode()?))
        })
        .collect()
}

/// Returns the contents of the entry `entry` in the `.tar.gz` at `path`.
fn archive_file(path: &Path, entry: &str) -> Result<Vec<u8>, Box<dyn Error>> {
    let mut archive = tar::Archive::new(GzDecoder::new(File::open(path)?));
    for file in archive.entries()? {
        let mut file = file?;
        if file.path_bytes().as_ref() == entry.as_bytes() {
            let mut contents = Vec::new();
            file.read_to_end(&mut contents)?;

            return Ok(contents);
        }
    }

    Err(format!("`{}` has no entry `{entry}`", path.display()).into())
}

#[test]
fn build_then_assemble_publishes_a_verified_release() -> Result<(), Box<dyn Error>> {
    // Arrange
    let workspace = committed_demo_workspace(&demo_manifest(), &DEMO_APPS)?;
    fs::write(
        workspace.path().join("demo-tool/README.md"),
        DEMO_TOOL_README,
    )?;
    let output = tempdir()?;
    let target_dir = output.path().join("target");
    let artifacts = output.path().join("artifacts");
    let out = artifacts.to_str().ok_or("UTF-8 artifacts path")?;
    let build_args = ["build", "--target", HOST_TARGET, "--out-dir", out];
    let assemble_args = ["assemble", "--tag", "v0.1.0", "--artifacts-dir", out];
    let archive = format!("demo-app-{HOST_TARGET}.tar.gz");
    let tool_archive = format!("demo-tool-{HOST_TARGET}.tar.gz");

    // Act
    let built = stdout(run(workspace.path(), &target_dir, &build_args)?);
    let assembled = stdout(run(workspace.path(), &target_dir, &assemble_args)?);
    fs::remove_file(artifacts.join(format!("{archive}.sha256")))?;
    let incomplete = stdout(run(workspace.path(), &target_dir, &assemble_args)?);

    // Assert
    assert_eq!(
        built,
        Ok(format!(
            "{out}/{archive}\n{out}/{archive}.sha256\n{out}/{tool_archive}\n{out}/{tool_archive}.\
             sha256\n"
        ))
    );
    let directory = format!("demo-app-{HOST_TARGET}");
    assert_eq!(
        archive_entries(&artifacts.join(&archive))?,
        [
            (format!("{directory}/"), 0o755),
            (format!("{directory}/README.md"), 0o644),
            (format!("{directory}/demo-app"), 0o755),
        ]
    );
    let root_readme = fs::read(workspace.path().join("README.md"))?;
    assert_eq!(
        archive_file(&artifacts.join(&archive), &format!("{directory}/README.md"))?,
        root_readme
    );
    assert_eq!(
        archive_file(
            &artifacts.join(&tool_archive),
            &format!("demo-tool-{HOST_TARGET}/README.md")
        )?,
        DEMO_TOOL_README.as_bytes()
    );
    let app_package = artifacts.join("demo-app-npm-package.tar.gz");
    let tool_package = artifacts.join("demo-tool-npm-package.tar.gz");
    assert_eq!(
        archive_file(&app_package, "package/README.md")?,
        root_readme
    );
    assert_eq!(
        archive_file(&tool_package, "package/README.md")?,
        DEMO_TOOL_README.as_bytes()
    );
    let written = [
        "demo-app-npm-package.tar.gz",
        "demo-tool-npm-package.tar.gz",
        "source.tar.gz",
        "source.tar.gz.sha256",
        "sha256.sum",
        "release-manifest.json",
    ];
    assert_eq!(
        assembled,
        Ok(written.map(|name| format!("{out}/{name}\n")).concat())
    );
    let source = archive_entries(&artifacts.join("source.tar.gz"))?;
    assert!(
        source
            .iter()
            .any(|(path, _)| path == "demo-app-0.1.0/demo-app/src/main.rs"),
        "{source:?}"
    );
    let checksums = fs::read_to_string(artifacts.join("sha256.sum"))?;
    let archive_digest = checksums
        .lines()
        .find_map(|line| line.strip_suffix(&format!("  {archive}")))
        .ok_or("archive checksum line")?;
    let manifest: Value =
        serde_json::from_slice(&fs::read(artifacts.join("release-manifest.json"))?)?;
    assert_eq!(manifest["plan"]["tag"], "v0.1.0");
    assert_eq!(manifest["sha256"][&archive], archive_digest);
    assert_eq!(
        manifest["sha256"].as_object().map(serde_json::Map::len),
        Some(checksums.lines().count())
    );
    assert_eq!(
        incomplete,
        Err(format!(
            "error: `{out}` does not hold every release archive with a matching checksum file:\n  \
             missing `{archive}.sha256`\n"
        ))
    );

    Ok(())
}

/// The workspace asks Cargo to unify features across all of its members, and
/// `demo-tool` alone selects the feature of the library both apps use.
#[test]
fn build_gives_each_app_only_the_features_it_selects() -> Result<(), Box<dyn Error>> {
    // Arrange
    let manifest = demo_manifest().replace("members = [", "members = [\"demo-lib\", ");
    let workspace = demo_workspace(&manifest, &["demo-app", "demo-lib", "demo-tool"])?;
    let root = workspace.path();
    fs::create_dir(root.join(".cargo"))?;
    fs::write(
        root.join(".cargo/config.toml"),
        "[unstable]\nfeature-unification = true\n\n[resolver]\nfeature-unification = \
         \"workspace\"\n",
    )?;
    let append = |path: &str, text: &str| {
        let path = root.join(path);
        fs::write(&path, fs::read_to_string(&path)? + text)
    };
    append("demo-lib/Cargo.toml", "\n[features]\nextra = []\n")?;
    append(
        "demo-app/Cargo.toml",
        "\n[dependencies]\ndemo-lib = { path = \"../demo-lib\" }\n",
    )?;
    append(
        "demo-tool/Cargo.toml",
        "\n[dependencies]\ndemo-lib = { path = \"../demo-lib\", features = [\"extra\"] }\n",
    )?;
    let lock = fs::read_to_string(root.join("Cargo.lock"))?;
    let locked = ["demo-app", "demo-tool"].iter().fold(lock, |lock, app| {
        let package = format!("name = \"{app}\"\nversion = \"0.1.0\"\n");
        lock.replace(
            &package,
            &format!("{package}dependencies = [\n \"demo-lib\",\n]\n"),
        )
    });
    fs::write(root.join("Cargo.lock"), locked)?;
    fs::write(
        root.join("demo-lib/src/lib.rs"),
        "pub const EXTRA: bool = cfg!(feature = \"extra\");\n",
    )?;
    for app in DEMO_APPS {
        fs::write(
            root.join(app).join("src/main.rs"),
            "fn main() { println!(\"{}\", demo_lib::EXTRA); }\n",
        )?;
    }
    let output = tempdir()?;
    let target_dir = output.path().join("target");
    let args = ["build", "--target", HOST_TARGET, "--profile", "dev"];

    // Act
    stdout(run(root, &target_dir, &args)?)?;

    // Assert
    let binaries = target_dir.join(HOST_TARGET).join("debug");
    let extra = |app: &str| -> Result<String, Box<dyn Error>> {
        Ok(stdout(Command::new(binaries.join(app)).output()?)?)
    };
    assert_eq!(extra("demo-app")?, "false\n");
    assert_eq!(extra("demo-tool")?, "true\n");

    Ok(())
}

#[test]
fn build_takes_the_readme_of_each_app_from_its_package_first() -> Result<(), Box<dyn Error>> {
    // Arrange
    let workspace = demo_workspace(&demo_manifest(), &DEMO_APPS)?;
    let root = workspace.path();
    fs::write(root.join("demo-tool/README.md"), DEMO_TOOL_README)?;
    let output = tempdir()?;
    let target_dir = output.path().join("target");
    let artifacts = output.path().join("artifacts");
    let out = artifacts.to_str().ok_or("UTF-8 artifacts path")?;
    // A `cargo` whose `build` does nothing, so nothing compiles and the
    // archives hold placeholder binaries.
    let cargo = output.path().join("cargo");
    write_executable(
        &cargo,
        &format!(
            "if [ \"$1\" = build ]; then exit 0; fi\nexec '{}' \"$@\"",
            env!("CARGO")
        ),
    )?;
    let binary_dir = target_dir.join(HOST_TARGET).join("stub");
    fs::create_dir_all(&binary_dir)?;
    for app in DEMO_APPS {
        fs::write(binary_dir.join(app), "placeholder binary")?;
    }
    let build_args = [
        "build",
        "--target",
        HOST_TARGET,
        "--profile",
        "stub",
        "--out-dir",
        out,
    ];

    // Act
    let built = ag_release(root, &build_args)
        .env("CARGO", &cargo)
        .env("CARGO_TARGET_DIR", &target_dir)
        .output()?;

    // Assert
    stdout(built)?;
    let readme = |app: &str| {
        archive_file(
            &artifacts.join(format!("{app}-{HOST_TARGET}.tar.gz")),
            &format!("{app}-{HOST_TARGET}/README.md"),
        )
    };
    assert_eq!(readme("demo-tool")?, DEMO_TOOL_README.as_bytes());
    assert_eq!(readme("demo-app")?, fs::read(root.join("README.md"))?);

    Ok(())
}
