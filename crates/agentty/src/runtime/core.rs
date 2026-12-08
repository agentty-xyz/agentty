//! Runtime event loop and terminal rendering orchestration.

use std::future::Future;
use std::io;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crossterm::style::Colored;
use ratatui::Terminal;
use ratatui::backend::{Backend, ClearType, CrosstermBackend};
use tokio::sync::mpsc;

use crate::app::{App, AppError, spawn};
use crate::infra::clock::{self, Clock};
use crate::infra::process_restart::Exit;
use crate::runtime::latency::CycleTiming;
use crate::runtime::screen_selection::ScreenAction;
use crate::runtime::synchronized_writer::{FrameHold, SynchronizedWriter};
use crate::runtime::{FRAME_INTERVAL, PresentationState, event, mode, terminal};
use crate::ui::style;

/// Fallback redraw cadence for visible spinner and timer UI when no new
/// events arrive.
const FORCED_REDRAW_INTERVAL: Duration = Duration::from_millis(200);
/// Fallback redraw cadence for visible smooth animations, such as the nerpa
/// greeting.
///
/// Half of [`FRAME_INTERVAL`], so every frame tick qualifies despite timer
/// jitter while bursts of other loop wake-ups stay bounded.
const ANIMATION_REDRAW_INTERVAL: Duration = match FRAME_INTERVAL.checked_div(2) {
    Some(interval) => interval,
    None => FRAME_INTERVAL,
};
const SECONDS_PER_MINUTE: i64 = 60;
/// Concrete terminal type used by the production runtime entry point. Each
/// frame reaches standard output as one synchronized update.
pub(crate) type TuiTerminal = Terminal<CrosstermBackend<SynchronizedWriter<io::Stdout>>>;

/// Converts a backend-specific error into `io::Error`.
///
/// This enables generic functions to use `?` with `Terminal` methods that
/// return `Result<_, B::Error>` for any backend, including `TestBackend`
/// whose error type is `Infallible`.
pub(crate) fn backend_err<E: std::error::Error + Send + Sync + 'static>(error: E) -> io::Error {
    io::Error::other(error)
}

/// Event-loop continuation outcome after processing one input/tick cycle.
pub(crate) enum EventResult {
    /// Continue running the runtime loop.
    Continue,
    /// Exit the runtime loop and terminate the TUI session.
    Quit,
}

/// Owns the blocking terminal-reader thread and its shutdown signal.
struct EventReaderTask {
    join_handle: std::thread::JoinHandle<()>,
    shutdown: Arc<AtomicBool>,
}

impl EventReaderTask {
    /// Starts the production terminal reader for `event_tx`.
    fn spawn(event_tx: mpsc::UnboundedSender<io::Result<crossterm::event::Event>>) -> Self {
        let shutdown = Arc::new(AtomicBool::new(false));
        let join_handle = event::spawn_event_reader(event_tx, Arc::clone(&shutdown));

        Self {
            join_handle,
            shutdown,
        }
    }

    /// Requests reader shutdown and waits for the blocking thread to finish.
    async fn shutdown(self) -> io::Result<()> {
        self.shutdown.store(true, Ordering::Relaxed);
        let join_result = spawn::spawn_blocking_detached(move || self.join_handle.join()).await;

        Self::map_join_result(join_result)
    }

    /// Maps the blocking join task and reader thread outcomes into one runtime
    /// error surface.
    fn map_join_result(
        join_result: Result<std::thread::Result<()>, tokio::task::JoinError>,
    ) -> io::Result<()> {
        let reader_result = join_result.map_err(|error| {
            io::Error::other(format!("failed to join event reader task: {error}"))
        })?;

        reader_result.map_err(|_| io::Error::other("terminal event reader panicked"))
    }
}

