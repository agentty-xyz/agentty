//! Prompt-composer tests for image attachments, slash suggestions, and
//! prompt submission rendering.

use std::path::PathBuf;

use ag_protocol::render_prompt_text_for_agent;
use ag_session::test_support as model_fixture;

use super::{
    PendingImagePaste, PromptAttachment, PromptAttachmentState, PromptComposerState,
    PromptHistoryState, PromptSlashCommandSet, PromptSlashStage, PromptSlashState,
    PromptSuggestionItem, PromptSuggestionList, PromptSuggestionSelection,
    apply_attachment_input_command, build_prompt_slash_suggestion_list, command_description,
    current_line_delete_range, drain_prompt_submission, image_token_end_index,
    insert_prompt_local_image, insert_prompt_local_image_at, needs_space_after_image_placeholder,
    prompt_slash_option_count, resolve_prompt_slash_selection,
};
use crate::domain::agent::{
    AgentKind, AgentModel, AgentSelection, AgentSelectionMetadata, ConfiguredContextWindow,
    HarnessModelOption, HarnessModelStatus, ModelCost, ReasoningLevel, ResponseStyle, ServedModel,
};
use crate::domain::input::{INPUT_HISTORY_LIMIT, InputCommand, InputState};

fn insert_test_attachment(
    attachment_state: &mut PromptAttachmentState,
    input: &mut InputState,
    local_image_path: PathBuf,
) -> String {
    let mut history_state = PromptHistoryState::default();
    let mut slash_state = PromptSlashState::default();
    insert_prompt_local_image(
        attachment_state,
        &mut history_state,
        input,
        &mut slash_state,
        local_image_path,
    );

    attachment_state
        .attachments
        .last()
        .expect("attachment should be registered")
        .placeholder
        .clone()
}

#[test]
fn test_prompt_attachment_state_registers_images_in_placeholder_order() {
    // Arrange
    let mut attachment_state = PromptAttachmentState::default();

    // Act
    let first_placeholder =
        attachment_state.register_local_image(PathBuf::from("/tmp/first-image.png"), 0);
    let second_placeholder =
        attachment_state.register_local_image(PathBuf::from("/tmp/second-image.png"), 10);

    // Assert
    assert_eq!(first_placeholder, "[Image #1]");
    assert_eq!(second_placeholder, "[Image #2]");
    assert_eq!(attachment_state.attachments.len(), 2);
    let attachment = &attachment_state.attachments[1];
    assert_eq!(attachment.attachment_number, 2);
    assert_eq!(
        attachment.local_image_path,
        PathBuf::from("/tmp/second-image.png")
    );
    assert_eq!(attachment.placeholder, "[Image #2]");
}

#[test]
fn test_prompt_attachment_state_reset_clears_attachments_and_restarts_numbering() {
    // Arrange
    let mut attachment_state = PromptAttachmentState::default();
    let _ = attachment_state.register_local_image(PathBuf::from("/tmp/first-image.png"), 0);
    attachment_state.pending_image_paste = Some(PendingImagePaste {
        anchor: Some(0),
        request_id: 7,
    });
    let was_pasting_image = attachment_state.is_pasting_image();

    // Act
    attachment_state.reset();
    let placeholder =
        attachment_state.register_local_image(PathBuf::from("/tmp/second-image.png"), 0);

    // Assert
    assert!(was_pasting_image);
    assert!(!attachment_state.is_pasting_image());
    assert_eq!(attachment_state.attachments.len(), 1);
    assert_eq!(attachment_state.next_attachment_number, 2);
    assert_eq!(placeholder, "[Image #1]");
}

/// Returns attachment state with one running capture anchored at `anchor`.
fn pasting_attachment_state(anchor: Option<usize>) -> PromptAttachmentState {
    PromptAttachmentState {
        pending_image_paste: Some(PendingImagePaste {
            anchor,
            request_id: 1,
        }),
        ..PromptAttachmentState::default()
    }
}

/// Returns the running capture's anchor.
fn pending_image_paste_anchor(attachment_state: &PromptAttachmentState) -> Option<usize> {
    attachment_state
        .pending_image_paste
        .expect("capture should still be pending")
        .anchor
}

#[test]
fn test_prompt_attachment_state_shifts_pending_image_paste_anchor_across_edits() {
    // Arrange
    let input = InputState::default();
    let edits = [
        // Insertion before the anchor shifts it right.
        (Some(5), (1, 1, 4), Some(8)),
        // Deletion before the anchor shifts it left.
        (Some(5), (1, 3, 1), Some(3)),
        // Typing at the anchor keeps the image before the typed text.
        (Some(5), (5, 5, 6), Some(5)),
        // Edits after the anchor leave it in place.
        (Some(5), (7, 9, 7), Some(5)),
        // Replacing text around the anchor moves it after the replacement.
        (Some(5), (3, 8, 4), Some(4)),
        // A dropped anchor stays dropped.
        (None, (0, 0, 1), None),
    ];

    for (anchor, (old_start, old_end, new_end), expected_anchor) in edits {
        let mut attachment_state = pasting_attachment_state(anchor);

        // Act
        attachment_state.sync_after_edit(&input, old_start, old_end, new_end);

        // Assert
        assert_eq!(
            pending_image_paste_anchor(&attachment_state),
            expected_anchor
        );
    }
}

#[test]
fn test_prompt_attachment_state_drops_pending_image_paste_anchor_on_text_replacement() {
    // Arrange
    let input = InputState::default();
    let mut history_restored = pasting_attachment_state(Some(3));
    let mut archived = pasting_attachment_state(Some(3));
    let mut draft_restored = pasting_attachment_state(Some(3));
    let mut idle = PromptAttachmentState::default();

    // Act
    history_restored.sync_after_history_restore(&input);
    archived.archive_current();
    draft_restored.restore_draft_revision(input.revision(), &input);
    idle.archive_current();

    // Assert
    assert_eq!(pending_image_paste_anchor(&history_restored), None);
    assert_eq!(pending_image_paste_anchor(&archived), None);
    assert_eq!(pending_image_paste_anchor(&draft_restored), None);
    assert!(!idle.is_pasting_image());
}

