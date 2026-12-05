//! Pure display-block assembly for the session-output panel.
//!
//! This module owns transcript classification, display ordering, and line
//! spacing. The `session_output` component owns layout caching and Ratatui
//! painting, so callers can exercise transcript projection without a frame.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::hash::{Hash, Hasher};
use std::rc::Rc;
use std::sync::Arc;

use ag_tui_text::text_util;
use ratatui::text::Line;
use rustc_hash::FxHasher;

use crate::domain::session::{QueuedMessage, Session, Status};
use crate::domain::session_message::{SessionMessage, SessionMessageKind, SessionTranscript};
use crate::domain::transient_message::{
    TransientMessage, TransientMessageAnchor, TransientMessageBody, TransientMessageSlot,
};
use crate::domain::turn_timeline::TimelineSnapshot;
use crate::ui::component::{session_output, turn_timeline};
use crate::ui::markdown::{self, render_markdown};
use crate::ui::prompt_block::{self, USER_PROMPT_PREFIX, USER_PROMPT_RIGHT_GUTTER_WIDTH};
use crate::ui::session_output_line::OutputLines;
use crate::ui::{session_format, style};

const DRAFT_PREVIEW_HEADER: &str = "## Draft Session";

const DRAFT_PREVIEW_EMPTY_NOTE: &str = "No draft messages staged yet. Use `Enter` to stage the \
                                        first draft locally, then press `s` in session view to \
                                        start the bundle.";

const DRAFT_PREVIEW_STAGED_NOTE: &str =
    "Draft messages stay local until you press `s` in session view to start the staged bundle.";

const USER_PROMPT_TAB_WIDTH: usize = 4;

/// One current rendered segment per durable message, owned by the bounded body
/// LRU. Removed messages are pruned on rebuild; content, width, theme, Markdown
/// version and live graph fingerprints invalidate individual segments.
///
/// The running turn's live timeline is cached per step: each visible step's
/// narration and thought, keyed by the turn's timeline and the step's index
/// in the turn. A step's header revision, the width, theme, and Markdown
/// version invalidate it; steps of another turn or hidden or vanished steps
/// are pruned on rebuild, and all of them go once the session shows no
/// timeline. The block of the turn's calls is a few lines and renders
/// uncached.
#[derive(Default)]
pub(crate) struct TranscriptRenderCache {
    entries: RefCell<HashMap<i64, TranscriptRenderEntry>>,
    timeline_parts: RefCell<HashMap<TimelinePart, TimelinePartEntry>>,
}

impl TranscriptRenderCache {
    /// Returns the rendered lines of timeline `part`, rendering them with
    /// `render` only when `revision` or the render inputs changed.
    fn render_timeline_part(
        &self,
        part: TimelinePart,
        revision: u64,
        input: TranscriptRenderInput<'_>,
        render: impl FnOnce() -> Vec<Line<'static>>,
    ) -> Arc<[Line<'static>]> {
        let mut hasher = FxHasher::default();
        revision.hash(&mut hasher);
        input.inner_width.hash(&mut hasher);
        style::active_theme_cache_version().hash(&mut hasher);
        input
            .markdown_render_cache
            .map_or(0, markdown::MarkdownRenderCache::version)
            .hash(&mut hasher);
        let fingerprint = hasher.finish();
        if let Some(entry) = self.timeline_parts.borrow().get(&part)
            && entry.fingerprint == fingerprint
        {
            return Arc::clone(&entry.lines);
        }
        let lines: Arc<[Line<'static>]> = render().into();
        self.timeline_parts.borrow_mut().insert(
            part,
            TimelinePartEntry {
                fingerprint,
                lines: Arc::clone(&lines),
            },
        );

        lines
    }

    /// Keeps only the cached parts of `snapshot`'s turn and its visible
    /// steps.
    fn retain_timeline(&self, snapshot: Option<&TimelineSnapshot>) {
        self.timeline_parts.borrow_mut().retain(|part, _| {
            snapshot.is_some_and(|snapshot| {
                part.turn == snapshot.id()
                    && part
                        .step
                        .checked_sub(snapshot.hidden_steps)
                        .is_some_and(|index| index < snapshot.steps.len())
            })
        });
    }

    fn retain_transcript(&self, session: &Session) {
        let positions = session.transcript.as_ref().map_or_default(|transcript| {
            transcript
                .messages()
                .iter()
                .map(|message| message.position)
                .collect::<HashSet<_>>()
        });
        self.entries
            .borrow_mut()
            .retain(|position, _| positions.contains(position));
    }

    fn render(
        &self,
        message: &SessionMessage,
        input: TranscriptRenderInput<'_>,
    ) -> Arc<OutputLines> {
        let mut hasher = FxHasher::default();
        message.kind.as_str().hash(&mut hasher);
        message.content.hash(&mut hasher);
        input.inner_width.hash(&mut hasher);
        style::active_theme_cache_version().hash(&mut hasher);
        input
            .markdown_render_cache
            .map_or(0, markdown::MarkdownRenderCache::version)
            .hash(&mut hasher);
        let fingerprint = hasher.finish();
        if let Some(entry) = self.entries.borrow().get(&message.position)
            && entry.fingerprint == fingerprint
        {
            return Arc::clone(&entry.lines);
        }
        let mut lines = OutputLines::default();
        append_transcript_message(&mut lines, message, input);
        let lines = Arc::new(lines);
        self.entries.borrow_mut().insert(
            message.position,
            TranscriptRenderEntry {
                fingerprint,
                lines: Arc::clone(&lines),
            },
        );

        lines
    }
}

struct TranscriptRenderEntry {
    fingerprint: u64,
    lines: Arc<OutputLines>,
}

/// One cached part of a live timeline: a step's narration and thought.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct TimelinePart {
    /// Index of the step in the turn, counting hidden steps.
    step: usize,
    /// Identity of the turn's timeline, whose revisions restart per turn.
    turn: u64,
}

