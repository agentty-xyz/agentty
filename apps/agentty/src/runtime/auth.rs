//! `agentty auth login` and `agentty auth logout`: the platform's device
//! sign-in and sign-out without the terminal UI.
//!
//! The login runs the same sign-in as the Platform tab, through
//! [`crate::app::platform_sign_in`]: it prints the sign-in page and code
//! instead of drawing them, waits for approval with the same polling and
//! lifetime, and saves the token where the tab keeps its own, so the
//! terminal UI is signed in afterwards. The logout runs the tab's sign-out
//! the same way: it forgets the saved sign-in and asks the platform to
//! revoke the token. Neither ever prints the token.

use std::io::Write;

use crate::app::AppError;
use crate::app::platform_sign_in::{
    StoredSignIn, forget_sign_in, is_token_revoked, load_sign_in, save_sign_in,
    sign_in_failure_text, sign_in_link, sign_in_with_device_code, sign_out_text,
};
use crate::infra::browser::BrowserClient;
use crate::infra::db::{AppRepositories, SettingRepository};
use crate::infra::platform::{AccessToken, PlatformClient, PlatformError};

/// Exit code of a sign-in the user denied in the browser.
pub const EXIT_DENIED: u8 = 3;
/// Exit code of a sign-in whose code expired before it was approved.
pub const EXIT_EXPIRED: u8 = 4;
/// Exit code of a sign-out that removed the sign-in from this computer
/// while the platform did not confirm revoking the token.
pub const EXIT_UNCONFIRMED: u8 = 3;

/// Said when the platform did not revoke a token that was forgotten here.
const TOKEN_MAY_STAY_VALID: &str =
    "The token may stay valid on the platform until you revoke it from your account page there.";

/// What one `agentty auth login` was asked to do.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LoginRequest<'request> {
    /// Name this Agentty asks the platform to show for it.
    pub client_name: &'request str,
    /// Signs in again even when a saved sign-in is still accepted.
    pub force: bool,
    /// Opens the sign-in page in this computer's browser.
    pub open_browser: bool,
    /// Platform the sign-in is for, as the terminal UI knows it.
    pub platform_url: &'request str,
}

