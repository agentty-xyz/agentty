//! Shortcut availability tests for list, settings, platform, session view,
//! and diff help actions.

use ag_remote::RelayStatus;

use super::{
    DiffReviewCommentHelp, HelpAction, PROMPT_IMAGE_PASTE_SHORTCUT_LABEL, ViewActionAvailability,
    ViewHelpState, ViewSessionState, diff_actions, insert_restart_action, platform_actions,
    platform_tab_actions, project_list_actions, session_list_actions, session_view_state,
    settings_actions, view_actions, view_actions_with_review_request,
};
use crate::domain::platform_sync::PlatformTaskChoice;
use crate::domain::session::{
    PublishBranchAction, ReviewRequestMergeAction, ReviewWatchToggle, Status,
};
use crate::presentation::platform::{
    PlatformAccess, PlatformAccountView, PlatformSignInView, PlatformState, PlatformTabView,
    PlatformView, SyncProjectRow,
};
use crate::presentation::remote_control::{
    RemoteControlView, RemoteDeviceView, RemotePairingRequestView, RemoteRelayView,
};
use crate::test_support::SessionFixtureBuilder;

#[test]
fn test_project_list_actions_include_explicit_registration_and_discovery() {
    // Arrange
    // Act
    let actions = project_list_actions();

    // Assert
    assert!(
        actions
            .iter()
            .any(|action| action.key == "a" && action.popup_label == "Add project by path")
    );
    assert!(actions.iter().any(|action| action.key == "d"));
}

#[test]
fn restart_action_follows_the_shared_list_actions_or_comes_first() {
    // Arrange
    let mut list_actions = settings_actions();
    let mut other_actions = vec![HelpAction::new("help", "?", "Help")];

    // Act
    insert_restart_action(&mut list_actions, false);
    insert_restart_action(&mut other_actions, true);

    // Assert
    let keys = list_actions
        .iter()
        .take(3)
        .map(|action| action.key)
        .collect::<Vec<_>>();
    assert_eq!(keys, ["q", "s", "R"]);
    assert_eq!(list_actions[2].popup_label, "Restart into new version");
    assert_eq!(other_actions[0].key, "R");
    assert_eq!(other_actions[0].popup_label, "Cancel pending restart");
}

#[test]
fn test_settings_actions_exclude_new_session_shortcut() {
    // Arrange
    // Act
    let actions = settings_actions();

    // Assert
    assert!(!actions.iter().any(|action| action.key == "a"));
}

#[test]
fn test_registered_platform_actions_follow_remote_control_pairings_and_devices() {
    // Arrange
    let platform = PlatformView {
        state: PlatformState::SignedIn(PlatformAccountView {
            access: PlatformAccess::Registered {
                name: "Agentty on box".to_string(),
            },
            ..PlatformAccountView::checking(None)
        }),
        ..PlatformView::new("https://platform.example".to_string())
    };
    let stopped = RemoteControlView::default();
    let running = RemoteControlView {
        devices: vec![RemoteDeviceView {
            id: "phone".to_string(),
            is_connected: true,
            name: "Phone".to_string(),
        }],
        pairing_requests: vec![RemotePairingRequestView {
            confirmation: "K7QX".to_string(),
            device_name: "Laptop".to_string(),
            id: 1,
        }],
        relay: Some(RemoteRelayView::new(
            "https://platform.example/sessions?pair".to_string(),
            RelayStatus::Connected,
        )),
        ..RemoteControlView::default()
    };
    let keys = |remote_control: &RemoteControlView| -> Vec<&'static str> {
        platform_actions(PlatformTabView {
            platform: &platform,
            remote_control,
            sync_project: SyncProjectRow::default(),
        })
        .into_iter()
        .map(|action| action.key)
        .collect()
    };
    let stopped_actions = platform_tab_actions(PlatformTabView {
        platform: &platform,
        remote_control: &stopped,
        sync_project: SyncProjectRow::default(),
    });

    // Act
    let stopped_keys = keys(&stopped);
    let running_keys = keys(&running);

    // Assert
    assert_eq!(
        stopped_keys,
        ["q", "s", "Enter", "a", "l", "Tab", "Shift+Tab", "?"]
    );
    assert_eq!(
        running_keys,
        [
            "q",
            "s",
            "y",
            "x",
            "n",
            "o",
            "c",
            "Enter",
            "j/k",
            "d",
            "a",
            "l",
            "Tab",
            "Shift+Tab",
            "?"
        ]
    );
    assert_eq!(
        stopped_actions.first(),
        Some(&HelpAction::new("start", "Enter", "Start remote control"))
    );
}