struct TimelinePartEntry {
    fingerprint: u64,
    lines: Arc<[Line<'static>]>,
}

/// One live-timeline row of a running call, whose glyph spins and whose
/// elapsed time the output paints each frame.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct SpinnerRow {
    /// Index of the row within the output lines.
    pub(crate) line: usize,
    /// Unix milliseconds the call started running.
    pub(crate) since: u64,
}

/// Cached transcript body that excludes the dynamic session-status tail.
#[derive(Clone)]
pub(crate) struct SessionOutputBody {
    pub(crate) lines: Arc<OutputLines>,
    pub(crate) message_cache: Rc<TranscriptRenderCache>,
    pub(crate) queued_line_indices: Arc<[usize]>,
    pub(crate) queued_lines: Arc<[Line<'static>]>,
    /// Live-timeline rows of running calls.
    pub(crate) spinner_rows: Arc<[SpinnerRow]>,
    pub(crate) transient_loader_line_index: Option<usize>,
}

/// Assembles the stable transcript body without the dynamic status tail.
pub(crate) fn output_body(
    session: &Session,
    inner_width: usize,
    markdown_render_cache: Option<&markdown::MarkdownRenderCache>,
    message_cache: Option<Rc<TranscriptRenderCache>>,
) -> SessionOutputBody {
    let message_cache = message_cache.unwrap_or_default();
    message_cache.retain_transcript(session);
    message_cache.retain_timeline(session.live_timeline());
    let mut assembly = output_assembly(session, inner_width, None, markdown_render_cache);
    assembly.message_cache = Some(&message_cache);

    assembly.into_output_body(Rc::clone(&message_cache))
}

/// Dynamic rows rendered after the shared transcript body.
pub(crate) struct SessionOutputTail {
    pub(crate) active_loader_line_index: Option<usize>,
    pub(crate) lines: Vec<Line<'static>>,
    pub(crate) trim_body: bool,
}

/// Builds only the status rows; the cached transcript stays shared.
///
/// A turn that shows its live timeline names its progress in the status
/// line above the composer instead of a loader row here.
pub(crate) fn output_tail(session: &Session, active_progress: Option<&str>) -> SessionOutputTail {
    if session.live_timeline().is_some() {
        return SessionOutputTail {
            active_loader_line_index: None,
            lines: vec![Line::from("")],
            trim_body: false,
        };
    }

    session_tail_lines(
        session.status,
        active_progress,
        session.review_loading_message(),
        session.generated_turn_progress_message(),
    )
}

/// Returns whether the status owns a live or queued turn whose newest prompt
/// remains separate from completed transcript content.
pub(crate) fn status_has_active_turn(status: Status) -> bool {
    matches!(status, Status::InProgress | Status::Queued)
}

#[derive(Clone, Copy)]
enum SessionOutputBlock {
    ActiveTurn,
    CompletedTranscript,
    QueuedMessage,
    SessionTail,
    Transient(TransientMessageAnchor),
    TrailingTranscriptNotice(TrailingTranscriptNoticePlacement),
}

#[derive(Clone, Copy)]
enum TrailingTranscriptNoticePlacement {
    AfterReview,
    BeforeActiveTurn,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum SessionOutputSeparator {
    Always,
    AfterPreviousContent,
}

const SESSION_OUTPUT_BLOCK_ORDER: [SessionOutputBlock; 9] = [
    SessionOutputBlock::CompletedTranscript,
    SessionOutputBlock::TrailingTranscriptNotice(
        TrailingTranscriptNoticePlacement::BeforeActiveTurn,
    ),
    SessionOutputBlock::Transient(TransientMessageAnchor::AfterCompletedTurn),
    SessionOutputBlock::ActiveTurn,
    SessionOutputBlock::Transient(TransientMessageAnchor::AfterActiveTurn),
    SessionOutputBlock::TrailingTranscriptNotice(TrailingTranscriptNoticePlacement::AfterReview),
    SessionOutputBlock::Transient(TransientMessageAnchor::Tail),
    SessionOutputBlock::SessionTail,
    SessionOutputBlock::QueuedMessage,
];

struct SessionOutputTextSections<'a> {
    active_turn: SessionOutputTranscriptSection<'a>,
    completed_turn: SessionOutputTranscriptSection<'a>,
    trailing_notice: SessionOutputTranscriptSection<'a>,
}

enum SessionOutputTranscriptSection<'a> {
    Empty,
    Markdown(String),
    Messages(&'a [SessionMessage]),
}

impl SessionOutputTranscriptSection<'_> {
    fn is_empty(&self) -> bool {
        match self {
            Self::Empty => true,
            Self::Markdown(text) => text.trim().is_empty(),
            Self::Messages(messages) => messages
                .iter()
                .all(|message| message.content.trim().is_empty()),
        }
    }
}