/// Signs in to the platform through its device authorization, and saves the
/// sign-in for the terminal UI. Progress goes to `out`, and the reasons a
/// sign-in did not complete to `err`.
///
/// A saved sign-in the platform still accepts ends the command at once with
/// success, unless the request forces a new one. A sign-in the platform no
/// longer accepts is replaced. A forced sign-in revokes the one it
/// replaces, as far as the platform answers.
///
/// Returns the exit code: `0` when this computer is signed in, including an
/// account on the waitlist, [`EXIT_DENIED`] when the sign-in was denied, and
/// [`EXIT_EXPIRED`] when its code expired.
///
/// # Errors
/// Returns an error when the sign-in could not start or ended without a
/// token for another reason, when a saved sign-in could not be checked, or
/// when the new token could not be saved, which revokes it as far as the
/// platform answers.
pub async fn login(
    request: LoginRequest<'_>,
    client: &dyn PlatformClient,
    browser: &dyn BrowserClient,
    settings: &dyn SettingRepository,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<u8, AppError> {
    let platform_url = request.platform_url;
    let saved = load_sign_in(settings, platform_url).await;
    if let Some(saved) = saved.as_ref().filter(|_| !request.force)
        && is_still_signed_in(client, saved, platform_url, out).await?
    {
        return Ok(0);
    }
    let sign_in = sign_in_with_device_code(client, request.client_name, |authorization| {
        let link = sign_in_link(authorization);
        let minutes = authorization.expires_in.as_secs().div_ceil(60);
        let _ = writeln!(
            out,
            "To sign in to {platform_url}, open this page and approve the code {}:\n\n  \
             {link}\n\nWaiting for your approval; the code expires in {minutes} minutes. Press \
             Ctrl+C to cancel.",
            authorization.user_code
        );
        if request.open_browser {
            browser.open(&link);
        }
    })
    .await;
    let sign_in = match sign_in {
        Ok(sign_in) => sign_in,
        Err(error) => return end_without_token(&error, err),
    };
    if save_sign_in(settings, platform_url, &sign_in.access_token)
        .await
        .is_err()
    {
        // A token nothing remembers would stay valid on the platform.
        let _ = client.revoke_token(&sign_in.access_token).await;

        return Err(AppError::Workflow(
            "Could not save the sign-in, so this computer is not signed in.".to_string(),
        ));
    }
    if let Some(replaced) =
        saved.filter(|replaced| replaced.access_token != sign_in.access_token.expose())
    {
        let _ = client
            .revoke_token(&AccessToken::new(replaced.access_token))
            .await;
    }
    let standing = match client.account(&sign_in.access_token).await {
        Ok(_) => ".".to_string(),
        Err(PlatformError::Waitlisted) => {
            ", but the account is on the platform's waitlist and has no access yet.".to_string()
        }
        Err(error) => format!(". Could not check the account: {error}"),
    };
    let _ = writeln!(
        out,
        "Signed in to {platform_url} as {}{standing}",
        sign_in.login
    );

    Ok(0)
}

/// Signs out of the platform at `platform_url`, as the Platform tab does:
/// forgets the saved sign-in, then asks the platform to revoke the token.
/// The sign-in is forgotten first, so a platform that cannot be reached or
/// refuses leaves this computer signed out all the same. Progress goes to
/// `out`, and what the platform did not confirm to `err`.
///
/// No saved sign-in for the platform ends the command at once with
/// success.
///
/// Returns the exit code: `0` when this computer is signed out, including
/// when it was not signed in, and [`EXIT_UNCONFIRMED`] when it is signed out
/// but the platform did not confirm revoking the token, which may stay valid
/// until it is revoked from the account page.
///
/// # Errors
/// Returns an error when the saved sign-in could not be removed from this
/// computer. The platform is still asked to revoke the token.
pub async fn logout(
    platform_url: &str,
    client: &dyn PlatformClient,
    repositories: &AppRepositories,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<u8, AppError> {
    let settings = repositories.settings();
    let Some(saved) = load_sign_in(settings, platform_url).await else {
        let _ = writeln!(out, "Not signed in to {platform_url}.");

        return Ok(0);
    };
    let token = AccessToken::new(saved.access_token);
    let forgotten = forget_sign_in(settings, repositories.platform_tasks(), platform_url).await;
    let revoked = client.revoke_token(&token).await;
    if forgotten.is_err() {
        return Err(AppError::Workflow(format!(
            "Could not remove the saved sign-in for {platform_url}, so this computer is still \
             signed in. {}",
            revocation_text(&revoked)
        )));
    }

    Ok(report_sign_out(&revoked, out, err))
}

/// Says what the platform did with the token, as an addition to a failure
/// on this computer.
fn revocation_text(revoked: &Result<(), PlatformError>) -> String {
    if is_token_revoked(revoked) {
        "The platform revoked the token, so it no longer works.".to_string()
    } else {
        format!("The platform did not revoke the token. {TOKEN_MAY_STAY_VALID}")
    }
}

/// Reports whether the platform `revoked` the token of a sign-out and
/// returns the exit code that says so. A token that may stay valid is
/// reported on `err`.
fn report_sign_out(
    revoked: &Result<(), PlatformError>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> u8 {
    let text = sign_out_text(revoked);
    if is_token_revoked(revoked) {
        let _ = writeln!(out, "{text}");

        return 0;
    }
    let _ = writeln!(err, "{text}\n{TOKEN_MAY_STAY_VALID}");

    EXIT_UNCONFIRMED
}

/// Says that a saved sign-in is still in use and returns `true` when the
/// platform accepts it. Returns `false` when the platform no longer accepts
/// it, which a new sign-in replaces.
///
/// # Errors
/// Returns an error when the platform could not say whether it accepts it.
async fn is_still_signed_in(
    client: &dyn PlatformClient,
    saved: &StoredSignIn,
    platform_url: &str,
    out: &mut dyn Write,
) -> Result<bool, AppError> {
    let token = AccessToken::new(saved.access_token.clone());
    let standing = match client.account(&token).await {
        Ok(account) => format!(" as {}.", account.login),
        Err(PlatformError::InvalidToken) => {
            let _ = writeln!(
                out,
                "The sign-in saved for {platform_url} is no longer accepted, so Agentty signs in \
                 again."
            );

            return Ok(false);
        }
        Err(PlatformError::Waitlisted) => {
            ", but the account is on the platform's waitlist and has no access yet.".to_string()
        }
        Err(error) => {
            return Err(AppError::Workflow(format!(
                "A sign-in is saved for {platform_url}, but the platform could not confirm that \
                 it is still accepted: {error} Try again, or use --force to sign in again."
            )));
        }
    };
    let _ = writeln!(
        out,
        "Already signed in to {platform_url}{standing}\nUse --force to sign in again."
    );

    Ok(true)
}

/// Reports why the sign-in ended without a token and returns the exit code
/// that says so, or the error of a failure with no code of its own.
fn end_without_token(error: &PlatformError, err: &mut dyn Write) -> Result<u8, AppError> {
    let text = sign_in_failure_text(error);
    let (code, advice) = match error {
        PlatformError::AccessDenied => (EXIT_DENIED, ""),
        PlatformError::ExpiredToken => (EXIT_EXPIRED, " Run `agentty auth login` again."),
        _ => return Err(AppError::Workflow(text)),
    };
    let _ = writeln!(err, "{text}{advice}");

    Ok(code)
}

#[cfg(test)]
#[path = "auth_test.rs"]
mod tests;