#[test]
fn test_insert_prompt_local_image_at_keeps_cursor_on_its_text() {
    // Arrange
    let cases = [
        // Cursor after the anchor moves past the placeholder and separator.
        (8, 4, "abc [Image #1] defgh", 19),
        // Cursor at the anchor ends after the placeholder and separator.
        (4, 4, "abc [Image #1] defgh", 15),
        // Cursor before the anchor stays put.
        (1, 4, "abc [Image #1] defgh", 1),
        // Anchors before whitespace add no separator.
        (8, 3, "abc[Image #1] defgh", 18),
        // Anchors past the text end are clamped.
        (8, 20, "abc defgh[Image #1]", 8),
    ];

    for (cursor, anchor, expected_text, expected_cursor) in cases {
        let mut attachment_state = PromptAttachmentState::default();
        let mut history_state = PromptHistoryState::default();
        let mut slash_state = PromptSlashState::default();
        let mut input = InputState::with_text("abc defgh".to_string());
        input.cursor = cursor;

        // Act
        insert_prompt_local_image_at(
            &mut attachment_state,
            &mut history_state,
            &mut input,
            &mut slash_state,
            PathBuf::from("/tmp/image.png"),
            anchor,
        );

        // Assert
        assert_eq!(input.text(), expected_text);
        assert_eq!(input.cursor, expected_cursor);
        assert_eq!(attachment_state.attachments.len(), 1);
    }
}

#[test]
fn restore_drained_tracks_attachments_whose_placeholders_remain() {
    // Arrange
    let mut drained_state = PromptAttachmentState::default();
    let mut input = InputState::default();
    insert_test_attachment(
        &mut drained_state,
        &mut input,
        PathBuf::from("/tmp/kept.png"),
    );
    input.insert_text(" and ");
    insert_test_attachment(
        &mut drained_state,
        &mut input,
        PathBuf::from("/tmp/dropped.png"),
    );
    let submission = drain_prompt_submission(&mut drained_state, &mut input);
    let restored_input = InputState::with_text("Use [Image #1] only".to_string());
    let mut attachment_state = PromptAttachmentState::default();

    // Act
    let missing = attachment_state.restore_drained(&restored_input, submission.attachments);
    let mut edited_input = restored_input.clone();
    edited_input.cursor = 4;
    let released = apply_attachment_input_command(
        &mut attachment_state,
        &mut edited_input,
        InputCommand::Insert('x'),
    );

    // Assert
    assert_eq!(
        missing
            .iter()
            .map(|attachment| attachment.local_image_path.clone())
            .collect::<Vec<_>>(),
        vec![PathBuf::from("/tmp/dropped.png")]
    );
    assert_eq!(attachment_state.attachments.len(), 1);
    assert_eq!(attachment_state.next_attachment_number, 2);
    assert_eq!(released, Some(Vec::new()));
    assert_eq!(edited_input.text(), "Use x[Image #1] only");
    assert_eq!(
        drain_prompt_submission(&mut attachment_state, &mut edited_input)
            .attachments
            .len(),
        1
    );
}

#[test]
fn apply_attachment_input_command_ignores_edits_that_change_no_text() {
    // Arrange
    let mut attachment_state = PromptAttachmentState::default();
    let mut input = InputState::default();

    // Act
    let delete = apply_attachment_input_command(
        &mut attachment_state,
        &mut input,
        InputCommand::DeleteBackward,
    );
    let movement =
        apply_attachment_input_command(&mut attachment_state, &mut input, InputCommand::MoveLeft);

    // Assert
    assert_eq!(delete, None);
    assert_eq!(movement, None);
}

#[test]
fn test_needs_space_after_image_placeholder_only_for_text_starting_at_token_end() {
    // Arrange
    let text = "See [Image #1] and [Image #2]";
    let cases = [
        // Words and opening punctuation after a placeholder need a space.
        (29, 'w', true),
        (29, '(', true),
        (29, '@', true),
        // Whitespace and closing punctuation attach directly.
        (29, ' ', false),
        (29, '\n', false),
        (29, '!', false),
        (29, ',', false),
        (29, ')', false),
        // Positions not at a placeholder end never need a space.
        (28, 'w', false),
        (3, 'w', false),
        (0, 'w', false),
    ];

    for (cursor, character, expected) in cases {
        // Act
        let needs_space = needs_space_after_image_placeholder(text, cursor, character);

        // Assert
        assert_eq!(
            needs_space, expected,
            "cursor {cursor}, character {character:?}"
        );
    }
}

#[test]
fn test_prompt_attachment_state_refresh_next_attachment_number_stays_monotonic() {
    // Arrange
    let mut attachment_state = PromptAttachmentState {
        archived_attachments: Vec::new(),
        attachments: vec![
            PromptAttachment::new(1, PathBuf::from("/tmp/first-image.png")),
            PromptAttachment::new(3, PathBuf::from("/tmp/third-image.png")),
        ],
        next_attachment_number: 99,
        pending_image_paste: None,
    };

    // Act
    attachment_state.refresh_next_attachment_number();

    // Assert
    assert_eq!(attachment_state.next_attachment_number, 4);
}

#[test]
fn test_prompt_attachment_state_ignores_revision_before_attachment_is_placed() {
    // Arrange
    let input = InputState::default();
    let mut attachment_state = PromptAttachmentState::default();
    attachment_state.attachments.push(PromptAttachment::new(
        1,
        PathBuf::from("/tmp/first-image.png"),
    ));

    // Act
    attachment_state.remember_current_revision(&input);

    // Assert
    assert_eq!(
        attachment_state.attachments[0].valid_locations,
        [] as [crate::domain::composer::AttachmentRevision; 0]
    );
}

#[test]
fn test_prompt_attachment_ignores_edits_while_not_in_input() {
    // Arrange
    let mut attachment = PromptAttachment::new(1, PathBuf::from("/tmp/first-image.png"));

    // Act
    attachment.apply_edit(0, 0, 1);

    // Assert
    assert_eq!(attachment.current_start, None);
}

#[test]
fn test_prompt_attachment_state_sync_restores_undone_attachment() {
    // Arrange
    let mut input = InputState::default();
    let mut attachment_state = PromptAttachmentState::default();
    let placeholder = insert_test_attachment(
        &mut attachment_state,
        &mut input,
        PathBuf::from("/tmp/first-image.png"),
    );
    attachment_state.remember_current_revision(&input);
    input.replace_range(0, placeholder.chars().count(), "");
    attachment_state.sync_after_edit(&input, 0, placeholder.chars().count(), 0);

    // Act
    input.undo();
    attachment_state.sync_after_history_restore(&input);

    // Assert
    assert_eq!(attachment_state.attachments.len(), 1);
    assert_eq!(
        attachment_state.archived_attachments,
        [] as [crate::domain::composer::PromptAttachment; 0]
    );
    assert_eq!(attachment_state.next_attachment_number, 2);
}

