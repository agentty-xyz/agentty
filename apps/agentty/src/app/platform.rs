//! Sign-in to an Agentty Platform behind the Platform tab: the device
//! sign-in, which `agentty auth login` shares through
//! `app::platform_sign_in`, account checks, and sign-out.
//!
//! Platform requests run in the background and report through
//! [`AppEvent::PlatformUpdated`]; each carries the request it answers, so
//! the result of a cancelled or replaced request is dropped. The access
//! token goes only to the platform.

use std::sync::Arc;

use tokio::task::JoinHandle;

use crate::app::link_copy::LinkCopy;
use crate::app::platform_sign_in::{
    forget_sign_in, load_sign_in, save_sign_in, sign_in_failure_text, sign_in_link,
    sign_in_with_device_code, sign_out_text,
};
use crate::app::{App, AppEvent, spawn};
use crate::infra::browser::BrowserClient;
use crate::infra::platform::{
    AccessToken, DeviceAuthorization, PlatformAccount, PlatformClient, PlatformError, SignIn,
};
use crate::infra::terminal_clipboard::TerminalClipboard;
use crate::presentation::platform::{
    PlatformAccess, PlatformAccountView, PlatformSignInView, PlatformState, PlatformView,
};

/// Longest name a platform accepts for this Agentty, in characters.
const MAX_INSTANCE_NAME_CHARS: usize = 64;
/// Shown after the platform revoked the token or no longer knows it.
const SIGNED_OUT_BY_PLATFORM: &str = "The platform no longer accepts this sign-in, so this \
                                      Agentty signed out. Sign in again to use it.";
/// Confirms a copied sign-in link.
const LINK_COPIED: &str = "Link copied.";
/// Reported when the terminal could not be asked to copy.
const LINK_NOT_COPIED: &str = "Could not copy the link; select it instead.";
/// Warns that a sign-out left the saved sign-in behind.
const SAVED_SIGN_IN_KEPT: &str =
    "The saved sign-in could not be removed, so it returns when Agentty restarts.";

/// Background platform progress delivered to the foreground reducer.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum PlatformUpdate {
    /// The platform issued a sign-in code for the user to approve.
    Authorized {
        /// Sign-in request this answers.
        request_id: u64,
        /// The code and the pages to approve it on.
        authorization: Box<DeviceAuthorization>,
    },
    /// The sign-in ended.
    SignInFinished {
        /// Sign-in request this answers.
        request_id: u64,
        /// The token and login, or why the sign-in ended without one.
        result: Result<SignIn, PlatformError>,
    },
    /// The account check ended.
    Refreshed {
        /// Account request this answers.
        request_id: u64,
        /// The account, or why it could not be read.
        result: Result<PlatformAccount, PlatformError>,
    },
    /// The platform answered the sign-out.
    SignedOut {
        /// Sign-out request this answers.
        request_id: u64,
        /// Whether the platform revoked the token.
        result: Result<(), PlatformError>,
    },
}

/// Platform client, sign-in state, and the token while signed in.
pub(crate) struct Platform {
    browser: Arc<dyn BrowserClient>,
    /// Client for the configured platform, once the launch enabled the tab.
    client: Option<Arc<dyn PlatformClient>>,
    /// Name this Agentty asks to be shown as.
    instance_name: String,
    /// Whether the last sign-out could not remove the saved sign-in, which
    /// then returns on the next launch.
    is_saved_sign_in_kept: bool,
    link_copy: LinkCopy,
    /// Identifies the latest background request.
    request_id: u64,
    /// Running sign-in poll or account check, aborted when a later request
    /// replaces it.
    task: Option<JoinHandle<()>>,
    /// Access token while signed in. It goes only to the platform.
    token: Option<AccessToken>,
    view: PlatformView,
}

