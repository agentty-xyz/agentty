//! Unit tests for the marketing recording staleness verdict and the shared
//! recording script.

use std::path::Path;

use testty::vhs::VhsTapeSettings;

use super::staleness;
use crate::clock::{PINNED_CLOCK_ENV_VAR, PINNED_CLOCK_UNIX_SECONDS};
use crate::marketing::Asset;

#[test]
fn asset_names_select_their_gif_and_sidecar() {
    // Arrange
    let expected = [
        ("demo", "static/demo/demo.gif", "static/demo/.demo.hash"),
        (
            "sessions",
            "static/features/sessions.gif",
            "static/features/.sessions.hash",
        ),
        (
            "tab_tour",
            "static/features/tab_tour.gif",
            "static/features/.tab_tour.hash",
        ),
    ];

    for (asset, (name, gif, hash)) in Asset::ALL.into_iter().zip(expected) {
        // Act
        let gif_path = asset.gif_path();
        let hash_path = asset.hash_path();

        // Assert
        assert_eq!(asset.name(), name);
        assert!(gif_path.ends_with(gif), "{}", gif_path.display());
        assert!(hash_path.ends_with(hash), "{}", hash_path.display());
    }
}

#[test]
fn feature_assets_record_on_the_feature_test_canvas() {
    // Arrange
    let expected = VhsTapeSettings::feature_demo();

    for asset in [Asset::Sessions, Asset::TabTour] {
        // Act
        let canvas = asset.canvas();

        // Assert
        assert_eq!(
            (
                canvas.font_size,
                canvas.framerate,
                canvas.height,
                canvas.padding,
                canvas.theme.name,
                canvas.width,
            ),
            (
                expected.font_size,
                expected.framerate,
                expected.height,
                expected.padding,
                expected.theme.as_str(),
                expected.width,
            ),
        );
    }
}

#[test]
fn demo_records_on_its_padded_dracula_canvas() {
    // Arrange
    let asset = Asset::Demo;

    // Act
    let canvas = asset.canvas();

    // Assert
    assert_eq!(
        (canvas.theme.name, canvas.theme.background),
        ("Dracula", "#1e1f29")
    );
    assert_eq!(
        (canvas.width, canvas.height, canvas.padding),
        (1600, 900, 28)
    );
}

#[tokio::test]
async fn tape_exports_the_stage_before_typing_agentty() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let stage = Asset::TabTour.stage().await?;

    // Act
    let tape = Asset::TabTour.tape(&stage);

    // Assert
    let show = tape
        .find("\nShow\n")
        .ok_or("tape never shows the terminal")?;
    let (hidden, shown) = tape.split_at(show);
    assert!(hidden.contains("/home/.agentty' "), "{hidden}");
    assert!(hidden.contains(&format!(
        "{PINNED_CLOCK_ENV_VAR}='{PINNED_CLOCK_UNIX_SECONDS}'"
    )));
    assert!(hidden.contains("OPENAI_API_KEY=''"));
    assert!(hidden.contains("/stub-bin' "), "{hidden}");
    assert!(!hidden.contains("/usr/bin"), "{hidden}");
    assert!(hidden.contains("Type \"unset NO_COLOR\""));
    assert!(hidden.contains("/home/opencloudtool'\"\n"), "{hidden}");
    assert_eq!(
        shown,
        "\nShow\n\nSleep 600ms\nType \"agentty\"\nSleep 400ms\nEnter\nSleep 2000ms\nTab\nSleep \
         2000ms\nTab\nSleep 2000ms\nTab\nSleep 2000ms\n\nHide\nType \"q\"\nSleep 1s\n"
    );

    Ok(())
}

#[tokio::test]
async fn demo_tape_types_both_session_prompts() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let stage = Asset::Demo.stage().await?;

    // Act
    let tape = Asset::Demo.tape(&stage);

    // Assert
    assert!(tape.contains("Type \"Add pagination to the users list endpoint\"\n"));
    assert!(tape.contains("Type \"Explain how agentty's session commits work\"\n"));
    assert_eq!(tape.matches("Type \"/model\"\n").count(), 2);
    assert_eq!(tape.matches("\nDown\n").count(), 4);

    Ok(())
}

/// Writes `gif` bytes and an optional sidecar into `directory` and returns
/// both paths.
fn write_recording(
    directory: &Path,
    gif: &[u8],
    sidecar: Option<&str>,
) -> std::io::Result<(std::path::PathBuf, std::path::PathBuf)> {
    let gif_path = directory.join("sessions.gif");
    let hash_path = directory.join(".sessions.hash");
    std::fs::write(&gif_path, gif)?;
    if let Some(sidecar) = sidecar {
        std::fs::write(&hash_path, sidecar)?;
    }

    Ok((gif_path, hash_path))
}

#[test]
fn matching_sidecar_and_nonempty_gif_are_fresh() -> std::io::Result<()> {
    // Arrange
    let directory = tempfile::tempdir()?;
    let (gif_path, hash_path) = write_recording(directory.path(), b"GIF89a", Some("42\n"))?;

    // Act
    let verdict = staleness(Asset::Sessions, 42, &gif_path, &hash_path);

    // Assert
    assert_eq!(verdict, None);

    Ok(())
}

#[test]
fn moved_hash_names_both_hashes_and_the_refresh_command() -> std::io::Result<()> {
    // Arrange
    let directory = tempfile::tempdir()?;
    let (gif_path, hash_path) = write_recording(directory.path(), b"GIF89a", Some("41\n"))?;

    // Act
    let verdict = staleness(Asset::Sessions, 42, &gif_path, &hash_path).unwrap_or_default();

    // Assert
    assert!(verdict.starts_with("Marketing GIF is stale for sessions: "));
    assert!(verdict.contains("current hash 42, committed hash 41"));
    assert!(verdict.contains(
        "`AGENTTY_MARKETING_ASSETS='sessions' prek run e2e-container --all-files --hook-stage \
         manual`"
    ));

    Ok(())
}

#[test]
fn empty_gif_is_stale_even_with_a_matching_sidecar() -> std::io::Result<()> {
    // Arrange
    let directory = tempfile::tempdir()?;
    let (gif_path, hash_path) = write_recording(directory.path(), b"", Some("42\n"))?;

    // Act
    let verdict = staleness(Asset::Sessions, 42, &gif_path, &hash_path).unwrap_or_default();

    // Assert
    assert!(verdict.contains("sessions.gif is missing or empty"));

    Ok(())
}

#[test]
fn missing_sidecar_is_stale() -> std::io::Result<()> {
    // Arrange
    let directory = tempfile::tempdir()?;
    let (gif_path, hash_path) = write_recording(directory.path(), b"GIF89a", None)?;

    // Act
    let verdict = staleness(Asset::Sessions, 42, &gif_path, &hash_path).unwrap_or_default();

    // Assert
    assert!(verdict.contains("current hash 42, but cannot read"));

    Ok(())
}

#[test]
fn unparsable_sidecar_is_stale() -> std::io::Result<()> {
    // Arrange
    let directory = tempfile::tempdir()?;
    let (gif_path, hash_path) = write_recording(directory.path(), b"GIF89a", Some("stale"))?;

    // Act
    let verdict = staleness(Asset::Sessions, 42, &gif_path, &hash_path).unwrap_or_default();

    // Assert
    assert!(verdict.contains("current hash 42, but cannot parse"));

    Ok(())
}
