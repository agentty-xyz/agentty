//! Trajectory page tests: loading a session's turns through the session
//! runtime factory, a failed read, drawing the page, and closing it.

use std::sync::Arc;
use std::time::UNIX_EPOCH;

use ag_contracts::{
    AgentError, MockSessionTranscriptClient, TranscriptItem, TranscriptTurn, TranscriptTurnStatus,
};
use ag_session::SessionId;

use crate::app::service::MockSessionRunFactory;
use crate::app::trajectory::TranscriptLoad;
use crate::app::{App, AppEvent};
use crate::presentation::app_mode::{AppMode, ConfirmationViewMode};
use crate::ui::style::ColorSupport;

/// Returns a test app titled session `sess` whose transcript reads return
/// `transcript`.
async fn app_with_transcript(
    transcript: Result<Vec<TranscriptTurn>, String>,
) -> (App, tempfile::TempDir) {
    let (mut app, directory) = crate::test_support::new_test_app().await;
    app.sessions.state_mut().replace_sessions(vec![
        crate::test_support::SessionFixtureBuilder::new()
            .id("sess")
            .title(Some("Add notes".into()))
            .build(),
    ]);
    let mut factory = MockSessionRunFactory::new();
    factory.expect_session_transcripts().returning(move || {
        let transcript = transcript.clone();
        let mut client = MockSessionTranscriptClient::new();
        client.expect_load().returning(move |session_id| {
            assert_eq!(session_id, "sess");
            let transcript = transcript.clone().map_err(AgentError::Runtime);

            Box::pin(async move { transcript })
        });

        Arc::new(client)
    });
    app.services.set_session_run_factory(Arc::new(factory));

    (app, directory)
}

/// Opens the trajectory page and applies the completion of its background
/// read, returning the page drawn before the read was applied.
async fn open_and_load(app: &mut App) -> String {
    app.open_trajectory(view());
    let loading = render(app);
    loop {
        let event = app.next_app_event().await.expect("app event");
        let is_transcript = matches!(event, AppEvent::SessionTranscriptLoaded(_));
        app.apply_single_app_event(event).await;
        if is_transcript {
            return loading;
        }
    }
}

/// Returns the session view the page restores.
fn view() -> ConfirmationViewMode {
    ConfirmationViewMode {
        scroll_offset: Some(3),
        session_id: SessionId::from("sess"),
    }
}

#[tokio::test]
async fn opening_loads_the_session_turns_and_draws_the_page() {
    // Arrange
    let turn = TranscriptTurn {
        failure: None,
        finished_at: UNIX_EPOCH,
        index: 0,
        input: vec!["Create notes".to_string()],
        instructions: None,
        items: vec![TranscriptItem::Output("Created notes.".to_string())],
        started_at: UNIX_EPOCH,
        status: TranscriptTurnStatus::Completed,
        usage: None,
    };
    let (mut app, _directory) = app_with_transcript(Ok(vec![turn])).await;

    // Act
    let loading = open_and_load(&mut app).await;
    let page = render(&app);
    app.close_trajectory();

    // Assert
    assert!(loading.contains("Reading the trajectory…"), "{loading}");
    assert!(page.contains("Trajectory  Add notes"), "{page}");
    assert!(page.contains("Create notes"), "{page}");
    assert!(page.contains("Created notes."), "{page}");
    assert!(matches!(
        &app.mode,
        AppMode::View { session_id, scroll_offset: Some(3) } if session_id == "sess"
    ));
}

#[tokio::test]
async fn a_failed_read_opens_the_page_with_the_reason() {
    // Arrange
    let (mut app, _directory) = app_with_transcript(Err("database is locked".to_string())).await;

    // Act
    open_and_load(&mut app).await;
    let page = render(&app);

    // Assert
    assert!(
        page.contains("Could not read the trajectory: database is"),
        "{page}"
    );
    assert!(page.contains("│locked"), "{page}");
}

#[tokio::test]
async fn closing_the_page_leaves_any_other_mode_alone() {
    // Arrange
    let (mut app, _directory) = crate::test_support::new_test_app().await;
    app.mode = AppMode::List;

    // Act
    app.close_trajectory();
    app.apply_trajectory_loaded(TranscriptLoad {
        load_id: 1,
        result: Ok(Vec::new()),
    });

    // Assert
    assert!(matches!(app.mode, AppMode::List));
}

/// Draws `app` through the production renderer and returns its text.
fn render(app: &App) -> String {
    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 30)).expect("terminal");
    let cache = crate::ui::RenderCacheStore::default();
    let mut project_table = ratatui::widgets::TableState::default();
    let mut session_table = ratatui::widgets::TableState::default();
    terminal
        .draw(|frame| {
            crate::ui::render_app(
                &app.view_snapshot(),
                frame,
                ColorSupport::Enabled,
                &mut project_table,
                &cache,
                &mut session_table,
            );
        })
        .expect("render");

    terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(ratatui::buffer::Cell::symbol)
        .collect()
}