#[test]
fn test_prompt_attachment_state_keeps_multiple_attachments_in_number_order() {
    // Arrange
    let mut input = InputState::default();
    let mut attachment_state = PromptAttachmentState::default();
    insert_test_attachment(
        &mut attachment_state,
        &mut input,
        PathBuf::from("/tmp/first-image.png"),
    );
    insert_test_attachment(
        &mut attachment_state,
        &mut input,
        PathBuf::from("/tmp/second-image.png"),
    );
    attachment_state.remember_current_revision(&input);
    let draft_revision = input.revision();
    let attachment_numbers = |attachments: &[PromptAttachment]| {
        attachments
            .iter()
            .map(|attachment| attachment.attachment_number)
            .collect::<Vec<_>>()
    };

    // Act
    attachment_state.archive_current();
    let archived_numbers = attachment_numbers(&attachment_state.archived_attachments);
    attachment_state.restore_draft_revision(draft_revision, &input);
    let restored_numbers = attachment_numbers(&attachment_state.attachments);
    let text_length = input.text().chars().count();
    attachment_state.remember_current_revision(&input);
    input.replace_range(0, text_length, "");
    attachment_state.sync_after_edit(&input, 0, text_length, 0);
    let deleted_numbers = attachment_numbers(&attachment_state.archived_attachments);
    input.undo();
    attachment_state.sync_after_history_restore(&input);

    // Assert
    assert_eq!(archived_numbers, [1, 2]);
    assert_eq!(restored_numbers, [1, 2]);
    assert_eq!(deleted_numbers, [1, 2]);
    assert_eq!(attachment_numbers(&attachment_state.attachments), [1, 2]);
    assert_eq!(
        attachment_state.archived_attachments,
        [] as [PromptAttachment; 0]
    );
}

#[test]
fn test_prompt_attachment_state_does_not_activate_manually_entered_placeholder() {
    // Arrange
    let mut input = InputState::default();
    let mut attachment_state = PromptAttachmentState::default();
    let placeholder = insert_test_attachment(
        &mut attachment_state,
        &mut input,
        PathBuf::from("/tmp/first-image.png"),
    );
    attachment_state.remember_current_revision(&input);
    input.replace_range(0, placeholder.chars().count(), "");
    attachment_state.sync_after_edit(&input, 0, placeholder.chars().count(), 0);

    // Act
    let insert_start = input.cursor;
    input.insert_text(&placeholder);
    attachment_state.sync_after_edit(&input, insert_start, insert_start, input.cursor);

    // Assert
    assert_eq!(
        attachment_state.attachments,
        [] as [crate::domain::composer::PromptAttachment; 0]
    );
    assert_eq!(attachment_state.archived_attachments.len(), 1);
    let submission = drain_prompt_submission(&mut attachment_state, &mut input);
    assert_eq!(
        submission.attachments,
        [] as [crate::domain::composer::PromptAttachment; 0]
    );
    assert_eq!(submission.text, placeholder);
}

#[test]
fn test_prompt_attachment_state_prunes_attachment_after_revision_eviction() {
    // Arrange
    let mut input = InputState::default();
    let mut attachment_state = PromptAttachmentState::default();
    let placeholder = insert_test_attachment(
        &mut attachment_state,
        &mut input,
        PathBuf::from("/tmp/first-image.png"),
    );
    attachment_state.remember_current_revision(&input);
    input.replace_range(0, placeholder.chars().count(), "");
    attachment_state.sync_after_edit(&input, 0, placeholder.chars().count(), 0);
    for _ in 0..INPUT_HISTORY_LIMIT {
        let insert_start = input.cursor;
        input.insert_char('x');
        attachment_state.sync_after_edit(&input, insert_start, insert_start, input.cursor);
    }

    // Act
    let unreachable = attachment_state.prune_unreachable(&input);

    // Assert
    assert_eq!(
        attachment_state.archived_attachments,
        [] as [crate::domain::composer::PromptAttachment; 0]
    );
    assert_eq!(unreachable.len(), 1);
    assert_eq!(
        unreachable[0].local_image_path,
        PathBuf::from("/tmp/first-image.png")
    );
}

#[test]
fn test_prompt_composer_default_reports_slash_input_and_empty_submission() {
    // Arrange
    let mut composer = PromptComposerState::default();
    let empty_slash_state = composer.is_slash_command();
    composer.input.insert_text("  ");
    let whitespace_submission =
        drain_prompt_submission(&mut composer.attachment_state, &mut composer.input);
    composer.input.insert_text("/model");

    // Act
    let slash_state = composer.is_slash_command();
    let non_slash_suggestions = build_prompt_slash_suggestion_list(
        "model",
        &composer.slash_state,
        AgentKind::Codex,
        PromptSlashCommandSet::WithoutApply,
    );
    let slash_submission =
        drain_prompt_submission(&mut composer.attachment_state, &mut composer.input);

    // Assert
    assert_eq!(
        composer.slash_state.available_agent_kinds,
        AgentKind::ALL.to_vec()
    );
    assert!(!empty_slash_state);
    assert!(whitespace_submission.is_empty());
    assert!(slash_state);
    assert_eq!(non_slash_suggestions, None);
    assert_eq!(slash_submission.text, "/model");
    assert!(!slash_submission.is_empty());
}

#[test]
fn test_unknown_slash_command_uses_generic_description() {
    // Arrange
    let command = "/unknown";

    // Act
    let description = command_description(command);

    // Assert
    assert_eq!(description, "Prompt slash command.");
}

#[test]
fn test_slash_suggestion_list_for_command_stage_has_description() {
    // Arrange
    let composer = PromptComposerState::with_input_and_history(
        InputState::with_text("/model".to_string()),
        AgentKind::ALL.to_vec(),
        Vec::new(),
    );

    // Act
    let suggestion_list = build_prompt_slash_suggestion_list(
        composer.input.text(),
        &composer.slash_state,
        AgentKind::Codex,
        PromptSlashCommandSet::WithApply,
    )
    .expect("expected suggestion list");

    // Assert
    assert_eq!(
        suggestion_list,
        PromptSuggestionList {
            items: vec![PromptSuggestionItem {
                badge: None,
                detail: Some("Choose an agent and model for this session.".to_string()),
                label: "/model".to_string(),
                metadata: None,
            }],
            selected_index: 0,
            title: "Slash Command (j/k move, Enter select)".to_string(),
        }
    );
}

#[test]
fn test_slash_suggestion_list_for_command_stage_contains_matches_non_prefix_input() {
    // Arrange
    let composer = PromptComposerState::with_input_and_history(
        InputState::with_text("/o".to_string()),
        AgentKind::ALL.to_vec(),
        Vec::new(),
    );

    // Act
    let suggestion_list = build_prompt_slash_suggestion_list(
        composer.input.text(),
        &composer.slash_state,
        AgentKind::Codex,
        PromptSlashCommandSet::WithApply,
    )
    .expect("expected suggestion list");

    // Assert
    let labels = suggestion_list
        .items
        .into_iter()
        .map(|item| item.label)
        .collect::<Vec<_>>();
    assert_eq!(labels, vec!["/model", "/reasoning"]);
}