impl Platform {
    /// Creates a disabled platform that opens and copies sign-in pages
    /// through `browser` and `clipboard`.
    pub(crate) fn new(
        browser: Arc<dyn BrowserClient>,
        clipboard: Arc<dyn TerminalClipboard>,
    ) -> Self {
        Self {
            browser,
            client: None,
            instance_name: String::new(),
            is_saved_sign_in_kept: false,
            link_copy: LinkCopy::new(clipboard, |request_id, is_copied| {
                AppEvent::PlatformLinkCopied {
                    is_copied,
                    request_id,
                }
            }),
            request_id: 0,
            task: None,
            token: None,
            view: PlatformView::new(String::new()),
        }
    }

    /// Returns whether the launch enabled the tab, as every launch from the
    /// command line does.
    pub(crate) fn is_enabled(&self) -> bool {
        self.client.is_some()
    }

    /// Returns the state projected into the Platform tab.
    pub(crate) fn view(&self) -> &PlatformView {
        &self.view
    }

    /// Stops any running request and returns the identifier the next one
    /// reports under.
    fn next_request(&mut self) -> u64 {
        if let Some(task) = self.task.take() {
            task.abort();
        }
        self.link_copy.forget();
        self.request_id += 1;

        self.request_id
    }

    /// Adds a warning to a sign-out `notice` when the saved sign-in could
    /// not be removed.
    fn with_kept_sign_in_warning(&self, notice: String) -> String {
        if self.is_saved_sign_in_kept {
            return format!("{notice} {SAVED_SIGN_IN_KEPT}");
        }

        notice
    }

    /// Returns the sign-in page shown, while a sign-in waits.
    fn sign_in_link(&self) -> Option<String> {
        match &self.view.state {
            PlatformState::SigningIn(sign_in) => Some(sign_in.link.clone()),
            _ => None,
        }
    }
}

impl Drop for Platform {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

/// Returns the name this Agentty asks a platform to show for it: `Agentty
/// on` and the computer's name, without control characters and cut to the
/// length the platform accepts.
pub fn platform_instance_name(host_name: &str) -> String {
    let host_name: String = host_name
        .chars()
        .filter(|character| !character.is_control())
        .collect();
    let host_name = host_name.trim();
    let name = if host_name.is_empty() {
        "Agentty".to_string()
    } else {
        format!("Agentty on {host_name}")
    };

    name.chars().take(MAX_INSTANCE_NAME_CHARS).collect()
}

impl App {
    /// Offers the Platform tab for the platform at
    /// `platform_url`, reached through `client`, naming this Agentty
    /// `instance_name` there. A sign-in saved for the same platform is
    /// checked right away.
    pub async fn enable_platform(
        &mut self,
        client: Arc<dyn PlatformClient>,
        platform_url: String,
        instance_name: String,
    ) {
        self.platform.client = Some(client);
        self.platform.instance_name = instance_name;
        self.platform.view = PlatformView::new(platform_url);
        self.tabs.enable_platform();
        if let Some(stored) = load_sign_in(
            self.services.db().settings(),
            &self.platform.view.platform_url,
        )
        .await
        {
            self.platform.token = Some(AccessToken::new(stored.access_token));
            self.platform.view.state = PlatformState::SignedIn(PlatformAccountView::checking(None));
            self.refresh_platform();
        }
    }

    /// Runs the Platform tab's `Enter` action: starts or cancels a sign-in,
    /// or checks the account again.
    pub(crate) fn activate_platform(&mut self) {
        match &self.platform.view.state {
            // Signing in again waits until the platform answered the
            // sign-out.
            PlatformState::SigningOut { .. } => {}
            PlatformState::SignedOut { .. } => self.start_platform_sign_in(),
            PlatformState::Requesting | PlatformState::SigningIn(_) => {
                self.platform.next_request();
                self.platform.view.state = PlatformState::SignedOut {
                    notice: Some("Sign-in cancelled.".to_string()),
                };
            }
            PlatformState::SignedIn(account) => match account.access {
                PlatformAccess::Checking => {}
                PlatformAccess::Admitted
                | PlatformAccess::Unavailable { .. }
                | PlatformAccess::Waitlisted => self.refresh_platform(),
            },
        }
    }

