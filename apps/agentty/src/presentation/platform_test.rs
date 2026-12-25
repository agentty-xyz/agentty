//! Platform view projection tests.

use crate::presentation::platform::{
    PlatformAccess, PlatformAccountView, PlatformSignInView, PlatformState, PlatformView,
};

/// Builds a view of the platform in `state`.
fn view(state: PlatformState) -> PlatformView {
    PlatformView {
        state,
        ..PlatformView::new("https://platform.example".to_string())
    }
}

#[test]
fn only_a_signed_in_view_shows_whether_sync_is_on() {
    // Arrange
    let mut signed_in = view(PlatformState::SignedIn(PlatformAccountView::checking(None)));
    let mut signed_out = PlatformView::new("https://platform.example".to_string());

    // Act
    signed_in.set_sync(true);
    signed_out.set_sync(true);

    // Assert
    assert!(signed_in.account().is_some_and(|account| account.sync));
    assert_eq!(signed_out.account(), None);
}

#[test]
fn only_a_signed_in_view_has_an_account() {
    // Arrange
    let signed_in = |access| {
        view(PlatformState::SignedIn(PlatformAccountView {
            access,
            ..PlatformAccountView::checking(Some("octocat".to_string()))
        }))
    };
    let views = [
        (
            PlatformView::new("https://platform.example".to_string()),
            false,
        ),
        (view(PlatformState::Requesting), false),
        (view(PlatformState::SigningOut { notice: None }), false),
        (
            view(PlatformState::SigningIn(PlatformSignInView {
                link: "https://platform.example/device".to_string(),
                notice: None,
                user_code: "BCDF-GHJK".to_string(),
            })),
            false,
        ),
        (signed_in(PlatformAccess::Waitlisted), true),
        (signed_in(PlatformAccess::Admitted), true),
    ];

    for (view, has_account) in views {
        // Act
        let account = view.account();

        // Assert
        assert_eq!(account.is_some(), has_account);
    }
}
