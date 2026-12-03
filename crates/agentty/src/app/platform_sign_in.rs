//! The platform's device sign-in and sign-out, shared by the Platform tab
//! and `agentty auth login` and `agentty auth logout`: asking for a code,
//! waiting for its approval, how a failure reads, where the issued token is
//! kept, and how it is forgotten and revoked.
//!
//! Neither caller has its own copy of any of it. The tab runs the flow in a
//! background task and shows each step in the terminal UI; the command
//! prints the same steps. The token is kept in the database next to the
//! platform that issued it, so a sign-in either caller saved is the other's.

use std::time::Duration;

use ag_store::PlatformTaskRepository;
use serde::Deserialize;
use tokio::time::{sleep, timeout};

use crate::domain::setting::SettingName;
use crate::infra::db::{DbError, SettingRepository};
use crate::infra::platform::{
    AccessToken, DeviceAuthorization, PlatformClient, PlatformError, SignIn,
};

/// Wait added after each `slow_down`, as RFC 8628 says.
const SLOW_DOWN_STEP: Duration = Duration::from_secs(5);

/// Stored form of a sign-in: the token together with the platform that
/// issued it, so a token is never sent to another platform, and whether
/// keep on starts remote control at launch. A fresh sign-in starts with
/// keep on off, and a sign-out clears it with the token.
#[derive(Deserialize)]
pub(crate) struct StoredSignIn {
    pub(crate) access_token: String,
    /// Missing in a sign-in saved before keep on existed, which reads as
    /// off.
    #[serde(default)]
    pub(crate) keep_on: bool,
    platform_url: String,
}

/// Asks the platform for a sign-in code, hands it to `on_authorized` so the
/// user can approve it, then polls until the user decides or the code
/// expires.
///
/// # Errors
/// Returns the platform's refusal to start, or the reason the sign-in ended
/// without a token.
pub(crate) async fn sign_in_with_device_code(
    client: &dyn PlatformClient,
    client_name: &str,
    on_authorized: impl FnOnce(&DeviceAuthorization),
) -> Result<SignIn, PlatformError> {
    let authorization = client.start_device_authorization(client_name).await?;
    on_authorized(&authorization);

    wait_for_sign_in(client, &authorization).await
}

/// Returns the page where the user approves `authorization`: the one that
/// already carries the code when the platform offers it.
pub(crate) fn sign_in_link(authorization: &DeviceAuthorization) -> String {
    authorization
        .verification_uri_complete
        .clone()
        .unwrap_or_else(|| authorization.verification_uri.clone())
}

/// Says in plain words why a sign-in ended without a token.
pub(crate) fn sign_in_failure_text(error: &PlatformError) -> String {
    match error {
        PlatformError::AccessDenied => "The sign-in was denied in the browser.".to_string(),
        PlatformError::ExpiredToken => {
            "The sign-in code expired before it was approved.".to_string()
        }
        error => format!("Sign-in failed: {error}"),
    }
}

/// Polls for the token of `authorization` no faster than the platform
/// allows, until the user decides or the code expires. The lifetime counts
/// requests as well as waits.
pub(crate) async fn wait_for_sign_in(
    client: &dyn PlatformClient,
    authorization: &DeviceAuthorization,
) -> Result<SignIn, PlatformError> {
    timeout(
        authorization.expires_in,
        poll_until_decided(client, authorization),
    )
    .await
    .unwrap_or(Err(PlatformError::ExpiredToken))
}

/// Polls for the token of `authorization` until the user decides, waiting
/// the platform's interval, 5 seconds more after each `slow_down`, and at
/// least as long as a `Retry-After` asks.
async fn poll_until_decided(
    client: &dyn PlatformClient,
    authorization: &DeviceAuthorization,
) -> Result<SignIn, PlatformError> {
    let mut interval = authorization.interval;
    let mut wait = interval;

    loop {
        sleep(wait).await;
        wait = interval;
        match client.poll_device_token(&authorization.device_code).await {
            Ok(sign_in) => return Ok(sign_in),
            // A dropped connection may recover before the code expires.
            Err(PlatformError::AuthorizationPending | PlatformError::Unreachable) => {}
            Err(PlatformError::SlowDown) => {
                interval += SLOW_DOWN_STEP;
                wait = interval;
            }
            Err(PlatformError::RateLimited { retry_after }) => {
                interval += SLOW_DOWN_STEP;
                wait = retry_after.map_or(interval, |retry_after| retry_after.max(interval));
            }
            Err(error) => return Err(error),
        }
    }
}

