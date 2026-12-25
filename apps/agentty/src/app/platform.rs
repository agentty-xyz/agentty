//! Sign-in to an Agentty Platform behind the Platform tab: the device
//! sign-in, which `agentty auth login` shares through
//! `app::platform_sign_in`, account checks, instance registration, and
//! sign-out.
//!
//! Platform requests run in the background and report through
//! [`AppEvent::PlatformUpdated`]; each carries the request it answers, so
//! the result of a cancelled or replaced request is dropped. A registered
//! Agentty hands the platform's relay to remote control. Remote control
//! starts only after an account check the user asked to connect, by signing
//! in, by `Enter`, or by turning keep on on; keep on, saved with the
//! sign-in, also connects the check a launch runs. The access token goes
//! only to the platform, never to the relay.

use std::collections::HashMap;
use std::sync::Arc;

use tokio::task::JoinHandle;

use crate::app::link_copy::LinkCopy;
use crate::app::platform_sign_in::{
    forget_sign_in, load_sign_in, save_sign_in, sign_in_failure_text, sign_in_link,
    sign_in_with_device_code, sign_out_on_platform, sign_out_text,
};
use crate::app::platform_sync::{SyncAccess, SyncAccessSlot, SyncTicket, TaskSettlement};
use crate::app::remote_control::{instance_key, saved_instance_id};
use crate::app::sync_project::{SyncProjectChoices, load_saved_sync_projects};
use crate::app::{App, AppEvent, spawn};
use crate::domain::platform_sync::PlatformTaskChoice;
use crate::infra::browser::BrowserClient;
use crate::infra::db::SettingRepository;
use crate::infra::platform::{
    AccessToken, DeviceAuthorization, PlatformAccount, PlatformClient, PlatformError,
    RemoteControlService, SignIn, SyncError, SyncProjects, SyncQueue, SyncStart,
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
/// Warns that a keep-on change lasts only for this launch.
const KEEP_ON_NOT_SAVED: &str =
    "Could not save keep on, so the change lasts only until Agentty quits.";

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
    /// The account was read and this Agentty registered as far as it may.
    Refreshed {
        /// Account request this answers.
        request_id: u64,
        /// Account login, when the account could be read.
        login: Option<String>,
        /// What this Agentty may use, or why that is unknown.
        result: Result<Access, PlatformError>,
        /// Whether the account answer enables the platform's Sync; `false`
        /// when the account could not be read.
        sync: bool,
    },
    /// The platform answered the sign-out.
    SignedOut {
        /// Sign-out request this answers.
        request_id: u64,
        /// Whether the platform removed the registration and the token.
        result: Result<(), PlatformError>,
    },
    /// The platform listed the account's Sync projects for a picker.
    SyncProjectsListed {
        /// List request this answers.
        request_id: u64,
        /// The projects, or why they could not be listed.
        result: Result<SyncProjects, SyncError>,
        /// Sign-in and account answer the request was sent under.
        ticket: SyncTicket,
    },
    /// The platform returned the Sync project's queue for the queue picker.
    SyncQueueLoaded {
        /// Queue request this answers.
        request_id: u64,
        /// Loaded queue, or why it failed.
        result: Result<SyncQueue, SyncError>,
        /// Sign-in and account answer the request was sent under.
        ticket: SyncTicket,
    },
    /// Explicit claim attempts finished for selected tasks in the queue picker.
    SyncQueueClaimed {
        /// Results for each selected task in queue order.
        outcomes: Vec<(u64, Result<SyncStart, SyncError>)>,
        /// Agentty project owning the sessions to spawn.
        project_id: i64,
        /// Claim batch request this answers.
        request_id: u64,
        /// Sign-in and account answer the request was sent under.
        ticket: SyncTicket,
    },
}

