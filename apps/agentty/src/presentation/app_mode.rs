//! Active UI modes and their state, including diff comments, confirmations,
//! and help overlays.

use std::fmt::Write as _;

use ag_forge::ReviewCommentSnapshot;

use super::help_action::{
    self, DiffReviewCommentHelp, HelpAction, ViewActionAvailability, ViewHelpState,
    ViewSessionState,
};
use super::prompt::{
    PromptAtMentionState, PromptAttachment, PromptAttachmentState, PromptHistoryState,
    PromptSlashState,
};
use crate::domain::input::InputState;
use crate::domain::platform_sync::PlatformTaskChoice;
use crate::domain::question::{QuestionAttachmentState, QuestionItem};
use crate::domain::session::{
    PublishBranchAction, ReviewRequestMergeAction, ReviewWatchToggle, Session, SessionId,
};
use crate::domain::session_usage::SessionUsage;

/// Side of a unified diff that owns one selected changed line.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DiffLineSide {
    /// Added line in the post-change file.
    New,
    /// Deleted line in the pre-change file.
    Old,
}

impl DiffLineSide {
    /// Returns the stable agent-facing label for this side.
    pub(crate) fn prompt_label(self) -> &'static str {
        match self {
            Self::New => "new",
            Self::Old => "old",
        }
    }
}

/// Repository location and source text for one selected changed line.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DiffLineCommentAnchor {
    /// Changed line text without its diff marker.
    pub(crate) content: String,
    /// One-based line number on the owning diff side.
    pub(crate) line: u32,
    /// Repository-relative changed file path.
    pub(crate) path: String,
    /// Pre-change or post-change side that owns `line`.
    pub(crate) side: DiffLineSide,
}

impl DiffLineCommentAnchor {
    /// Builds one targeted next-turn prompt item, retaining deleted source
    /// text.
    pub(crate) fn prompt_line(&self, comment: &str) -> String {
        let location = match self.side {
            DiffLineSide::New => {
                format!("{}:{} [{}]", self.path, self.line, self.side.prompt_label())
            }
            DiffLineSide::Old => format!(
                "{}:{} [{}, source={:?}]",
                self.path,
                self.line,
                self.side.prompt_label(),
                self.content,
            ),
        };

        format_diff_comment_prompt_line(&location, comment)
    }
}

/// Formats one targeted comment while keeping multiline continuations bound
/// to its list item.
fn format_diff_comment_prompt_line(location: &str, comment: &str) -> String {
    let mut comment_lines = comment.trim().lines();
    let first_line = comment_lines.next().unwrap_or_default();
    let mut prompt_line = format!("- {location}: {first_line}");
    for continuation in comment_lines {
        let _ = write!(prompt_line, "\n  | {continuation}");
    }

    prompt_line
}

/// Ordered changed rows that share one inline comment.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DiffLineCommentTarget {
    /// First changed row in this target.
    first_anchor: DiffLineCommentAnchor,
    /// Additional changed rows in visual top-to-bottom order.
    remaining_anchors: Vec<DiffLineCommentAnchor>,
}

impl DiffLineCommentTarget {
    /// Creates a target containing one changed row.
    pub(crate) fn single(anchor: DiffLineCommentAnchor) -> Self {
        Self {
            first_anchor: anchor,
            remaining_anchors: Vec::new(),
        }
    }

    /// Creates a nonempty target from changed rows in visual order.
    pub(crate) fn from_anchors(anchors: Vec<DiffLineCommentAnchor>) -> Option<Self> {
        let mut anchors = anchors.into_iter();
        let first_anchor = anchors.next()?;

        Some(Self {
            first_anchor,
            remaining_anchors: anchors.collect(),
        })
    }

    /// Returns the top changed row in this comment target.
    pub(crate) fn first_anchor(&self) -> &DiffLineCommentAnchor {
        &self.first_anchor
    }

    /// Returns the inclusive line bounds for anchors on one diff side.
    pub(crate) fn line_bounds(&self, side: DiffLineSide) -> Option<(u32, u32)> {
        self.anchors()
            .filter(|anchor| anchor.side == side)
            .map(|anchor| anchor.line)
            .fold(None, |bounds: Option<(u32, u32)>, line| {
                Some(bounds.map_or((line, line), |(first, last)| {
                    (first.min(line), last.max(line))
                }))
            })
    }

    /// Returns the bottom changed row used to place the inline editor.
    pub(crate) fn last_anchor(&self) -> &DiffLineCommentAnchor {
        self.remaining_anchors.last().unwrap_or(&self.first_anchor)
    }

    /// Iterates through every changed row in visual order.
    fn anchors(&self) -> impl Iterator<Item = &DiffLineCommentAnchor> {
        std::iter::once(&self.first_anchor).chain(self.remaining_anchors.iter())
    }

    /// Builds one targeted next-turn prompt item for this row range.
    fn prompt_line(&self, comment: &str) -> String {
        let first_anchor = &self.first_anchor;
        if self.remaining_anchors.is_empty() {
            return first_anchor.prompt_line(comment);
        }
        let last_anchor = self.last_anchor();
        let mut location =
            if first_anchor.path == last_anchor.path && first_anchor.side == last_anchor.side {
                format!(
                    "{}:{}-{} [{}]",
                    first_anchor.path,
                    first_anchor.line,
                    last_anchor.line,
                    first_anchor.side.prompt_label(),
                )
            } else {
                format!(
                    "{}:{} [{}]..{}:{} [{}]",
                    first_anchor.path,
                    first_anchor.line,
                    first_anchor.side.prompt_label(),
                    last_anchor.path,
                    last_anchor.line,
                    last_anchor.side.prompt_label(),
                )
            };
        let deleted_source = self
            .anchors()
            .filter(|anchor| anchor.side == DiffLineSide::Old)
            .map(|anchor| anchor.content.as_str())
            .collect::<Vec<_>>();
        if !deleted_source.is_empty() {
            let _ = write!(location, ", deleted source={deleted_source:?}");
        }

        format_diff_comment_prompt_line(&location, comment)
    }
}