struct SessionOutputAssembly<'a> {
    active_loader_line_index: Option<usize>,
    active_progress: Option<&'a str>,
    active_turn_has_visible_text: bool,
    active_turn_section: SessionOutputTranscriptSection<'a>,
    completed_turn_section: SessionOutputTranscriptSection<'a>,
    inner_width: usize,
    lines: OutputLines,
    markdown_render_cache: Option<&'a markdown::MarkdownRenderCache>,
    message_cache: Option<&'a TranscriptRenderCache>,
    queued_line_indices: Vec<usize>,
    session: &'a Session,
    spinner_rows: Vec<SpinnerRow>,
    trailing_notice_section: SessionOutputTranscriptSection<'a>,
    transient_loader_line_index: Option<usize>,
}

impl<'assembly> SessionOutputAssembly<'assembly> {
    fn into_output_body(mut self, message_cache: Rc<TranscriptRenderCache>) -> SessionOutputBody {
        for block in SESSION_OUTPUT_BLOCK_ORDER {
            if !matches!(
                block,
                SessionOutputBlock::SessionTail | SessionOutputBlock::QueuedMessage
            ) {
                self.append_block(block);
            }
        }
        let mut queued_lines = OutputLines::default();
        let queued_line_indices = append_queued_entries(
            &mut queued_lines,
            self.session.transient_messages.messages(),
            &self.session.queued_messages,
            QueueHint::for_session(self.session),
            self.inner_width,
        );

        SessionOutputBody {
            lines: Arc::new(self.lines),
            message_cache,
            queued_line_indices: Arc::from(queued_line_indices),
            queued_lines: queued_lines.iter().cloned().collect(),
            spinner_rows: Arc::from(self.spinner_rows),
            transient_loader_line_index: self.transient_loader_line_index,
        }
    }

    fn append_block(&mut self, block: SessionOutputBlock) {
        match block {
            SessionOutputBlock::CompletedTranscript => self.append_completed_transcript(),
            SessionOutputBlock::TrailingTranscriptNotice(placement) => {
                self.append_trailing_transcript_notice(placement);
            }
            SessionOutputBlock::Transient(anchor) => self.append_transient_messages(anchor),
            SessionOutputBlock::ActiveTurn => self.append_active_turn(),
            SessionOutputBlock::QueuedMessage => self.append_queued_messages(),
            SessionOutputBlock::SessionTail => self.append_session_tail(),
        }
    }

    fn append_completed_transcript(&mut self) {
        let input = self.render_input();
        append_transcript_section(&mut self.lines, &self.completed_turn_section, input);
    }