#[test]
fn test_model_is_selected_for_m_shortcut() {
    // Arrange
    let slash_state = PromptSlashState::default();

    // Act
    let suggestion_list = build_prompt_slash_suggestion_list(
        "/m",
        &slash_state,
        AgentKind::Codex,
        PromptSlashCommandSet::WithoutApply,
    )
    .expect("expected suggestion list");
    let selection = resolve_prompt_slash_selection(
        "/m",
        &slash_state,
        AgentKind::Codex,
        PromptSlashCommandSet::WithoutApply,
    );

    // Assert
    assert_eq!(
        suggestion_list
            .items
            .iter()
            .map(|item| item.label.as_str())
            .collect::<Vec<_>>(),
        vec!["/model"]
    );
    assert_eq!(
        selection,
        Some(PromptSuggestionSelection::Command("/model"))
    );
}

#[test]
fn test_selected_slash_action_uses_fuzzy_matched_command() {
    // Arrange
    let composer = PromptComposerState::with_input_and_history(
        InputState::with_text("/rsn".to_string()),
        AgentKind::ALL.to_vec(),
        Vec::new(),
    );

    // Act
    let selection = composer.selected_slash_action(AgentKind::Codex);

    // Assert
    assert_eq!(
        selection,
        Some(PromptSuggestionSelection::Command("/reasoning"))
    );
}

#[test]
fn test_slash_suggestion_list_for_agent_stage_uses_available_agent_kinds() {
    // Arrange
    let mut composer = PromptComposerState::with_input_and_history(
        InputState::with_text("/model".to_string()),
        vec![AgentKind::Claude],
        Vec::new(),
    );
    composer.slash_state.stage = PromptSlashStage::Agent;

    // Act
    let suggestion_list = build_prompt_slash_suggestion_list(
        composer.input.text(),
        &composer.slash_state,
        AgentKind::Codex,
        PromptSlashCommandSet::WithApply,
    )
    .expect("expected suggestion list");

    // Assert
    assert_eq!(suggestion_list.items.len(), 1);
    assert_eq!(suggestion_list.items[0].label, "claude");
}

#[test]
fn test_selected_slash_action_returns_selected_model() {
    // Arrange
    let mut composer = PromptComposerState::with_input_and_history(
        InputState::with_text("/model".to_string()),
        vec![AgentKind::Claude],
        Vec::new(),
    );
    composer.slash_state.stage = PromptSlashStage::Model;
    composer.slash_state.selected_agent = Some(AgentKind::Claude);

    // Act
    let selection = composer.selected_slash_action(AgentKind::Codex);

    // Assert
    assert_eq!(
        selection,
        Some(PromptSuggestionSelection::Model(AgentSelection::new(
            AgentKind::Claude,
            AgentModel::ClaudeFable52,
        )))
    );
}

#[test]
fn test_selected_slash_action_returns_selected_reasoning_level() {
    // Arrange
    let mut composer = PromptComposerState::with_input_and_history(
        InputState::with_text("/reasoning".to_string()),
        AgentKind::ALL.to_vec(),
        Vec::new(),
    );
    composer.slash_state.stage = PromptSlashStage::Reasoning;
    composer.slash_state.selected_index = 2;

    // Act
    let selection = composer.selected_slash_action(AgentKind::Codex);

    // Assert
    assert_eq!(
        selection,
        Some(PromptSuggestionSelection::Reasoning(ReasoningLevel::High))
    );
}

#[test]
fn test_fast_command_is_available_only_for_supported_agents() {
    for &agent_kind in AgentKind::ALL {
        // Arrange
        let slash_state = PromptSlashState::default();

        // Act
        let suggestion_list = build_prompt_slash_suggestion_list(
            "/fast",
            &slash_state,
            agent_kind,
            PromptSlashCommandSet::WithoutApply,
        );
        let selection = resolve_prompt_slash_selection(
            "/fast",
            &slash_state,
            agent_kind,
            PromptSlashCommandSet::WithoutApply,
        );

        // Assert
        if matches!(agent_kind, AgentKind::Claude | AgentKind::Codex) {
            let suggestion_list = suggestion_list.expect("fast command should render");
            assert_eq!(suggestion_list.items.len(), 1);
            assert_eq!(suggestion_list.items[0].label, "/fast");
            assert_eq!(
                suggestion_list.items[0].detail.as_deref(),
                Some("Toggle between normal and fast responses for this session.")
            );
            assert_eq!(selection, Some(PromptSuggestionSelection::Command("/fast")));
        } else {
            assert!(suggestion_list.is_none());
            assert_eq!(selection, None);
        }
    }
}

#[test]
fn test_selected_slash_action_clamps_stale_command_index() {
    // Arrange
    let mut composer = PromptComposerState::with_input_and_history(
        InputState::with_text("/s".to_string()),
        AgentKind::ALL.to_vec(),
        Vec::new(),
    );
    composer.slash_state.selected_index = 9;

    // Act
    let selection = composer.selected_slash_action(AgentKind::Codex);

    // Assert
    assert_eq!(
        selection,
        Some(PromptSuggestionSelection::Command("/reasoning"))
    );
}

#[test]
fn test_model_stage_suggestion_list_prefers_available_session_agent_when_unset() {
    // Arrange
    let mut composer = PromptComposerState::with_input_and_history(
        InputState::with_text("/model".to_string()),
        vec![AgentKind::Antigravity, AgentKind::Codex],
        Vec::new(),
    );
    composer.slash_state.stage = PromptSlashStage::Model;

    // Act
    let suggestion_list = build_prompt_slash_suggestion_list(
        composer.input.text(),
        &composer.slash_state,
        AgentKind::Codex,
        PromptSlashCommandSet::WithApply,
    )
    .expect("expected suggestion list");

    // Assert
    let labels = suggestion_list
        .items
        .into_iter()
        .map(|item| item.label)
        .collect::<Vec<_>>();
    assert_eq!(
        labels,
        vec![
            "gpt-6-astra".to_string(),
            model_fixture::CODEX_MODEL_ID.to_string(),
            "gpt-6.2-sol".to_string(),
            "gpt-6.2-astra".to_string(),
            "gpt-6-luna".to_string(),
            "gpt-5.6-terra".to_string(),
            "gpt-5.3-codex-spark".to_string(),
        ]
    );
}

#[test]
fn test_reasoning_stage_suggestion_list_omits_default_option() {
    // Arrange
    let mut composer = PromptComposerState::with_input_and_history(
        InputState::with_text("/reasoning".to_string()),
        AgentKind::ALL.to_vec(),
        Vec::new(),
    );
    composer.slash_state.stage = PromptSlashStage::Reasoning;

    // Act
    let suggestion_list = build_prompt_slash_suggestion_list(
        composer.input.text(),
        &composer.slash_state,
        AgentKind::Codex,
        PromptSlashCommandSet::WithApply,
    )
    .expect("expected suggestion list");
    let labels = suggestion_list
        .items
        .into_iter()
        .map(|item| item.label)
        .collect::<Vec<_>>();

    // Assert
    assert_eq!(labels, vec!["low", "medium", "high", "xhigh", "max"]);
}