/// Repository file or changed source rows that own one diff comment.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DiffCommentTarget {
    /// One complete changed file, independent of a source line.
    File {
        /// Repository-relative changed file path.
        path: String,
    },
    /// One or more changed source rows.
    Lines(DiffLineCommentTarget),
}

impl DiffCommentTarget {
    /// Creates a whole-file comment target.
    pub(crate) fn file(path: impl Into<String>) -> Self {
        Self::File { path: path.into() }
    }

    /// Builds one targeted next-turn prompt item.
    fn prompt_line(&self, comment: &str) -> String {
        match self {
            Self::File { path } => format_diff_comment_prompt_line(path, comment),
            Self::Lines(target) => target.prompt_line(comment),
        }
    }
}

impl From<DiffLineCommentTarget> for DiffCommentTarget {
    fn from(target: DiffLineCommentTarget) -> Self {
        Self::Lines(target)
    }
}

/// One editable comment attached to a changed file or source rows.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DiffLineComment {
    /// User-authored diff comment text.
    pub(crate) input: InputState,
    /// Whole file or changed source rows that own this comment.
    pub(crate) target: DiffCommentTarget,
}

/// File and inline comments accumulated while the unified diff remains open.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DiffLineComments {
    /// Repository lookup for the comment currently receiving input.
    pub(crate) at_mention_state: Option<Box<PromptAtMentionState>>,
    /// Comments retained in the order in which their targets were selected.
    pub(crate) comments: Vec<DiffLineComment>,
    /// Index of the comment currently receiving text input.
    pub(crate) editing_index: Option<usize>,
    /// Diff comment currently selected for navigation, when any.
    pub(crate) selected_comment_index: Option<usize>,
    /// Changed-row index where visual line selection started.
    pub(crate) selection_anchor_index: Option<usize>,
    /// Highlighted option of the leave-diff submit confirmation, when open.
    pub(crate) submit_confirmation_index: Option<usize>,
}

impl DiffLineComments {
    /// Starts editing the existing comment for `target` or inserts a new one,
    /// retaining any active visual row selection until editing finishes.
    pub(crate) fn start_editing_target(&mut self, target: impl Into<DiffCommentTarget>) -> usize {
        let target = target.into();
        let editing_index = self
            .comments
            .iter()
            .position(|comment| comment.target == target)
            .unwrap_or_else(|| {
                self.comments.push(DiffLineComment {
                    input: InputState::default(),
                    target,
                });

                self.comments.len().saturating_sub(1)
            });
        self.editing_index = Some(editing_index);
        self.selected_comment_index = Some(editing_index);

        editing_index
    }

    /// Selects an existing diff comment for navigation and editing.
    pub(crate) fn select_comment(&mut self, comment_index: usize) {
        self.selected_comment_index = self.comments.get(comment_index).map(|_| comment_index);
    }

    /// Returns the selected diff comment index, when it is still valid.
    pub(crate) fn selected_comment_index(&self) -> Option<usize> {
        self.selected_comment_index
            .filter(|comment_index| self.comments.get(*comment_index).is_some())
    }

    /// Returns the target owned by the selected diff comment.
    pub(crate) fn selected_comment_target(&self) -> Option<&DiffCommentTarget> {
        self.selected_comment_index()
            .and_then(|comment_index| self.comments.get(comment_index))
            .map(|comment| &comment.target)
    }

    /// Returns changed-line navigation to the source-row cursor.
    pub(crate) fn clear_comment_selection(&mut self) {
        self.selected_comment_index = None;
    }

    /// Starts visual changed-row selection at `selected_index`.
    pub(crate) fn start_selection(&mut self, selected_index: usize) {
        self.clear_comment_selection();
        self.selection_anchor_index.get_or_insert(selected_index);
    }

    /// Cancels visual changed-row selection.
    pub(crate) fn cancel_selection(&mut self) {
        self.selection_anchor_index = None;
    }

    /// Returns whether changed-row visual selection is active.
    pub(crate) fn is_selecting(&self) -> bool {
        self.selection_anchor_index.is_some()
    }

    /// Returns normalized inclusive bounds for the active row selection or
    /// cursor.
    pub(crate) fn selected_row_bounds(&self, selected_index: usize) -> (usize, usize) {
        let anchor_index = self.selection_anchor_index.unwrap_or(selected_index);

        (
            anchor_index.min(selected_index),
            anchor_index.max(selected_index),
        )
    }

    /// Returns the input currently receiving diff comment keystrokes.
    pub(crate) fn editing_input_mut(&mut self) -> Option<&mut InputState> {
        self.editing_index
            .and_then(|editing_index| self.comments.get_mut(editing_index))
            .map(|comment| &mut comment.input)
    }

    /// Finishes editing, clears visual selection, and removes blank comments.
    pub(crate) fn finish_editing(&mut self) {
        let Some(editing_index) = self.editing_index.take() else {
            return;
        };
        self.at_mention_state = None;
        self.selection_anchor_index = None;
        if self
            .comments
            .get(editing_index)
            .is_some_and(|comment| comment.input.text().trim().is_empty())
        {
            self.comments.remove(editing_index);
            self.clear_comment_selection();
        }
    }

    /// Returns whether a diff comment currently owns keyboard focus.
    pub(crate) fn is_editing(&self) -> bool {
        self.editing_index.is_some()
    }

