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
    /// Restricts the agent as `ReadOnly` does, and asks the provider to keep
    /// the agent's own tools off the web and the network: no web search, no
    /// page fetch, no MCP server, and no command network access. Its model
    /// requests still reach the provider, and graphs it directs run nodes of
    /// their own permissions. A turn nobody watches runs in it. No selector
    /// offers it.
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

    /// Returns the mode that allows only what both `self` and `other` allow.
    ///
    /// The modes form a chain from least to most restrictive: `AutoEdit`,
    /// `ReadOnly`, `ReadOnlyOffline`. Each restricts everything the one before
    /// it does, so the intersection is the more restrictive of the two and
    /// never wider than either.
    #[must_use]
    pub fn intersect(self, other: Self) -> Self {
        if self.restriction_rank() >= other.restriction_rank() {
            self
        } else {
            other
        }
    }

    /// Returns the position of this mode in the chain of restrictions, where a
    /// higher rank allows less.
    fn restriction_rank(self) -> u8 {
        match self {
            Self::AutoEdit => 0,
            Self::ReadOnly => 1,
            Self::ReadOnlyOffline => 2,
        }
    }

    /// Returns the mode a protocol repair of a turn in this mode runs in: a
    /// repair never edits, and the repair of an offline turn stays offline.
    #[must_use]
    pub fn for_repair(self) -> Self {
        if self.is_offline() {
            self
        } else {
            Self::ReadOnly
        }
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