#[test]
fn test_prompt_composer_delete_range_removes_whole_image_token() {
    // Arrange
    let mut composer = PromptComposerState::new(AgentKind::ALL.to_vec());
    composer.insert_text("Review ");
    composer.insert_local_image(PathBuf::from("/tmp/image.png"));
    composer.insert_text(" now");

    // Act
    composer.delete_range(10, 11);

    // Assert
    assert_eq!(composer.input.text(), "Review  now");
    assert_eq!(
        composer.attachment_state.attachments,
        [] as [crate::domain::composer::PromptAttachment; 0]
    );
    assert_eq!(composer.attachment_state.archived_attachments.len(), 1);
    assert_eq!(composer.attachment_state.next_attachment_number, 2);
}

#[test]
fn test_prompt_composer_empty_delete_range_keeps_draft_and_slash_menu() {
    // Arrange
    let mut composer = PromptComposerState::new(AgentKind::ALL.to_vec());
    composer.insert_text("/mo");
    composer.slash_state.selected_index = 2;

    // Act
    composer.delete_range(2, 2);

    // Assert
    assert_eq!(composer.input.text(), "/mo");
    assert_eq!(composer.slash_state.selected_index, 2);
}

#[test]
fn test_prompt_composer_insert_char_keeps_attachment_position_synchronized() {
    // Arrange
    let mut composer = PromptComposerState::new(AgentKind::ALL.to_vec());
    composer.insert_local_image(PathBuf::from("/tmp/image.png"));
    composer.input.cursor = 0;

    // Act
    composer.insert_char('x');
    let submission = drain_prompt_submission(&mut composer.attachment_state, &mut composer.input);

    // Assert
    assert_eq!(submission.text, "x[Image #1]");
    assert_eq!(submission.attachments.len(), 1);
    assert_eq!(submission.attachments[0].current_start, Some(1));
}

#[test]
fn test_drain_prompt_submission_filters_deleted_attachment_placeholders() {
    // Arrange
    let mut composer = PromptComposerState::new(AgentKind::ALL.to_vec());
    composer.insert_text("One ");
    composer.insert_local_image(PathBuf::from("/tmp/one.png"));
    composer.insert_text(" two ");
    composer.insert_local_image(PathBuf::from("/tmp/two.png"));
    composer.delete_range(4, 15);

    // Act
    let submission = drain_prompt_submission(&mut composer.attachment_state, &mut composer.input);

    // Assert
    assert_eq!(submission.text, "One two [Image #2]");
    assert_eq!(submission.attachments.len(), 1);
    assert_eq!(submission.attachments[0].placeholder, "[Image #2]");
}

#[test]
fn test_drain_prompt_submission_keeps_raw_at_lookup_text() {
    // Arrange
    let mut composer = PromptComposerState::new(AgentKind::ALL.to_vec());
    composer.input =
        InputState::with_text("Check @src/main.rs and @docs/guide.md before @".to_string());

    // Act
    let submission = drain_prompt_submission(&mut composer.attachment_state, &mut composer.input);

    // Assert
    assert_eq!(
        submission.text,
        "Check @src/main.rs and @docs/guide.md before @"
    );
    assert_eq!(submission.attachments.len(), 0);
}

#[test]
fn test_drain_prompt_submission_preserves_email_lookalikes() {
    // Arrange
    let mut composer = PromptComposerState::new(AgentKind::ALL.to_vec());
    composer.input = InputState::with_text("Notify user@example.com and @!".to_string());

    // Act
    let submission = drain_prompt_submission(&mut composer.attachment_state, &mut composer.input);

    // Assert
    assert_eq!(submission.text, "Notify user@example.com and @!");
    assert_eq!(
        submission.attachments,
        [] as [crate::domain::composer::PromptAttachment; 0]
    );
}

#[test]
fn test_render_prompt_text_for_agent_quotes_user_at_lookups() {
    // Arrange
    let prompt_text = "Check @src/main.rs and (@docs/guide.md)";

    // Act
    let rendered_text = render_prompt_text_for_agent(prompt_text);

    // Assert
    assert_eq!(
        rendered_text,
        "Check \"src/main.rs\" and (\"docs/guide.md\")"
    );
}

/// Ensures prompt preparation does not special-case literal `looked/up/`
/// text beyond ordinary `@` lookup quoting.
#[test]
fn test_render_prompt_text_for_agent_preserves_literal_looked_up_paths() {
    // Arrange
    let prompt_text = "Check looked/up/README.md, @looked/up/Cargo.toml, \
                       \"looked/up/src/main.rs\", or `looked/up/lib.rs`";

    // Act
    let rendered_text = render_prompt_text_for_agent(prompt_text);

    // Assert
    assert_eq!(
        rendered_text,
        "Check looked/up/README.md, \"looked/up/Cargo.toml\", \"looked/up/src/main.rs\", or \
         `looked/up/lib.rs`"
    );
}

#[test]
fn test_render_prompt_text_for_agent_preserves_non_lookup_at_tokens() {
    // Arrange
    let prompt_text = "Notify user@example.com and leave @ alone";

    // Act
    let rendered_text = render_prompt_text_for_agent(prompt_text);

    // Assert
    assert_eq!(rendered_text, "Notify user@example.com and leave @ alone");
}

#[test]
fn test_current_line_delete_range_returns_first_line_range() {
    // Arrange
    let mut input = InputState::with_text("first line\nsecond line".to_string());
    input.cursor = 0;

    // Act
    let delete_range = current_line_delete_range(&input);

    // Assert
    assert_eq!(delete_range, Some((0, 11)));
}

#[test]
fn test_current_line_delete_range_handles_empty_and_single_line_input() {
    // Arrange
    let empty_input = InputState::default();
    let single_line_input = InputState::with_text("only line".to_string());
    let last_line_input = InputState::with_text("first\nsecond".to_string());

    // Act
    let empty_range = current_line_delete_range(&empty_input);
    let single_line_range = current_line_delete_range(&single_line_input);
    let last_line_range = current_line_delete_range(&last_line_input);

    // Assert
    assert_eq!(empty_range, None);
    assert_eq!(single_line_range, Some((0, 9)));
    assert_eq!(last_line_range, Some((5, 12)));
}

