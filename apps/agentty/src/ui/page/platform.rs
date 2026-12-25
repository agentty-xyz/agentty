//! Platform tab page showing the sign-in, the account, and Sync.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Padding, Paragraph, Wrap};
use unicode_width::UnicodeWidthStr;

use crate::presentation::help_action::platform_tab_actions;
use crate::presentation::platform::{
    PlatformAccess, PlatformAccountView, PlatformState, PlatformTabView, SyncProjectRow,
};
use crate::ui::style::palette;
use crate::ui::{Page, layout, style};

/// Separates the key hints on one row.
const HINT_SEPARATOR: &str = " | ";

/// Width of the left-hand field labels.
const LABEL_WIDTH: usize = 8;

/// Explains what signing in gives, while signed out.
const SIGN_IN_PITCH: &str = "Sign in to use the platform's Sync, a shared record of the work your \
                             sessions do: once you choose a Sync project for a project here, each \
                             new session records its first message there as a task, so two \
                             sessions do not start the same work. Sessions of a project without \
                             one start no task.";

/// Sync state while the account answer enables it.
const SYNC_ON: &str = "On";

/// Title of the Platform tab, which names no project, since the account is
/// the same for all of them.
const TITLE: &str = "Agentty Platform";

/// Renders the Platform tab.
pub struct PlatformPage<'a> {
    view: PlatformTabView<'a>,
}

impl<'a> PlatformPage<'a> {
    /// Creates the page for one frame.
    pub(crate) fn new(view: PlatformTabView<'a>) -> Self {
        Self { view }
    }

    /// Returns the render lines for text `width` columns wide.
    fn lines(&self, width: usize) -> Vec<Line<'static>> {
        let platform = self.view.platform;
        let mut lines = vec![field_line(
            "Address",
            &platform.platform_url,
            palette::text(),
        )];
        match &platform.state {
            PlatformState::SignedOut { notice } => {
                lines.push(field_line("Account", "Signed out", palette::text_muted()));
                lines.push(Line::from(""));
                lines.push(muted_line(SIGN_IN_PITCH));
                if let Some(notice) = notice {
                    lines.push(Line::from(""));
                    lines.push(colored_line(notice, palette::text()));
                }
            }
            PlatformState::SigningOut { notice } => {
                lines.push(field_line("Account", "Signing out...", palette::warning()));
                if let Some(notice) = notice {
                    lines.push(Line::from(""));
                    lines.push(colored_line(notice, palette::warning()));
                }
            }
            PlatformState::Requesting => {
                lines.push(field_line("Account", "Signing in...", palette::warning()));
            }
            PlatformState::SigningIn(sign_in) => {
                lines.push(field_line(
                    "Account",
                    "Waiting for approval",
                    palette::warning(),
                ));
                lines.push(field_line("Code", &sign_in.user_code, palette::warning()));
                lines.push(field_line("Open", &sign_in.link, palette::text()));
                lines.push(Line::from(""));
                lines.push(muted_line(
                    "Open the page in a browser, sign in, and approve this Agentty if the page \
                     shows the same code.",
                ));
                if let Some(notice) = &sign_in.notice {
                    lines.push(colored_line(notice, palette::success()));
                }
            }
            PlatformState::SignedIn(account) => {
                lines.extend(self.account_lines(account));
            }
        }

        lines.push(Line::from(""));
        lines.extend(hint_lines(&self.hints(), width));

        lines
    }

    /// Returns the signed-in account, its Sync, and, unless the platform
    /// admits it, where its check stands.
    fn account_lines(&self, account: &PlatformAccountView) -> Vec<Line<'static>> {
        let login = account.login.as_deref().unwrap_or("Signed in");
        let mut lines = vec![field_line("Account", login, palette::text())];
        lines.push(sync_line(account));
        if account.sync {
            lines.extend(sync_project_lines(self.view.sync_project));
        }
        match &account.access {
            PlatformAccess::Admitted => {}
            PlatformAccess::Checking => {
                lines.push(Line::from(""));
                lines.push(colored_line("Checking the account...", palette::warning()));
            }
            PlatformAccess::Unavailable { message } => {
                lines.push(Line::from(""));
                lines.push(colored_line(message, palette::danger()));
                lines.push(Line::from(""));
                lines.push(muted_line("Press Enter to try again."));
            }
            PlatformAccess::Waitlisted => {
                lines.push(Line::from(""));
                lines.push(colored_line(
                    "This account is on the platform's waitlist and has no access yet. Press \
                     Enter to check again.",
                    palette::warning(),
                ));
            }
        }

        lines
    }

    /// Returns the key hints that apply to the current state.
    fn hints(&self) -> Vec<String> {
        platform_tab_actions(self.view)
            .iter()
            .map(|action| format!("{}: {}", action.key, action.footer_label))
            .collect()
    }
}

