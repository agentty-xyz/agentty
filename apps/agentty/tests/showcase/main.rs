//! Marketing asset generators for the README and the website.
//!
//! This target is a plain binary (`harness = false`), not a test suite. Each
//! argument names one [`marketing::Asset`] to re-record with VHS:
//!
//! - `demo`: the README and landing-page hero,
//!   `docs/site/static/demo/demo.gif`.
//! - `sessions` and `tab_tour`: the feature GIFs of the same name under
//!   `docs/site/static/features/`.
//!
//! Generation always re-records and fails when VHS is missing or produces no
//! GIF. Before recording, it replays the asset's journey in a PTY proof for
//! its freshness hash, and it writes that hash to the `.{name}.hash` sidecar
//! beside the new GIF, which the e2e suite's freshness check compares
//! against. It removes the asset's same-named PNG poster so a stale poster
//! cannot survive a new recording. Run it only through the `e2e-container`
//! hook with `AGENTTY_MARKETING_ASSETS`, as
//! `skills/refresh-feature-recordings/references/recording.md` describes;
//! never record on the bare host.

mod vhs;

#[path = "../support/clock.rs"]
mod clock;
#[path = "../support/isolation.rs"]
mod isolation;
#[path = "../support/marketing.rs"]
mod marketing;

use std::io::{self, Write};
use std::process::ExitCode;

use marketing::{Asset, MarketingResult};

/// Records every asset named on the command line.
#[tokio::main]
async fn main() -> ExitCode {
    let names = std::env::args().skip(1).collect::<Vec<_>>();
    match generate(&names).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            let _ = writeln!(io::stderr(), "Marketing asset generation failed: {error}");

            ExitCode::FAILURE
        }
    }
}

/// Validates every name and VHS before recording the assets in order.
async fn generate(names: &[String]) -> MarketingResult {
    if names.is_empty() {
        return Err(format!("Name at least one asset: {}", expected_names()).into());
    }
    let assets = names
        .iter()
        .map(|name| parse_asset(name))
        .collect::<MarketingResult<Vec<_>>>()?;
    vhs::require_installed().await?;

    for asset in assets {
        record(asset).await?;
        writeln!(io::stdout(), "Recorded {}", asset.gif_path().display())?;
    }

    Ok(())
}

/// Resolves a command-line asset name.
fn parse_asset(name: &str) -> MarketingResult<Asset> {
    Asset::ALL
        .into_iter()
        .find(|asset| asset.name() == name)
        .ok_or_else(|| format!("Unknown asset `{name}`; expected {}", expected_names()).into())
}

/// Lists the accepted names for error messages.
fn expected_names() -> String {
    Asset::ALL.map(Asset::name).join(", ")
}

/// Records `asset` and writes its freshness sidecar.
///
/// The proof runs first, so a journey that no longer completes fails before
/// VHS spends minutes on it. It runs again after the recording, and the
/// sidecar is written only when both runs captured the same screens: a
/// capture that depends on host speed would fail the e2e check at random.
async fn record(asset: Asset) -> MarketingResult {
    let (hash, _) = asset.proof().await?;
    let stage = asset.stage().await?;
    vhs::record(&asset.gif_path(), asset.canvas(), &asset.tape(&stage)).await?;
    drop(stage);
    let (repeated_hash, _) = asset.proof().await?;
    if repeated_hash != hash {
        return Err(format!(
            "The {} proof captured different screens before ({hash}) and after ({repeated_hash}) \
             the recording; settle its captures before recording again",
            asset.name()
        )
        .into());
    }
    // Trailing newline so end-of-file fixers leave the sidecar alone.
    tokio::fs::write(asset.hash_path(), format!("{hash}\n")).await?;

    Ok(())
}