    /// Builds one next-turn prompt containing every completed file and line
    /// comment.
    pub(crate) fn prompt_text(&self) -> String {
        let mut file_comments = Vec::new();
        let mut line_comments = Vec::new();
        for comment in self
            .comments
            .iter()
            .filter(|comment| !comment.input.text().trim().is_empty())
        {
            let prompt_line = comment.target.prompt_line(comment.input.text());
            match &comment.target {
                DiffCommentTarget::File { .. } => file_comments.push(prompt_line),
                DiffCommentTarget::Lines(_) => line_comments.push(prompt_line),
            }
        }

        let mut sections = Vec::new();
        if !file_comments.is_empty() {
            sections.push(format!("File comments:\n{}", file_comments.join("\n")));
        }
        if !line_comments.is_empty() {
            sections.push(format!("Line comments:\n{}", line_comments.join("\n")));
        }

        sections.join("\n\n")
    }
}

/// One actionable forge thread selected for batched agent evaluation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReviewCommentSelection {
    /// Forge-native thread identifier.
    pub(crate) thread_id: String,
}

/// Review-comment data attached to the unified diff workspace.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DiffReviewComments {
    /// User-facing failure returned while loading review comments.
    pub comment_error: Option<String>,
    /// Loaded review-request comment snapshot.
    pub comment_snapshot: Option<ReviewCommentSnapshot>,
    /// Whether the linked review request's comments are loading.
    pub is_loading_comments: bool,
    /// Request generation used to reject stale background completions.
    pub request_id: u64,
    /// Selected general comment or inline review thread.
    pub selected_comment_index: usize,
    /// Actionable threads selected for batched agent evaluation.
    pub selected_comments: Vec<ReviewCommentSelection>,
    /// Sidebar section currently controlling the unified diff workspace.
    pub sidebar_focus: DiffSidebarFocus,
}

impl DiffReviewComments {
    /// Creates the initial loading state for one linked review request.
    pub fn loading(request_id: u64) -> Self {
        Self {
            selected_comments: Vec::new(),
            comment_error: None,
            comment_snapshot: None,
            is_loading_comments: true,
            request_id,
            selected_comment_index: 0,
            sidebar_focus: DiffSidebarFocus::Files,
        }
    }
}

/// Sidebar section currently controlling the unified diff workspace.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum DiffSidebarFocus {
    /// Changed-file explorer navigation and diff or preview content.
    #[default]
    Files,
    /// Linked forge review-comment navigation and detail content.
    Comments,
}

/// Keyboard focus within the changed-files diff workspace.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum DiffFocus {
    /// The changed-file tree receives navigation input.
    #[default]
    Files,
    /// The right-hand diff panel receives line navigation input.
    Content,
}

/// Semantic intent for a `Confirmation` overlay interaction.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConfirmationIntent {
    /// Confirms quitting the application.
    Quit,
    /// Confirms canceling a selected review session.
    CancelSession,
    /// Confirms creating a continuation draft from one terminal session.
    ContinueSession,
    /// Confirms forking a review-ready session into a new session.
    ForkSession,
    /// Confirms queueing merge for the active view session.
    MergeSession,
    /// Confirms merging the active view session's pull request on its forge,
    /// bypassing branch protections when `bypass` is true.
    MergeReviewRequest {
        /// Whether the confirmed merge bypasses branch protections.
        bypass: bool,
    },
    /// Asks whether to cancel the running graph node the session's chat
    /// asked to cancel; declining keeps it running.
    OrchestratorCancel,
    /// Confirms regenerating the focused review for the active view session.
    RegenerateReview,
    /// Confirms restarting Agentty into the installed update.
    Restart,
    /// Confirms restarting Agentty into the update once running work ends.
    RestartWhenIdle,
    /// Confirms syncing every active-project session that admits session
    /// sync.
    SyncAllSessions,
    /// Asks, before pushing, whether to watch the review request a publish
    /// creates. `No` still publishes; cancel publishes nothing.
    WatchPublishedReviewRequest,
    /// Confirms watching a session's linked review request for automatic
    /// follow-up.
    WatchReviewRequest,
}

/// Stored view-mode values used to restore session view after session-scoped
/// confirmations and overlays.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConfirmationViewMode {
    /// Scroll position to restore in session view.
    pub scroll_offset: Option<usize>,
    /// Session to reopen when the overlay closes.
    pub session_id: SessionId,
}

impl ConfirmationViewMode {
    /// Restores this snapshot as `AppMode::View`.
    #[must_use]
    pub fn into_view_mode(self) -> AppMode {
        AppMode::View {
            session_id: self.session_id,
            scroll_offset: self.scroll_offset,
        }
    }
}

/// Cached scroll bounds for the current diff selection and content area.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DiffScrollCache {
    /// Diff content rectangle used to compute the cached bound.
    pub content_area: ViewportRect,
    /// File-tree selection for which the bound was computed.
    pub file_explorer_selected_index: usize,
    /// Largest valid vertical scroll offset.
    pub max_scroll_offset: u16,
}

/// Rendered markdown preview state for the active diff-tree selection.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DiffPreview {
    /// Preview mode is disabled while retaining the last request generation.
    Off {
        /// Last request generation, retained to invalidate older completions.
        request_id: u64,
    },
    /// Preview mode is enabled, but the current tree item is not markdown.
    Unsupported {
        /// Request generation that invalidated the prior selection load.
        request_id: u64,
    },
    /// Markdown content is loading from the session worktree.
    Loading {
        /// Repository-relative markdown path being loaded.
        path: String,
        /// Generation assigned to this background read.
        request_id: u64,
    },
    /// Renderable post-change markdown content is ready.
    Ready {
        /// Complete post-change markdown text.
        content: String,
        /// Repository-relative markdown path represented by `content`.
        path: String,
        /// Generation completed by this content.
        request_id: u64,
    },
    /// The selected markdown file cannot be previewed.
    Unavailable {
        /// Repository-relative markdown path that could not be previewed.
        path: String,
        /// Classified user-facing reason the preview is unavailable.
        reason: DiffPreviewUnavailableReason,
        /// Generation completed by this unavailable result.
        request_id: u64,
    },
}

