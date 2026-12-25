//! The input list of the Native Harness Sandbox workflow must name exactly the
//! workspace crates that `ag-harness` builds from, plus `ag-agent`, which
//! owns Agentty's sandbox grants, so a pull request that changes one of them
//! still qualifies the macOS launcher and those grants.

use std::collections::BTreeSet;
use std::error::Error;
use std::path::Path;

use serde_yaml_ng::Value as Yaml;

use crate::support::workspace_crate;

const ROOT_PACKAGE: &str = "ag-harness";
/// Crate whose sandbox grant suite the workflow also runs; its other
/// dependencies are left to the daily run.
const GRANT_CRATE: &str = "crates/ag-agent";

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
        .chain(std::iter::once(format!("{GRANT_CRATE}/**")))
        .collect::<BTreeSet<_>>();

    // Assert
    assert_eq!(
        input_crates, built_crates,
        "`.github/workflows/harness-sandbox.yml` must list every workspace crate `ag-harness` \
         builds from and `ag-agent`, and no others"
    );

    Ok(())
}