#[test]
fn test_platform_actions_follow_the_sign_in_state() {
    // Arrange
    let remote_control = RemoteControlView::default();
    let signed_in = |access| {
        PlatformState::SignedIn(PlatformAccountView {
            access,
            ..PlatformAccountView::checking(None)
        })
    };
    let cases = [
        (PlatformState::SignedOut { notice: None }, vec!["Enter"]),
        (PlatformState::SigningOut { notice: None }, vec![]),
        (PlatformState::Requesting, vec!["Enter"]),
        (
            PlatformState::SigningIn(PlatformSignInView {
                link: "https://platform.example/device".to_string(),
                notice: None,
                user_code: "BCDF-GHJK".to_string(),
            }),
            vec!["o", "c", "Enter"],
        ),
        (signed_in(PlatformAccess::Checking), vec!["l"]),
        (
            signed_in(PlatformAccess::Waitlisted),
            vec!["Enter", "a", "l"],
        ),
        (
            signed_in(PlatformAccess::Registered {
                name: "Agentty on box".to_string(),
            }),
            vec!["Enter", "a", "l"],
        ),
        (
            PlatformState::SignedIn(PlatformAccountView {
                access: PlatformAccess::Waitlisted,
                sync: true,
                ..PlatformAccountView::checking(None)
            }),
            vec!["Enter", "a", "p", "l"],
        ),
    ];

    for (state, expected) in cases {
        let platform = PlatformView {
            state,
            ..PlatformView::new("https://platform.example".to_string())
        };
        let view = PlatformTabView {
            platform: &platform,
            remote_control: &remote_control,
            sync_project: SyncProjectRow::default(),
        };

        // Act
        let tab_keys: Vec<&str> = platform_tab_actions(view)
            .into_iter()
            .map(|action| action.key)
            .collect();
        let overlay_keys: Vec<&str> = platform_actions(view)
            .into_iter()
            .map(|action| action.key)
            .collect();

        // Assert
        assert_eq!(tab_keys, expected);
        assert!(expected.iter().all(|key| overlay_keys.contains(key)));
        assert_eq!(overlay_keys.last(), Some(&"?"));
        assert!(overlay_keys.contains(&"Shift+Tab"));
    }
}

#[test]
fn test_session_list_actions_include_new_session_shortcut() {
    // Arrange
    // Act
    let actions = session_list_actions(false, false, false);

    // Assert
    assert!(actions.iter().any(|action| action.key == "a"));
}

#[test]
fn test_session_list_actions_include_switch_project_shortcut() {
    // Arrange
    // Act
    let actions = session_list_actions(false, false, false);

    // Assert
    assert!(
        actions
            .iter()
            .any(|action| action.key == "p" && action.popup_label == "Switch project")
    );
}

#[test]
fn test_session_list_actions_include_cancel_and_open_for_selected_session() {
    // Arrange
    // Act
    let actions = session_list_actions(true, true, false);

    // Assert
    assert!(actions.iter().any(|action| action.key == "c"));
    assert!(actions.iter().any(|action| action.key == "Enter"));
}

#[test]
fn test_session_list_actions_hide_enter_without_openable_session() {
    // Arrange
    // Act
    let actions = session_list_actions(false, false, false);

    // Assert
    assert!(!actions.iter().any(|action| action.key == "Enter"));
    assert!(actions.iter().any(|action| action.key == "j/k"));
}

#[test]
fn session_list_actions_offer_sync_all_only_with_syncable_sessions() {
    // Arrange, Act
    let without_syncable = session_list_actions(false, false, false);
    let with_syncable = session_list_actions(false, false, true);

    // Assert
    assert!(!without_syncable.iter().any(|action| action.key == "r"));
    assert!(
        with_syncable
            .iter()
            .any(|action| action.key == "r" && action.popup_label == "Sync all sessions")
    );
}

#[test]
fn test_view_actions_in_progress_shows_stop_sync_and_queue_and_hides_open_and_commands() {
    // Arrange
    let state = ViewHelpState {
        can_fork_session: ViewActionAvailability::Enabled,
        can_merge_session_branch: ViewActionAvailability::Enabled,
        can_open_worktree: ViewActionAvailability::Enabled,
        can_remove_held_queued_messages: ViewActionAvailability::Disabled,
        can_start_staged_session: ViewActionAvailability::Disabled,
        can_steer_queued_messages: ViewActionAvailability::Disabled,
        platform_task_choice: None,
        publish_pull_request_action: None,
        review_request_merge_action: None,
        session_state: ViewSessionState::InProgress,
    };

    // Act
    let actions = view_actions(state);

    // Assert
    assert!(actions.iter().any(|action| action.key == "Ctrl+c"));
    assert!(actions.iter().any(|action| action.key == "r"));
    assert!(
        actions
            .iter()
            .any(|action| action.key == "Enter" && action.popup_label == "Queue message")
    );
    assert!(!actions.iter().any(|action| action.key == "/"));
    assert!(!actions.iter().any(|action| action.key == "o"));
    assert!(actions.iter().any(|action| action.key == "d"));
}