/// Runs the TUI event/render loop until the user exits, and returns how the
/// process ends: [`Exit::Restart`] when the user confirmed a restart into the
/// installed update.
///
/// Background work settles before this returns, and the terminal is
/// restored when it returns.
///
/// # Errors
/// Returns [`AppError::TerminalSetup`] if the terminal cannot be prepared,
/// or [`AppError::Terminal`] if rendering, event processing, or cleanup
/// fails afterward.
pub async fn run(app: &mut App) -> Result<Exit, AppError> {
    let terminal_guard = terminal::TerminalGuard::new();
    let frame_hold = FrameHold::default();
    let mut terminal = terminal::setup_terminal(&terminal_guard, frame_hold.clone())
        .map_err(AppError::TerminalSetup)?;

    // Spawn a dedicated thread for crossterm event reading so the main async
    // loop can yield to tokio between iterations.
    let (event_tx, mut event_rx) = mpsc::unbounded_channel();
    let event_reader_task = EventReaderTask::spawn(event_tx);

    let mut tick = tokio::time::interval(FRAME_INTERVAL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let run_result = run_main_loop(app, &mut terminal, frame_hold, &mut event_rx, &mut tick).await;
    let reader_shutdown_result = event_reader_task.shutdown().await;
    app.wait_for_background_cleanup_tasks().await;
    let cursor_result = terminal.show_cursor().map_err(backend_err);

    run_result
        .and(reader_shutdown_result)
        .and(cursor_result)
        .map_err(AppError::Terminal)?;

    Ok(exit_for(app))
}

/// Returns how the process ends after the loop of `app` stopped.
fn exit_for(app: &App) -> Exit {
    if app.is_restart_requested() {
        Exit::Restart
    } else {
        Exit::SUCCESS
    }
}

/// Runs the TUI event/render loop with an externally provided backend and
/// event channel.
///
/// Tests use this to drive the full runtime with a `TestBackend` and injected
/// `crossterm::event::Event` values, bypassing terminal setup and the
/// background event-reader thread.
///
/// # Errors
/// Returns an error if rendering or event processing fails.
pub async fn run_with_backend<B: Backend>(
    app: &mut App,
    terminal: &mut Terminal<B>,
    event_rx: &mut mpsc::UnboundedReceiver<crossterm::event::Event>,
) -> io::Result<Exit>
where
    B::Error: std::error::Error + Send + Sync + 'static,
{
    let mut tick = tokio::time::interval(FRAME_INTERVAL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let run_result = run_main_loop(app, terminal, FrameHold::default(), event_rx, &mut tick).await;
    app.wait_for_background_cleanup_tasks().await;
    run_result?;

    Ok(exit_for(app))
}

/// Drives the main render/event loop until quit or error.
///
/// Reads the runtime clock from `app.services.clock()` so render-throttle
/// timing is sourced through the same `Clock` trait used by session refresh
/// logic, keeping `runtime` free of direct `Instant::now()` calls.
///
/// `frame_hold` is shared with the terminal's writer, if it has one, so each
/// frame reaches the terminal as one synchronized update.
async fn run_main_loop<B: Backend, Message: event::TerminalEventMessage>(
    app: &mut App,
    terminal: &mut Terminal<B>,
    frame_hold: FrameHold,
    event_rx: &mut mpsc::UnboundedReceiver<Message>,
    tick: &mut tokio::time::Interval,
) -> io::Result<()>
where
    B::Error: std::error::Error + Send + Sync + 'static,
{
    let _session_runtime_consumer = app.sessions.foreground_consumer();
    let clock = app.services.clock();
    let last_draw = DrawStamp::now(clock.as_ref());
    let mut main_loop_state = MainLoopState {
        app,
        clock,
        event_rx,
        frame_hold,
        last_draw,
        presentation: Rc::new(PresentationState::default()),
        terminal,
        tick,
        timing: CycleTiming::default(),
    };
    // Draw before applying queued background results so the first screen
    // appears immediately and never depends on how quickly startup work, such
    // as agent CLI version checks, finishes.
    main_loop_state.render()?;

    let run_result =
        run_until_quit(&mut main_loop_state, |state| Box::pin(state.run_cycle())).await;
    // Whatever ended the loop, the composers typed since the last periodic
    // save go to the draft writer, which the cleanup wait after the loop
    // lets finish before the process exits or restarts.
    main_loop_state.app.flush_composer_drafts();

    run_result
}

/// Clock readings captured when the latest frame was drawn.
#[derive(Clone, Copy)]
struct DrawStamp {
    instant: Instant,
    unix_millis: u128,
    wall_clock_minute: i64,
}

impl DrawStamp {
    /// Captures the injected clock's current monotonic instant, wall-clock
    /// milliseconds, and wall-clock minute.
    fn now(clock: &dyn Clock) -> Self {
        Self {
            instant: clock.now_instant(),
            unix_millis: clock::unix_timestamp_millis(clock.now_system_time()),
            wall_clock_minute: wall_clock_minute(clock::unix_timestamp_seconds(clock)),
        }
    }
}

/// Borrowed runtime state required to process one main-loop cycle.
struct MainLoopState<'a, B: Backend, Message> {
    app: &'a mut App,
    clock: Arc<dyn Clock>,
    event_rx: &'a mut mpsc::UnboundedReceiver<Message>,
    frame_hold: FrameHold,
    last_draw: DrawStamp,
    presentation: Rc<PresentationState>,
    terminal: &'a mut Terminal<B>,
    tick: &'a mut tokio::time::Interval,
    timing: CycleTiming,
}

impl<B: Backend, Message: event::TerminalEventMessage> MainLoopState<'_, B, Message>
where
    B::Error: std::error::Error + Send + Sync + 'static,
{
    /// Runs one render/event cycle and returns the continuation result.
    ///
    /// Pending app events are reduced before draw so touched sessions refresh
    /// from their live handles without a full per-frame session sweep. The open
    /// session first leaves input mode if it has been archived. The open
    /// session view then reconciles into the clarification panel when its
    /// session has reached `Status::Question`, covering cases where the live
    /// `AgentResponseReceived` projection did not flip the view. Visible `@`
    /// lookup rows then request their file descriptions so drawing never reads
    /// files. Changed composer drafts go to the background draft writer, at
    /// most once per save interval. Remote clients then hear of any change to
    /// what the session API reports from memory.
    ///
    /// The drawn frame ends the latency measurement that began when the
    /// previous cycle's wait returned, so a slow wake-up-to-frame interval is
    /// traced once, after its frame is visible.
    async fn run_cycle(&mut self) -> io::Result<EventResult> {
        let reduce_started_at = self.clock.now_instant();
        self.app.process_pending_app_events().await;
        // A restart that waited for running work fires once it ended.
        if matches!(
            mode::restart::poll(self.app, reduce_started_at).await,
            EventResult::Quit
        ) {
            return Ok(EventResult::Quit);
        }
        self.app.reconcile_terminal_session_input_mode().await;
        self.app.reconcile_open_session_question_mode().await;
        self.app.load_visible_session_usage().await;
        self.app.request_visible_at_mention_descriptions();
        self.app
            .expire_project_sync_status(self.clock.now_instant());
        self.app.save_composer_drafts();
        // Covers everything the previous cycle's events, session commands,
        // terminal input, and tick changed, as well as the reduction above.
        self.app.publish_reported_state_changes();
        self.timing.record_reduce(CycleTiming::elapsed_since(
            self.clock.as_ref(),
            reduce_started_at,
        ));
        let render_started_at = self.clock.now_instant();
        self.render()?;
        self.timing.record_render(CycleTiming::elapsed_since(
            self.clock.as_ref(),
            render_started_at,
        ));
        self.timing.report(self.clock.as_ref());

        event::process_events(
            self.app,
            Rc::clone(&self.presentation),
            self.terminal,
            self.event_rx,
            self.tick,
            &mut self.timing,
        )
        .await
    }

    /// Renders one frame as a single synchronized update.
    ///
    /// Clearing for a new page, Ratatui's resize clear, and cursor placement
    /// each flush the backend, so the frame hold keeps the update open until
    /// the frame is complete. The flush afterwards presents it, even when
    /// rendering failed partway.
    fn render(&mut self) -> io::Result<()> {
        let held_frame = self.frame_hold.hold();
        let render_result = render_frame(
            self.app,
            self.terminal,
            self.clock.as_ref(),
            &mut self.last_draw,
            self.presentation.as_ref(),
        );
        drop(held_frame);
        self.terminal.backend_mut().flush().map_err(backend_err)?;

        render_result
    }
}

/// Repeats an async runtime cycle until one cycle returns `EventResult::Quit`.
async fn run_until_quit<State, CycleFn>(state: &mut State, mut cycle: CycleFn) -> io::Result<()>
where
    CycleFn: for<'state> FnMut(
        &'state mut State,
    )
        -> Pin<Box<dyn Future<Output = io::Result<EventResult>> + 'state>>,
{
    loop {
        if matches!(cycle(state).await?, EventResult::Quit) {
            break;
        }
    }

    Ok(())
}