/// What a checked account lets this Agentty use.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Access {
    /// The platform offers no relay.
    NoRelay,
    /// The platform offers a relay, but this Agentty's instance key could
    /// not be loaded or saved, so it did not register.
    KeyUnavailable {
        /// Why the key is unavailable.
        message: String,
    },
    /// Registered as `name`; remote control may use `service`.
    Registered {
        /// Name the platform shows.
        name: String,
        /// The platform's relay and pairing page.
        service: RemoteControlService,
    },
}

/// Platform client, sign-in state, and the token while signed in.
pub(crate) struct Platform {
    browser: Arc<dyn BrowserClient>,
    /// Client for the configured platform, once the launch enabled the tab.
    client: Option<Arc<dyn PlatformClient>>,
    /// Whether the next account check `Enter` asks for connects, because it
    /// is the first check of a sign-in that could not be saved.
    connects_on_next_check: bool,
    /// Name this Agentty asks to be shown as.
    instance_name: String,
    /// Whether the last sign-out could not remove the saved sign-in, which
    /// then returns on the next launch.
    is_saved_sign_in_kept: bool,
    link_copy: LinkCopy,
    /// Identifies the latest background request.
    request_id: u64,
    /// Whether remote control starts once the running account check
    /// confirms the registration.
    starts_remote_control_after_check: bool,
    /// The platform's Sync as this launch sees it.
    sync: SyncState,
    /// Shared snapshot published to session workers whenever Sync access
    /// changes.
    sync_access: SyncAccessSlot,
    /// Running sign-in poll or account check, aborted when a later request
    /// replaces it.
    task: Option<JoinHandle<()>>,
    /// Access token while signed in. It goes only to the platform.
    token: Option<AccessToken>,
    view: PlatformView,
}

impl Platform {
    /// Creates a disabled platform that opens and copies sign-in pages
    /// through `browser` and `clipboard`, publishing active Sync access to
    /// `sync_access`.
    pub(crate) fn new(
        browser: Arc<dyn BrowserClient>,
        clipboard: Arc<dyn TerminalClipboard>,
        sync_access: SyncAccessSlot,
    ) -> Self {
        Self {
            browser,
            client: None,
            connects_on_next_check: false,
            instance_name: String::new(),
            is_saved_sign_in_kept: false,
            link_copy: LinkCopy::new(clipboard, |request_id, is_copied| {
                AppEvent::PlatformLinkCopied {
                    is_copied,
                    request_id,
                }
            }),
            request_id: 0,
            starts_remote_control_after_check: false,
            sync: SyncState::default(),
            sync_access,
            task: None,
            token: None,
            view: PlatformView::new(String::new()),
        }
    }

    /// Publishes the current `sync_access()` state to background session
    /// workers.
    pub(crate) fn publish_sync_access(&self) {
        let next = self.sync_access();
        *self
            .sync_access
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = next;
    }

    /// Returns what a Sync request needs while the latest account answer
    /// enables the platform's Sync: the client, the token, and the
    /// platform's address.
    pub(crate) fn sync_access(&self) -> Option<SyncAccess> {
        self.signed_in_access().filter(|_| self.sync.is_on)
    }

    /// Returns the client, token, and platform address of the current
    /// sign-in, whether or not its latest account answer enables Sync, for
    /// matching an answer to the sign-in it was sent under.
    pub(crate) fn signed_in_access(&self) -> Option<SyncAccess> {
        let (Some(client), Some(token)) = (&self.client, &self.token) else {
            return None;
        };

        Some(SyncAccess {
            client: Arc::clone(client),
            platform_url: self.view.platform_url.clone(),
            ticket: SyncTicket {
                account_answer: self.sync.account_answers,
                sign_in: self.sync.sign_ins,
            },
            token: token.clone(),
        })
    }

    /// Treats the platform's Sync as off until the next account answer, as
    /// a `sync_disabled` answer to a request sent under `ticket` asks. An
    /// answer to a request sent before the latest account answer changes
    /// nothing.
    pub(crate) fn disable_sync(&mut self, ticket: SyncTicket) {
        if ticket.account_answer != self.sync.account_answers {
            return;
        }
        self.sync.is_on = false;
        self.view.set_sync(false);
        self.publish_sync_access();
    }