#[test]
fn in_progress_help_offers_send_now_only_for_steerable_queued_chat() {
    // Arrange
    let state = |can_steer_queued_messages, session_state| ViewHelpState {
        can_fork_session: ViewActionAvailability::Disabled,
        can_merge_session_branch: ViewActionAvailability::Disabled,
        can_open_worktree: ViewActionAvailability::Disabled,
        can_remove_held_queued_messages: ViewActionAvailability::Disabled,
        can_start_staged_session: ViewActionAvailability::Disabled,
        can_steer_queued_messages,
        platform_task_choice: None,
        publish_pull_request_action: None,
        review_request_merge_action: None,
        session_state,
    };
    let has_send_now = |state| {
        view_actions(state)
            .iter()
            .any(|action| action.key == "Ctrl+s" && action.footer_label == "send now")
    };

    // Act / Assert
    assert!(has_send_now(state(
        ViewActionAvailability::Enabled,
        ViewSessionState::InProgress
    )));
    assert!(!has_send_now(state(
        ViewActionAvailability::Disabled,
        ViewSessionState::InProgress
    )));
    assert!(!has_send_now(state(
        ViewActionAvailability::Enabled,
        ViewSessionState::Review
    )));
}

#[test]
fn review_help_offers_removing_restored_queued_chat_only_while_it_waits() {
    // Arrange
    let state = |can_remove_held_queued_messages| ViewHelpState {
        can_fork_session: ViewActionAvailability::Disabled,
        can_merge_session_branch: ViewActionAvailability::Disabled,
        can_open_worktree: ViewActionAvailability::Disabled,
        can_remove_held_queued_messages,
        can_start_staged_session: ViewActionAvailability::Disabled,
        can_steer_queued_messages: ViewActionAvailability::Disabled,
        platform_task_choice: None,
        publish_pull_request_action: None,
        review_request_merge_action: None,
        session_state: ViewSessionState::Review,
    };
    let has_remove = |state| {
        view_actions(state)
            .iter()
            .any(|action| action.key == "Ctrl+c" && action.footer_label == "remove queued")
    };

    // Act / Assert
    assert!(has_remove(state(ViewActionAvailability::Enabled)));
    assert!(!has_remove(state(ViewActionAvailability::Disabled)));
}

#[test]
fn a_session_held_back_by_the_platform_sync_lists_its_choices_instead_of_start() {
    // Arrange: the choice, then the keys and labels help lists.
    let cases = [
        (
            PlatformTaskChoice::Conflict,
            vec![("t", "take over"), ("n", "separate work")],
        ),
        (PlatformTaskChoice::Interrupted, vec![("s", "ask again")]),
        (
            PlatformTaskChoice::ChangedDecision,
            vec![("y", "work follows")],
        ),
    ];

    for (choice, expected) in cases {
        let state = ViewHelpState {
            can_fork_session: ViewActionAvailability::Disabled,
            can_merge_session_branch: ViewActionAvailability::Disabled,
            can_open_worktree: ViewActionAvailability::Disabled,
            can_remove_held_queued_messages: ViewActionAvailability::Disabled,
            can_start_staged_session: ViewActionAvailability::Enabled,
            can_steer_queued_messages: ViewActionAvailability::Disabled,
            platform_task_choice: Some(choice),
            publish_pull_request_action: None,
            review_request_merge_action: None,
            session_state: ViewSessionState::NewSession,
        };

        // Act
        let actions = view_actions(state);

        // Assert
        for (key, label) in expected {
            assert!(
                actions
                    .iter()
                    .any(|action| action.key == key && action.footer_label == label)
            );
        }
        assert!(!actions.iter().any(|action| action.footer_label == "start"));
    }
}

#[test]
fn test_view_actions_hide_open_when_worktree_is_unavailable() {
    // Arrange
    let state = ViewHelpState {
        can_fork_session: ViewActionAvailability::Enabled,
        can_merge_session_branch: ViewActionAvailability::Enabled,
        can_open_worktree: ViewActionAvailability::Disabled,
        can_remove_held_queued_messages: ViewActionAvailability::Disabled,
        can_start_staged_session: ViewActionAvailability::Disabled,
        can_steer_queued_messages: ViewActionAvailability::Disabled,
        platform_task_choice: None,
        publish_pull_request_action: None,
        review_request_merge_action: None,
        session_state: ViewSessionState::Review,
    };

    // Act
    let actions = view_actions(state);

    // Assert
    assert!(!actions.iter().any(|action| action.key == "o"));
}