#[test]
fn test_image_token_end_index_rejects_malformed_placeholders() {
    // Arrange
    let cases = [
        ("[Image #12]", Some(11)),
        ("[Imagine #1]", None),
        ("[Image #x1]", None),
        ("[Image #12", None),
    ];

    for (text, expected_end) in cases {
        let characters: Vec<char> = text.chars().collect();

        // Act
        let end_index = image_token_end_index(&characters, 0);

        // Assert
        assert_eq!(end_index, expected_end, "{text}");
    }
}

#[test]
fn test_slash_suggestion_list_includes_apply_command() {
    // Arrange
    let composer = PromptComposerState::with_input_and_history(
        InputState::with_text("/a".to_string()),
        AgentKind::ALL.to_vec(),
        Vec::new(),
    );

    // Act
    let suggestion_list = build_prompt_slash_suggestion_list(
        composer.input.text(),
        &composer.slash_state,
        AgentKind::Codex,
        PromptSlashCommandSet::WithApply,
    )
    .expect("expected suggestion list");

    // Assert
    assert_eq!(suggestion_list.items[0].label, "/apply");
    assert_eq!(
        suggestion_list.items[0].detail.as_deref(),
        Some("Verify focused-review suggestions, then apply the correct ones.")
    );
}

#[test]
fn test_prompt_slash_command_list_omits_apply_when_disabled() {
    // Arrange
    let slash_state = PromptSlashState::default();

    // Act
    let suggestion_list = build_prompt_slash_suggestion_list(
        "/",
        &slash_state,
        AgentKind::Codex,
        PromptSlashCommandSet::WithoutApply,
    )
    .expect("expected suggestion list");
    let labels = suggestion_list
        .items
        .iter()
        .map(|item| item.label.as_str())
        .collect::<Vec<_>>();

    // Assert
    assert_eq!(
        labels,
        vec![
            "/graph",
            "/model",
            "/reasoning",
            "/style",
            "/fast",
            "/usage"
        ]
    );
    assert_eq!(suggestion_list.selected_index, 0);
}

#[test]
fn graph_command_availability_keeps_menu_and_selection_aligned() {
    // Arrange
    let slash_state = PromptSlashState::default();

    for (command_set, is_offered) in [
        (PromptSlashCommandSet::WithoutApply, true),
        (PromptSlashCommandSet::SettingsOnly, false),
    ] {
        // Act
        let menu =
            build_prompt_slash_suggestion_list("/", &slash_state, AgentKind::Codex, command_set)
                .expect("slash menu");
        let selection =
            resolve_prompt_slash_selection("/graph", &slash_state, AgentKind::Codex, command_set);

        // Assert
        assert_eq!(
            menu.items.iter().any(|item| item.label == "/graph"),
            is_offered
        );
        assert!(!menu.items.iter().any(|item| item.label == "/plan"));
        assert_eq!(
            selection,
            is_offered.then_some(PromptSuggestionSelection::Command("/graph"))
        );
        assert_eq!(
            prompt_slash_option_count("/graph", &slash_state, AgentKind::Codex, command_set),
            usize::from(is_offered)
        );
    }
}

#[test]
fn test_prompt_slash_command_list_omits_fast_for_unsupported_agent() {
    // Arrange
    let slash_state = PromptSlashState::default();

    // Act
    let suggestion_list = build_prompt_slash_suggestion_list(
        "/",
        &slash_state,
        AgentKind::Antigravity,
        PromptSlashCommandSet::WithoutApply,
    )
    .expect("expected suggestion list");

    // Assert
    assert_eq!(
        suggestion_list
            .items
            .iter()
            .map(|item| item.label.as_str())
            .collect::<Vec<_>>(),
        vec!["/graph", "/model", "/reasoning", "/style", "/usage"]
    );
}

#[test]
fn test_prompt_slash_selection_uses_filtered_command_indexes() {
    // Arrange
    let slash_state = PromptSlashState {
        selected_index: 0,
        ..PromptSlashState::default()
    };

    // Act
    let selection = resolve_prompt_slash_selection(
        "/",
        &slash_state,
        AgentKind::Codex,
        PromptSlashCommandSet::WithoutApply,
    );

    // Assert
    assert_eq!(
        selection,
        Some(PromptSuggestionSelection::Command("/graph"))
    );
}

#[test]
fn test_style_stage_lists_descriptions_and_returns_selected_style() {
    // Arrange
    let slash_state = PromptSlashState {
        selected_index: 2,
        stage: PromptSlashStage::Style,
        ..PromptSlashState::default()
    };

    // Act
    let suggestion_list = build_prompt_slash_suggestion_list(
        "/style",
        &slash_state,
        AgentKind::Codex,
        PromptSlashCommandSet::WithoutApply,
    )
    .expect("expected style suggestions");
    let selection = resolve_prompt_slash_selection(
        "/style",
        &slash_state,
        AgentKind::Codex,
        PromptSlashCommandSet::WithoutApply,
    );

    // Assert
    assert_eq!(
        suggestion_list.title,
        "/style Response style (j/k move, Enter select)"
    );
    assert_eq!(
        suggestion_list
            .items
            .iter()
            .map(|item| (item.label.as_str(), item.detail.as_deref()))
            .collect::<Vec<_>>(),
        vec![
            (
                "Concise",
                Some("Compact answers with essential results, caveats, and verification.")
            ),
            (
                "Balanced",
                Some("Enough context to understand and verify without exhaustive detail.")
            ),
            (
                "Detailed",
                Some("Thorough decisions, trade-offs, effects, and verification.")
            ),
        ]
    );
    assert_eq!(suggestion_list.selected_index, 2);
    assert_eq!(
        selection,
        Some(PromptSuggestionSelection::Style(ResponseStyle::Detailed))
    );
}

/// Returns one harness model option.
fn harness_option(
    model: AgentModel,
    cost: ModelCost,
    provider: &str,
    status: HarnessModelStatus,
) -> HarnessModelOption {
    HarnessModelOption {
        configured_context_window: None,
        context_window: None,
        cost,
        loaded_context_window: None,
        model,
        provider: provider.to_string(),
        status,
        trains_on_prompts: false,
    }
}

/// Returns the served local model `name`.
fn served(name: &str) -> AgentModel {
    AgentModel::OpenAiCompatible(ServedModel::new(name).expect("served name"))
}

/// Returns a Harness `/model` stage over `harness_models`.
fn harness_model_stage(
    harness_models: Vec<HarnessModelOption>,
    selected_index: usize,
) -> PromptSlashState {
    PromptSlashState {
        harness_models,
        selected_agent: Some(AgentKind::Harness),
        selected_index,
        stage: PromptSlashStage::Model,
        ..PromptSlashState::with_available_agent_kinds(vec![AgentKind::Harness])
    }
}