    /// Returns the Sync project each project names.
    pub(crate) fn sync_projects(&self) -> &SyncProjectChoices {
        &self.sync.projects
    }

    /// Returns the Sync project each project names, to change it.
    pub(crate) fn sync_projects_mut(&mut self) -> &mut SyncProjectChoices {
        &mut self.sync.projects
    }

    /// Returns the choice the session `session_id` offers about its platform
    /// task. The one of an ended session follows from the refusal it shows, so
    /// it goes with that refusal.
    pub(crate) fn task_choice(&self, session_id: &str) -> Option<PlatformTaskChoice> {
        if self
            .task_settlement(session_id)
            .is_some_and(|settlement| !settlement.changed_answers().is_empty())
        {
            return Some(PlatformTaskChoice::ChangedDecision);
        }

        self.sync.choices.get(session_id).copied()
    }

    /// Replaces the choice the session `session_id` offers.
    pub(crate) fn set_task_choice(&mut self, session_id: &str, choice: Option<PlatformTaskChoice>) {
        match choice {
            Some(choice) => {
                self.sync.choices.insert(session_id.to_string(), choice);
            }
            None => {
                self.sync.choices.remove(session_id);
            }
        }
    }

    /// Returns how the settlement of the ended session `session_id` stands,
    /// once it was sent.
    pub(crate) fn task_settlement(&self, session_id: &str) -> Option<&TaskSettlement> {
        self.sync.settlements.get(session_id)
    }

    /// Records how the settlement of the ended session `session_id` stands.
    pub(crate) fn set_task_settlement(&mut self, session_id: &str, settlement: TaskSettlement) {
        self.sync
            .settlements
            .insert(session_id.to_string(), settlement);
    }

    /// Forgets and returns how the settlement of `session_id` stood.
    pub(crate) fn end_task_settlement(&mut self, session_id: &str) -> Option<TaskSettlement> {
        self.sync.settlements.remove(session_id)
    }

