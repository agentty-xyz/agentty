//! The `Sync server image` check must build the image when any workspace crate
//! that `sync-server` builds from changes, and pass without a build otherwise.

use std::collections::BTreeSet;
use std::error::Error;
use std::path::Path;

use serde_yaml_ng::Value as Yaml;

use crate::support::workspace_crate;

#[test]
fn image_inputs_name_every_sync_server_workspace_crate() -> Result<(), Box<dyn Error>> {
    // Arrange
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .canonicalize()?;
    let workflow: Yaml =
        serde_yaml_ng::from_str(include_str!("../../../.github/workflows/presubmit.yml"))?;
    let script = workflow["jobs"]["sync-image"]["steps"]
        .as_sequence()
        .ok_or("steps")?
        .iter()
        .find(|step| step["id"].as_str() == Some("changes"))
        .and_then(|step| step["run"].as_str())
        .ok_or("decision step")?;
    let input_crates = script
        .split_whitespace()
        .filter(|word| word.starts_with("crates/") || word.starts_with("apps/"))
        .map(str::to_string)
        .collect::<BTreeSet<_>>();

    // Act
    let built_crates = workspace_crate::directories(&root, "sync-server", false)?
        .into_iter()
        .map(|directory| directory.display().to_string())
        .collect::<BTreeSet<_>>();

    // Assert
    assert_eq!(
        input_crates, built_crates,
        "the `sync-image` job of `.github/workflows/presubmit.yml` must compare every workspace \
         crate `sync-server` builds from, and no others"
    );

    Ok(())
}
