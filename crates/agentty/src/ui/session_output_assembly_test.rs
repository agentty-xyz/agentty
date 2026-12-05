//! Session output assembly unit tests covering transcript sections, queued
//! messages, user prompts, and loaders.

use std::rc::Rc;
use std::sync::Arc;

use ag_contracts::{OutputEvent, OutputKind};
use ratatui::text::Line;

use super::{
    QueueHint, SESSION_OUTPUT_BLOCK_ORDER, SessionOutputAssembly, SessionOutputTranscriptSection,
    append_markdown_lines, append_queued_entries, append_transient_message, append_user_prompt,
    output_assembly, output_body, protect_user_prompt_indentation, typed_transcript_sections,
};
use crate::domain::session::{QueuedMessage, Session, Status};
use crate::domain::session_message::{SessionMessage, SessionMessageKind, SessionTranscript};
use crate::domain::transient_message::{
    QueuedAction, TransientMessage, TransientMessageAnchor, TransientMessageBody,
    TransientMessageSlot,
};
use crate::domain::turn_prompt::TurnPrompt;
use crate::domain::turn_timeline::TurnTimeline;
use crate::ui::session_output_line::OutputLines;
use crate::ui::{markdown, session_format, style};

fn queued_message(order: u64, text: &str) -> QueuedMessage {
    QueuedMessage::new(order, TurnPrompt::from_text(text.to_string()))
}

#[test]
fn test_cached_messages_preserve_spacing_for_empty_and_visible_content() {
    // Arrange
    for kind in [
        SessionMessageKind::UserPrompt,
        SessionMessageKind::AgentPrompt,
        SessionMessageKind::AssistantAnswer,
        SessionMessageKind::ActivitySummary,
        SessionMessageKind::WorkflowNotice,
    ] {
        for content in ["", " \n", "**Content**\n\n"] {
            let mut session = crate::test_support::session_fixture("spacing", Status::Review);
            session.transcript = Some(SessionTranscript::new(vec![
                SessionMessage::new(0, SessionMessageKind::AssistantAnswer, "Earlier answer"),
                SessionMessage::new(1, kind, content),
            ]));

            // Act
            let uncached =
                output_assembly(&session, 80, None, None).into_output_body(Rc::default());
            let cached = output_body(&session, 80, None, None);

            // Assert
            assert_eq!(
                body_texts(&cached.lines),
                body_texts(&uncached.lines),
                "{kind:?}: {content:?}"
            );
        }
    }
}

#[test]
fn test_message_segments_survive_updates_and_prune_removed_history() {
    // Arrange
    let mut session = crate::test_support::session_fixture("segments", Status::Review);
    let mut messages = (0..128)
        .map(|position| {
            SessionMessage::conversation(
                position,
                SessionMessageKind::AssistantAnswer,
                format!("**Answer {position}**"),
            )
        })
        .collect::<Vec<_>>();
    session.transcript = Some(SessionTranscript::new(messages.clone()));
    let markdown = markdown::MarkdownRenderCache::default();
    let first = output_body(&session, 80, Some(&markdown), None);
    let initial_lines = Arc::clone(&first.message_cache.entries.borrow()[&0].lines);

    // Act
    messages.push(SessionMessage::conversation(
        128,
        SessionMessageKind::AssistantAnswer,
        "New answer",
    ));
    session.transcript = Some(SessionTranscript::new(messages.clone()));
    let appended = output_body(
        &session,
        80,
        Some(&markdown),
        Some(Rc::clone(&first.message_cache)),
    );

    // Assert
    assert!(Arc::ptr_eq(
        &initial_lines,
        &appended.message_cache.entries.borrow()[&0].lines
    ));
    assert_eq!(appended.message_cache.entries.borrow().len(), 129);
    assert!(
        body_texts(&appended.lines)
            .iter()
            .any(|line| line == "New answer")
    );

    // Act
    messages[0].content = "Edited answer".into();
    messages.remove(1);
    session.transcript = Some(SessionTranscript::new(messages));
    let edited = output_body(
        &session,
        80,
        Some(&markdown),
        Some(Rc::clone(&appended.message_cache)),
    );

    // Assert
    assert!(!Arc::ptr_eq(
        &initial_lines,
        &edited.message_cache.entries.borrow()[&0].lines
    ));
    assert!(!edited.message_cache.entries.borrow().contains_key(&1));
    assert!(
        body_texts(&edited.lines)
            .iter()
            .any(|line| line == "Edited answer")
    );
    assert!(
        body_texts(&first.lines)
            .iter()
            .any(|line| line == "Answer 0")
    );

    // Act
    let edited_lines = Arc::clone(&edited.message_cache.entries.borrow()[&0].lines);
    markdown.bump_version();
    let invalidated = output_body(
        &session,
        80,
        Some(&markdown),
        Some(Rc::clone(&edited.message_cache)),
    );

    // Assert
    assert!(!Arc::ptr_eq(
        &edited_lines,
        &invalidated.message_cache.entries.borrow()[&0].lines
    ));

    // Act
    let previous_lines = Arc::clone(&invalidated.message_cache.entries.borrow()[&0].lines);
    let resized = output_body(
        &session,
        6,
        Some(&markdown),
        Some(Rc::clone(&invalidated.message_cache)),
    );

    // Assert
    assert!(!Arc::ptr_eq(
        &previous_lines,
        &resized.message_cache.entries.borrow()[&0].lines
    ));
    assert!(resized.lines.len() > invalidated.lines.len());

    // Act
    session.transcript = None;
    let cleared = output_body(
        &session,
        80,
        Some(&markdown),
        Some(Rc::clone(&invalidated.message_cache)),
    );

    // Assert
    assert!(cleared.message_cache.entries.borrow().is_empty());
}

