//! The notice that development of the app has ended, for the terminal UI and
//! `agentty --help`.

/// The notice with the address of the Agentty repository.
pub const NOTICE: &str =
    "Agentty app development has ended: https://github.com/agentty-xyz/agentty";

/// The notice for a terminal too narrow for [`NOTICE`].
pub(crate) const SHORT_NOTICE: &str = "Agentty app development has ended";