#[test]
fn test_view_actions_show_diff_in_every_session_state() {
    for session_state in [
        ViewSessionState::Done,
        ViewSessionState::Canceled,
        ViewSessionState::Merged,
        ViewSessionState::InProgress,
        ViewSessionState::Rebasing,
        ViewSessionState::MergeQueue,
        ViewSessionState::NewSession,
        ViewSessionState::Review,
        ViewSessionState::AgentReview,
        ViewSessionState::Interactive,
    ] {
        // Arrange
        let state = ViewHelpState {
            can_fork_session: ViewActionAvailability::Enabled,
            can_merge_session_branch: ViewActionAvailability::Enabled,
            can_open_worktree: ViewActionAvailability::Enabled,
            can_remove_held_queued_messages: ViewActionAvailability::Disabled,
            can_start_staged_session: ViewActionAvailability::Disabled,
            can_steer_queued_messages: ViewActionAvailability::Disabled,
            platform_task_choice: None,
            publish_pull_request_action: None,
            review_request_merge_action: None,
            session_state,
        };

        // Act
        let actions = view_actions(state);

        // Assert
        assert!(
            actions.iter().any(|action| action.key == "d"),
            "{session_state:?} should offer the diff action"
        );
    }
}

#[test]
fn merged_view_actions_keep_diff_and_hide_mutating_actions() {
    // Arrange
    let state = ViewHelpState {
        can_fork_session: ViewActionAvailability::Enabled,
        can_merge_session_branch: ViewActionAvailability::Enabled,
        can_open_worktree: ViewActionAvailability::Enabled,
        can_remove_held_queued_messages: ViewActionAvailability::Disabled,
        can_start_staged_session: ViewActionAvailability::Enabled,
        can_steer_queued_messages: ViewActionAvailability::Disabled,
        platform_task_choice: None,
        publish_pull_request_action: Some(PublishBranchAction::PublishPullRequest),
        review_request_merge_action: None,
        session_state: ViewSessionState::Merged,
    };

    // Act
    let actions = view_actions(state);
    let session = SessionFixtureBuilder::new().status(Status::Merged).build();
    let session_state = session_view_state(&session);

    // Assert
    assert_eq!(session_state, ViewSessionState::Merged);
    assert!(actions.iter().any(|action| action.key == "d"));
    for key in ["Enter", "/", "o", "p", "f", "F", "m", "r", "s", "c"] {
        assert!(!actions.iter().any(|action| action.key == key));
    }
}

#[test]
fn review_view_actions_offer_the_pull_request_merge_on_m() {
    // Arrange
    let state = |review_request_merge_action| ViewHelpState {
        can_fork_session: ViewActionAvailability::Enabled,
        can_merge_session_branch: ViewActionAvailability::Disabled,
        can_open_worktree: ViewActionAvailability::Enabled,
        can_remove_held_queued_messages: ViewActionAvailability::Disabled,
        can_start_staged_session: ViewActionAvailability::Disabled,
        can_steer_queued_messages: ViewActionAvailability::Disabled,
        platform_task_choice: None,
        publish_pull_request_action: Some(PublishBranchAction::PublishPullRequest),
        review_request_merge_action,
        session_state: ViewSessionState::Review,
    };
    let merge_action = |review_request_merge_action| {
        view_actions(state(review_request_merge_action))
            .into_iter()
            .filter(|action| action.key == "m")
            .collect::<Vec<_>>()
    };

    // Act
    let ready = merge_action(Some(ReviewRequestMergeAction::Merge));
    let bypass = merge_action(Some(ReviewRequestMergeAction::BypassMerge));
    let unavailable = merge_action(None);

    // Assert
    assert_eq!(
        ready,
        [HelpAction::new(
            "merge PR",
            "m",
            "Merge pull request, or add it to its merge queue",
        )]
    );
    assert_eq!(
        bypass,
        [HelpAction::new(
            "merge PR (bypass)",
            "m",
            "Merge pull request by bypassing branch protections",
        )]
    );
    assert_eq!(unavailable, Vec::<HelpAction>::new());
}

#[test]
fn test_view_actions_rebasing_shows_queue_publish_and_hides_open_and_stop() {
    // Arrange
    let state = ViewHelpState {
        can_fork_session: ViewActionAvailability::Enabled,
        can_merge_session_branch: ViewActionAvailability::Enabled,
        can_open_worktree: ViewActionAvailability::Enabled,
        can_remove_held_queued_messages: ViewActionAvailability::Disabled,
        can_start_staged_session: ViewActionAvailability::Disabled,
        can_steer_queued_messages: ViewActionAvailability::Disabled,
        platform_task_choice: None,
        publish_pull_request_action: Some(PublishBranchAction::PublishPullRequest),
        review_request_merge_action: None,
        session_state: ViewSessionState::Rebasing,
    };

    // Act
    let actions = view_actions(state);

    // Assert
    assert!(
        actions
            .iter()
            .any(|action| { action.key == "Enter" && action.popup_label == "Queue message" })
    );
    assert!(actions.iter().any(|action| action.key == "p"));
    assert!(!actions.iter().any(|action| action.key == "o"));
    assert!(!actions.iter().any(|action| action.key == "Ctrl+c"));
    assert!(actions.iter().any(|action| action.key == "d"));
}