impl DiffPreview {
    /// Returns whether preview remains enabled across tree selection changes.
    #[must_use]
    pub fn is_enabled(&self) -> bool {
        !matches!(self, Self::Off { .. })
    }

    /// Returns the request generation retained by this preview state.
    #[must_use]
    pub fn request_id(&self) -> u64 {
        match self {
            Self::Off { request_id }
            | Self::Unsupported { request_id }
            | Self::Loading { request_id, .. }
            | Self::Ready { request_id, .. }
            | Self::Unavailable { request_id, .. } => *request_id,
        }
    }

    /// Returns the repository-relative path represented by an active load or
    /// result.
    #[must_use]
    pub fn path(&self) -> Option<&str> {
        match self {
            Self::Loading { path, .. }
            | Self::Ready { path, .. }
            | Self::Unavailable { path, .. } => Some(path),
            Self::Off { .. } | Self::Unsupported { .. } => None,
        }
    }

    /// Returns a fresh non-zero request generation for a new selection load.
    #[must_use]
    pub fn next_request_id(&self) -> u64 {
        let next_request_id = self.request_id().wrapping_add(1);

        next_request_id.max(1)
    }

    /// Disables preview while invalidating any outstanding request.
    #[must_use]
    pub fn disabled(&self) -> Self {
        Self::Off {
            request_id: self.next_request_id(),
        }
    }
}

impl Default for DiffPreview {
    fn default() -> Self {
        Self::Off { request_id: 0 }
    }
}

/// User-facing reason a selected markdown file has no rendered preview.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DiffPreviewUnavailableReason {
    /// The selected file was deleted from the post-change worktree.
    Deleted,
    /// The selected file is not valid UTF-8 text.
    Binary,
    /// The selected file exceeds the bounded preview read size.
    TooLarge,
    /// The worktree read failed for another reason.
    LoadFailed(String),
}

/// Frontend-neutral rectangular viewport coordinates.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ViewportRect {
    /// Rectangle height in terminal cells.
    pub height: u16,
    /// Rectangle width in terminal cells.
    pub width: u16,
    /// Horizontal origin in terminal cells.
    pub x: u16,
    /// Vertical origin in terminal cells.
    pub y: u16,
}

/// Captured question-mode state for restoring after diff preview.
///
/// When the user opens diff preview from question mode (`d` key while chat
/// is focused), the full question state is snapshotted here so it can be
/// restored when leaving the diff view.
pub struct QuestionModeSnapshot {
    /// Restorable file and directory mention dropdown state.
    pub at_mention_state: Option<PromptAtMentionState>,
    /// Pasted images owned by submitted answers and the current input.
    pub attachment_state: QuestionAttachmentState,
    /// Active question index.
    pub current_index: usize,
    /// Editable response input and cursor state.
    pub input: InputState,
    /// Ordered clarification questions.
    pub questions: Vec<QuestionItem>,
    /// Collected responses aligned with `questions`.
    pub responses: Vec<String>,
    /// Transcript scroll position to restore.
    pub scroll_offset: Option<usize>,
    /// Highlighted predefined option, when any.
    pub selected_option_index: Option<usize>,
    /// Session receiving the clarification response.
    pub session_id: SessionId,
}

impl QuestionModeSnapshot {
    /// Restores this snapshot as `AppMode::Question` with `Input` focus.
    #[must_use]
    pub fn into_question_mode(self) -> AppMode {
        AppMode::Question {
            at_mention_state: self.at_mention_state,
            attachment_state: self.attachment_state,
            current_index: self.current_index,
            focus: ChatFocus::Input,
            input: self.input,
            questions: self.questions,
            responses: self.responses,
            scroll_offset: self.scroll_offset,
            selected_option_index: self.selected_option_index,
            session_id: self.session_id,
        }
    }
}

/// Captured prompt-composer state for restoring after diff preview.
///
/// When the user opens diff preview from prompt mode (`d` key while the chat
/// transcript is focused), the composer state is snapshotted here so it can be
/// restored when leaving the diff view.
#[derive(Clone)]
pub struct PromptModeSnapshot {
    /// Restorable file and directory mention dropdown state.
    pub at_mention_state: Option<PromptAtMentionState>,
    /// Ordered local image attachments and their prompt placeholders.
    pub attachment_state: PromptAttachmentState,
    /// Prompt-history navigation state, including any saved draft.
    pub history_state: PromptHistoryState,
    /// Editable prompt input and cursor state.
    pub input: InputState,
    /// Transcript scroll position to restore.
    pub scroll_offset: Option<usize>,
    /// Session receiving the restored prompt.
    pub session_id: SessionId,
    /// Slash-command selection state for the current input.
    pub slash_state: PromptSlashState,
}

impl PromptModeSnapshot {
    /// Restores this snapshot as `AppMode::Prompt` with `Input` focus.
    #[must_use]
    pub fn into_prompt_mode(self) -> AppMode {
        AppMode::Prompt {
            at_mention_state: self.at_mention_state,
            attachment_state: self.attachment_state,
            focus: ChatFocus::Input,
            history_state: self.history_state,
            slash_state: self.slash_state,
            session_id: self.session_id,
            input: self.input,
            scroll_offset: self.scroll_offset,
        }
    }
}