/// Shows a fresh snapshot of `timeline` as `session`'s live timeline.
fn show_timeline(session: &mut Session, timeline: &mut TurnTimeline) {
    session.transient_messages.upsert(TransientMessage {
        anchor: TransientMessageAnchor::AfterActiveTurn,
        body: TransientMessageBody::Timeline(Arc::new(timeline.snapshot())),
        lifecycle: crate::domain::transient_message::TransientMessageLifecycle::ClearOnNewTurn,
        slot: TransientMessageSlot::Turn,
        turn_position: None,
    });
}

#[test]
fn test_timeline_cache_keeps_only_visible_steps_and_shares_unchanged_ones() {
    // Arrange
    let mut session = crate::test_support::session_fixture("timeline", Status::InProgress);
    let mut timeline = TurnTimeline::default();
    for id in 0..402 {
        timeline.observe_output(
            OutputEvent::Started {
                id,
                kind: OutputKind::Message,
            },
            0,
        );
        timeline.observe_output(
            OutputEvent::Completed {
                id,
                text: format!("Step {id}."),
            },
            0,
        );
    }
    for event in [
        ag_contracts::ActivityEvent {
            kind: ag_contracts::ActivityKind::Read,
            status: ag_contracts::ActivityStatus::Completed,
            ..crate::test_support::activity_event("read")
        },
        ag_contracts::ActivityEvent {
            status: ag_contracts::ActivityStatus::Completed,
            ..crate::test_support::activity_event("done")
        },
        crate::test_support::activity_event("call"),
    ] {
        timeline.observe_activity(event, 0);
    }
    show_timeline(&mut session, &mut timeline);
    let cache = Rc::new(super::TranscriptRenderCache::default());
    output_body(&session, 80, None, Some(Rc::clone(&cache)));
    let first_parts = cache.timeline_parts.borrow().len();

    // Act
    output_body(&session, 80, None, Some(Rc::clone(&cache)));
    let reused = cache.timeline_parts.borrow().len();
    for id in 402..410 {
        timeline.observe_output(
            OutputEvent::Started {
                id,
                kind: OutputKind::Message,
            },
            0,
        );
    }
    show_timeline(&mut session, &mut timeline);
    output_body(&session, 80, None, Some(Rc::clone(&cache)));
    let hidden_steps = session
        .live_timeline()
        .map(|snapshot| snapshot.hidden_steps);
    output_body(&session, 80, None, Some(Rc::clone(&cache)));
    let pruned = cache.timeline_parts.borrow().len();
    session.status = Status::Review;
    output_body(&session, 80, None, Some(Rc::clone(&cache)));
    let cleared = cache.timeline_parts.borrow().len();

    // Assert
    assert_eq!(first_parts, 400);
    assert_eq!(reused, first_parts);
    assert_eq!(hidden_steps, Some(10));
    assert_eq!(pruned, 400);
    assert!(
        cache
            .timeline_parts
            .borrow()
            .keys()
            .all(|part| part.step >= 10)
    );
    assert_eq!(cleared, 0);
}