    fn render_input(&self) -> TranscriptRenderInput<'assembly> {
        TranscriptRenderInput {
            inner_width: self.inner_width,
            markdown_render_cache: self.markdown_render_cache,
            message_cache: self.message_cache,
        }
    }

    fn append_trailing_transcript_notice(&mut self, placement: TrailingTranscriptNoticePlacement) {
        let should_append = match placement {
            TrailingTranscriptNoticePlacement::BeforeActiveTurn => {
                self.active_turn_has_visible_text
            }
            TrailingTranscriptNoticePlacement::AfterReview => !self.active_turn_has_visible_text,
        };
        if should_append {
            let input = self.render_input();
            append_transcript_section(&mut self.lines, &self.trailing_notice_section, input);
        }
    }

    fn append_transient_messages(&mut self, anchor: TransientMessageAnchor) {
        let transient_messages = &self.session.transient_messages;
        let remaining_messages = transient_messages.messages().iter().filter(|message| {
            message.anchor == anchor && !matches!(&message.body, TransientMessageBody::Queued(_))
        });

        for message in remaining_messages {
            // A timeline shows only while its turn runs, matching the
            // status line and the cache it renders into.
            if let TransientMessageBody::Timeline(_) = &message.body {
                if let Some(snapshot) = self.session.live_timeline() {
                    self.append_timeline(snapshot);
                }

                continue;
            }
            if let Some(loader_line_index) = append_transient_message(
                &mut self.lines,
                message,
                self.inner_width,
                self.markdown_render_cache,
            ) {
                self.transient_loader_line_index = Some(loader_line_index);
            }
        }
    }

    /// Appends a running turn's live timeline, sharing the rendered lines
    /// of unchanged steps, then the block of its calls: their totals, the
    /// call that finished last, and the calls still running, whose rows it
    /// records.
    fn append_timeline(&mut self, snapshot: &TimelineSnapshot) {
        let mut timeline = OutputLines::default();
        let mut spinner_rows = Vec::new();
        if snapshot.hidden_steps > 0 {
            timeline.push(turn_timeline::hidden_steps_line(snapshot.hidden_steps));
        }
        // An uncached assembly renders every part into a throwaway cache.
        let uncached = TranscriptRenderCache::default();
        let input = self.render_input();
        let cache = self.message_cache.unwrap_or(&uncached);
        for (index, step) in snapshot.steps.iter().enumerate() {
            let step_index = snapshot.hidden_steps + index;
            timeline.append(cache.render_timeline_part(
                TimelinePart {
                    step: step_index,
                    turn: snapshot.id(),
                },
                step.header_revision,
                input,
                || {
                    turn_timeline::header_lines(
                        step,
                        input.inner_width,
                        input.markdown_render_cache,
                    )
                },
            ));
        }
        let calls = &snapshot.calls;
        timeline.extend(turn_timeline::stats_line(&calls.stats, input.inner_width));
        for row in calls.latest.iter().chain(&calls.running) {
            if let Some(since) = row.running_since {
                spinner_rows.push(SpinnerRow {
                    line: timeline.len(),
                    since,
                });
            }
            timeline.extend(turn_timeline::row_lines(row, input.inner_width));
        }
        if timeline.is_empty() {
            return;
        }
        append_block_separator(
            &mut self.lines,
            SessionOutputSeparator::AfterPreviousContent,
        );
        let offset = self.lines.len();
        self.spinner_rows
            .extend(spinner_rows.into_iter().map(|row| SpinnerRow {
                line: row.line + offset,
                since: row.since,
            }));
        self.lines.append_shared(&timeline);
    }

    fn append_active_turn(&mut self) {
        let input = self.render_input();
        append_transcript_section(&mut self.lines, &self.active_turn_section, input);
    }

    fn append_queued_messages(&mut self) {
        self.queued_line_indices = append_queued_entries(
            &mut self.lines,
            self.session.transient_messages.messages(),
            &self.session.queued_messages,
            QueueHint::for_session(self.session),
            self.inner_width,
        );
    }

    fn append_session_tail(&mut self) {
        self.active_loader_line_index = append_session_tail_lines(
            &mut self.lines,
            output_tail(self.session, self.active_progress),
        );
    }
}

fn output_assembly<'assembly>(
    session: &'assembly Session,
    inner_width: usize,
    active_progress: Option<&'assembly str>,
    markdown_render_cache: Option<&'assembly markdown::MarkdownRenderCache>,
) -> SessionOutputAssembly<'assembly> {
    let transcript_sections = output_text_sections(session, session.status);
    let active_turn_has_visible_text = !transcript_sections.active_turn.is_empty();

    SessionOutputAssembly {
        active_loader_line_index: None,
        active_progress,
        active_turn_has_visible_text,
        active_turn_section: transcript_sections.active_turn,
        completed_turn_section: transcript_sections.completed_turn,
        inner_width,
        lines: OutputLines::default(),
        markdown_render_cache,
        message_cache: None,
        queued_line_indices: Vec::new(),
        session,
        spinner_rows: Vec::new(),
        transient_loader_line_index: None,
        trailing_notice_section: transcript_sections.trailing_notice,
    }
}

fn append_block_separator(lines: &mut OutputLines, separator: SessionOutputSeparator) {
    trim_trailing_blank_lines(lines);

    if separator == SessionOutputSeparator::Always || !lines.is_empty() {
        lines.push(Line::from(""));
    }
}