/// Saves `token` as the sign-in for the platform at `platform_url`, with
/// `keep_on`, replacing any sign-in saved before.
///
/// # Errors
/// Returns an error when the database cannot be written.
pub(crate) async fn save_sign_in(
    settings: &dyn SettingRepository,
    platform_url: &str,
    token: &AccessToken,
    keep_on: bool,
) -> Result<(), DbError> {
    let stored = serde_json::json!({
        "access_token": token.expose(),
        "keep_on": keep_on,
        "platform_url": platform_url,
    });

    settings
        .upsert_setting(SettingName::PlatformSignIn, &stored.to_string())
        .await
}

/// Loads the sign-in saved for the platform at `platform_url`, ignoring one
/// another platform issued together with its keep on.
pub(crate) async fn load_sign_in(
    settings: &dyn SettingRepository,
    platform_url: &str,
) -> Option<StoredSignIn> {
    let stored = settings
        .get_setting(SettingName::PlatformSignIn)
        .await
        .ok()
        .flatten()?;
    let stored: StoredSignIn = serde_json::from_str(&stored).ok()?;
    let is_this_platform = stored.platform_url == platform_url;

    (is_this_platform && !stored.access_token.is_empty()).then_some(stored)
}

/// Forgets the saved sign-in, with its keep on, and every Sync claim the
/// platform at `platform_url` issued here.
///
/// The claims are forgotten without a request, since the token they would
/// be sent with is gone; the platform then reads their tasks as stale.
///
/// # Errors
/// Returns an error when the saved sign-in cannot be removed. The claims
/// are forgotten as far as the database allows either way.
pub(crate) async fn forget_sign_in(
    settings: &dyn SettingRepository,
    platform_tasks: &dyn PlatformTaskRepository,
    platform_url: &str,
) -> Result<(), DbError> {
    let _ = platform_tasks
        .forget_platform_task_claims(platform_url)
        .await;

    // An empty value leaves no token, and no keep on, behind.
    settings
        .upsert_setting(SettingName::PlatformSignIn, "")
        .await
}

/// What the platform answered to a sign-out.
#[derive(Debug, Eq, PartialEq)]
pub(crate) struct SignOutAnswer {
    /// Whether this Agentty's registration was removed, which needs no
    /// request when none was saved.
    pub(crate) removed: Result<(), PlatformError>,
    /// Whether the token was revoked.
    pub(crate) revoked: Result<(), PlatformError>,
}

impl SignOutAnswer {
    /// Returns the first answer that did not confirm the sign-out.
    pub(crate) fn into_result(self) -> Result<(), PlatformError> {
        self.removed.and(self.revoked)
    }

    /// Returns whether the token no longer works on the platform.
    pub(crate) fn is_revoked(&self) -> bool {
        is_token_revoked(&self.revoked)
    }

    /// Returns why the registration was not removed, unless it needed no
    /// removal: an account on the waitlist has none, and a token the
    /// platform no longer accepts cannot remove one.
    pub(crate) fn registration_error(&self) -> Option<&PlatformError> {
        self.removed.as_ref().err().filter(|error| {
            !matches!(
                error,
                PlatformError::InvalidToken | PlatformError::Waitlisted
            )
        })
    }
}

/// Returns whether `revoked` leaves no token that works. A token the
/// platform no longer accepts counts as revoked.
fn is_token_revoked(revoked: &Result<(), PlatformError>) -> bool {
    matches!(revoked, Ok(()) | Err(PlatformError::InvalidToken))
}

/// Asks the platform to remove the registration `instance_id` names, when
/// there is one, and to revoke `token`. The token is revoked even when the
/// registration could not be removed.
pub(crate) async fn sign_out_on_platform(
    client: &dyn PlatformClient,
    token: &AccessToken,
    instance_id: Option<&str>,
) -> SignOutAnswer {
    let removed = match instance_id {
        Some(instance_id) => client.remove_instance(token, instance_id).await,
        None => Ok(()),
    };
    let revoked = client.revoke_token(token).await;

    SignOutAnswer { removed, revoked }
}

/// Says in plain words what a sign-out did. A token the platform no longer
/// accepts counts as revoked.
pub(crate) fn sign_out_text(result: &Result<(), PlatformError>) -> String {
    match result {
        Err(error) if !is_token_revoked(result) => {
            format!("Signed out on this computer, but the platform did not confirm it: {error}")
        }
        _ => "Signed out.".to_string(),
    }
}

#[cfg(test)]
#[path = "platform_sign_in_test.rs"]
mod tests;

#[cfg(test)]
#[path = "platform_sign_in_support_test.rs"]
pub(crate) mod test_support;
