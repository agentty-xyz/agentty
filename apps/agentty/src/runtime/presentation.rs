//! Runtime-owned presentation state: render caches, table selection, mouse
//! selection, and terminal-clear tracking for frame drawing.

use std::cell::{Cell, RefCell};
use std::time::Instant;

use ratatui::Frame;
use ratatui::widgets::TableState;

use crate::app::AppViewSnapshot;
use crate::runtime::screen_selection::ScreenSelection;
use crate::ui::style::ColorSupport;
use crate::ui::{self, RenderCacheStore};

/// Runtime-owned state used to measure and render the terminal presentation.
///
/// Keeping render caches here prevents application orchestration from
/// depending on concrete UI cache implementations or their invalidation
/// details.
#[derive(Default)]
pub(crate) struct PresentationState {
    project_table_state: RefCell<TableState>,
    render_cache_store: RenderCacheStore,
    /// Base page from the last successful draw. It is compared before each
    /// draw to invalidate the terminal buffer when routing selects another
    /// page.
    rendered_surface: Cell<Option<ui::router::SurfaceKind>>,
    /// Mouse selection drawn over each frame while Agentty takes mouse
    /// reports.
    screen_selection: ScreenSelection,
    session_table_state: RefCell<TableState>,
}

impl PresentationState {
    /// Returns whether the terminal must be cleared before painting `snapshot`.
    pub(crate) fn terminal_clear_needed(&self, snapshot: &AppViewSnapshot<'_>) -> bool {
        let current_surface = ui::router::surface_kind_for_mode(snapshot.mode);

        self.rendered_surface
            .get()
            .is_some_and(|rendered_surface| rendered_surface != current_surface)
    }

    /// Records the base page painted by a successful terminal draw.
    pub(crate) fn record_rendered_surface(&self, snapshot: &AppViewSnapshot<'_>) {
        let rendered_surface = ui::router::surface_kind_for_mode(snapshot.mode);

        self.rendered_surface.set(Some(rendered_surface));
    }

    /// Renders one immutable application snapshot through the single runtime
    /// presentation boundary.
    ///
    /// `color_support` tells the UI whether the terminal renders colors, so
    /// art that relies on a second tone can adapt its glyphs.
    /// `frame_instant` is the monotonic time of the frame, which times the
    /// nerpa greeting's surfacing and dive.
    pub(crate) fn render(
        &self,
        snapshot: &AppViewSnapshot<'_>,
        frame: &mut Frame,
        color_support: ColorSupport,
        frame_instant: Instant,
    ) {
        let mut project_table_state = self.project_table_state.borrow_mut();
        let mut session_table_state = self.session_table_state.borrow_mut();
        self.render_cache_store
            .nerpa_timeline()
            .begin_frame(frame_instant);

        ui::render_app(
            snapshot,
            frame,
            color_support,
            &mut project_table_state,
            &self.render_cache_store,
            &mut session_table_state,
        );
    }

    /// Returns whether the nerpa greeting painted by the last successful draw,
    /// at `last_draw_unix_millis`, moves by `current_unix_millis`.
    pub(crate) fn greeting_moving(
        &self,
        current_unix_millis: u128,
        last_draw_unix_millis: u128,
    ) -> bool {
        self.render_cache_store
            .nerpa_timeline()
            .is_moving(current_unix_millis, last_draw_unix_millis)
    }

    /// Returns the UI cache collection shared by input metrics and rendering.
    pub(crate) fn render_cache_store(&self) -> &RenderCacheStore {
        &self.render_cache_store
    }

    /// Returns the mouse selection that input updates and drawing resolves.
    pub(crate) fn screen_selection(&self) -> &ScreenSelection {
        &self.screen_selection
    }
}