fn trim_trailing_blank_lines(lines: &mut OutputLines) {
    while lines.last().is_some_and(|line| line.width() == 0) {
        lines.pop();
    }
}

fn append_session_tail_lines(lines: &mut OutputLines, tail: SessionOutputTail) -> Option<usize> {
    if tail.trim_body {
        trim_trailing_blank_lines(lines);
    }
    let active_loader_line_index = tail
        .active_loader_line_index
        .map(|index| lines.len() + index);
    lines.extend(tail.lines);

    active_loader_line_index
}

fn session_tail_lines(
    status: Status,
    active_progress: Option<&str>,
    review_status_message: Option<&str>,
    review_comment_resolution_message: Option<&str>,
) -> SessionOutputTail {
    let status_lines = session_format::session_output_status_lines(
        status,
        active_progress,
        review_status_message,
        review_comment_resolution_message,
    );
    let trim_body = !status_lines.is_empty();
    let mut lines = vec![Line::from("")];
    let active_loader_line_index = if trim_body {
        lines.extend(status_lines);

        session_format::session_output_uses_tachyon_loader(status).then_some(1)
    } else {
        if status == Status::Done {
            lines.push(session_format::session_output_done_line());
            lines.push(Line::from(""));
        }

        None
    };

    SessionOutputTail {
        active_loader_line_index,
        lines,
        trim_body,
    }
}

fn append_transient_message(
    lines: &mut OutputLines,
    message: &TransientMessage,
    inner_width: usize,
    markdown_render_cache: Option<&markdown::MarkdownRenderCache>,
) -> Option<usize> {
    match &message.body {
        TransientMessageBody::Markdown(markdown) => {
            let markdown = match message.slot {
                TransientMessageSlot::Review => session_format::format_review_markdown(markdown),
                _ => markdown.clone(),
            };
            append_markdown_lines(lines, &markdown, inner_width, markdown_render_cache);

            None
        }
        TransientMessageBody::Plain(status_message) => {
            // Empty bodies retain lifecycle state without occupying display
            // rows.
            if status_message.is_empty() {
                return None;
            }

            append_block_separator(lines, SessionOutputSeparator::AfterPreviousContent);
            append_plain_status_lines(lines, status_message, inner_width);

            None
        }
        TransientMessageBody::Loading(status_message) => {
            if matches!(
                message.slot,
                TransientMessageSlot::Review | TransientMessageSlot::GeneratedTurnProgress
            ) {
                return None;
            }

            append_block_separator(lines, SessionOutputSeparator::Always);
            let loader_line_index = lines.len();
            lines.extend(session_format::session_output_transient_loading_lines(
                status_message,
            ));

            Some(loader_line_index)
        }
        TransientMessageBody::Queued(_) | TransientMessageBody::Timeline(_) => None,
    }
}

fn output_text_sections(session: &Session, status: Status) -> SessionOutputTextSections<'_> {
    if session.status == Status::Draft && session.is_draft_session() {
        return SessionOutputTextSections {
            active_turn: SessionOutputTranscriptSection::Empty,
            completed_turn: SessionOutputTranscriptSection::Markdown(render_draft_session_preview(
                session,
            )),
            trailing_notice: SessionOutputTranscriptSection::Empty,
        };
    }

    if let Some(transcript) = session
        .transcript
        .as_ref()
        .filter(|transcript| !transcript.is_empty())
    {
        return typed_transcript_sections(status, transcript);
    }

    SessionOutputTextSections {
        active_turn: SessionOutputTranscriptSection::Empty,
        completed_turn: SessionOutputTranscriptSection::Empty,
        trailing_notice: SessionOutputTranscriptSection::Empty,
    }
}

fn typed_transcript_sections(
    status: Status,
    transcript: &SessionTranscript,
) -> SessionOutputTextSections<'_> {
    let messages = transcript.messages();
    let active_prompt_index =
        active_prompt_message_index(status, messages).unwrap_or(messages.len());
    let (completed_messages, active_messages) = messages.split_at(active_prompt_index);
    let trailing_notice_start =
        trailing_workflow_notice_start(completed_messages).unwrap_or(completed_messages.len());
    let (completed_messages, trailing_notice_messages) =
        completed_messages.split_at(trailing_notice_start);

    SessionOutputTextSections {
        active_turn: messages_section(active_messages),
        completed_turn: messages_section(completed_messages),
        trailing_notice: messages_section(trailing_notice_messages),
    }
}

fn messages_section(messages: &[SessionMessage]) -> SessionOutputTranscriptSection<'_> {
    if messages.is_empty() {
        return SessionOutputTranscriptSection::Empty;
    }

    SessionOutputTranscriptSection::Messages(messages)
}

