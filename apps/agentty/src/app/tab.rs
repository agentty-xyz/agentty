//! List-view tab definitions and state management.

/// Describes whether a tab is global or tied to the active project.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TabScope {
    /// Tab is available without an active project.
    Global,
    /// Tab displays data belonging to the active project.
    Project,
}

/// Available top-level tabs in list mode.
///
/// The derived `Default` selects `Tab::Projects` so newly initialized
/// navigation state starts on the projects tab.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Tab {
    /// Project selection and management.
    #[default]
    Projects,
    /// Sessions belonging to the active project.
    Sessions,
    /// Settings for the active project.
    Settings,
}

impl Tab {
    /// Every tab in the order they are rendered.
    pub const ALL: [Self; 3] = [Self::Projects, Self::Sessions, Self::Settings];

    /// Returns the tab's name: its persisted value and its header label.
    pub fn title(self) -> &'static str {
        match self {
            Tab::Projects => "Projects",
            Tab::Sessions => "Sessions",
            Tab::Settings => "Settings",
        }
    }

    /// Returns the stable persisted value used for startup restoration.
    pub(crate) fn as_str(self) -> &'static str {
        self.title()
    }

    /// Parses one persisted tab value.
    pub(crate) fn from_str(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|tab| tab.as_str() == value)
    }

    /// Returns whether the tab is global or tied to the active project.
    #[must_use]
    pub fn scope(self) -> TabScope {
        match self {
            Tab::Projects => TabScope::Global,
            Tab::Sessions | Tab::Settings => TabScope::Project,
        }
    }
}

/// Manages selection state for top-level tabs.
///
/// The derived `Default` initializes `current` to `Tab::default()`, which
/// selects `Tab::Projects` on a freshly constructed manager.
#[derive(Default)]
pub struct TabManager {
    current: Tab,
}

impl TabManager {
    /// Builds a manager with an explicit starting tab.
    #[must_use]
    pub fn new(current: Tab) -> Self {
        Self { current }
    }

    /// Returns the currently selected tab.
    #[must_use]
    pub fn current(&self) -> Tab {
        self.current
    }

    /// Cycles selection to the next tab.
    pub fn next(&mut self) {
        self.current = self.offset_tab(1);
    }

    /// Cycles selection to the previous tab.
    pub fn previous(&mut self) {
        self.current = self.offset_tab(Tab::ALL.len() - 1);
    }

    /// Sets the currently selected tab.
    pub fn set(&mut self, tab: Tab) {
        self.current = tab;
    }

    /// Returns the tab `offset` places after the current one, wrapping around.
    fn offset_tab(&self, offset: usize) -> Tab {
        let current_index = Tab::ALL
            .iter()
            .position(|tab| *tab == self.current)
            .unwrap_or_default();

        Tab::ALL[(current_index + offset) % Tab::ALL.len()]
    }
}

#[cfg(test)]
#[path = "tab_test.rs"]
mod tests;