#[test]
fn test_view_actions_merge_queue_hides_worktree_shortcuts_and_stop() {
    // Arrange
    let state = ViewHelpState {
        can_fork_session: ViewActionAvailability::Enabled,
        can_merge_session_branch: ViewActionAvailability::Enabled,
        can_open_worktree: ViewActionAvailability::Enabled,
        can_remove_held_queued_messages: ViewActionAvailability::Disabled,
        can_start_staged_session: ViewActionAvailability::Disabled,
        can_steer_queued_messages: ViewActionAvailability::Disabled,
        platform_task_choice: None,
        publish_pull_request_action: None,
        review_request_merge_action: None,
        session_state: ViewSessionState::MergeQueue,
    };

    // Act
    let actions = view_actions(state);

    // Assert
    assert!(!actions.iter().any(|action| action.key == "Enter"));
    assert!(!actions.iter().any(|action| action.key == "o"));
    assert!(!actions.iter().any(|action| action.key == "Ctrl+c"));
    assert!(actions.iter().any(|action| action.key == "d"));
}

#[test]
fn test_view_actions_review_shows_diff() {
    // Arrange
    let state = ViewHelpState {
        can_fork_session: ViewActionAvailability::Enabled,
        can_merge_session_branch: ViewActionAvailability::Enabled,
        can_open_worktree: ViewActionAvailability::Enabled,
        can_remove_held_queued_messages: ViewActionAvailability::Disabled,
        can_start_staged_session: ViewActionAvailability::Disabled,
        can_steer_queued_messages: ViewActionAvailability::Disabled,
        platform_task_choice: None,
        publish_pull_request_action: Some(PublishBranchAction::PublishPullRequest),
        review_request_merge_action: None,
        session_state: ViewSessionState::Review,
    };

    // Act
    let actions = view_actions(state);

    // Assert
    assert!(actions.iter().any(|action| action.key == "d"));
    assert!(actions.iter().any(|action| action.key == "f"));
    assert!(
        actions
            .iter()
            .any(|action| action.key == "p" && action.footer_label == "PR")
    );
    assert!(actions.iter().any(|action| action.key == "p"));
    assert!(actions.iter().any(|action| action.key == "o"));
    assert!(actions.iter().any(|action| action.key == "Enter"));
    assert!(actions.iter().any(|action| action.key == "F"));
    assert!(actions.iter().any(|action| {
        action.key == "/"
            && action.footer_label == "commands menu"
            && action.popup_label == "Open commands menu"
    }));
    assert!(!actions.iter().any(|action| action.key == "S-Tab"));
    assert!(
        actions
            .iter()
            .any(|action| action.key == "f" && action.popup_label == "Focused review")
    );
}

#[test]
fn test_view_actions_review_hides_fork_when_unavailable() {
    // Arrange
    let state = ViewHelpState {
        can_fork_session: ViewActionAvailability::Disabled,
        can_merge_session_branch: ViewActionAvailability::Enabled,
        can_open_worktree: ViewActionAvailability::Enabled,
        can_remove_held_queued_messages: ViewActionAvailability::Disabled,
        can_start_staged_session: ViewActionAvailability::Disabled,
        can_steer_queued_messages: ViewActionAvailability::Disabled,
        platform_task_choice: None,
        publish_pull_request_action: Some(PublishBranchAction::PublishPullRequest),
        review_request_merge_action: None,
        session_state: ViewSessionState::Review,
    };

    // Act
    let actions = view_actions(state);

    // Assert
    assert!(!actions.iter().any(|action| action.key == "F"));
}

#[test]
fn test_view_actions_review_hides_merge_when_merge_gate_is_disabled_but_keeps_sync() {
    // Arrange
    let state = ViewHelpState {
        can_fork_session: ViewActionAvailability::Enabled,
        can_merge_session_branch: ViewActionAvailability::Disabled,
        can_open_worktree: ViewActionAvailability::Enabled,
        can_remove_held_queued_messages: ViewActionAvailability::Disabled,
        can_start_staged_session: ViewActionAvailability::Disabled,
        can_steer_queued_messages: ViewActionAvailability::Disabled,
        platform_task_choice: None,
        publish_pull_request_action: None,
        review_request_merge_action: None,
        session_state: ViewSessionState::Review,
    };

    // Act
    let actions = view_actions(state);

    // Assert
    assert!(!actions.iter().any(|action| action.key == "m"));
    assert!(actions.iter().any(|action| action.key == "r"));
    assert!(actions.iter().any(|action| action.key == "/"));
}