    /// Asks the platform for a sign-in code, then polls until the user
    /// approves or denies it in a browser, or it expires.
    fn start_platform_sign_in(&mut self) {
        let Some(client) = self.platform.client.clone() else {
            return;
        };
        let request_id = self.platform.next_request();
        self.platform.view.state = PlatformState::Requesting;
        let instance_name = self.platform.instance_name.clone();
        let event_tx = self.services.event_sender();
        self.platform.task = Some(spawn::spawn_detached(async move {
            let result =
                sign_in_with_device_code(client.as_ref(), &instance_name, |authorization| {
                    let _ = event_tx.send(AppEvent::PlatformUpdated {
                        update: PlatformUpdate::Authorized {
                            request_id,
                            authorization: Box::new(authorization.clone()),
                        },
                    });
                })
                .await;
            let _ = event_tx.send(AppEvent::PlatformUpdated {
                update: PlatformUpdate::SignInFinished { request_id, result },
            });
        }));
    }

    /// Reads the account in the background.
    fn refresh_platform(&mut self) {
        let (Some(client), Some(token)) =
            (self.platform.client.clone(), self.platform.token.clone())
        else {
            return;
        };
        let request_id = self.platform.next_request();
        self.set_platform_access(PlatformAccess::Checking);
        let event_tx = self.services.event_sender();
        self.platform.task = Some(spawn::spawn_detached(async move {
            let result = client.account(&token).await;
            let _ = event_tx.send(AppEvent::PlatformUpdated {
                update: PlatformUpdate::Refreshed { request_id, result },
            });
        }));
    }

    /// Signs out: forgets the token, and asks the platform in the
    /// background to revoke it.
    pub(crate) async fn sign_out_platform(&mut self) {
        let (Some(client), Some(token)) =
            (self.platform.client.clone(), self.platform.token.clone())
        else {
            return;
        };
        let request_id = self.forget_platform_sign_in(None).await;
        self.platform.view.state = PlatformState::SigningOut {
            notice: self
                .platform
                .is_saved_sign_in_kept
                .then(|| SAVED_SIGN_IN_KEPT.to_string()),
        };
        let event_tx = self.services.event_sender();
        spawn::spawn_detached(async move {
            let result = client.revoke_token(&token).await;
            let _ = event_tx.send(AppEvent::PlatformUpdated {
                update: PlatformUpdate::SignedOut { request_id, result },
            });
        });
    }

    /// Opens the sign-in page in this machine's browser while a sign-in
    /// waits.
    pub(crate) fn open_platform_link(&self) {
        if let Some(link) = self.platform.sign_in_link() {
            self.platform.browser.open(&link);
        }
    }

    /// Copies the sign-in page through the terminal while a sign-in waits.
    pub(crate) fn copy_platform_link(&mut self) {
        if let Some(link) = self.platform.sign_in_link() {
            self.set_platform_link_notice(None);
            self.platform
                .link_copy
                .start(link, self.services.event_sender());
        }
    }

    /// Shows whether the sign-in page copy identified by `request_id`
    /// reached a clipboard.
    pub(crate) fn apply_platform_link_copied(&mut self, request_id: u64, is_copied: bool) {
        if let Some(is_copied) = self.platform.link_copy.finish(request_id, is_copied) {
            let notice = if is_copied {
                LINK_COPIED
            } else {
                LINK_NOT_COPIED
            };
            self.set_platform_link_notice(Some(notice.to_string()));
        }
    }

