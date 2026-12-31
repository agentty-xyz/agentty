//! The input list of the Native Harness Sandbox workflow must name exactly the
//! workspace crates that `ag-harness` builds from, so a pull request that
//! changes one of them still qualifies the macOS launcher.

use std::collections::BTreeSet;
use std::error::Error;
use std::path::Path;

use serde_yaml_ng::Value as Yaml;

use crate::support::workspace_crate;

const ROOT_PACKAGE: &str = "ag-harness";

#[test]
fn sandbox_inputs_name_every_ag_harness_workspace_crate() -> Result<(), Box<dyn Error>> {
    // Arrange
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .canonicalize()?;
    let workflow: Yaml = serde_yaml_ng::from_str(include_str!(
        "../../../.github/workflows/harness-sandbox.yml"
    ))?;
    let input_crates = workflow["jobs"]["changes"]["steps"]
        .as_sequence()
        .ok_or("steps")?
        .iter()
        .find_map(|step| step["env"]["SANDBOX_INPUTS"].as_str())
        .ok_or("sandbox inputs")?
        .lines()
        .filter(|path| path.starts_with("crates/"))
        .map(str::to_string)
        .collect::<BTreeSet<_>>();

    // Act
    let built_crates = workspace_crate::directories(&root, ROOT_PACKAGE, true)?
        .into_iter()
        .map(|directory| format!("{}/**", directory.display()))
        .collect::<BTreeSet<_>>();

    // Assert
    assert_eq!(
        input_crates, built_crates,
        "`.github/workflows/harness-sandbox.yml` must list every workspace crate `ag-harness` \
         builds from, and no others"
    );

    Ok(())
}