fn active_prompt_message_index(status: Status, messages: &[SessionMessage]) -> Option<usize> {
    if !status_has_active_turn(status) {
        return None;
    }

    messages
        .iter()
        .rposition(|message| message.kind.is_prompt())
}

fn trailing_workflow_notice_start(messages: &[SessionMessage]) -> Option<usize> {
    if messages.is_empty() {
        return None;
    }

    let Some(first_non_notice_from_end) = messages
        .iter()
        .rposition(|message| message.kind != SessionMessageKind::WorkflowNotice)
    else {
        return Some(0);
    };
    let notice_start = first_non_notice_from_end.saturating_add(1);

    (notice_start < messages.len()).then_some(notice_start)
}

fn render_draft_session_preview(session: &Session) -> String {
    let mut output = String::from(DRAFT_PREVIEW_HEADER);

    if session.has_staged_drafts() {
        let _ = write!(output, "\n\n{DRAFT_PREVIEW_STAGED_NOTE}\n\n");
        output.push_str(&staged_draft_transcript_block(&session.prompt));
    } else {
        let _ = write!(output, "\n\n{DRAFT_PREVIEW_EMPTY_NOTE}\n");
    }

    if let Some(transcript_text) = session
        .transcript
        .as_ref()
        .and_then(SessionTranscript::replay_text)
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty())
    {
        let _ = write!(output, "\n\n{transcript_text}");
    }

    output
}

fn staged_draft_transcript_block(prompt_text: &str) -> String {
    let prompt_lines = prompt_text.split('\n').collect::<Vec<_>>();
    let mut formatted_lines = Vec::with_capacity(prompt_lines.len());
    let continuation_prefix = prompt_block::user_prompt_continuation_prefix();

    for (index, prompt_line) in prompt_lines.into_iter().enumerate() {
        let prefix = if index == 0 {
            USER_PROMPT_PREFIX
        } else {
            continuation_prefix.as_str()
        };
        formatted_lines.push(format!("{prefix}{prompt_line}"));
    }

    format!("{}\n\n", formatted_lines.join("\n"))
}

fn append_plain_status_lines(lines: &mut OutputLines, status_message: &str, inner_width: usize) {
    let rendered_lines = text_util::wrap_lines(status_message, inner_width)
        .into_iter()
        .map(|line| Line::from(line.to_string()));
    lines.extend(rendered_lines);
}

/// Shared per-body inputs for rendering transcript messages.
#[derive(Clone, Copy)]
struct TranscriptRenderInput<'a> {
    inner_width: usize,
    markdown_render_cache: Option<&'a markdown::MarkdownRenderCache>,
    message_cache: Option<&'a TranscriptRenderCache>,
}

fn append_transcript_section(
    lines: &mut OutputLines,
    section: &SessionOutputTranscriptSection<'_>,
    input: TranscriptRenderInput<'_>,
) {
    match section {
        SessionOutputTranscriptSection::Empty => {}
        SessionOutputTranscriptSection::Markdown(markdown) => {
            append_markdown_lines(
                lines,
                markdown,
                input.inner_width,
                input.markdown_render_cache,
            );
        }
        SessionOutputTranscriptSection::Messages(messages) => {
            append_transcript_messages(lines, messages, input);
        }
    }
}

fn append_transcript_messages(
    lines: &mut OutputLines,
    messages: &[SessionMessage],
    input: TranscriptRenderInput<'_>,
) {
    for message in messages {
        if let Some(cache) = input.message_cache {
            let rendered = cache.render(message, input);
            if !rendered.is_empty() || message.kind == SessionMessageKind::ActivitySummary {
                append_block_separator(lines, SessionOutputSeparator::AfterPreviousContent);
                lines.append_shared(&rendered);
            }
        } else {
            append_transcript_message(lines, message, input);
        }
    }
}

fn append_transcript_message(
    lines: &mut OutputLines,
    message: &SessionMessage,
    input: TranscriptRenderInput<'_>,
) {
    let TranscriptRenderInput {
        inner_width,
        markdown_render_cache,
        ..
    } = input;
    match message.kind {
        SessionMessageKind::UserPrompt => {
            append_user_prompt(lines, &message.content, inner_width, markdown_render_cache);
        }
        SessionMessageKind::AgentPrompt => {}
        SessionMessageKind::ActivitySummary => {
            append_block_separator(lines, SessionOutputSeparator::AfterPreviousContent);
            lines.extend(session_output::activity_summary_lines(
                &message.content,
                inner_width,
            ));
        }
        SessionMessageKind::AssistantAnswer | SessionMessageKind::WorkflowNotice => {
            append_markdown_lines(lines, &message.content, inner_width, markdown_render_cache);
        }
    }
}