#[test]
fn test_timeline_cache_never_reuses_a_previous_turns_parts() {
    // Arrange
    let mut session = crate::test_support::session_fixture("turns", Status::InProgress);
    let cache = Rc::new(super::TranscriptRenderCache::default());
    let turn = |command: &str| {
        let mut timeline = TurnTimeline::default();
        timeline.observe_activity(
            ag_contracts::ActivityEvent {
                input: Some(command.into()),
                status: ag_contracts::ActivityStatus::Completed,
                ..crate::test_support::activity_event("call")
            },
            0,
        );

        timeline
    };
    let text = |body: &super::SessionOutputBody| {
        body.lines
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n")
    };
    show_timeline(&mut session, &mut turn("first-command"));
    output_body(&session, 80, None, Some(Rc::clone(&cache)));

    // Act
    show_timeline(&mut session, &mut turn("second-command"));
    let second = output_body(&session, 80, None, Some(Rc::clone(&cache)));

    // Assert
    let second_text = text(&second);
    assert!(second_text.contains("second-command"), "{second_text}");
    assert!(!second_text.contains("first-command"));
    assert!(second_text.contains("1 tool · 1 command"), "{second_text}");
    assert_eq!(cache.timeline_parts.borrow().len(), 1);
}

#[test]
fn test_section_display_text_handles_empty_and_markdown_sections() {
    // Arrange
    let empty_section = SessionOutputTranscriptSection::Empty;
    let markdown_section = SessionOutputTranscriptSection::Markdown("draft preview".to_string());

    // Act
    let empty_text = section_display_text(&empty_section);
    let markdown_text = section_display_text(&markdown_section);

    // Assert
    assert!(empty_section.is_empty());
    assert!(!markdown_section.is_empty());
    assert_eq!(empty_text, "");
    assert_eq!(markdown_text, "draft preview");
}

#[test]
fn test_queued_messages_skip_blank_entries() {
    // Arrange
    let mut lines = OutputLines::default();
    let queued_messages = vec![
        queued_message(0, " \n\t"),
        queued_message(1, "queued reply"),
    ];

    // Act
    append_queued_entries(&mut lines, &[], &queued_messages, QueueHint::None, 80);

    // Assert
    assert_eq!(
        lines.iter().map(ToString::to_string).collect::<Vec<_>>(),
        ["", "≡ queued › queued reply", ""]
    );
}

#[test]
fn steerable_queued_messages_end_with_a_send_now_hint() {
    // Arrange
    let mut lines = OutputLines::default();
    let queued_messages = vec![queued_message(1, "also add tests")];

    // Act
    let queued_line_indices =
        append_queued_entries(&mut lines, &[], &queued_messages, QueueHint::SteerNow, 80);

    // Assert
    assert_eq!(
        lines.iter().map(ToString::to_string).collect::<Vec<_>>(),
        [
            "",
            "≡ queued › also add tests",
            session_format::STEER_HINT_TEXT,
            ""
        ]
    );
    assert_eq!(queued_line_indices, [1]);
}

#[test]
fn restored_queued_messages_end_with_how_they_run_or_leave() {
    // Arrange
    let mut lines = OutputLines::default();
    let queued_messages = vec![crate::domain::session::QueuedMessage::restored(
        0,
        crate::domain::turn_prompt::TurnPrompt::from_text("restored".to_string()),
    )];

    // Act
    append_queued_entries(
        &mut lines,
        &[],
        &queued_messages,
        QueueHint::RestoredWait,
        120,
    );

    // Assert
    assert_eq!(
        lines.iter().map(ToString::to_string).collect::<Vec<_>>(),
        [
            "",
            "≡ queued › restored",
            session_format::HELD_QUEUE_HINT_TEXT,
            ""
        ]
    );
}

