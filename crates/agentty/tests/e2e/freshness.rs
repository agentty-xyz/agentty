//! Freshness of the marketing recordings the `showcase` generators publish.
//!
//! Each test replays one asset's journey in a PTY proof. With
//! `TESTTY_GIF_MODE` set, as `test-agentty-e2e` sets it to `check`, the
//! proof's hash must match the committed `.{name}.hash` sidecar and the GIF
//! must be nonempty, just as a published `FeatureTest` must. The generators
//! re-record instead of a test run, so every mode fails a stale recording
//! and names the command that refreshes it.

use std::path::Path;

use crate::common;
use crate::marketing::Asset;

type E2eResult = Result<(), Box<dyn std::error::Error>>;

/// The README and landing-page demo matches its committed sidecar.
#[tokio::test]
async fn demo_recording_is_fresh() -> E2eResult {
    // Arrange
    let asset = Asset::Demo;

    // Act & Assert
    check_fresh(asset).await
}

/// The `sessions` feature GIF matches its committed sidecar.
#[tokio::test]
async fn sessions_recording_is_fresh() -> E2eResult {
    // Arrange
    let asset = Asset::Sessions;

    // Act & Assert
    check_fresh(asset).await
}

/// The `tab_tour` feature GIF matches its committed sidecar.
#[tokio::test]
async fn tab_tour_recording_is_fresh() -> E2eResult {
    // Arrange
    let asset = Asset::TabTour;

    // Act & Assert
    check_fresh(asset).await
}

/// Runs `asset`'s proof and, when a GIF mode is set, fails unless its
/// committed recording is fresh. The error appends the proof's captures, so
/// a CI failure can be compared with a local run.
async fn check_fresh(asset: Asset) -> E2eResult {
    let _test_guard = common::acquire_e2e_test_lock().await;
    let (hash, report) = asset.proof().await?;
    if common::resolve_gif_mode().is_none() {
        return Ok(());
    }

    staleness(asset, hash, &asset.gif_path(), &asset.hash_path()).map_or(Ok(()), |error| {
        Err(format!("{error}\n{}", common::capture_frames_text(&report)).into())
    })
}

/// Returns why `asset`'s committed recording is stale against the current
/// proof `hash`, or `None` when the GIF is nonempty and its sidecar records
/// that hash.
fn staleness(asset: Asset, hash: u64, gif_path: &Path, hash_path: &Path) -> Option<String> {
    let gif_present = std::fs::metadata(gif_path).is_ok_and(|metadata| metadata.len() > 0);
    let committed = std::fs::read_to_string(hash_path).map_or_else(
        |error| Err(format!("cannot read {}: {error}", hash_path.display())),
        |raw| {
            raw.trim()
                .parse::<u64>()
                .map_err(|error| format!("cannot parse {}: {error}", hash_path.display()))
        },
    );
    let problem = match committed {
        _ if !gif_present => format!("{} is missing or empty", gif_path.display()),
        Ok(committed) if committed == hash => return None,
        Ok(committed) => format!(
            "{} has current hash {hash}, committed hash {committed}",
            gif_path.display()
        ),
        Err(error) => format!("current hash {hash}, but {error}"),
    };
    let name = asset.name();

    Some(format!(
        "Marketing GIF is stale for {name}: {problem}. Re-record it with \
         `AGENTTY_MARKETING_ASSETS='{name}' prek run e2e-container --all-files --hook-stage \
         manual`, then refresh its PNG poster."
    ))
}

#[cfg(test)]
#[path = "freshness_test.rs"]
mod tests;