/// Hint row shown below queued chat, naming the key that acts on it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum QueueHint {
    /// No key acts on the queued chat.
    None,
    /// Queued chat can join the running turn now.
    SteerNow,
    /// Prompts restored after a restart wait for the user's next message.
    RestoredWait,
}

impl QueueHint {
    /// Selects the hint for the queued chat of `session`.
    fn for_session(session: &Session) -> Self {
        if session.can_steer_queued_messages() {
            Self::SteerNow
        } else if session.has_held_queued_messages() {
            Self::RestoredWait
        } else {
            Self::None
        }
    }
}

/// Appends queued actions and chat prompts in submission order, followed by
/// the row `hint` selects. Returns the pulsing queued-row indices.
fn append_queued_entries(
    lines: &mut OutputLines,
    transient_messages: &[TransientMessage],
    queued_messages: &[QueuedMessage],
    hint: QueueHint,
    inner_width: usize,
) -> Vec<usize> {
    let mut queued_line_indices = Vec::new();
    let mut has_rendered_message = false;
    let mut queued_entries = transient_messages
        .iter()
        .filter_map(|message| {
            if let TransientMessageBody::Queued(queued_action) = &message.body {
                Some((queued_action.order, queued_action.text.as_str(), ""))
            } else {
                None
            }
        })
        .chain(
            queued_messages
                .iter()
                .map(|message| (message.order(), message.transcript_text(), "queued › ")),
        )
        .collect::<Vec<_>>();
    queued_entries.sort_by_key(|(order, _, _)| *order);

    for (_, queued_text, first_line_prefix) in queued_entries {
        append_queued_entry(
            lines,
            &mut queued_line_indices,
            &mut has_rendered_message,
            queued_text,
            first_line_prefix,
            inner_width,
        );
    }

    if has_rendered_message {
        match hint {
            QueueHint::None => {}
            QueueHint::SteerNow => {
                lines.extend(session_format::session_output_steer_hint_line(inner_width));
            }
            QueueHint::RestoredWait => {
                lines.extend(session_format::session_output_held_queue_hint_line(
                    inner_width,
                ));
            }
        }
        lines.push(Line::from(""));
    }

    queued_line_indices
}

fn append_queued_entry(
    lines: &mut OutputLines,
    queued_line_indices: &mut Vec<usize>,
    has_rendered_message: &mut bool,
    message: &str,
    first_line_prefix: &str,
    inner_width: usize,
) {
    let queued_lines =
        session_format::session_output_queued_lines(message, first_line_prefix, inner_width);
    if queued_lines.is_empty() {
        return;
    }
    if !*has_rendered_message {
        append_block_separator(lines, SessionOutputSeparator::Always);
    }

    queued_line_indices.push(lines.len());
    lines.extend(queued_lines);
    *has_rendered_message = true;
}

fn append_user_prompt(
    lines: &mut OutputLines,
    prompt_text: &str,
    inner_width: usize,
    markdown_render_cache: Option<&markdown::MarkdownRenderCache>,
) {
    if prompt_text.trim().is_empty() {
        return;
    }

    let prompt_prefix_width = USER_PROMPT_PREFIX.chars().count();
    let prompt_content_width = inner_width
        .saturating_sub(prompt_prefix_width)
        .saturating_sub(USER_PROMPT_RIGHT_GUTTER_WIDTH)
        .max(1);
    let (protected_prompt_text, indent_marker) = protect_user_prompt_indentation(prompt_text);
    let rendered_lines = rendered_markdown_lines(
        &protected_prompt_text,
        prompt_content_width,
        markdown_render_cache,
    );
    let Some(first_visible_line_index) = rendered_lines.iter().position(|line| line.width() > 0)
    else {
        return;
    };
    let last_visible_line_index = rendered_lines
        .iter()
        .rposition(|line| line.width() > 0)
        .unwrap_or(first_visible_line_index);

    append_block_separator(lines, SessionOutputSeparator::AfterPreviousContent);
    lines.push(prompt_block::user_prompt_padding_line(inner_width));

    let mut has_rendered_content_line = false;
    let continuation_prefix = prompt_block::user_prompt_continuation_prefix();
    for rendered_line in &rendered_lines[first_visible_line_index..=last_visible_line_index] {
        if rendered_line.width() == 0 {
            lines.push(prompt_block::user_prompt_padding_line(inner_width));

            continue;
        }

        let prefix = if has_rendered_content_line {
            continuation_prefix.as_str()
        } else {
            USER_PROMPT_PREFIX
        };
        let prefix_style = if has_rendered_content_line {
            prompt_block::user_prompt_content_style()
        } else {
            prompt_block::user_prompt_prefix_style()
        };
        lines.push(prompt_block::user_prompt_markdown_line(
            markdown::user_prompt_content_line_spans(restored_user_prompt_spans(
                rendered_line,
                indent_marker,
            )),
            prefix,
            prefix_style,
            inner_width,
        ));
        has_rendered_content_line = true;
    }

    lines.push(prompt_block::user_prompt_padding_line(inner_width));
}

