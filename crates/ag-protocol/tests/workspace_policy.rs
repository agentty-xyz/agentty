//! Workspace policy contracts: the CLI and app-server backends keep their
//! policy byte for byte, and the Harness gets its own shorter policy.

use std::path::Path;

use ag_protocol::{
    ProtocolRequestProfile, ProtocolSchemaInstructionMode, prepend_harness_protocol_instructions,
    prepend_protocol_instructions, workspace_instructions,
};

/// Workspace root every snapshot renders.
const WORKSPACE_ROOT: &str = "/tmp/agentty-wt/session-1";

#[test]
/// Pins the CLI and app-server policy to snapshots taken before the Harness
/// variant existed, so that variant cannot change their prompts.
fn cli_policy_and_envelopes_match_their_golden_snapshots() {
    // Arrange
    let root = Path::new(WORKSPACE_ROOT);
    let goldens = [
        (
            "cli_workspace_policy.txt",
            workspace_instructions(root),
            include_str!("golden/cli_workspace_policy.txt"),
        ),
        (
            "cli_session_turn_envelope.txt",
            prepend_protocol_instructions(
                "PROMPT",
                ProtocolRequestProfile::SessionTurn,
                ProtocolSchemaInstructionMode::TransportSchema,
                root,
            ),
            include_str!("golden/cli_session_turn_envelope.txt"),
        ),
        (
            "cli_utility_prompt_envelope.txt",
            prepend_protocol_instructions(
                "PROMPT",
                ProtocolRequestProfile::UtilityPrompt,
                ProtocolSchemaInstructionMode::TransportSchema,
                root,
            ),
            include_str!("golden/cli_utility_prompt_envelope.txt"),
        ),
    ];

    // Act and Assert: each snapshot ends in the newline its file needs.
    for (name, rendered, golden) in goldens {
        assert_eq!(format!("{rendered}\n"), golden, "{name}");
    }
}

#[test]
/// The Harness envelope keeps the CLI envelope's response protocol and
/// prompt but swaps the workspace policy for a shorter one without the
/// workspace root.
fn harness_envelope_swaps_only_the_workspace_policy() {
    // Arrange
    let root = Path::new(WORKSPACE_ROOT);
    let profile = ProtocolRequestProfile::SessionTurn;
    let mode = ProtocolSchemaInstructionMode::TransportSchema;

    // Act
    let cli = prepend_protocol_instructions("PROMPT", profile, mode, root);
    let harness = prepend_harness_protocol_instructions("PROMPT", profile, mode);

    // Assert
    let policy = workspace_instructions(root);
    let protocol = cli.strip_prefix(&policy).unwrap_or_default();
    assert_ne!(protocol, "");
    assert!(harness.ends_with(protocol));
    assert!(harness.len() + 1_200 < cli.len(), "{}", harness.len());
    assert!(!harness.contains(WORKSPACE_ROOT));
}