    /// Applies one background platform update, dropping it when a later
    /// request replaced the one it answers.
    pub(crate) async fn apply_platform_update(&mut self, update: PlatformUpdate) {
        match update {
            PlatformUpdate::Authorized {
                request_id,
                authorization,
            } => {
                if request_id == self.platform.request_id {
                    self.platform.view.state = PlatformState::SigningIn(PlatformSignInView {
                        link: sign_in_link(&authorization),
                        notice: None,
                        user_code: authorization.user_code,
                    });
                }
            }
            PlatformUpdate::SignInFinished { request_id, result } => {
                if request_id == self.platform.request_id {
                    self.platform.task = None;
                    self.finish_platform_sign_in(result).await;
                }
            }
            PlatformUpdate::Refreshed { request_id, result } => {
                if request_id == self.platform.request_id {
                    self.apply_platform_refresh(result).await;
                }
            }
            PlatformUpdate::SignedOut { request_id, result } => {
                let is_waiting =
                    matches!(self.platform.view.state, PlatformState::SigningOut { .. });
                if request_id == self.platform.request_id && is_waiting {
                    self.platform.view.state = PlatformState::SignedOut {
                        notice: Some(
                            self.platform
                                .with_kept_sign_in_warning(sign_out_text(&result)),
                        ),
                    };
                }
            }
        }
    }

    /// Saves the token of a finished sign-in and checks the account, or
    /// shows why the sign-in ended without a token.
    async fn finish_platform_sign_in(&mut self, result: Result<SignIn, PlatformError>) {
        let sign_in = match result {
            Ok(sign_in) => sign_in,
            Err(error) => {
                let mut notice = sign_in_failure_text(&error);
                if error == PlatformError::ExpiredToken {
                    notice.push_str(" Press Enter to try again.");
                }
                self.platform.view.state = PlatformState::SignedOut {
                    notice: Some(notice),
                };

                return;
            }
        };
        let saved = save_sign_in(
            self.services.db().settings(),
            &self.platform.view.platform_url,
            &sign_in.access_token,
        )
        .await;
        self.platform.token = Some(sign_in.access_token);
        self.platform.view.state =
            PlatformState::SignedIn(PlatformAccountView::checking(Some(sign_in.login)));
        if saved.is_err() {
            // Checking the account now would hide this until the next check.
            self.set_platform_access(PlatformAccess::Unavailable {
                message: "Could not save the sign-in, so it lasts only until Agentty quits. Press \
                          Enter to use it anyway."
                    .to_string(),
            });

            return;
        }
        self.refresh_platform();
    }

    /// Shows the checked account, or why it could not be read. A token the
    /// platform no longer accepts signs this Agentty out.
    async fn apply_platform_refresh(&mut self, result: Result<PlatformAccount, PlatformError>) {
        let access = match result {
            Ok(checked) => {
                if let PlatformState::SignedIn(account) = &mut self.platform.view.state {
                    account.login = Some(checked.login);
                }

                PlatformAccess::Admitted
            }
            Err(PlatformError::InvalidToken) => {
                self.forget_platform_sign_in(Some(SIGNED_OUT_BY_PLATFORM.to_string()))
                    .await;

                return;
            }
            Err(PlatformError::Waitlisted) => PlatformAccess::Waitlisted,
            Err(error) => PlatformAccess::Unavailable {
                message: error.to_string(),
            },
        };
        self.set_platform_access(access);
    }

    /// Forgets the token and shows `notice`. Returns the request a sign-out
    /// reports under.
    async fn forget_platform_sign_in(&mut self, notice: Option<String>) -> u64 {
        let request_id = self.platform.next_request();
        self.platform.token = None;
        let cleared = forget_sign_in(self.services.db().settings()).await;
        self.platform.is_saved_sign_in_kept = cleared.is_err();
        self.platform.view.state = PlatformState::SignedOut {
            notice: notice.map(|notice| self.platform.with_kept_sign_in_warning(notice)),
        };

        request_id
    }

    /// Replaces what the signed-in account may use.
    fn set_platform_access(&mut self, access: PlatformAccess) {
        if let PlatformState::SignedIn(account) = &mut self.platform.view.state {
            account.access = access;
        }
    }

    /// Replaces the notice shown under a waiting sign-in.
    fn set_platform_link_notice(&mut self, notice: Option<String>) {
        if let PlatformState::SigningIn(sign_in) = &mut self.platform.view.state {
            sign_in.notice = notice;
        }
    }
}

#[cfg(test)]
#[path = "platform_test.rs"]
mod tests;