impl Page for PlatformPage<'_> {
    /// Renders the platform state in one bordered section that fills the
    /// tab page.
    fn render(&mut self, frame: &mut Frame, area: Rect) {
        let main_area = layout::tab_page_area(area);
        let block = Block::default()
            .borders(Borders::ALL)
            .title(TITLE)
            .border_style(style::border_style())
            .padding(Padding::horizontal(1));
        let content_area = block.inner(main_area);
        let lines = self.lines(usize::from(content_area.width));

        frame.render_widget(block, main_area);
        frame.render_widget(
            Paragraph::new(lines).wrap(Wrap { trim: true }),
            content_area,
        );
    }
}

/// Returns whether the platform's Sync is on for the account, which records
/// the first message of every new session there.
fn sync_line(account: &PlatformAccountView) -> Line<'static> {
    if account.sync {
        return field_line("Sync", SYNC_ON, palette::success());
    }

    field_line("Sync", "Off", palette::text_muted())
}

/// Returns the Sync project row of the active project and what it means:
/// a project without one starts no task, and one whose chosen project the
/// platform answered as unavailable says so.
fn sync_project_lines(row: SyncProjectRow<'_>) -> Vec<Line<'static>> {
    let (value, color, hint) = match (row.key, row.is_stale) {
        (None, _) => (
            "None".to_string(),
            palette::text_muted(),
            format!(
                "Sessions of {} start no task on the platform. Press p to choose its Sync project.",
                row.project_name
            ),
        ),
        (Some(key), false) => (
            key.to_string(),
            palette::text(),
            format!(
                "Sessions of {} record their work in this Sync project. Press p to change it.",
                row.project_name
            ),
        ),
        (Some(key), true) => (
            format!("{key} (unavailable)"),
            palette::warning(),
            format!(
                "The platform has no such project for this account, so sessions of {} start no \
                 task. Press p to choose another Sync project.",
                row.project_name
            ),
        ),
    };

    vec![field_line("Project", &value, color), muted_line(&hint)]
}

/// Builds one `label  value` row with the value in `color`.
fn field_line(label: &str, value: &str, color: Color) -> Line<'static> {
    Line::from(vec![
        Span::styled(
            format!("{label:<LABEL_WIDTH$}"),
            Style::default().fg(palette::text_muted()),
        ),
        Span::styled(
            value.to_string(),
            Style::default().fg(color).add_modifier(Modifier::BOLD),
        ),
    ])
}

/// Builds the key `hints` as muted rows of at most `width` columns that
/// break only between hints, so no hint splits across rows.
fn hint_lines(hints: &[String], width: usize) -> Vec<Line<'static>> {
    let mut rows: Vec<String> = Vec::new();
    for hint in hints {
        match rows.last_mut() {
            Some(row) if row.width() + HINT_SEPARATOR.len() + hint.width() <= width => {
                row.push_str(HINT_SEPARATOR);
                row.push_str(hint);
            }
            _ => rows.push(hint.clone()),
        }
    }

    rows.iter().map(|row| muted_line(row)).collect()
}

/// Builds one muted explanatory row.
fn muted_line(text: &str) -> Line<'static> {
    colored_line(text, palette::text_muted())
}

/// Builds one row of `text` in `color`.
fn colored_line(text: &str, color: Color) -> Line<'static> {
    Line::from(Span::styled(text.to_string(), Style::default().fg(color)))
}

#[cfg(test)]
#[path = "platform_test.rs"]
mod tests;