/// Renders one frame of the TUI application into the terminal buffer.
///
/// Idle redraws are skipped unless the app explicitly requested a fresh frame,
/// one visible spinner, timer, or animation has reached its forced redraw
/// cadence, or the
/// wall-clock minute changed so minute-granular labels such as session ages
/// stay current. Elapsed-time comparisons and the `last_draw` stamp read
/// through the injected `Clock` so test runs can virtualize the
/// render-throttle clock without mutating production timing behavior.
///
/// The mouse selection is highlighted on top of the frame. Gestures that
/// ended since the last draw were resolved against that earlier frame when
/// the button came up, and their copies and links are handed to the app
/// after this draw.
fn render_frame<B: Backend>(
    app: &mut App,
    terminal: &mut Terminal<B>,
    clock: &dyn Clock,
    last_draw: &mut DrawStamp,
    presentation: &PresentationState,
) -> io::Result<()>
where
    B::Error: std::error::Error + Send + Sync + 'static,
{
    let current_unix_millis = clock::unix_timestamp_millis(clock.now_system_time());
    let greeting_moving = app.has_visible_frame_animation()
        && presentation.greeting_moving(current_unix_millis, last_draw.unix_millis);
    let forced_redraw_due = (greeting_moving || app.has_visible_tick_driven_ui())
        && forced_redraw_elapsed(
            clock,
            last_draw.instant,
            forced_redraw_interval(greeting_moving),
        );
    let current_wall_clock_minute = wall_clock_minute(clock::unix_timestamp_seconds(clock));
    let wall_clock_minute_changed = current_wall_clock_minute != last_draw.wall_clock_minute;
    if !app.needs_redraw() && !forced_redraw_due && !wall_clock_minute_changed {
        return Ok(());
    }

    let snapshot = app.view_snapshot();
    if presentation.terminal_clear_needed(&snapshot) {
        clear_terminal_for_surface_change(terminal)?;
    }
    let color_support =
        style::ColorSupport::from_colors_disabled(Colored::ansi_color_disabled_memoized());
    let mut screen_actions = Vec::new();
    let frame_instant = clock.now_instant();
    terminal
        .draw(|frame| {
            presentation.render(&snapshot, frame, color_support, frame_instant);
            style::prepare_terminal_frame(frame.buffer_mut(), snapshot.theme, color_support);
            screen_actions = presentation.screen_selection().apply(frame.buffer_mut());
        })
        .map_err(backend_err)?;
    presentation.record_rendered_surface(&snapshot);
    app.clear_redraw();
    for screen_action in screen_actions {
        match screen_action {
            ScreenAction::Copy(text) => app.copy_screen_text(&text),
            ScreenAction::OpenLink(link) => app.open_screen_link(&link),
        }
    }
    *last_draw = DrawStamp {
        instant: clock.now_instant(),
        unix_millis: current_unix_millis,
        wall_clock_minute: current_wall_clock_minute,
    };

    Ok(())
}