/// Returns local and paid models covering every row label shape.
fn labeled_harness_models() -> Vec<HarnessModelOption> {
    vec![
        HarnessModelOption {
            context_window: Some(40_960),
            loaded_context_window: Some(32_768),
            ..harness_option(
                served("qwen3:latest"),
                ModelCost::Local,
                "Ollama",
                HarnessModelStatus::Ready,
            )
        },
        HarnessModelOption {
            loaded_context_window: Some(4096),
            ..harness_option(
                served("llama3.2:3b"),
                ModelCost::Local,
                "Ollama",
                HarnessModelStatus::Ready,
            )
        },
        harness_option(
            served("gemma:latest"),
            ModelCost::Local,
            "Ollama",
            HarnessModelStatus::NoToolSupport,
        ),
        HarnessModelOption {
            context_window: Some(262_144),
            ..harness_option(
                AgentModel::MuseSpark13,
                ModelCost::Standard,
                "Muse",
                HarnessModelStatus::Ready,
            )
        },
        HarnessModelOption {
            trains_on_prompts: true,
            ..harness_option(
                AgentModel::MuseSpark13Contributor,
                ModelCost::Cheap,
                "Muse",
                HarnessModelStatus::Ready,
            )
        },
        harness_option(
            AgentModel::KimiK3,
            ModelCost::Premium,
            "Kimi",
            HarnessModelStatus::ApiKeyRequired("kimi"),
        ),
        harness_option(
            AgentModel::ChatGptGpt61Sol,
            ModelCost::Plan,
            "ChatGPT plan",
            HarnessModelStatus::SignInRequired("ag-harness login chatgpt"),
        ),
        HarnessModelOption {
            context_window: Some(512),
            ..harness_option(
                served("tiny"),
                ModelCost::Local,
                "OpenAI-compatible server",
                HarnessModelStatus::Ready,
            )
        },
        harness_option(
            served("plain"),
            ModelCost::Local,
            "OpenAI-compatible server",
            HarnessModelStatus::Ready,
        ),
    ]
}

/// Returns a model of a server other than Ollama named `name`, with the
/// window its models listing states and the one turns use otherwise.
fn listed_option(
    name: &str,
    listed_context_window: Option<u64>,
    configured_context_window: Option<ConfiguredContextWindow>,
) -> HarnessModelOption {
    HarnessModelOption {
        configured_context_window,
        context_window: listed_context_window,
        loaded_context_window: listed_context_window,
        ..harness_option(
            served(name),
            ModelCost::Local,
            "OpenAI-compatible server",
            HarnessModelStatus::Ready,
        )
    }
}

#[test]
fn harness_model_stage_tells_where_a_local_context_window_comes_from() {
    // Arrange
    let default = Some(ConfiguredContextWindow::Default(32_768));
    let declared = Some(ConfiguredContextWindow::Declared(40_960));
    let slash_state = harness_model_stage(
        vec![
            listed_option("unreported", None, default),
            listed_option("listed", Some(1_048_576), default),
            listed_option("largest", Some(2_000_000), None),
            listed_option("declared", Some(1_048_576), declared),
        ],
        0,
    );

    // Act
    let suggestion_list = build_prompt_slash_suggestion_list(
        "/model",
        &slash_state,
        AgentKind::Harness,
        PromptSlashCommandSet::WithApply,
    )
    .expect("harness models should render");

    // Assert
    assert_eq!(
        suggestion_list
            .items
            .iter()
            .map(|item| item.detail.as_deref().unwrap_or_default())
            .collect::<Vec<_>>(),
        [
            "assumes 32k ctx · OpenAI-compatible server",
            "runs 1M ctx · OpenAI-compatible server",
            "runs 1.9M ctx · OpenAI-compatible server",
            "set to 40k ctx · OpenAI-compatible server",
        ]
    );
}

#[test]
fn model_agent_stage_lists_harness_as_ag_harness_after_agent_clis() {
    // Arrange
    let mut slash_state = PromptSlashState {
        selected_agent: Some(AgentKind::Harness),
        selected_index: 3,
        ..PromptSlashState::with_available_agent_kinds(vec![
            AgentKind::Antigravity,
            AgentKind::Claude,
            AgentKind::Codex,
            AgentKind::Harness,
        ])
    };

    // Act
    slash_state.open_model_stage();
    let suggestion_list = build_prompt_slash_suggestion_list(
        "/model",
        &slash_state,
        AgentKind::Harness,
        PromptSlashCommandSet::WithApply,
    )
    .expect("agents should render");

    // Assert
    assert_eq!(slash_state.stage, PromptSlashStage::Agent);
    assert_eq!(slash_state.selected_agent, None);
    assert_eq!(slash_state.selected_index, 0);
    assert_eq!(
        suggestion_list
            .items
            .iter()
            .map(|item| item.label.as_str())
            .collect::<Vec<_>>(),
        ["antigravity", "claude", "codex", "ag-harness"]
    );
}