/// State of the per-session usage panel.
pub struct UsagePanel {
    /// Page restored when the panel closes.
    pub restore: UsageRestore,
    /// Vertical panel-content scroll offset.
    pub scroll_offset: u16,
    /// Recorded usage loaded when the panel opened or the store last
    /// recorded usage for the session; running turns' live usage is folded
    /// in at render time.
    pub usage: SessionUsage,
}

/// Session page restored when the usage panel closes.
pub enum UsageRestore {
    /// Restore the prompt composer that ran `/usage`.
    Prompt(Box<PromptModeSnapshot>),
    /// Restore the session view that pressed `u`.
    View(ConfirmationViewMode),
}

impl UsageRestore {
    /// Returns the session whose usage the panel shows.
    pub fn session_id(&self) -> &SessionId {
        match self {
            Self::Prompt(snapshot) => &snapshot.session_id,
            Self::View(view) => &view.session_id,
        }
    }

    /// Returns the transcript scroll position painted behind the panel.
    pub fn scroll_offset(&self) -> Option<usize> {
        match self {
            Self::Prompt(snapshot) => snapshot.scroll_offset,
            Self::View(view) => view.scroll_offset,
        }
    }

    /// Restores the originating page.
    #[must_use]
    pub fn into_mode(self) -> AppMode {
        match self {
            Self::Prompt(snapshot) => snapshot.into_prompt_mode(),
            Self::View(view) => view.into_view_mode(),
        }
    }
}

/// Originating mode restored when leaving a diff preview.
///
/// A diff preview replaces the whole page, so the composer or question state it
/// was opened from is captured here and restored on exit. `None` on the diff
/// mode restores session view instead.
pub enum DiffRestoreTarget {
    /// Restore the prompt composer opened from prompt chat focus.
    Prompt(PromptModeSnapshot),
    /// Restore the question flow opened from question chat focus.
    Question(QuestionModeSnapshot),
}

impl DiffRestoreTarget {
    /// Reconstructs the originating `AppMode` for this restore target.
    #[must_use]
    pub fn into_mode(self) -> AppMode {
        match self {
            DiffRestoreTarget::Prompt(snapshot) => snapshot.into_prompt_mode(),
            DiffRestoreTarget::Question(snapshot) => snapshot.into_question_mode(),
        }
    }
}

/// Returns whether the visible diff may collect and submit diff comments.
pub(crate) fn allows_diff_line_comment_reply(
    session: &Session,
    restore: Option<&DiffRestoreTarget>,
) -> bool {
    !matches!(restore, Some(DiffRestoreTarget::Question(_)))
        && session.status.allows_chat_composer()
}

/// Tracks which panel has input focus on the session chat page.
///
/// Both the prompt composer and the question panel share this focus model:
/// `Tab` moves focus to the transcript for scrolling and back to the bottom
/// input panel.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ChatFocus {
    /// Bottom input panel is focused for typing, option navigation, or
    /// submission.
    #[default]
    Input,
    /// Chat output area is focused for scrolling.
    Chat,
}