#[test]
fn test_view_actions_agent_review_shows_sync() {
    // Arrange
    let state = ViewHelpState {
        can_fork_session: ViewActionAvailability::Enabled,
        can_merge_session_branch: ViewActionAvailability::Enabled,
        can_open_worktree: ViewActionAvailability::Enabled,
        can_remove_held_queued_messages: ViewActionAvailability::Disabled,
        can_start_staged_session: ViewActionAvailability::Disabled,
        can_steer_queued_messages: ViewActionAvailability::Disabled,
        platform_task_choice: None,
        publish_pull_request_action: Some(PublishBranchAction::PublishPullRequest),
        review_request_merge_action: None,
        session_state: ViewSessionState::AgentReview,
    };

    // Act
    let actions = view_actions(state);

    // Assert
    assert!(actions.iter().any(|action| action.key == "d"));
    assert!(actions.iter().any(|action| action.key == "f"));
    assert!(actions.iter().any(|action| action.key == "m"));
    assert!(actions.iter().any(|action| action.key == "p"));
    assert!(actions.iter().any(|action| action.key == "r"));
}

#[test]
fn test_view_actions_interactive_hides_review_actions() {
    // Arrange
    let state = ViewHelpState {
        can_fork_session: ViewActionAvailability::Enabled,
        can_merge_session_branch: ViewActionAvailability::Enabled,
        can_open_worktree: ViewActionAvailability::Enabled,
        can_remove_held_queued_messages: ViewActionAvailability::Disabled,
        can_start_staged_session: ViewActionAvailability::Disabled,
        can_steer_queued_messages: ViewActionAvailability::Disabled,
        platform_task_choice: None,
        publish_pull_request_action: None,
        review_request_merge_action: None,
        session_state: ViewSessionState::Interactive,
    };

    // Act
    let actions = view_actions(state);

    // Assert
    assert!(!actions.iter().any(|action| action.key == "f"));
    assert!(!actions.iter().any(|action| action.key == "r"));
    assert!(actions.iter().any(|action| action.key == "Enter"));
    assert!(actions.iter().any(|action| action.key == "/"));
}

#[test]
fn test_view_actions_new_session_shows_add_draft_and_start() {
    // Arrange
    let state = ViewHelpState {
        can_fork_session: ViewActionAvailability::Enabled,
        can_merge_session_branch: ViewActionAvailability::Enabled,
        can_open_worktree: ViewActionAvailability::Enabled,
        can_remove_held_queued_messages: ViewActionAvailability::Disabled,
        can_start_staged_session: ViewActionAvailability::Enabled,
        can_steer_queued_messages: ViewActionAvailability::Disabled,
        platform_task_choice: None,
        publish_pull_request_action: None,
        review_request_merge_action: None,
        session_state: ViewSessionState::NewSession,
    };

    // Act
    let actions = view_actions(state);

    // Assert
    assert!(
        actions
            .iter()
            .any(|action| action.key == "Enter" && action.footer_label == "add draft")
    );
    assert!(actions.iter().any(|action| {
        action.key == PROMPT_IMAGE_PASTE_SHORTCUT_LABEL && action.footer_label == "paste image"
    }));
    assert!(actions.iter().any(|action| action.key == "/"));
    assert!(actions.iter().any(|action| action.key == "s"));
    assert!(actions.iter().any(|action| action.key == "m"));
    assert!(!actions.iter().any(|action| action.key == "r"));
}

#[test]
fn test_view_actions_done_shows_continue_and_hides_edit_actions() {
    // Arrange
    let state = ViewHelpState {
        can_fork_session: ViewActionAvailability::Enabled,
        can_merge_session_branch: ViewActionAvailability::Enabled,
        can_open_worktree: ViewActionAvailability::Enabled,
        can_remove_held_queued_messages: ViewActionAvailability::Disabled,
        can_start_staged_session: ViewActionAvailability::Disabled,
        can_steer_queued_messages: ViewActionAvailability::Disabled,
        platform_task_choice: None,
        publish_pull_request_action: None,
        review_request_merge_action: None,
        session_state: ViewSessionState::Done,
    };

    // Act
    let actions = view_actions(state);

    // Assert
    assert!(actions.iter().any(|action| {
        action.key == "c"
            && action.footer_label == "continue"
            && action.popup_label == "Continue in new session"
    }));
    assert!(!actions.iter().any(|action| action.key == "p"));
    assert!(!actions.iter().any(|action| action.key == "Enter"));
    assert!(actions.iter().any(|action| action.key == "d"));
    assert!(!actions.iter().any(|action| action.key == "f"));
    assert!(!actions.iter().any(|action| action.key == "m"));
    assert!(!actions.iter().any(|action| action.key == "r"));
}