#[test]
fn restored_queue_hint_shows_only_where_ctrl_c_and_routing_reach_it() {
    // Arrange
    let hint = |status, queued_message| {
        let mut session = crate::test_support::SessionFixtureBuilder::new()
            .status(status)
            .build();
        session.queued_messages = vec![queued_message];

        QueueHint::for_session(&session)
    };
    let restored = || {
        QueuedMessage::restored(
            0,
            crate::domain::turn_prompt::TurnPrompt::from_text("restored".to_string()),
        )
    };

    // Act / Assert
    for status in [Status::Review, Status::Watching, Status::AgentReview] {
        assert_eq!(hint(status, restored()), QueueHint::RestoredWait);
    }
    for status in [Status::Question, Status::Draft, Status::InProgress] {
        assert_eq!(hint(status, restored()), QueueHint::None);
    }
    assert_eq!(
        hint(Status::Review, queued_message(0, "sent")),
        QueueHint::None
    );
    assert_eq!(
        hint(
            Status::InProgress,
            queued_message(0, "steer").with_steering(true)
        ),
        QueueHint::SteerNow
    );
}

#[test]
fn test_empty_preparation_marker_preserves_draft_output_rows() {
    for messages in [
        vec![],
        vec![SessionMessage::conversation(
            0,
            SessionMessageKind::UserPrompt,
            "A saved prompt",
        )],
    ] {
        // Arrange
        let mut session = crate::test_support::session_fixture("preparing", Status::Draft);
        session.transcript = Some(SessionTranscript::new(messages));
        let expected = output_lines(&session, 80, None, None);
        session.transient_messages.upsert(TransientMessage {
            anchor: TransientMessageAnchor::Tail,
            body: TransientMessageBody::Plain(String::new()),
            lifecycle: crate::domain::transient_message::TransientMessageLifecycle::UntilResolved,
            slot: TransientMessageSlot::WorkspacePreparation,
            turn_position: None,
        });

        // Act
        let actual = output_lines(&session, 80, None, None);

        // Assert
        assert_eq!(actual.lines, expected.lines);
        assert_eq!(actual.transient_loader_line_index, None);
        assert!(session.allows_cancel_action());
    }
}

#[test]
fn test_transient_message_appender_skips_queued_actions() {
    // Arrange
    let mut lines = OutputLines::default();
    let message = TransientMessage {
        anchor: TransientMessageAnchor::Tail,
        body: TransientMessageBody::Queued(QueuedAction::new(
            0,
            "sync after this turn".to_string(),
        )),
        lifecycle: crate::domain::transient_message::TransientMessageLifecycle::UntilResolved,
        slot: TransientMessageSlot::SyncQueue,
        turn_position: None,
    };

    // Act
    let loader_line_index = append_transient_message(&mut lines, &message, 80, None);

    // Assert
    assert_eq!(loader_line_index, None);
    assert!(lines.is_empty());
}

#[test]
fn test_generated_review_prompt_is_hidden_behind_resolution_loader() {
    // Arrange
    let mut session = crate::test_support::SessionFixtureBuilder::new()
        .status(Status::InProgress)
        .build();
    session.transcript = Some(SessionTranscript::new(vec![
        SessionMessage::conversation(0, SessionMessageKind::UserPrompt, "initial request"),
        SessionMessage::conversation(1, SessionMessageKind::AssistantAnswer, "initial answer"),
        SessionMessage::conversation(
            2,
            SessionMessageKind::AgentPrompt,
            "Process the following selected forge review comments",
        ),
    ]));
    session.transient_messages.upsert(TransientMessage {
        anchor: TransientMessageAnchor::Tail,
        body: TransientMessageBody::Loading("Resolving 3 review comments...".to_string()),
        lifecycle: crate::domain::transient_message::TransientMessageLifecycle::UntilResolved,
        slot: TransientMessageSlot::GeneratedTurnProgress,
        turn_position: None,
    });

    // Act
    let output = output_lines(&session, 80, Some("Inspecting files"), None);
    let rendered_text = output
        .lines
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n");

    // Assert
    assert!(rendered_text.contains("initial request"));
    assert!(rendered_text.contains("initial answer"));
    assert!(rendered_text.contains("Resolving 3 review comments..."));
    assert!(!rendered_text.contains("Process the following"));
    assert!(!rendered_text.contains("Inspecting files"));
    assert!(output.active_loader_line_index.is_some());
    assert_eq!(output.transient_loader_line_index, None);
}