/// Represents the active UI mode for the application.
pub enum AppMode {
    /// Inspects and controls saved graphs for one session.
    ExecutionGraph(Box<super::execution_graph::GraphView>),
    /// Explicit project registration, discovery, and startup suggestion.
    ProjectCatalog {
        /// Current project dialog state.
        dialog: crate::presentation::project_catalog::ProjectCatalogDialog,
    },
    /// Displays the active top-level list tab.
    List,
    /// Displays the session creation selector above the sessions list.
    SessionCreation {
        /// Highlighted session creation option.
        selected_option_index: usize,
    },
    /// Displays an advisory before opening the session creation selector.
    PreCommitHookWarning {
        /// Full warning text, installation commands, and future-enforcement
        /// guidance.
        message: String,
    },
    /// Displays the picker that chooses the platform Sync project of the
    /// active project, opened from the Platform tab.
    SyncProjectPicker {
        /// Choices, highlight, and the request the list waits for.
        picker: Box<crate::presentation::sync_project_picker::SyncProjectPicker>,
    },
    /// Displays the active Sync project's work queue with multi-select task
    /// spawning, opened from the Sessions list.
    SyncQueuePicker {
        /// Queue items, highlight, selection set, and filter state.
        picker: Box<crate::presentation::sync_queue_picker::SyncQueuePicker>,
    },
    /// Displays the MRU-ordered project switcher popup above the sessions
    /// list.
    ProjectSwitcher {
        /// Highlighted project row in most-recently-opened order.
        selected_option_index: usize,
    },
    /// Displays a generic binary-choice confirmation overlay.
    Confirmation {
        /// Semantic action represented by the two visible choices.
        confirmation_intent: ConfirmationIntent,
        /// Body text explaining the decision.
        confirmation_message: String,
        /// Short title for the confirmation popup.
        confirmation_title: String,
        /// View state to restore when dismissing a session-scoped
        /// confirmation.
        restore_view: Option<ConfirmationViewMode>,
        /// Session affected by the action, when session-scoped.
        session_id: Option<SessionId>,
        /// Highlighted first or second option index.
        selected_confirmation_index: usize,
    },
    /// Informational popup displayed above the list for action failures such
    /// as a failed project switch. Explicit project sync uses the non-modal
    /// status bar instead.
    SyncBlockedPopup {
        /// Project name the reported action applies to, when the action was
        /// scoped to one project.
        project_name: Option<String>,
        /// Repository default branch used as sync target. Stays `None` for
        /// actions that have no branch target, such as a project switch.
        default_branch: Option<String>,
        /// Whether the reported action is still running in the background.
        is_loading: bool,
        /// Body text describing the current action state or final outcome.
        message: String,
        /// Popup title describing the reported action.
        title: String,
    },
    /// Informational popup rendered above session view for review-request
    /// workflows.
    ViewInfoPopup {
        /// Whether the background review-request workflow is still running.
        is_loading: bool,
        /// Spinner label rendered while the popup remains in the loading
        /// state.
        loading_label: String,
        /// Body text describing the current review-request outcome.
        message: String,
        /// View state restored after the popup is dismissed.
        restore_view: ConfirmationViewMode,
        /// Popup title describing the current review-request phase.
        title: String,
    },
    /// `ChatGPT` plan sign-in popup rendered above the prompt composer that
    /// opened it.
    ChatGptSignIn {
        /// Sign-in step, target model, and composer restored afterwards.
        dialog: Box<crate::presentation::chatgpt_sign_in::ChatGptSignInDialog>,
    },
    /// Harness provider API key popup rendered above the prompt composer
    /// that opened it.
    ApiKeyInput {
        /// Pasted key, step, target model, and composer restored afterwards.
        dialog: Box<crate::presentation::api_key::ApiKeyDialog>,
    },
    /// Launch-configuration selector overlay opened from session view when
    /// multiple entries are configured.
    LaunchConfigurationSelector {
        /// Available launch configurations in display/selection order.
        commands: Vec<String>,
        /// View state restored after launch-configuration selection or cancel.
        restore_view: ConfirmationViewMode,
        /// Highlighted launch-configuration index in `commands`.
        selected_command_index: usize,
    },
    /// Session-view popup that collects an optional remote branch name before
    /// publishing or refreshing the current forge review request.
    PublishBranchInput {
        /// Default remote branch name used when users leave the field blank.
        default_branch_name: String,
        /// Editable remote branch name. An empty value keeps the default push
        /// target for the session branch before review-request publication.
        input: InputState,
        /// Existing upstream reference, when the session branch already tracks
        /// one remote branch and the input must stay locked.
        locked_upstream_ref: Option<String>,
        /// Publish action that will run when users confirm the popup.
        publish_branch_action: PublishBranchAction,
        /// View state restored after publish or cancel.
        restore_view: ConfirmationViewMode,
    },
    /// Session-view popup that asks the user to confirm where the session
    /// publishes before it pushes to or fetches from a remote.
    RemoteConfirmation {
        /// The addresses shown, what the popup offers, and the action it
        /// holds back.
        confirmation: Box<super::remote_confirmation::RemoteConfirmation>,
        /// View state restored after the choice or cancel.
        restore_view: ConfirmationViewMode,
    },
    /// Popup, over the session view or the graph inspector, that asks the
    /// user to allow publishing the session's node branches.
    NodePublishConsent {
        /// The question, what it names, and what its keys do.
        prompt: Box<super::node_publish_consent::NodePublishConsentPrompt>,
        /// The page the popup opened over, restored when it closes.
        restore: super::session_document::SessionDocumentRestore,
    },
    /// List popup that asks the user to confirm where the project's own
    /// branch syncs before it pulls from or pushes to a remote.
    ProjectRemoteConfirmation {
        /// Project whose sync the popup holds back.
        project_id: i64,
        /// The addresses shown and what the popup offers.
        prompt: Box<super::remote_confirmation::RemotePrompt>,
    },
    /// Session chat composer for the first prompt or a follow-up reply.
    Prompt {
        /// Active `@`-mention dropdown state for file and directory lookup.
        at_mention_state: Option<PromptAtMentionState>,
        /// Ordered local image attachments referenced by inline placeholders in
        /// `input`.
        attachment_state: PromptAttachmentState,
        /// Panel that currently receives key input: the composer or the chat
        /// transcript above it.
        focus: ChatFocus,
        /// Prompt-history navigation state for `Up`/`Down`.
        history_state: PromptHistoryState,
        /// Slash-command selection state for the current prompt input.
        slash_state: PromptSlashState,
        /// Session whose prompt composer is currently active.
        session_id: SessionId,
        /// Editable prompt text, including inline attachment placeholders.
        input: InputState,
        /// Scroll position applied to the session transcript above the
        /// composer.
        scroll_offset: Option<usize>,
    },
    /// Displays one session transcript without an active input panel.
    View {
        /// Session whose transcript is visible.
        session_id: SessionId,
        /// Scroll position applied to the transcript.
        scroll_offset: Option<usize>,
    },
    /// Displays an immediately responsive loading page while the full session
    /// diff is computed outside the foreground event loop.
    DiffLoading {
        /// Scroll position restored when loading ends without opening diff.
        fallback_view_scroll_offset: Option<usize>,
        /// Request generation used to ignore a completion after cancellation.
        request_id: u64,
        /// Captured composer or question state restored when loading is
        /// canceled or produces no changes.
        restore: Option<Box<DiffRestoreTarget>>,
        /// Session whose diff is loading.
        session_id: SessionId,
        /// Sidebar section to focus when the diff finishes loading.
        sidebar_focus: DiffSidebarFocus,
    },
    /// Focused diff view with file-tree navigation and independent scrolling.
    Diff {
        /// Raw git diff rendered in the right-hand panel.
        diff: String,
        /// Selected file or folder in the left explorer tree.
        file_explorer_selected_index: usize,
        /// Panel currently receiving changed-file navigation input.
        focus: DiffFocus,
        /// File and inline comments accumulated for the next turn.
        line_comments: DiffLineComments,
        /// Sticky rendered-markdown preview state for the selected file.
        preview: DiffPreview,
        /// Optional linked review-request comments rendered below the files.
        review_comments: Option<DiffReviewComments>,
        /// Captured composer or question state restored when leaving diff, if
        /// the diff was opened from an editing page. `None` restores to `View`
        /// mode. Boxed to keep the `Diff` variant small.
        restore: Option<Box<DiffRestoreTarget>>,
        /// Cached max scroll bound for the current content-area and selection.
        scroll_cache: Option<DiffScrollCache>,
        /// Vertical offset inside the rendered right panel.
        scroll_offset: u16,
        /// Addition or deletion selected in the right-hand diff panel.
        selected_diff_line_index: usize,
        /// Session whose diff is currently visible.
        session_id: SessionId,
    },