#[test]
fn test_view_actions_canceled_shows_continue_without_edit_actions() {
    // Arrange
    let state = ViewHelpState {
        can_fork_session: ViewActionAvailability::Enabled,
        can_merge_session_branch: ViewActionAvailability::Enabled,
        can_open_worktree: ViewActionAvailability::Enabled,
        can_remove_held_queued_messages: ViewActionAvailability::Disabled,
        can_start_staged_session: ViewActionAvailability::Disabled,
        can_steer_queued_messages: ViewActionAvailability::Disabled,
        platform_task_choice: None,
        publish_pull_request_action: None,
        review_request_merge_action: None,
        session_state: ViewSessionState::Canceled,
    };

    // Act
    let actions = view_actions(state);

    // Assert
    assert!(actions.iter().any(|action| {
        action.key == "c"
            && action.footer_label == "continue"
            && action.popup_label == "Continue in new session"
    }));
    assert!(!actions.iter().any(|action| action.key == "p"));
    assert!(!actions.iter().any(|action| action.key == "Enter"));
    assert!(!actions.iter().any(|action| action.key == "o"));
    assert!(!actions.iter().any(|action| action.key == "t"));
}

#[test]
fn test_view_actions_terminal_sessions_hide_linked_review_comments() {
    // Arrange
    let terminal_states = [ViewSessionState::Done, ViewSessionState::Canceled];

    for session_state in terminal_states {
        let state = ViewHelpState {
            can_fork_session: ViewActionAvailability::Enabled,
            can_merge_session_branch: ViewActionAvailability::Enabled,
            can_open_worktree: ViewActionAvailability::Enabled,
            can_remove_held_queued_messages: ViewActionAvailability::Disabled,
            can_start_staged_session: ViewActionAvailability::Disabled,
            can_steer_queued_messages: ViewActionAvailability::Disabled,
            platform_task_choice: None,
            publish_pull_request_action: None,
            review_request_merge_action: None,
            session_state,
        };

        // Act
        let full_actions = view_actions_with_review_request(state, true, None);

        // Assert
        assert_eq!(
            full_actions
                .iter()
                .filter(|action| action.key == "c")
                .count(),
            1
        );
        assert!(full_actions.iter().any(|action| {
            action.key == "c" && action.popup_label == "Continue in new session"
        }));
        assert!(
            !full_actions
                .iter()
                .any(|action| action.popup_label == "Show review comments")
        );
    }
}

#[test]
fn test_view_actions_non_terminal_review_comments_follow_availability() {
    // Arrange
    let state = ViewHelpState {
        can_fork_session: ViewActionAvailability::Enabled,
        can_merge_session_branch: ViewActionAvailability::Enabled,
        can_open_worktree: ViewActionAvailability::Enabled,
        can_remove_held_queued_messages: ViewActionAvailability::Disabled,
        can_start_staged_session: ViewActionAvailability::Disabled,
        can_steer_queued_messages: ViewActionAvailability::Disabled,
        platform_task_choice: None,
        publish_pull_request_action: None,
        review_request_merge_action: None,
        session_state: ViewSessionState::Review,
    };

    // Act
    let available_actions = view_actions_with_review_request(state, true, None);
    let unavailable_actions = view_actions_with_review_request(state, false, None);

    // Assert
    assert!(
        available_actions
            .iter()
            .any(|action| action.popup_label == "Show review comments")
    );
    assert!(
        !unavailable_actions
            .iter()
            .any(|action| action.popup_label == "Show review comments")
    );
}

#[test]
fn test_view_actions_review_hides_stop() {
    // Arrange
    let state = ViewHelpState {
        can_fork_session: ViewActionAvailability::Enabled,
        can_merge_session_branch: ViewActionAvailability::Enabled,
        can_open_worktree: ViewActionAvailability::Enabled,
        can_remove_held_queued_messages: ViewActionAvailability::Disabled,
        can_start_staged_session: ViewActionAvailability::Disabled,
        can_steer_queued_messages: ViewActionAvailability::Disabled,
        platform_task_choice: None,
        publish_pull_request_action: None,
        review_request_merge_action: None,
        session_state: ViewSessionState::Review,
    };

    // Act
    let actions = view_actions(state);

    // Assert
    assert!(!actions.iter().any(|action| action.key == "Ctrl+c"));
}

#[test]
fn test_session_view_state_maps_agent_review_status() {
    // Arrange
    let session = SessionFixtureBuilder::new()
        .status(Status::AgentReview)
        .build();

    // Act
    let state = session_view_state(&session);

    // Assert
    assert_eq!(state, ViewSessionState::AgentReview);
}

#[test]
fn test_read_only_detail_and_diff_action_groups_expose_expected_keys() {
    // Arrange, Act
    let diff_keys = diff_actions(true, DiffReviewCommentHelp::Reply)
        .iter()
        .map(|action| action.key)
        .collect::<Vec<_>>();

    // Assert
    assert_eq!(
        diff_keys,
        [
            "q",
            "j/k",
            "Enter/l",
            "f/h/Esc/Left",
            "c",
            "p",
            "J/K/Up/Down",
            "Shift+C",
            "Shift+V",
            "Alt/Shift+Enter",
            "Enter/Esc",
            "s",
            "Space",
            "Enter",
            "?"
        ]
    );
}

