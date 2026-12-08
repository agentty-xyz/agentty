//! `PermissionMode` parsing, default, and label tests.

use std::str::FromStr;

use crate::permission::PermissionMode;

#[test]
fn test_from_str_accepts_supported_modes() {
    // Arrange
    let permission_modes = ["auto_edit", "read_only", "read_only_offline"];

    // Act
    let parsed_permission_modes = permission_modes.map(PermissionMode::from_str);

    // Assert
    assert_eq!(
        parsed_permission_modes,
        [
            Ok(PermissionMode::AutoEdit),
            Ok(PermissionMode::ReadOnly),
            Ok(PermissionMode::ReadOnlyOffline)
        ]
    );
}

#[test]
fn test_from_str_rejects_removed_permission_modes() {
    // Arrange
    let removed_modes = ["autonomous", "auto_edit_address_comments"];

    // Act
    let parsed_permission_modes = removed_modes.map(PermissionMode::from_str);

    // Assert
    assert_eq!(
        parsed_permission_modes,
        [
            Err("Unknown permission mode: autonomous".to_string()),
            Err("Unknown permission mode: auto_edit_address_comments".to_string()),
        ]
    );
}

#[test]
fn test_default_uses_auto_edit_mode() {
    // Arrange, Act
    let permission_mode = PermissionMode::default();

    // Assert
    assert_eq!(permission_mode, PermissionMode::AutoEdit);
}

#[test]
fn test_label_and_display_label_return_persisted_and_user_facing_text() {
    // Arrange
    let permission_modes = PermissionMode::ALL;

    // Act
    let labels = permission_modes.map(PermissionMode::label);
    let display_labels = permission_modes.map(PermissionMode::display_label);
    let read_only = permission_modes.map(PermissionMode::is_read_only);

    // Assert
    assert_eq!(labels, ["auto_edit", "read_only"]);
    assert_eq!(display_labels, ["Auto Edit", "Read Only"]);
    assert_eq!(read_only, [false, true]);
}

#[test]
fn test_display_uses_persisted_label() {
    // Arrange
    let permission_mode = PermissionMode::AutoEdit;

    // Act
    let formatted = permission_mode.to_string();

    // Assert
    assert_eq!(formatted, "auto_edit");
}

#[test]
fn test_read_only_offline_is_read_only_and_offline_and_no_selector_offers_it() {
    // Arrange
    let permission_mode = PermissionMode::ReadOnlyOffline;

    // Act
    let described = (
        permission_mode.label(),
        permission_mode.display_label(),
        permission_mode.is_read_only(),
        permission_mode.is_offline(),
    );
    let offline = PermissionMode::ALL.map(PermissionMode::is_offline);

    // Assert
    assert_eq!(
        described,
        ("read_only_offline", "Read Only, Offline", true, true)
    );
    assert_eq!(offline, [false, false]);
    assert!(!PermissionMode::ALL.contains(&permission_mode));
}

#[test]
fn test_a_repair_never_edits_and_stays_offline_for_an_offline_turn() {
    // Arrange
    let permission_modes = [
        PermissionMode::AutoEdit,
        PermissionMode::ReadOnly,
        PermissionMode::ReadOnlyOffline,
    ];

    // Act
    let repair_modes = permission_modes.map(PermissionMode::for_repair);

    // Assert
    assert_eq!(
        repair_modes,
        [
            PermissionMode::ReadOnly,
            PermissionMode::ReadOnly,
            PermissionMode::ReadOnlyOffline
        ]
    );
}

#[test]
fn test_intersect_returns_the_more_restrictive_mode_for_every_pair() {
    // Arrange
    let modes = [
        PermissionMode::AutoEdit,
        PermissionMode::ReadOnly,
        PermissionMode::ReadOnlyOffline,
    ];

    // Act
    let intersections = modes.map(|left| modes.map(|right| left.intersect(right)));

    // Assert
    assert_eq!(
        intersections,
        [
            [
                PermissionMode::AutoEdit,
                PermissionMode::ReadOnly,
                PermissionMode::ReadOnlyOffline
            ],
            [
                PermissionMode::ReadOnly,
                PermissionMode::ReadOnly,
                PermissionMode::ReadOnlyOffline
            ],
            [
                PermissionMode::ReadOnlyOffline,
                PermissionMode::ReadOnlyOffline,
                PermissionMode::ReadOnlyOffline
            ],
        ]
    );
}