    /// Interactive clarification flow that asks agent questions one-by-one.
    Question {
        /// File/directory mention dropdown state for the free-text input.
        at_mention_state: Option<PromptAtMentionState>,
        /// Pasted images referenced by `[Image #n]` placeholders in submitted
        /// answers and the free-text input.
        attachment_state: QuestionAttachmentState,
        /// Session receiving the follow-up clarification reply.
        session_id: SessionId,
        /// Ordered clarification prompts emitted by the model.
        questions: Vec<QuestionItem>,
        /// Collected user responses aligned to `questions`.
        responses: Vec<String>,
        /// Active question index inside `questions`.
        current_index: usize,
        /// Which panel currently owns keyboard focus.
        focus: ChatFocus,
        /// Editable response input for the active question.
        input: InputState,
        /// Scroll position applied to the session transcript above the
        /// question panel.
        scroll_offset: Option<usize>,
        /// Highlighted option index when the current question has predefined
        /// options. `None` means free-text input is active.
        selected_option_index: Option<usize>,
    },

    /// Displays one session's token usage and estimated cost above the
    /// session page that opened it.
    Usage(Box<UsagePanel>),

    /// Displays one session's shared notes document above the session view
    /// or graph inspector that opened it; its one action clears it.
    SessionDocument(Box<super::session_document::SessionDocumentPanel>),

    /// Displays one harness session's trajectory as a collapsible tree
    /// beside an inspector, in place of the session view that opened it.
    Trajectory(Box<super::trajectory::TrajectoryPanel>),

    /// Displays context-sensitive keybindings above the originating page.
    Help {
        /// Originating page state used for help content and restoration.
        context: HelpContext,
        /// Vertical help-content scroll offset.
        scroll_offset: u16,
    },
}

impl AppMode {
    /// Consumes the mode and returns the pasted images owned by its prompt
    /// composer or clarification answers, for cleanup.
    ///
    /// Diff modes return the images of the composer or question state saved
    /// in their restore target.
    #[must_use]
    pub fn into_input_attachments(self) -> Vec<PromptAttachment> {
        match self {
            Self::Prompt {
                attachment_state, ..
            } => attachment_state
                .attachments
                .into_iter()
                .chain(attachment_state.archived_attachments)
                .collect(),
            Self::Question {
                attachment_state, ..
            } => attachment_state.into_attachments(),
            Self::Diff { restore, .. } | Self::DiffLoading { restore, .. } => {
                restore.map_or_default(|restore| restore.into_mode().into_input_attachments())
            }
            _ => Vec::new(),
        }
    }

    /// Returns the session and input of the prompt composer this mode holds,
    /// whether open or saved behind a diff, usage panel, or popup that
    /// restores it.
    pub(crate) fn prompt_composer_input(&self) -> Option<(&SessionId, &InputState)> {
        let snapshot = match self {
            Self::Prompt {
                input, session_id, ..
            } => return Some((session_id, input)),
            Self::Diff { restore, .. } | Self::DiffLoading { restore, .. } => {
                let Some(DiffRestoreTarget::Prompt(snapshot)) = restore.as_deref() else {
                    return None;
                };

                snapshot
            }
            Self::Usage(panel) => {
                let UsageRestore::Prompt(snapshot) = &panel.restore else {
                    return None;
                };

                snapshot.as_ref()
            }
            Self::ApiKeyInput { dialog } => &dialog.restore,
            Self::ChatGptSignIn { dialog } => &dialog.restore,
            _ => return None,
        };

        Some((&snapshot.session_id, &snapshot.input))
    }

    /// Returns the open `@`-mention lookup of the prompt composer, question
    /// answer, or diff comment currently being edited.
    pub(crate) fn active_at_mention_mut(&mut self) -> Option<ActiveAtMention<'_>> {
        match self {
            Self::Prompt {
                at_mention_state: Some(state),
                input,
                session_id,
                ..
            }
            | Self::Question {
                at_mention_state: Some(state),
                input,
                session_id,
                ..
            } => Some(ActiveAtMention {
                input,
                session_id,
                state,
            }),
            Self::Diff {
                line_comments:
                    DiffLineComments {
                        at_mention_state: Some(state),
                        comments,
                        editing_index: Some(editing_index),
                        ..
                    },
                session_id,
                ..
            } => Some(ActiveAtMention {
                input: &comments.get(*editing_index)?.input,
                session_id,
                state,
            }),
            _ => None,
        }
    }
}

/// Mutable view of one open `@`-mention lookup and the input that owns it.
pub(crate) struct ActiveAtMention<'a> {
    /// Input whose `@` token drives the lookup query.
    pub(crate) input: &'a InputState,
    /// Session whose worktree backs the lookup.
    pub(crate) session_id: &'a SessionId,
    /// Lookup entries, selection, and description cache.
    pub(crate) state: &'a mut PromptAtMentionState,
}