#[test]
fn test_queued_entries_follow_shared_submission_order() {
    // Arrange
    let mut lines = OutputLines::default();
    lines.push(Line::from("Active turn"));
    let transient_messages = vec![
        TransientMessage {
            anchor: TransientMessageAnchor::Tail,
            body: TransientMessageBody::Queued(QueuedAction::new(
                0,
                "sync after this turn".to_string(),
            )),
            lifecycle: crate::domain::transient_message::TransientMessageLifecycle::UntilResolved,
            slot: TransientMessageSlot::SyncQueue,
            turn_position: Some(1),
        },
        TransientMessage {
            anchor: TransientMessageAnchor::Tail,
            body: TransientMessageBody::Queued(QueuedAction::new(
                2,
                "publish review request".to_string(),
            )),
            lifecycle: crate::domain::transient_message::TransientMessageLifecycle::UntilResolved,
            slot: TransientMessageSlot::BranchPublish,
            turn_position: Some(1),
        },
    ];
    let queued_messages = vec![queued_message(1, "follow up")];

    // Act
    let queued_line_indices = append_queued_entries(
        &mut lines,
        &transient_messages,
        &queued_messages,
        QueueHint::None,
        80,
    );

    // Assert
    assert_eq!(
        lines.iter().map(ToString::to_string).collect::<Vec<_>>(),
        [
            "Active turn",
            "",
            "≡ sync after this turn",
            "≡ queued › follow up",
            "≡ publish review request",
            "",
        ]
    );
    assert_eq!(queued_line_indices, [2, 3, 4]);
}

#[test]
fn test_blank_user_prompt_does_not_add_output_lines() {
    // Arrange
    let mut lines = OutputLines::default();

    // Act
    append_user_prompt(&mut lines, " \n\t", 80, None);

    // Assert
    assert!(lines.is_empty());
}

#[test]
fn test_user_prompt_highlights_at_lookup_file() {
    // Arrange
    let mut lines = OutputLines::default();
    let lookup = "@crates/agentty/src/ui/markdown.rs";

    // Act
    append_user_prompt(
        &mut lines,
        &format!("Review {lookup} before replying"),
        80,
        None,
    );

    // Assert
    let lookup_span = lines
        .iter()
        .flat_map(|line| &line.spans)
        .find(|span| span.content.as_ref() == lookup)
        .expect("file lookup should render as one highlighted span");
    assert_eq!(lookup_span.style.fg, Some(style::palette::info()));
    assert_eq!(lookup_span.style.bg, Some(style::palette::surface_prompt()));
}

#[test]
fn test_zero_width_user_prompt_does_not_add_output_lines() {
    // Arrange
    let mut lines = OutputLines::default();

    // Act
    append_user_prompt(&mut lines, "\u{200b}", 80, None);

    // Assert
    assert!(lines.is_empty());
}

#[test]
fn test_zero_width_markdown_does_not_add_output_lines() {
    // Arrange
    let mut lines = OutputLines::default();

    // Act
    append_markdown_lines(&mut lines, "\u{200b}", 80, None);

    // Assert
    assert!(lines.is_empty());
}

#[test]
fn test_protected_prompt_falls_back_when_private_use_is_exhausted() {
    // Arrange
    let prompt_text = [
        0xe000..=0xf8ff,
        0x000f_0000..=0x000f_fffd,
        0x0010_0000..=0x0010_fffd,
    ]
    .into_iter()
    .flatten()
    .filter_map(char::from_u32)
    .collect::<String>();

    // Act
    let (protected_text, indent_marker) = protect_user_prompt_indentation(&prompt_text);

    // Assert
    assert_eq!(indent_marker, None);
    assert_eq!(protected_text, prompt_text);
}

