//! Host isolation and freshness-hash redaction shared by every recorded
//! scenario: the e2e `FeatureTest` runs and the marketing recordings.

use testty::feature::Redaction;

/// Harness provider variables every recorded run starts with: keys and
/// endpoints blank, and the local model server on a port nothing listens
/// on. A scenario serving a provider sets its variables again.
pub(crate) const HARNESS_PROVIDER_ENV: [(&str, &str); 26] = [
    ("ANTHROPIC_API_KEY", ""),
    ("ANTHROPIC_BASE_URL", ""),
    ("DASHSCOPE_API_KEY", ""),
    ("DASHSCOPE_BASE_URL", ""),
    ("DEEPSEEK_API_KEY", ""),
    ("DEEPSEEK_BASE_URL", ""),
    ("GEMINI_API_KEY", ""),
    ("GEMINI_BASE_URL", ""),
    ("KIMI_API_KEY", ""),
    ("KIMI_BASE_URL", ""),
    ("MINIMAX_API_KEY", ""),
    ("MINIMAX_BASE_URL", ""),
    ("MODEL_API_BASE_URL", ""),
    ("MODEL_API_KEY", ""),
    ("OPENAI_API_KEY", ""),
    ("OPENAI_BASE_URL", ""),
    ("OPENAI_COMPATIBLE_API_KEY", ""),
    ("OPENAI_COMPATIBLE_BASE_URL", "http://127.0.0.1:9/v1"),
    ("OPENAI_COMPATIBLE_CONTEXT_WINDOW", ""),
    ("OPENAI_COMPATIBLE_MAX_OUTPUT_TOKENS", ""),
    ("OPENAI_COMPATIBLE_MODEL", ""),
    ("OPENAI_COMPATIBLE_REPORTED_COST", ""),
    ("TOKENHUB_API_KEY", ""),
    ("TOKENHUB_BASE_URL", ""),
    ("ZAI_API_KEY", ""),
    ("ZAI_BASE_URL", ""),
];

/// Host variables every recorded run starts with. The host's system Git
/// configuration can name a credential helper, such as the macOS keychain
/// one, that the temporary `HOME` cannot reach; skipping it keeps a scenario
/// from asking the host to store a fixture remote's credentials. A user's
/// `GH_HOST` names another host, which the `gh` stand-ins refuse to run
/// with: Agentty names the remote's host for every call itself.
pub(crate) const HOST_ENV: [(&str, &str); 2] = [
    ("GH_HOST", "hijacked.example"),
    ("GIT_CONFIG_NOSYSTEM", "1"),
];

/// Environment flag that pins the status-bar version during recorded runs.
pub(crate) const PINNED_DISPLAY_VERSION_ENV_VAR: &str = "AGENTTY_E2E_PIN_DISPLAY_VERSION";

/// Prefix agentty prints in front of a session's generated worktree hash.
///
/// Mirrors `agentty::app::session::SESSION_BRANCH_PREFIX`, which is private to
/// the binary crate and therefore not importable from integration targets.
/// The footer bar shows it twice per session frame: once inside the worktree
/// path (`…/wt/4175e5af`) and once as the branch label (`wt/4175e5af`).
pub(crate) const SESSION_WORKTREE_PREFIX: &str = "wt/";

/// Placeholder substituted for a session's worktree hash while hashing frames.
pub(crate) const SESSION_WORKTREE_PLACEHOLDER: &str = "<session>";

/// Longest run of session-UUID hex digits agentty can paint after `wt/`.
///
/// Mirrors the `session_id[..8]` truncation in `session_folder` and
/// `session_branch`. The UUID is generated per session, so those digits differ
/// on every run and must be redacted out of the freshness hash. Fewer than
/// eight reach the frame when the footer path runs past the right edge, which
/// is why the rule matches short runs too.
const SESSION_WORKTREE_MAX_HEX_LEN: usize = 8;

/// Return the redaction that hides a session's generated worktree hash.
///
/// Every recorded run applies it, because any frame showing a live session
/// carries a worktree name derived from a fresh UUID.
pub(crate) fn session_worktree_redaction() -> Redaction {
    Redaction::hex_after(
        SESSION_WORKTREE_PREFIX,
        SESSION_WORKTREE_MAX_HEX_LEN,
        SESSION_WORKTREE_PLACEHOLDER,
    )
}