/// Captures which page opened the help overlay so it can be restored on close.
pub enum HelpContext {
    /// Generic list-mode help context with precomputed keybindings.
    List {
        /// Keybinding entries for the active list tab.
        keybindings: Vec<HelpAction>,
    },
    /// Session-view help context and action availability.
    View {
        /// Whether the session may be forked.
        can_fork_session: bool,
        /// Whether the session branch may enter the merge queue.
        can_merge_session_branch: bool,
        /// Whether the session worktree may be opened externally.
        can_open_worktree: bool,
        /// Whether `Ctrl+c` removes queued prompts restored after a restart.
        can_remove_held_queued_messages: bool,
        /// Whether a staged draft session may begin its first turn.
        can_start_staged_session: bool,
        /// Whether queued chat messages may join the running turn now.
        can_steer_queued_messages: bool,
        /// Whether linked forge review comments may be opened.
        can_view_review_comments: bool,
        /// Choice the session offers about its task on the platform's Sync,
        /// when that waits for the user.
        platform_task_choice: Option<PlatformTaskChoice>,
        /// Pull-request publication action currently available.
        publish_pull_request_action: Option<PublishBranchAction>,
        /// Pull-request merge currently available on the forge.
        review_request_merge_action: Option<ReviewRequestMergeAction>,
        /// Review-request watch action currently available.
        review_watch_toggle: Option<ReviewWatchToggle>,
        /// Session whose view opened help.
        session_id: SessionId,
        /// Session lifecycle projection used to derive help actions.
        session_state: ViewSessionState,
        /// Transcript scroll position to restore.
        scroll_offset: Option<usize>,
    },
    /// Diff-view help context and restorable diff state.
    Diff {
        /// Whether this session may collect diff comments for a reply.
        can_comment: bool,
        /// Whether linked review comments may be selected and sent to the
        /// agent.
        can_reply_review_comments: bool,
        /// Raw git diff to restore after help closes.
        diff: String,
        /// Selected file-tree row to restore.
        file_explorer_selected_index: usize,
        /// Panel that held keyboard focus before help opened.
        focus: DiffFocus,
        /// File and inline comments accumulated before help opened.
        line_comments: DiffLineComments,
        /// Rendered-markdown preview state to restore.
        preview: DiffPreview,
        /// Optional linked review-request comments to restore.
        review_comments: Option<Box<DiffReviewComments>>,
        /// Preserved diff restore target so the help→diff→exit path can still
        /// return to the originating page when the diff was opened from there.
        /// Boxed to keep the `Diff` variant small.
        restore: Option<Box<DiffRestoreTarget>>,
        /// Session whose diff is visible.
        session_id: SessionId,
        /// Diff-panel scroll position to restore.
        scroll_offset: u16,
        /// Addition or deletion selected before help opened.
        selected_diff_line_index: usize,
    },
}

impl HelpContext {
    /// Returns projected keybinding entries for the originating page.
    pub fn keybindings(&self) -> Vec<HelpAction> {
        match self {
            HelpContext::View {
                can_fork_session,
                can_merge_session_branch,
                can_open_worktree,
                can_remove_held_queued_messages,
                can_start_staged_session,
                can_steer_queued_messages,
                can_view_review_comments,
                platform_task_choice,
                publish_pull_request_action,
                review_request_merge_action,
                review_watch_toggle,
                session_state,
                ..
            } => help_action::view_actions_with_review_request(
                ViewHelpState {
                    can_fork_session: ViewActionAvailability::from_bool(*can_fork_session),
                    can_merge_session_branch: ViewActionAvailability::from_bool(
                        *can_merge_session_branch,
                    ),
                    can_open_worktree: ViewActionAvailability::from_bool(*can_open_worktree),
                    can_remove_held_queued_messages: ViewActionAvailability::from_bool(
                        *can_remove_held_queued_messages,
                    ),
                    can_start_staged_session: ViewActionAvailability::from_bool(
                        *can_start_staged_session,
                    ),
                    can_steer_queued_messages: ViewActionAvailability::from_bool(
                        *can_steer_queued_messages,
                    ),
                    platform_task_choice: *platform_task_choice,
                    publish_pull_request_action: *publish_pull_request_action,
                    review_request_merge_action: *review_request_merge_action,
                    session_state: *session_state,
                },
                *can_view_review_comments,
                *review_watch_toggle,
            ),
            HelpContext::List { keybindings } => keybindings.clone(),
            HelpContext::Diff {
                can_comment,
                can_reply_review_comments,
                review_comments,
                ..
            } => help_action::diff_actions(
                *can_comment,
                DiffReviewCommentHelp::new(review_comments.is_some(), *can_reply_review_comments),
            ),
        }
    }

    /// Reconstructs the `AppMode` that was active before help was opened.
    pub fn restore_mode(self) -> AppMode {
        match self {
            HelpContext::List { .. } => AppMode::List,
            HelpContext::View {
                publish_pull_request_action: _,
                session_id,
                scroll_offset,
                ..
            } => AppMode::View {
                session_id,
                scroll_offset,
            },
            HelpContext::Diff {
                can_comment: _,
                can_reply_review_comments: _,
                diff,
                file_explorer_selected_index,
                focus,
                line_comments,
                preview,
                review_comments,
                restore,
                selected_diff_line_index,
                session_id,
                scroll_offset,
            } => AppMode::Diff {
                diff,
                file_explorer_selected_index,
                focus,
                line_comments,
                preview,
                review_comments: review_comments.map(|review_comments| *review_comments),
                restore,
                scroll_cache: None,
                selected_diff_line_index,
                session_id,
                scroll_offset,
            },
        }
    }

    /// Display title for the help overlay header.
    pub fn title(&self) -> &'static str {
        "Keybindings"
    }
}

#[cfg(test)]
#[path = "app_mode_test.rs"]
mod tests;
