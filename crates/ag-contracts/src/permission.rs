//! `PermissionMode` values that govern agent execution permissions.

use std::fmt;
use std::str::FromStr;

/// Supported permission mode values for agent execution workflows.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Hash)]
pub enum PermissionMode {
    /// Allows the agent to edit files automatically within its sandbox.
    #[default]
    AutoEdit,
    /// Restricts the agent to repository inspection without filesystem writes
    /// or mutating command approvals.
    ReadOnly,
    /// Restricts the agent as `ReadOnly` does, and keeps it off the web and
    /// the network: no web search, no page fetch, no MCP server, and no
    /// command network access. A turn nobody watches runs in it, so what it
    /// reads cannot send the workspace anywhere. No selector offers it.
    ReadOnlyOffline,
}

impl PermissionMode {
    /// Ordered permission-mode options shown by interactive selectors;
    /// `ReadOnlyOffline` is chosen by Agentty, never by the user.
    pub const ALL: [PermissionMode; 2] = [PermissionMode::AutoEdit, PermissionMode::ReadOnly];

    /// Returns the wire label used for persistence and provider invocation.
    pub fn label(self) -> &'static str {
        match self {
            Self::AutoEdit => "auto_edit",
            Self::ReadOnly => "read_only",
            Self::ReadOnlyOffline => "read_only_offline",
        }
    }

    /// Returns the user-facing label shown in the UI.
    pub fn display_label(self) -> &'static str {
        match self {
            Self::AutoEdit => "Auto Edit",
            Self::ReadOnly => "Read Only",
            Self::ReadOnlyOffline => "Read Only, Offline",
        }
    }

    /// Returns whether the provider must deny repository mutations.
    pub fn is_read_only(self) -> bool {
        matches!(self, Self::ReadOnly | Self::ReadOnlyOffline)
    }

    /// Returns whether the provider must keep the agent off the web and the
    /// network.
    pub fn is_offline(self) -> bool {
        self == Self::ReadOnlyOffline
    }
}

impl fmt::Display for PermissionMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.label())
    }
}

impl FromStr for PermissionMode {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "auto_edit" => Ok(PermissionMode::AutoEdit),
            "read_only" => Ok(PermissionMode::ReadOnly),
            "read_only_offline" => Ok(PermissionMode::ReadOnlyOffline),
            _ => Err(format!("Unknown permission mode: {s}")),
        }
    }
}

#[cfg(test)]
#[path = "permission_test.rs"]
mod tests;