#[test]
fn test_read_only_diff_hides_inline_comment_actions() {
    // Arrange, Act
    let help_labels = diff_actions(false, DiffReviewCommentHelp::Hidden)
        .iter()
        .map(|action| action.footer_label)
        .collect::<Vec<_>>();

    // Assert
    assert!(help_labels.contains(&"open"));
    assert!(!help_labels.contains(&"open/comment"));
    assert!(!help_labels.contains(&"comment file"));
    assert!(!help_labels.contains(&"save comment"));
    assert!(!help_labels.contains(&"submit comments"));
}

#[test]
fn test_diff_actions_hide_review_comment_keys_without_linked_review_request() {
    // Arrange, Act
    let diff_keys = diff_actions(true, DiffReviewCommentHelp::Hidden)
        .iter()
        .map(|action| action.key)
        .collect::<Vec<_>>();

    // Assert
    assert!(!diff_keys.contains(&"c"));
    assert!(!diff_keys.contains(&"Space"));
    assert!(!diff_keys.contains(&"Enter"));
    assert_eq!(diff_keys.last(), Some(&"?"));
}

#[test]
fn test_diff_actions_read_only_review_comments_keep_focus_and_hide_reply_keys() {
    // Arrange, Act
    let diff_keys = diff_actions(false, DiffReviewCommentHelp::ReadOnly)
        .iter()
        .map(|action| action.key)
        .collect::<Vec<_>>();

    // Assert
    assert!(diff_keys.contains(&"c"));
    assert!(!diff_keys.contains(&"Space"));
    assert!(!diff_keys.contains(&"Enter"));
}

#[test]
fn test_diff_review_comment_help_requires_linked_comments_before_reply() {
    // Arrange, Act, Assert
    assert_eq!(
        DiffReviewCommentHelp::new(false, true),
        DiffReviewCommentHelp::Hidden
    );
    assert_eq!(
        DiffReviewCommentHelp::new(true, false),
        DiffReviewCommentHelp::ReadOnly
    );
    assert_eq!(
        DiffReviewCommentHelp::new(true, true),
        DiffReviewCommentHelp::Reply
    );
}

#[test]
fn test_list_actions_list_reverse_tab_cycling() {
    // Arrange, Act
    let tab_actions = [
        session_list_actions(false, false, false),
        project_list_actions(),
        settings_actions(),
    ];

    // Assert
    for actions in tab_actions {
        assert!(
            actions
                .iter()
                .any(|action| action.key == "Tab" && action.popup_label == "Next tab")
        );
        assert!(
            actions
                .iter()
                .any(|action| action.key == "Shift+Tab" && action.popup_label == "Previous tab")
        );
    }
}

#[test]
fn review_watch_action_follows_toggle_before_trailing_help_actions() {
    // Arrange
    let state = ViewHelpState {
        can_fork_session: ViewActionAvailability::Enabled,
        can_merge_session_branch: ViewActionAvailability::Disabled,
        can_open_worktree: ViewActionAvailability::Disabled,
        can_remove_held_queued_messages: ViewActionAvailability::Disabled,
        can_start_staged_session: ViewActionAvailability::Disabled,
        can_steer_queued_messages: ViewActionAvailability::Disabled,
        platform_task_choice: None,
        publish_pull_request_action: Some(PublishBranchAction::PublishPullRequest),
        review_request_merge_action: None,
        session_state: ViewSessionState::Review,
    };

    // Act
    let start_actions =
        view_actions_with_review_request(state, false, Some(ReviewWatchToggle::Start));
    let stop_actions =
        view_actions_with_review_request(state, false, Some(ReviewWatchToggle::Stop));
    let hidden_actions = view_actions_with_review_request(state, false, None);

    // Assert
    let start_index = start_actions
        .iter()
        .position(|action| action.key == "W")
        .expect("watch action");
    assert_eq!(
        start_actions[start_index].popup_label,
        "Watch review request and resolve checks, comments, and conflicts"
    );
    assert_eq!(start_actions[start_index - 1].key, "r");
    assert_eq!(start_actions[start_index + 1].key, "j/k");
    let trailing: Vec<_> = start_actions
        .iter()
        .rev()
        .take(2)
        .map(|action| action.key)
        .collect();
    assert_eq!(trailing, ["?", "T"]);
    assert!(
        stop_actions
            .iter()
            .any(|action| action.key == "W"
                && action.popup_label == "Stop watching review request")
    );
    assert!(hidden_actions.iter().all(|action| action.key != "W"));
    assert_eq!(start_actions.len(), hidden_actions.len() + 1);
}

#[test]
fn watching_sessions_share_review_view_actions() {
    // Arrange
    let session = SessionFixtureBuilder::new()
        .status(Status::Watching)
        .build();

    // Act
    let session_state = session_view_state(&session);

    // Assert
    assert_eq!(session_state, ViewSessionState::Review);
}
