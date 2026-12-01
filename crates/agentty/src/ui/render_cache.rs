//! UI-owned store of render caches shared by drawing and scroll-metric paths.

use crate::ui::{component, markdown, page};

/// UI-owned cache store shared by render and scroll-metric paths.
///
/// The store keeps the concrete markdown, session-output, and diff cache
/// lifetimes together inside the UI boundary so app orchestration only needs
/// to retain one render-cache handle instead of knowing each cache type. It
/// also carries the nerpa greeting timeline, whose painted scene the runtime
/// reads after a draw.
#[derive(Default)]
pub struct RenderCacheStore {
    diff_layout: page::diff::DiffLayoutCache,
    markdown_render: markdown::MarkdownRenderCache,
    /// Surfacing and diving times of the shown session's nerpa greeting.
    /// Each draw begins a frame on it before painting.
    nerpa_timeline: component::nerpa_timeline::NerpaTimeline,
    session_document_layout: component::session_document_overlay::SessionDocumentLayoutCache,
    session_output_layout: component::session_output::SessionOutputLayoutCache,
    trajectory_inspector: page::trajectory::TrajectoryInspectorCache,
}

impl RenderCacheStore {
    /// Returns the cache for parsed diff content and rendered diff layouts.
    pub(crate) fn diff_layout_cache(&self) -> &page::diff::DiffLayoutCache {
        &self.diff_layout
    }

    /// Returns the cache for styled markdown lines.
    pub(crate) fn markdown_render_cache(&self) -> &markdown::MarkdownRenderCache {
        &self.markdown_render
    }

    /// Returns the timeline that picks the nerpa greeting scene of each draw.
    pub(crate) fn nerpa_timeline(&self) -> &component::nerpa_timeline::NerpaTimeline {
        &self.nerpa_timeline
    }

    /// Returns the cache for the session notes panel's wrapped entries.
    pub(crate) fn session_document_layout_cache(
        &self,
    ) -> &component::session_document_overlay::SessionDocumentLayoutCache {
        &self.session_document_layout
    }

    /// Returns the cache for fully assembled session-output layouts.
    pub(crate) fn session_output_layout_cache(
        &self,
    ) -> &component::session_output::SessionOutputLayoutCache {
        &self.session_output_layout
    }

    /// Returns the cache for the trajectory inspector's wrapped lines.
    pub(crate) fn trajectory_inspector_cache(&self) -> &page::trajectory::TrajectoryInspectorCache {
        &self.trajectory_inspector
    }
}

#[cfg(test)]
#[path = "render_cache_test.rs"]
mod tests;