#[test]
fn test_output_lines_places_queued_messages_after_active_turn() {
    // Arrange
    let mut session = crate::test_support::SessionFixtureBuilder::new()
        .status(Status::InProgress)
        .build();
    session.transcript = Some(SessionTranscript::new(vec![
        SessionMessage::conversation(0, SessionMessageKind::UserPrompt, "first prompt"),
        SessionMessage::conversation(1, SessionMessageKind::AssistantAnswer, "first answer"),
        SessionMessage::conversation(2, SessionMessageKind::UserPrompt, "active prompt"),
    ]));
    session.queued_messages = vec![queued_message(0, "queued reply")];

    // Act
    let output = output_lines(&session, 80, None, None)
        .lines
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n");

    // Assert
    let active_prompt_index = output
        .find("active prompt")
        .expect("active prompt should be rendered");
    let queued_reply_index = output
        .find("queued › queued reply")
        .expect("queued reply should be rendered");

    assert!(active_prompt_index < queued_reply_index);
}

/// Fully assembled session-output lines plus metadata derived during assembly.
pub(crate) struct SessionOutputLines {
    pub(crate) active_loader_line_index: Option<usize>,
    pub(crate) lines: Vec<Line<'static>>,
    pub(crate) queued_line_indices: Vec<usize>,
    pub(crate) transient_loader_line_index: Option<usize>,
}
/// Assembles a complete session-output panel in canonical display order.
pub(crate) fn output_lines(
    session: &Session,
    inner_width: usize,
    active_progress: Option<&str>,
    markdown_render_cache: Option<&markdown::MarkdownRenderCache>,
) -> SessionOutputLines {
    output_assembly(session, inner_width, active_progress, markdown_render_cache)
        .into_output_lines()
}
/// Returns display text for typed transcript sections in canonical order.
pub(crate) fn transcript_section_texts(
    status: Status,
    transcript: &SessionTranscript,
) -> (String, String, String) {
    let sections = typed_transcript_sections(status, transcript);

    (
        section_display_text(&sections.completed_turn),
        section_display_text(&sections.active_turn),
        section_display_text(&sections.trailing_notice),
    )
}
fn body_texts(lines: &OutputLines) -> Vec<String> {
    lines.iter().map(ToString::to_string).collect()
}

fn section_display_text(section: &SessionOutputTranscriptSection<'_>) -> String {
    match section {
        SessionOutputTranscriptSection::Empty => String::new(),
        SessionOutputTranscriptSection::Markdown(markdown) => markdown.clone(),
        SessionOutputTranscriptSection::Messages(messages) => {
            SessionTranscript::display_text_for_messages(messages)
        }
    }
}
/// Appends queued chat rows in submission order beneath the active turn.
pub(crate) fn append_queued_message_lines(
    lines: &mut Vec<Line<'static>>,
    queued_messages: &[QueuedMessage],
) {
    let mut output = OutputLines::default();
    output.extend(std::mem::take(lines));
    append_queued_entries(&mut output, &[], queued_messages, QueueHint::None, 80);
    lines.extend(output.iter().cloned());
}
/// Appends one user prompt block while retaining its prompt marker and shading.
pub(crate) fn append_user_prompt_markdown_lines(
    lines: &mut Vec<Line<'static>>,
    prompt_text: &str,
    inner_width: usize,
    markdown_render_cache: Option<&markdown::MarkdownRenderCache>,
) {
    let mut output = OutputLines::default();
    output.extend(std::mem::take(lines));
    append_user_prompt(&mut output, prompt_text, inner_width, markdown_render_cache);
    lines.extend(output.iter().cloned());
}
impl SessionOutputAssembly<'_> {
    fn into_output_lines(mut self) -> SessionOutputLines {
        for block in SESSION_OUTPUT_BLOCK_ORDER {
            self.append_block(block);
        }

        SessionOutputLines {
            active_loader_line_index: self.active_loader_line_index,
            lines: self.lines.iter().cloned().collect(),
            queued_line_indices: self.queued_line_indices,
            transient_loader_line_index: self.transient_loader_line_index,
        }
    }
}