    /// Forgets and returns how every settlement stood, by session.
    pub(crate) fn take_task_settlements(&mut self) -> HashMap<String, TaskSettlement> {
        std::mem::take(&mut self.sync.settlements)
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

    /// Returns the name this Agentty asks to be shown as.
    pub(crate) fn instance_name(&self) -> &str {
        &self.instance_name
    }

    /// Stops any running request and returns the identifier the next one
    /// reports under.
    fn next_request(&mut self) -> u64 {
        if let Some(task) = self.task.take() {
            task.abort();
        }
        self.link_copy.forget();
        self.connects_on_next_check = false;
        self.starts_remote_control_after_check = false;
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

/// The platform's Sync as this launch sees it.
#[derive(Default)]
struct SyncState {
    /// Account answers applied, so an older request's `sync_disabled`
    /// cannot undo a newer answer.
    account_answers: u64,
    /// Choices offered in the sessions whose platform task holds them
    /// back, by session.
    choices: HashMap<String, PlatformTaskChoice>,
    /// Whether the latest account answer enables the platform's Sync, until
    /// a Sync answer says the platform no longer does.
    is_on: bool,
    /// The Sync project each project names.
    projects: SyncProjectChoices,
    /// How the finish or release of each ended session's task stands, by
    /// session, from when it is sent until Sync accepts it.
    settlements: HashMap<String, TaskSettlement>,
    /// Sign-ins ended, so an answer to a request of an ended sign-in never
    /// stores its claim.
    sign_ins: u64,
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
    /// checked right away, and with keep on, remote control starts once the
    /// check confirms the registration.
    pub async fn enable_platform(
        &mut self,
        client: Arc<dyn PlatformClient>,
        platform_url: String,
        instance_name: String,
    ) {
        self.platform.client = Some(client);
        self.platform.instance_name = instance_name;
        self.platform.view = PlatformView::new(platform_url);
        self.platform.publish_sync_access();
        self.tabs.enable_platform();
        self.platform.sync.projects = load_saved_sync_projects(self.services.db()).await;
        // The tab lists paired devices before remote control starts.
        self.refresh_remote_devices().await;
        if let Some(stored) = load_sign_in(
            self.services.db().settings(),
            &self.platform.view.platform_url,
        )
        .await
        {
            self.platform.token = Some(AccessToken::new(stored.access_token));
            self.platform.publish_sync_access();
            self.platform.view.state = PlatformState::SignedIn(PlatformAccountView {
                keep_on: stored.keep_on,
                ..PlatformAccountView::checking(None)
            });
            self.refresh_platform(stored.keep_on);
        }
    }

    /// Runs the Platform tab's `Enter` action: starts or cancels a sign-in,
    /// starts or stops remote control through the platform's relay for this
    /// launch, or checks the account again, which connects with keep on.
    pub(crate) async fn activate_platform(&mut self) {
        match &self.platform.view.state {
            // Signing in again waits until the old registration is removed.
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
                PlatformAccess::Registered { .. } if self.remote_control.view().relay.is_some() => {
                    self.stop_remote_control().await;
                }
                // Checks the sign-in and the registration first, so a token
                // revoked meanwhile signs out instead of dialling the relay.
                PlatformAccess::Registered { .. } => self.refresh_platform(true),
                PlatformAccess::NoRelay
                | PlatformAccess::Unavailable { .. }
                | PlatformAccess::Waitlisted => {
                    let starts_remote_control =
                        account.keep_on || self.platform.connects_on_next_check;
                    self.refresh_platform(starts_remote_control);
                }
            },
        }
    }

    /// Runs the Platform tab's keep-on toggle while signed in and not
    /// checking: saves whether remote control through the platform starts
    /// whenever Agentty starts. Turning it on while registered with remote
    /// control off also connects now, after an account check; turning it
    /// off leaves running remote control alone.
    pub(crate) async fn toggle_platform_keep_on(&mut self) {
        let platform = &mut self.platform;
        let (PlatformState::SignedIn(account), Some(token)) =
            (&mut platform.view.state, platform.token.as_ref())
        else {
            return;
        };
        if !account.offers_keep_on() {
            return;
        }
        account.keep_on = !account.keep_on;
        let saved = save_sign_in(
            self.services.db().settings(),
            &platform.view.platform_url,
            token,
            account.keep_on,
        )
        .await;
        account.keep_on_notice = saved.is_err().then(|| KEEP_ON_NOT_SAVED.to_string());
        let connects = account.keep_on
            && matches!(account.access, PlatformAccess::Registered { .. })
            && self.remote_control.view().relay.is_none();
        if connects {
            self.refresh_platform(true);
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

    /// Reads the account in the background and registers this Agentty
    /// when the platform offers a relay. With `starts_remote_control`,
    /// remote control starts once the check confirms the registration.
    fn refresh_platform(&mut self, starts_remote_control: bool) {
        let (Some(client), Some(token)) =
            (self.platform.client.clone(), self.platform.token.clone())
        else {
            return;
        };
        let request_id = self.platform.next_request();
        self.set_platform_access(PlatformAccess::Checking);
        self.platform.starts_remote_control_after_check = starts_remote_control;
        let instance_name = self.platform.instance_name.clone();
        let repositories = self.services.db().clone();
        let event_tx = self.services.event_sender();
        // Kept, so a sign-out or a later check stops it before it registers.
        self.platform.task = Some(spawn::spawn_detached(async move {
            let (account, result) = check_account(
                client.as_ref(),
                &token,
                instance_name,
                repositories.settings(),
            )
            .await;
            let _ = event_tx.send(AppEvent::PlatformUpdated {
                update: PlatformUpdate::Refreshed {
                    request_id,
                    login: account.as_ref().map(|account| account.login.clone()),
                    result,
                    sync: account.is_some_and(|account| account.sync),
                },
            });
        }));
    }

    /// Signs out: forgets the token, stops the platform's relay, and asks
    /// the platform in the background to remove the registration and
    /// revoke the token.
    pub(crate) async fn sign_out_platform(&mut self) {
        let (Some(client), Some(token)) =
            (self.platform.client.clone(), self.platform.token.clone())
        else {
            return;
        };
        // A running account check could register this Agentty again after
        // the removal below, so it stops first.
        let previous = self.platform.task.take();
        if let Some(previous) = &previous {
            previous.abort();
        }
        let request_id = self.forget_platform_sign_in(None).await;
        self.platform.view.state = PlatformState::SigningOut {
            notice: self
                .platform
                .is_saved_sign_in_kept
                .then(|| SAVED_SIGN_IN_KEPT.to_string()),
        };
        let repositories = self.services.db().clone();
        let event_tx = self.services.event_sender();
        spawn::spawn_detached(async move {
            if let Some(previous) = previous {
                let _ = previous.await;
            }
            // Only an Agentty that saved an instance key can have registered
            // an instance, and the key is read once the check that creates it
            // has stopped.
            let instance_id = saved_instance_id(repositories.settings()).await;
            let answer =
                sign_out_on_platform(client.as_ref(), &token, instance_id.as_deref()).await;
            let _ = event_tx.send(AppEvent::PlatformUpdated {
                update: PlatformUpdate::SignedOut {
                    request_id,
                    result: answer.into_result(),
                },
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
            PlatformUpdate::Refreshed {
                request_id,
                login,
                result,
                sync,
            } => {
                if request_id == self.platform.request_id {
                    self.apply_platform_sync(sync).await;
                    self.apply_platform_refresh(login, result).await;
                }
            }
            PlatformUpdate::SyncProjectsListed {
                request_id,
                result,
                ticket,
            } => self.apply_sync_projects_listed(request_id, ticket, result),
            PlatformUpdate::SyncQueueLoaded {
                request_id,
                result,
                ticket,
            } => self.apply_sync_queue_loaded(request_id, ticket, result),
            PlatformUpdate::SyncQueueClaimed {
                outcomes,
                project_id,
                request_id,
                ticket,
            } => {
                self.apply_sync_queue_claimed(request_id, project_id, ticket, outcomes)
                    .await;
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

    /// Saves the token of a finished sign-in with keep on off and checks
    /// the account, whose answer then starts remote control; or shows why
    /// the sign-in ended without a token.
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
            false,
        )
        .await;
        self.platform.token = Some(sign_in.access_token);
        self.platform.publish_sync_access();
        self.platform.view.state =
            PlatformState::SignedIn(PlatformAccountView::checking(Some(sign_in.login)));
        if saved.is_err() {
            // Checking the account now would hide this until the next check.
            self.set_platform_access(PlatformAccess::Unavailable {
                message: "Could not save the sign-in, so it lasts only until Agentty quits. Press \
                          Enter to use it anyway."
                    .to_string(),
            });
            // The `Enter` that uses it anyway runs the sign-in's check.
            self.platform.connects_on_next_check = true;

            return;
        }
        // Only `Enter` starts a sign-in, so it ends connected.
        self.refresh_platform(true);
    }

    /// Shows the checked account, hands its relay, if any, to remote
    /// control, and starts remote control when the check was to connect,
    /// this Agentty is registered, and remote control is off.
    async fn apply_platform_refresh(
        &mut self,
        login: Option<String>,
        result: Result<Access, PlatformError>,
    ) {
        if let (Some(login), PlatformState::SignedIn(account)) =
            (login, &mut self.platform.view.state)
        {
            account.login = Some(login);
        }
        let (access, relay) = match result {
            Ok(Access::NoRelay) => (PlatformAccess::NoRelay, None),
            Ok(Access::KeyUnavailable { message }) => {
                (PlatformAccess::Unavailable { message }, None)
            }
            Ok(Access::Registered { name, service }) => {
                (PlatformAccess::Registered { name }, Some(service))
            }
            Err(PlatformError::InvalidToken) => {
                self.forget_platform_sign_in(Some(SIGNED_OUT_BY_PLATFORM.to_string()))
                    .await;

                return;
            }
            Err(PlatformError::Waitlisted) => (PlatformAccess::Waitlisted, None),
            Err(error) => (
                PlatformAccess::Unavailable {
                    message: error.to_string(),
                },
                None,
            ),
        };
        let starts_remote_control =
            std::mem::take(&mut self.platform.starts_remote_control_after_check);
        let is_registered = relay.is_some();
        self.set_platform_access(access);
        self.set_platform_relay(relay).await;
        let is_running = self.remote_control.view().relay.is_some();
        if starts_remote_control && is_registered && !is_running {
            self.start_remote_control().await;
        }
    }

    /// Applies whether the latest account answer enables the platform's
    /// Sync, and once it does, settles the tasks of sessions that ended
    /// while it did not, and those whose settlement was refused, again.
    async fn apply_platform_sync(&mut self, sync: bool) {
        for settlement in self.platform.sync.settlements.values_mut() {
            if matches!(settlement, TaskSettlement::Refused { .. }) {
                *settlement = TaskSettlement::Due;
            }
        }
        self.platform.sync.account_answers += 1;
        self.platform.sync.is_on = sync;
        self.platform.view.set_sync(sync);
        self.platform.publish_sync_access();
        if sync {
            self.settle_platform_tasks().await;
        }
    }

    /// Forgets the token, keep on, and every Sync claim this platform
    /// issued here, stops remote control through the platform, and shows
    /// `notice`. Returns the request a sign-out reports under.
    ///
    /// The claims are forgotten without a request, since the token they
    /// would be sent with is gone; the platform then reads their tasks as
    /// stale. A start request still on its way stores no claim when it is
    /// answered: its session starts without a task.
    async fn forget_platform_sign_in(&mut self, notice: Option<String>) -> u64 {
        let request_id = self.platform.next_request();
        self.platform.token = None;
        self.platform.sync.is_on = false;
        self.platform.sync.sign_ins += 1;
        self.platform.sync.projects.clear_stale();
        self.forget_task_settlements();
        self.platform.publish_sync_access();
        let cleared = forget_sign_in(
            self.services.db().settings(),
            self.services.db().platform_tasks(),
            &self.platform.view.platform_url,
        )
        .await;
        self.platform.is_saved_sign_in_kept = cleared.is_err();
        self.platform.view.state = PlatformState::SignedOut {
            notice: notice.map(|notice| self.platform.with_kept_sign_in_warning(notice)),
        };
        self.set_platform_relay(None).await;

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

/// Reads the account behind `token` and, when the platform offers a relay,
/// registers this Agentty as `name` under the instance key in `settings`,
/// which is created only then. Returns the account when it could be read.
pub(crate) async fn check_account(
    client: &dyn PlatformClient,
    token: &AccessToken,
    name: String,
    settings: &dyn SettingRepository,
) -> (Option<PlatformAccount>, Result<Access, PlatformError>) {
    let account = match client.account(token).await {
        Ok(account) => account,
        Err(error) => return (None, Err(error)),
    };
    let result = match account.remote_control.clone() {
        None => Ok(Access::NoRelay),
        Some(service) => match instance_key(settings).await {
            Ok(instance_key) => client
                .register_instance(token, &instance_key.public().fingerprint(), &name)
                .await
                .map(|registered| Access::Registered {
                    name: registered.name,
                    service,
                }),
            Err(message) => Ok(Access::KeyUnavailable { message }),
        },
    };

    (Some(account), result)
}

#[cfg(test)]
#[path = "platform_test.rs"]
mod tests;