/// Clears the fullscreen backend and invalidates Ratatui's previous frame.
///
/// `Terminal::clear()` snapshots the cursor through an interactive terminal
/// query. Agentty renders in the alternate fullscreen buffer, so clearing the
/// full backend directly preserves the cursor while avoiding that query. The
/// extra buffer swap resets Ratatui's previous frame and forces the following
/// draw to repaint every rendered cell.
fn clear_terminal_for_surface_change<B: Backend>(terminal: &mut Terminal<B>) -> io::Result<()>
where
    B::Error: std::error::Error + Send + Sync + 'static,
{
    terminal
        .backend_mut()
        .clear_region(ClearType::All)
        .map_err(backend_err)?;
    terminal.swap_buffers();

    Ok(())
}

/// Returns the forced redraw cadence for the visible UI: every frame tick
/// while a smooth animation is moving, otherwise the spinner/timer fallback.
///
/// The nerpa greeting moves while it surfaces, dives, or wags its tail, and
/// only when the last draw painted it. Hidden art keeps the fallback cadence.
/// The fast cadence also covers the first draw after each motion ends, so
/// the seal settles into its next pose promptly.
fn forced_redraw_interval(greeting_moving: bool) -> Duration {
    if greeting_moving {
        ANIMATION_REDRAW_INTERVAL
    } else {
        FORCED_REDRAW_INTERVAL
    }
}

/// Returns whether the injected clock has advanced past `last_draw_at` by at
/// least `interval`.
fn forced_redraw_elapsed(clock: &dyn Clock, last_draw_at: Instant, interval: Duration) -> bool {
    clock.now_instant().saturating_duration_since(last_draw_at) >= interval
}

/// Returns the whole wall-clock minute containing one Unix timestamp.
fn wall_clock_minute(unix_seconds: i64) -> i64 {
    unix_seconds.div_euclid(SECONDS_PER_MINUTE)
}

#[cfg(test)]
#[path = "core_test.rs"]
mod tests;