fn protect_user_prompt_indentation(prompt_text: &str) -> (String, Option<char>) {
    let Some(indent_marker) = unused_private_use_character(prompt_text) else {
        return (prompt_text.to_string(), None);
    };

    let mut protected_text = String::with_capacity(prompt_text.len());
    let prompt_lines = prompt_text.split('\n').collect::<Vec<_>>();
    let preservation_mask = markdown::markdown_block_preservation_mask(prompt_text);

    for (line_index, line) in prompt_lines.into_iter().enumerate() {
        if line_index > 0 {
            protected_text.push('\n');
        }

        if preservation_mask[line_index] {
            protected_text.push_str(line);
        } else {
            let (content_start, indentation_width) = leading_indentation(line);
            let content = &line[content_start..];
            protected_text.extend(std::iter::repeat_n(indent_marker, indentation_width));
            protected_text.push_str(content);
        }
    }

    (protected_text, Some(indent_marker))
}

fn unused_private_use_character(prompt_text: &str) -> Option<char> {
    const DEFAULT_INDENT_MARKER: char = '\u{e000}';

    if !prompt_text.contains(DEFAULT_INDENT_MARKER) {
        return Some(DEFAULT_INDENT_MARKER);
    }

    let used_characters = prompt_text
        .chars()
        .filter(|character| {
            matches!(
                u32::from(*character),
                0xe000..=0xf8ff | 0x000f_0000..=0x000f_fffd | 0x0010_0000..=0x0010_fffd
            )
        })
        .collect::<HashSet<_>>();
    [
        0xe000..=0xf8ff,
        0x000f_0000..=0x000f_fffd,
        0x0010_0000..=0x0010_fffd,
    ]
    .into_iter()
    .flatten()
    .filter_map(char::from_u32)
    .find(|character| !used_characters.contains(character))
}

fn leading_indentation(line: &str) -> (usize, usize) {
    let mut content_start = 0;
    let mut indentation_width = 0;

    for (byte_index, character) in line.char_indices() {
        match character {
            ' ' => indentation_width += 1,
            '\t' => {
                indentation_width +=
                    USER_PROMPT_TAB_WIDTH - (indentation_width % USER_PROMPT_TAB_WIDTH);
            }
            _ => break,
        }
        content_start = byte_index + character.len_utf8();
    }

    (content_start, indentation_width)
}

fn restored_user_prompt_spans<'line>(
    rendered_line: &'line Line<'static>,
    indent_marker: Option<char>,
) -> impl Iterator<Item = ratatui::text::Span<'static>> + 'line {
    rendered_line.spans.iter().cloned().map(move |mut span| {
        if let Some(indent_marker) = indent_marker
            && span.content.contains(indent_marker)
        {
            span.content = span.content.replace(indent_marker, " ").into();
        }

        span
    })
}

fn append_markdown_lines(
    lines: &mut OutputLines,
    markdown: &str,
    inner_width: usize,
    markdown_render_cache: Option<&markdown::MarkdownRenderCache>,
) {
    let rendered_lines = rendered_markdown_lines(markdown, inner_width, markdown_render_cache);
    let Some(visible_lines) = visible_rendered_lines(&rendered_lines) else {
        return;
    };

    append_block_separator(lines, SessionOutputSeparator::AfterPreviousContent);
    lines.extend(visible_lines.iter().cloned());
}

/// Returns rendered rows without leading or trailing blank rows.
fn visible_rendered_lines<'lines>(
    rendered_lines: &'lines [Line<'static>],
) -> Option<&'lines [Line<'static>]> {
    let first_visible_line_index = rendered_lines.iter().position(|line| line.width() > 0)?;
    let last_visible_line_index = rendered_lines
        .iter()
        .rposition(|line| line.width() > 0)
        .unwrap_or(first_visible_line_index);

    Some(&rendered_lines[first_visible_line_index..=last_visible_line_index])
}

fn rendered_markdown_lines(
    markdown: &str,
    inner_width: usize,
    markdown_render_cache: Option<&markdown::MarkdownRenderCache>,
) -> Arc<[Line<'static>]> {
    match markdown_render_cache {
        Some(cache) => cache.render(markdown, inner_width),
        None => Arc::from(render_markdown(markdown, inner_width)),
    }
}

#[cfg(test)]
#[path = "session_output_assembly_test.rs"]
pub(crate) mod tests;