#[test]
fn harness_model_stage_labels_free_local_models_and_paid_price_classes() {
    // Arrange
    let slash_state = harness_model_stage(labeled_harness_models(), 0);

    // Act
    let suggestion_list = build_prompt_slash_suggestion_list(
        "/model",
        &slash_state,
        AgentKind::Harness,
        PromptSlashCommandSet::WithApply,
    )
    .expect("harness models should render");

    // Assert
    assert_eq!(
        suggestion_list.title,
        "/model Model (j/k move, Enter select)"
    );
    let rows = suggestion_list
        .items
        .iter()
        .map(|item| {
            (
                item.badge.as_deref().unwrap_or_default(),
                item.label.trim_end(),
                item.detail.as_deref().unwrap_or_default(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        rows,
        vec![
            ("local", "qwen3:latest", "runs 32k ctx · Ollama"),
            ("local", "llama3.2:3b", "runs 4k ctx, needs 16k · Ollama"),
            ("local", "gemma:latest", "no tool calls · Ollama"),
            (
                "paid",
                "muse-spark-1.3",
                AgentModel::MuseSpark13.description()
            ),
            (
                "paid",
                "muse-spark-1.3-contributor",
                AgentModel::MuseSpark13Contributor.description()
            ),
            ("paid", "kimi-k3", AgentModel::KimiK3.description()),
            (
                "paid",
                "chatgpt/gpt-6.1-sol",
                AgentModel::ChatGptGpt61Sol.description()
            ),
            ("local", "tiny", "up to 512 ctx · OpenAI-compatible server"),
            ("local", "plain", "OpenAI-compatible server"),
        ]
    );
    // Details start in one column after each `[badge] label`.
    let detail_columns = suggestion_list
        .items
        .iter()
        .map(|item| item.badge.as_deref().unwrap_or_default().len() + item.label.len())
        .collect::<Vec<_>>();
    assert!(
        detail_columns
            .iter()
            .all(|column| *column == "paid".len() + "muse-spark-1.3-contributor".len())
    );
    assert!(
        suggestion_list
            .items
            .iter()
            .all(|item| item.metadata.is_none())
    );
}

#[test]
fn harness_model_stage_offers_api_key_entry_and_reports_what_unavailable_models_need() {
    // Arrange
    let harness_models = vec![
        harness_option(
            served("qwen3:latest"),
            ModelCost::Local,
            "Ollama",
            HarnessModelStatus::Ready,
        ),
        harness_option(
            AgentModel::Qwen38Flash,
            ModelCost::Cheap,
            "Qwen",
            HarnessModelStatus::MissingConfiguration("DASHSCOPE_BASE_URL"),
        ),
        harness_option(
            AgentModel::KimiK3,
            ModelCost::Premium,
            "Kimi",
            HarnessModelStatus::ApiKeyRequired("kimi"),
        ),
    ];

    // Act
    let local = resolve_prompt_slash_selection(
        "/model",
        &harness_model_stage(harness_models.clone(), 0),
        AgentKind::Harness,
        PromptSlashCommandSet::WithApply,
    );
    let missing_base_url = resolve_prompt_slash_selection(
        "/model",
        &harness_model_stage(harness_models.clone(), 1),
        AgentKind::Harness,
        PromptSlashCommandSet::WithApply,
    );
    let missing_key = resolve_prompt_slash_selection(
        "/model",
        &harness_model_stage(harness_models, 2),
        AgentKind::Harness,
        PromptSlashCommandSet::WithApply,
    );

    // Assert
    assert_eq!(
        local,
        Some(PromptSuggestionSelection::Model(AgentSelection::new(
            AgentKind::Harness,
            served("qwen3:latest"),
        )))
    );
    assert_eq!(
        missing_base_url,
        Some(PromptSuggestionSelection::Unavailable(
            "`qwen3.8-flash` needs `DASHSCOPE_BASE_URL`. Set it before starting Agentty."
                .to_string()
        ))
    );
    assert_eq!(
        missing_key,
        Some(PromptSuggestionSelection::ApiKey(AgentSelection::new(
            AgentKind::Harness,
            AgentModel::KimiK3,
        )))
    );
}

#[test]
fn harness_model_stage_offers_sign_in_for_models_that_need_it() {
    // Arrange
    let harness_models = vec![
        harness_option(
            served("qwen3:latest"),
            ModelCost::Local,
            "Ollama",
            HarnessModelStatus::Ready,
        ),
        harness_option(
            AgentModel::ChatGptGpt6Sol,
            ModelCost::Plan,
            "ChatGPT",
            HarnessModelStatus::SignInRequired("ag-harness login chatgpt"),
        ),
        harness_option(
            served("embed:latest"),
            ModelCost::Local,
            "Ollama",
            HarnessModelStatus::NoToolSupport,
        ),
    ];

    // Act
    let sign_in = resolve_prompt_slash_selection(
        "/model",
        &harness_model_stage(harness_models.clone(), 1),
        AgentKind::Harness,
        PromptSlashCommandSet::WithApply,
    );
    let no_tools = resolve_prompt_slash_selection(
        "/model",
        &harness_model_stage(harness_models, 2),
        AgentKind::Harness,
        PromptSlashCommandSet::WithApply,
    );

    // Assert
    assert_eq!(
        sign_in,
        Some(PromptSuggestionSelection::SignIn(AgentSelection::new(
            AgentKind::Harness,
            AgentModel::ChatGptGpt6Sol,
        )))
    );
    assert_eq!(
        no_tools,
        Some(PromptSuggestionSelection::Unavailable(
            "`openai-compatible/embed:latest` does not support tool calls, which Agentty needs. \
             Choose another model."
                .to_string()
        ))
    );
}

#[test]
fn harness_model_stage_explains_how_to_add_local_models() {
    // Arrange
    let slash_state = harness_model_stage(
        vec![harness_option(
            AgentModel::MuseSpark13,
            ModelCost::Standard,
            "Muse",
            HarnessModelStatus::Ready,
        )],
        0,
    );

    // Act
    let suggestion_list = build_prompt_slash_suggestion_list(
        "/model",
        &slash_state,
        AgentKind::Harness,
        PromptSlashCommandSet::WithApply,
    )
    .expect("harness models should render");
    let hint_selection = resolve_prompt_slash_selection(
        "/model",
        &slash_state,
        AgentKind::Harness,
        PromptSlashCommandSet::WithApply,
    );

    // Assert
    assert_eq!(suggestion_list.items[0].label.trim_end(), "no local models");
    assert_eq!(
        suggestion_list.items[0].detail.as_deref(),
        Some("Start Ollama or set OPENAI_COMPATIBLE_BASE_URL.")
    );
    assert_eq!(suggestion_list.items[1].label.trim_end(), "muse-spark-1.3");
    assert_eq!(
        hint_selection,
        Some(PromptSuggestionSelection::Unavailable(
            "No local models found. Start Ollama or set `OPENAI_COMPATIBLE_BASE_URL` before \
             starting Agentty."
                .to_string()
        ))
    );
}

#[test]
fn harness_model_stage_lists_the_paid_catalog_before_discovery() {
    // Arrange
    let slash_state = harness_model_stage(Vec::new(), 1);

    // Act
    let suggestion_list = build_prompt_slash_suggestion_list(
        "/model",
        &slash_state,
        AgentKind::Harness,
        PromptSlashCommandSet::WithApply,
    )
    .expect("harness catalog should render");
    let selection = resolve_prompt_slash_selection(
        "/model",
        &slash_state,
        AgentKind::Harness,
        PromptSlashCommandSet::WithApply,
    );

    // Assert
    assert_eq!(
        suggestion_list.items.len(),
        AgentKind::Harness.models().len()
    );
    assert!(
        suggestion_list
            .items
            .iter()
            .all(|item| item.badge.as_deref() == Some("paid"))
    );
    assert_eq!(
        selection,
        Some(PromptSuggestionSelection::Model(AgentSelection::new(
            AgentKind::Harness,
            AgentModel::MuseSpark13Contributor,
        )))
    );
}

#[test]
fn slash_command_set_offers_setting_commands_only_for_busy_sessions() {
    // Arrange
    let cases = [
        (true, true, PromptSlashCommandSet::SettingsOnly),
        (false, true, PromptSlashCommandSet::SettingsOnly),
        (true, false, PromptSlashCommandSet::WithApply),
        (false, false, PromptSlashCommandSet::WithoutApply),
    ];

    for (allow_apply_command, session_is_busy, expected) in cases {
        // Act
        let command_set = PromptSlashCommandSet::for_session(allow_apply_command, session_is_busy);

        // Assert
        assert_eq!(command_set, expected);
    }
}
