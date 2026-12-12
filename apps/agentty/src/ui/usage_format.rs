//! Usage display formatting: money and token figures, honesty states, the
//! per-session usage panel's cells, summary, and notes, and the figures of
//! the live usage readout.
//!
//! Each figure is a [`UsageFigure`] that records how exact it is, so every
//! surface renders the same states its own way. The panel writes a lower
//! bound with `≥`, a charge that is an upper bound with `≤`, one that is
//! both with `~`, the API equivalent of plan-billed usage with `≈`, a figure
//! no request reported as `?`, a cost without a price as `unknown`, and a
//! detail the backend did not record as `—`. Each state that appears gets
//! one note naming its cause. API equivalents are never summed into a
//! charged estimate. An `other` row gets a quiet note that earlier versions
//! recorded more kinds of utility work there.

use std::collections::HashMap;

use ag_contracts::{CostBasis, PlanLogin, TurnUsage, UsagePurpose};
use ag_tui_text::text_util;
use ratatui::style::Color;

use crate::domain::session::SessionId;
use crate::domain::session_usage::{
    ContextNow, LiveUsageKey, LiveUsageRun, SessionUsage, UsageRecord,
};
use crate::ui::style::palette;

/// Prefix of a figure that is a lower bound.
const LOWER_BOUND_MARK: &str = "≥";

/// Prefix of a charge that is an upper bound.
const UPPER_BOUND_MARK: &str = "≤";

/// Prefix of a charge that is both a lower and an upper bound.
const BOTH_BOUNDS_MARK: &str = "~";

/// Prefix of the API equivalent of plan-billed usage.
const API_EQUIVALENT_MARK: &str = "≈";

/// Title label of a Claude login whose usage is plan-billed.
const CLAUDE_LOGIN: &str = "Claude subscription";

/// Title label of a `ChatGPT` plan login.
const CHATGPT_LOGIN: &str = "ChatGPT subscription";

/// Panel spelling of a figure no request reported.
const UNREPORTED_TEXT: &str = "?";

/// Panel spelling of a detail the backend did not record.
const NOT_RECORDED_TEXT: &str = "—";

/// Panel spelling of a cost without a price.
const UNPRICED_TEXT: &str = "unknown";

/// Money text of a lower-bound charge below half a cent: the true charge is
/// at least what was counted, and one mark per figure is enough.
const LOWER_BOUND_SUB_CENT_TEXT: &str = "$0.00";

/// Purpose label of utility work under no named purpose.
const OTHER_PURPOSE_LABEL: &str = "other";

/// Note under the table when a [`UsagePurpose::Other`] row appears, which
/// may hold work that earlier versions did not record under its own purpose.
const OTHER_PURPOSE_NOTE: &str =
    "rows from earlier versions may also hold commit, title, rebase, pull-request, and graph work.";

/// Label of the bold totals row.
const SESSION_TOTAL_LABEL: &str = "Session total";

/// Cells of the context gauge.
const CONTEXT_GAUGE_CELLS: u64 = 5;

/// Context fill from which the gauge turns to the warning tone.
const CONTEXT_WARNING_PERCENT: u64 = 75;

/// Context fill from which the gauge turns to the danger tone.
const CONTEXT_DANGER_PERCENT: u64 = 90;

const MICRO_USD_PER_CENT: u64 = 10_000;
const MICRO_USD_PER_DOLLAR: u64 = 1_000_000;
const CENTS_PER_THOUSAND_DOLLARS: u64 = 100_000;

/// One usage figure and how exact it is.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum UsageFigure {
    /// A recorded figure, formatted without its mark.
    Known {
        /// Whether some usage is left out, so the true value is at least
        /// this.
        is_lower_bound: bool,
        /// Formatted figure.
        text: String,
    },
    /// A recorded charge with its bounds and basis.
    Cost(CostFigure),
    /// Charged estimates and API equivalents, summed apart because an API
    /// equivalent is no charge, shown side by side.
    CostPair {
        /// Sum of the charged estimates.
        charged: CostFigure,
        /// Sum of the API equivalents.
        equivalent: CostFigure,
    },
    /// The backend did not record this figure.
    NotRecorded,
    /// No request reported this figure.
    Unreported,
    /// The usage has no price.
    Unpriced,
}

impl UsageFigure {
    /// Returns how the usage panel writes this figure.
    pub(crate) fn panel_text(&self) -> String {
        match self {
            Self::Known {
                is_lower_bound,
                text,
            } => {
                if *is_lower_bound {
                    return format!("{LOWER_BOUND_MARK}{text}");
                }

                text.clone()
            }
            Self::Cost(cost) => cost.panel_text(),
            Self::CostPair {
                charged,
                equivalent,
            } => format!("{} + {}", charged.panel_text(), equivalent.panel_text()),
            Self::NotRecorded => NOT_RECORDED_TEXT.to_string(),
            Self::Unreported => UNREPORTED_TEXT.to_string(),
            Self::Unpriced => UNPRICED_TEXT.to_string(),
        }
    }

    /// Returns whether this figure is a known lower bound.
    fn is_lower_bound(&self) -> bool {
        match self {
            Self::Known { is_lower_bound, .. } => *is_lower_bound,
            Self::Cost(cost) | Self::CostPair { charged: cost, .. } => cost.is_lower_bound,
            Self::NotRecorded | Self::Unreported | Self::Unpriced => false,
        }
    }

    /// Returns whether this figure is marked as a charge whose cached input
    /// was priced at the input price; an API equivalent's `≈` covers that.
    fn is_upper_bound(&self) -> bool {
        match self {
            Self::Cost(cost) | Self::CostPair { charged: cost, .. } => cost.shows_upper_bound(),
            Self::Known { .. } | Self::NotRecorded | Self::Unreported | Self::Unpriced => false,
        }
    }

    /// Returns whether this figure holds an API equivalent.
    fn has_api_equivalent(&self) -> bool {
        match self {
            Self::Cost(cost)
            | Self::CostPair {
                equivalent: cost, ..
            } => cost.is_api_equivalent,
            Self::Known { .. } | Self::NotRecorded | Self::Unreported | Self::Unpriced => false,
        }
    }

    /// Returns a known token count.
    fn tokens(count: u64, is_lower_bound: bool) -> Self {
        Self::Known {
            is_lower_bound,
            text: text_util::format_token_count(count),
        }
    }
}

/// One estimated charge and how exact it is.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct CostFigure {
    /// Whether the figure is the API equivalent of plan-billed usage rather
    /// than a charge.
    pub(crate) is_api_equivalent: bool,
    /// Whether some usage is left out, so the true charge is at least this.
    pub(crate) is_lower_bound: bool,
    /// Whether cached input was priced at the input price, so the true
    /// charge is at most this.
    pub(crate) is_upper_bound: bool,
    /// Formatted charge, without marks.
    pub(crate) text: String,
}

impl CostFigure {
    /// Returns a charge of `micro_usd`; a lower bound below half a cent
    /// reads `$0.00` rather than carrying a second mark.
    fn new(micro_usd: u64, is_lower_bound: bool, is_upper_bound: bool) -> Self {
        let text = if is_lower_bound && micro_usd < MICRO_USD_PER_CENT / 2 {
            LOWER_BOUND_SUB_CENT_TEXT.to_string()
        } else {
            format_money(micro_usd)
        };

        Self {
            is_api_equivalent: false,
            is_lower_bound,
            is_upper_bound,
            text,
        }
    }

    /// Returns this charge as the API equivalent of plan-billed usage.
    fn api_equivalent(self) -> Self {
        Self {
            is_api_equivalent: true,
            ..self
        }
    }

    /// Returns how the usage panel writes this charge: `≥`, `≤`, or `~` for
    /// its bounds, then `≈` for an API equivalent. The `≈` already says the
    /// figure is approximate, so an API equivalent's upper bound adds no mark
    /// of its own; its note names the cause.
    fn panel_text(&self) -> String {
        let bound_mark = match (self.is_lower_bound, self.shows_upper_bound()) {
            (false, false) => "",
            (true, false) => LOWER_BOUND_MARK,
            (false, true) => UPPER_BOUND_MARK,
            (true, true) => BOTH_BOUNDS_MARK,
        };
        let api_mark = if self.is_api_equivalent {
            API_EQUIVALENT_MARK
        } else {
            ""
        };

        format!("{bound_mark}{api_mark}{}", self.text)
    }

    /// Returns whether this figure carries the upper-bound mark: a charge
    /// whose cached input was priced at the input price. An API
    /// equivalent's `≈` covers its own upper bound.
    fn shows_upper_bound(&self) -> bool {
        self.is_upper_bound && !self.is_api_equivalent
    }
}

/// One table column of the usage panel, after the model column.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum UsageColumn {
    /// Provider requests.
    Requests,
    /// Input tokens, cache included.
    Input,
    /// Input tokens served from the prompt cache.
    Cached,
    /// Input tokens written to the prompt cache.
    CacheWrite,
    /// Output tokens, reasoning included.
    Output,
    /// Reasoning tokens.
    Reasoning,
    /// Largest request input against the model's window.
    ContextPeak,
    /// Estimated charge.
    Cost,
}

impl UsageColumn {
    /// Every column in display order, which is also variant order.
    pub(crate) const ALL: [Self; Self::COUNT] = [
        Self::Requests,
        Self::Input,
        Self::Cached,
        Self::CacheWrite,
        Self::Output,
        Self::Reasoning,
        Self::ContextPeak,
        Self::Cost,
    ];
    /// Number of columns; [`Self::Cost`] is the last variant.
    pub(crate) const COUNT: usize = Self::Cost as usize + 1;
    /// Columns dropped first when the panel is too narrow, in order. The
    /// cost column is never dropped.
    pub(crate) const DROP_ORDER: [Self; Self::COUNT - 1] = [
        Self::CacheWrite,
        Self::Reasoning,
        Self::ContextPeak,
        Self::Cached,
        Self::Requests,
        Self::Output,
        Self::Input,
    ];

    /// Returns the column header.
    pub(crate) fn header(self) -> &'static str {
        match self {
            Self::Requests => "Req",
            Self::Input => "Input",
            Self::Cached => "Cached",
            Self::CacheWrite => "Cache wr",
            Self::Output => "Output",
            Self::Reasoning => "Reason",
            Self::ContextPeak => "Ctx peak",
            Self::Cost => "Est. cost",
        }
    }

    /// Returns the column's position in [`Self::ALL`].
    pub(crate) fn index(self) -> usize {
        self as usize
    }
}

/// Returns the columns that fit in `available_width` beside a model column
/// of at least `model_min_width`, separated by `gap_width`, dropping columns
/// by [`UsageColumn::DROP_ORDER`].
pub(crate) fn visible_usage_columns(
    column_widths: &[usize; UsageColumn::COUNT],
    model_min_width: usize,
    gap_width: usize,
    available_width: usize,
) -> Vec<UsageColumn> {
    let mut columns = UsageColumn::ALL.to_vec();
    let required_width = |columns: &[UsageColumn]| {
        columns.iter().fold(model_min_width, |width, column| {
            width + gap_width + column_widths[column.index()]
        })
    };
    for dropped in UsageColumn::DROP_ORDER {
        if required_width(&columns) <= available_width {
            break;
        }
        columns.retain(|column| *column != dropped);
    }

    columns
}

/// One row of the usage table.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct UsageTableRow {
    /// Cells in [`UsageColumn::ALL`] order.
    pub(crate) cells: [UsageFigure; UsageColumn::COUNT],
    /// Model identifier, or the totals label.
    pub(crate) model: String,
    /// Short purpose label shown dimmed after the model, absent for session
    /// turns and the totals row.
    pub(crate) purpose: Option<&'static str>,
}

impl UsageTableRow {
    /// Returns the cell of `column`.
    pub(crate) fn cell(&self, column: UsageColumn) -> &UsageFigure {
        &self.cells[column.index()]
    }
}

/// Context line of the usage summary.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ContextSummary {
    /// Filled gauge cells out of [`CONTEXT_GAUGE_CELLS`], when the window is
    /// known.
    pub(crate) gauge_filled: Option<u64>,
    /// Latest fill, such as `384.2k / 1.0M now (38%)`.
    pub(crate) now: Option<String>,
    /// Latest fill as a whole percentage of the window, when known.
    pub(crate) now_percent: Option<u64>,
    /// Largest fill, such as `612.4k (61%)`.
    pub(crate) peak: Option<String>,
}

/// Headline figures above the usage table.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct UsageSummary {
    /// Share of input served from cache, when any model reports it.
    pub(crate) cache: Option<String>,
    /// Context fill, when any request reported its input.
    pub(crate) context: Option<ContextSummary>,
    /// Estimated session cost.
    pub(crate) cost: UsageFigure,
    /// Short explanation of the cost figure.
    pub(crate) cost_explanation: &'static str,
    /// Provider requests.
    pub(crate) requests: UsageFigure,
    /// Input and output tokens.
    pub(crate) tokens: UsageFigure,
    /// Turns started.
    pub(crate) turns: String,
}

/// One note line explaining a mark or label shown in the panel.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct UsageNote {
    /// Whether the note is background shown quietly, such as the statement
    /// that costs are estimates, rather than explaining an inexact figure.
    pub(crate) is_quiet: bool,
    /// Mark or label the note explains.
    pub(crate) mark: &'static str,
    /// Text that follows the mark.
    pub(crate) text: String,
}

/// Everything the usage panel shows.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct UsagePanelContent {
    /// Subscription logins whose usage carries API-equivalent costs, such
    /// as `ChatGPT subscription`, shown in the panel title.
    pub(crate) logins: Vec<PlanLogin>,
    /// One note per mark that appears.
    pub(crate) notes: Vec<UsageNote>,
    /// One row per model and purpose.
    pub(crate) rows: Vec<UsageTableRow>,
    /// Headline figures.
    pub(crate) summary: UsageSummary,
    /// Bold totals row.
    pub(crate) total: UsageTableRow,
}

/// Builds the panel content of `session_id`: its recorded `usage` with the
/// running turns in `live` that belong to it folded in.
pub(crate) fn session_panel_content(
    usage: &SessionUsage,
    session_id: &SessionId,
    live: &HashMap<LiveUsageKey, TurnUsage>,
) -> UsagePanelContent {
    let session_live = live
        .iter()
        .filter(|(key, _)| key.session_id == *session_id)
        .map(|(key, turn_usage)| (&key.run, turn_usage));

    usage_panel_content(&usage.with_live(session_live))
}

/// Context fill of the live readout.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ReadoutContext {
    /// Gauge cells the fill covers, when the window is known.
    pub(crate) gauge_filled: Option<u64>,
    /// Rounded share of the window, when the window is known.
    pub(crate) percent: Option<u64>,
    /// Input tokens of the latest request, formatted.
    pub(crate) tokens: String,
}

/// Figures of the running session turn in the live readout.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ReadoutTurn {
    /// Estimated charge of the turn so far.
    pub(crate) cost: UsageFigure,
    /// Input tokens of the turn so far, cache included.
    pub(crate) input: UsageFigure,
    /// Output tokens of the turn so far.
    pub(crate) output: UsageFigure,
}

/// Figures the live readout shows for one session: the running turn, the
/// latest context fill, and the session's estimated charge.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ReadoutFigures {
    /// Latest context fill, when any request reported its input.
    pub(crate) context: Option<ReadoutContext>,
    /// Estimated charge of the whole session, running turns included.
    pub(crate) session_cost: UsageFigure,
    /// Running session turn, once a model request of it completed.
    pub(crate) turn: Option<ReadoutTurn>,
}

/// Builds the live readout figures of `session_id` from its recorded
/// `stored` usage and the running turns in `live`; `None` until the session
/// records any usage.
pub(crate) fn session_readout_figures(
    stored: Option<&SessionUsage>,
    session_id: &SessionId,
    live: &HashMap<LiveUsageKey, TurnUsage>,
) -> Option<ReadoutFigures> {
    let session_live = live
        .iter()
        .filter(|(key, _)| key.session_id == *session_id)
        .map(|(key, turn_usage)| (&key.run, turn_usage));
    let empty = SessionUsage::default();
    let usage = stored.unwrap_or(&empty).with_live(session_live);
    if usage.records.is_empty() && usage.context.is_none() {
        return None;
    }
    let turn = live
        .get(&LiveUsageKey {
            run: LiveUsageRun::SessionTurn,
            session_id: session_id.clone(),
        })
        .filter(|turn_usage| !turn_usage.models.is_empty())
        .map(|turn_usage| {
            let turn_records = SessionUsage::default()
                .with_live([(&LiveUsageRun::SessionTurn, turn_usage)])
                .records;
            let total = total_row(&turn_records);

            ReadoutTurn {
                cost: total.cell(UsageColumn::Cost).clone(),
                input: total.cell(UsageColumn::Input).clone(),
                output: total.cell(UsageColumn::Output).clone(),
            }
        });

    Some(ReadoutFigures {
        context: usage.context.map(readout_context),
        session_cost: total_cost_cell(&usage.records),
        turn,
    })
}

/// Returns the gauge tone for a context fill: muted, then warning, then
/// danger; the percentage label always accompanies it.
pub(crate) fn context_tone(percent: Option<u64>) -> Color {
    match percent {
        Some(percent) if percent >= CONTEXT_DANGER_PERCENT => palette::danger(),
        Some(percent) if percent >= CONTEXT_WARNING_PERCENT => palette::warning(),
        _ => palette::text_muted(),
    }
}

/// Returns the context gauge with `filled` of its cells filled.
pub(crate) fn context_gauge(filled: u64) -> String {
    let filled = filled.min(CONTEXT_GAUGE_CELLS);

    format!(
        "{}{}",
        "▰".repeat(usize::try_from(filled).unwrap_or_default()),
        "▱".repeat(usize::try_from(CONTEXT_GAUGE_CELLS - filled).unwrap_or_default())
    )
}

/// Returns the readout's context fill of `context`.
fn readout_context(context: ContextNow) -> ReadoutContext {
    let window = context.window_tokens.filter(|window| *window > 0);

    ReadoutContext {
        gauge_filled: window.map(|window| gauge_filled(context.tokens, window)),
        percent: window.map(|window| {
            u64::try_from(rounded_percent(context.tokens, window)).unwrap_or(u64::MAX)
        }),
        tokens: text_util::format_token_count(context.tokens),
    }
}

/// Builds the usage panel's rows, totals, summary, and notes for `usage`.
pub(crate) fn usage_panel_content(usage: &SessionUsage) -> UsagePanelContent {
    let rows = usage.records.iter().map(record_row).collect::<Vec<_>>();
    let total = total_row(&usage.records);
    let summary = usage_summary(usage, &total);
    let notes = usage_notes(&usage.records, &rows, &total, &summary);

    UsagePanelContent {
        logins: subscription_logins(&usage.records),
        notes,
        rows,
        summary,
        total,
    }
}

/// Returns the dimmed label shown after the model for `purpose`; a purpose
/// this build does not name reads as [`OTHER_PURPOSE_LABEL`].
fn purpose_label(purpose: UsagePurpose) -> Option<&'static str> {
    match purpose {
        UsagePurpose::Turn => None,
        UsagePurpose::Title => Some("title"),
        UsagePurpose::CommitAssist => Some("commit"),
        UsagePurpose::Review => Some("review"),
        UsagePurpose::Rebase => Some("rebase"),
        UsagePurpose::PullRequest => Some("pull request"),
        UsagePurpose::GraphDriver => Some("graph"),
        UsagePurpose::GraphChat => Some("graph chat"),
        _ => Some(OTHER_PURPOSE_LABEL),
    }
}

/// Builds the table row of one record.
fn record_row(record: &UsageRecord) -> UsageTableRow {
    let is_unreported = record.is_fully_unreported();
    let has_unreported = record.unreported_request_count > 0;
    let token_cell = |tokens: u64, is_lower_bound: bool| {
        if is_unreported {
            return UsageFigure::Unreported;
        }

        UsageFigure::tokens(tokens, is_lower_bound)
    };
    let detail_cell = |tokens: Option<u64>| {
        if is_unreported {
            return UsageFigure::Unreported;
        }

        tokens.map_or(UsageFigure::NotRecorded, |tokens| {
            UsageFigure::tokens(tokens, has_unreported)
        })
    };
    let requests = if record.detailed_invocation_count == 0 {
        UsageFigure::NotRecorded
    } else {
        UsageFigure::Known {
            is_lower_bound: record.undetailed_invocation_count() > 0,
            text: record.request_count.to_string(),
        }
    };
    let context_peak = if is_unreported {
        UsageFigure::Unreported
    } else {
        record
            .context_peak_tokens
            .map_or(UsageFigure::NotRecorded, |peak| {
                context_figure(peak, record.context_window_tokens)
            })
    };

    UsageTableRow {
        cells: [
            requests,
            token_cell(
                record.input_tokens,
                has_unreported || record.undetailed_invocation_count() > 0,
            ),
            detail_cell(record.cache_read_tokens),
            detail_cell(record.cache_write_tokens),
            token_cell(record.output_tokens, has_unreported),
            detail_cell(record.reasoning_tokens),
            context_peak,
            record_cost_cell(record),
        ],
        model: record.model.clone(),
        purpose: purpose_label(record.purpose),
    }
}

/// Returns the cost cell of one record.
fn record_cost_cell(record: &UsageRecord) -> UsageFigure {
    let is_lower_bound = record_cost_is_lower_bound(record);
    let charged = record
        .cost_micro_usd
        .map(|micro_usd| CostFigure::new(micro_usd, is_lower_bound, record.cost_upper_bound));
    let equivalent = record.api_equivalent_micro_usd.map(|micro_usd| {
        CostFigure::new(micro_usd, is_lower_bound, record.api_equivalent_upper_bound)
            .api_equivalent()
    });

    cost_cell(charged, equivalent).unwrap_or(if record.detailed_invocation_count == 0 {
        UsageFigure::NotRecorded
    } else {
        UsageFigure::Unpriced
    })
}

/// Returns the cost figure of a charge and an API equivalent, side by side
/// when both are present, or `None` when neither is.
fn cost_cell(charged: Option<CostFigure>, equivalent: Option<CostFigure>) -> Option<UsageFigure> {
    match (charged, equivalent) {
        (Some(charged), Some(equivalent)) => Some(UsageFigure::CostPair {
            charged,
            equivalent,
        }),
        (charged, equivalent) => charged.or(equivalent).map(UsageFigure::Cost),
    }
}

/// Returns whether a record has no price at all: neither a charge nor an
/// API equivalent.
fn is_unpriced(record: &UsageRecord) -> bool {
    record.cost_micro_usd.is_none() && record.api_equivalent_micro_usd.is_none()
}

/// Returns whether a record's known cost leaves out some of its usage.
fn record_cost_is_lower_bound(record: &UsageRecord) -> bool {
    record.unpriced_invocation_count > 0
        || record.unreported_request_count > 0
        || record.undetailed_invocation_count() > 0
}

/// Builds the bold totals row over every record.
fn total_row(records: &[UsageRecord]) -> UsageTableRow {
    let all_unreported =
        !records.is_empty() && records.iter().all(UsageRecord::is_fully_unreported);
    let any_unreported = records
        .iter()
        .any(|record| record.unreported_request_count > 0);
    let any_undetailed = records
        .iter()
        .any(|record| record.undetailed_invocation_count() > 0);
    let token_total = |tokens: fn(&UsageRecord) -> u64, is_lower_bound: bool| {
        if all_unreported {
            return UsageFigure::Unreported;
        }
        let total = records
            .iter()
            .fold(0_u64, |total, record| total.saturating_add(tokens(record)));

        UsageFigure::tokens(total, is_lower_bound)
    };
    let requests = if records
        .iter()
        .all(|record| record.detailed_invocation_count == 0)
    {
        UsageFigure::NotRecorded
    } else {
        let total = records.iter().fold(0_u64, |total, record| {
            total.saturating_add(record.request_count)
        });

        UsageFigure::Known {
            is_lower_bound: any_undetailed,
            text: total.to_string(),
        }
    };

    UsageTableRow {
        cells: [
            requests,
            token_total(
                |record| record.input_tokens,
                any_unreported || any_undetailed,
            ),
            detail_total(records, |record| record.cache_read_tokens),
            detail_total(records, |record| record.cache_write_tokens),
            token_total(|record| record.output_tokens, any_unreported),
            detail_total(records, |record| record.reasoning_tokens),
            context_peak_total(records),
            total_cost_cell(records),
        ],
        model: SESSION_TOTAL_LABEL.to_string(),
        purpose: None,
    }
}

/// Sums a detail column, marking the total a lower bound when any record
/// left it unknown or had unreported requests.
fn detail_total(records: &[UsageRecord], detail: fn(&UsageRecord) -> Option<u64>) -> UsageFigure {
    let known = records.iter().filter_map(detail).collect::<Vec<_>>();
    if known.is_empty() {
        if !records.is_empty() && records.iter().all(UsageRecord::is_fully_unreported) {
            return UsageFigure::Unreported;
        }

        return UsageFigure::NotRecorded;
    }
    let total = known
        .iter()
        .fold(0_u64, |total, tokens| total.saturating_add(*tokens));
    let is_lower_bound = known.len() < records.len()
        || records
            .iter()
            .any(|record| record.unreported_request_count > 0);

    UsageFigure::tokens(total, is_lower_bound)
}

/// Returns the largest context fill over every record: a percentage when a
/// window is known, else the absolute peak.
fn context_peak_total(records: &[UsageRecord]) -> UsageFigure {
    peak_context(records).map_or_else(
        || {
            if !records.is_empty() && records.iter().all(UsageRecord::is_fully_unreported) {
                return UsageFigure::Unreported;
            }

            UsageFigure::NotRecorded
        },
        |(peak, window)| context_figure(peak, window),
    )
}

/// Returns the largest context peak and its window, preferring peaks with a
/// known window, compared by their share of it.
fn peak_context(records: &[UsageRecord]) -> Option<(u64, Option<u64>)> {
    let windowed = records
        .iter()
        .filter_map(|record| {
            record
                .context_peak_tokens
                .zip(record.context_window_tokens.filter(|window| *window > 0))
        })
        .max_by_key(|(peak, window)| u128::from(*peak) * 1_000_000 / u128::from(*window));
    if let Some((peak, window)) = windowed {
        return Some((peak, Some(window)));
    }

    records
        .iter()
        .filter_map(|record| record.context_peak_tokens)
        .max()
        .map(|peak| (peak, None))
}

/// Returns the session cost cell: the sum of known costs, a lower bound when
/// any usage was left out, an upper bound when any summed cost is one, and
/// `unknown` when nothing was priced. Charged estimates and API equivalents
/// are summed apart. Unpriced usage could belong to either, so it makes both
/// sums lower bounds.
fn total_cost_cell(records: &[UsageRecord]) -> UsageFigure {
    let has_unpriced = records.iter().any(is_unpriced);
    let sum = |amount: fn(&UsageRecord) -> Option<u64>, upper_bound: fn(&UsageRecord) -> bool| {
        let priced = records
            .iter()
            .filter(|record| amount(record).is_some())
            .collect::<Vec<_>>();
        if priced.is_empty() {
            return None;
        }
        let micro_usd = priced.iter().fold(0_u64, |total, record| {
            total.saturating_add(amount(record).unwrap_or_default())
        });
        let is_lower_bound = has_unpriced
            || priced
                .iter()
                .any(|record| record_cost_is_lower_bound(record));
        let is_upper_bound = priced.iter().any(|record| upper_bound(record));

        Some(CostFigure::new(micro_usd, is_lower_bound, is_upper_bound))
    };
    let charged = sum(
        |record| record.cost_micro_usd,
        |record| record.cost_upper_bound,
    );
    let equivalent = sum(
        |record| record.api_equivalent_micro_usd,
        |record| record.api_equivalent_upper_bound,
    )
    .map(CostFigure::api_equivalent);

    cost_cell(charged, equivalent).unwrap_or_else(|| {
        if records
            .iter()
            .any(|record| record.detailed_invocation_count > 0)
        {
            UsageFigure::Unpriced
        } else {
            UsageFigure::NotRecorded
        }
    })
}

/// Builds the headline figures from the totals row and session context.
fn usage_summary(usage: &SessionUsage, total: &UsageTableRow) -> UsageSummary {
    let cost = total.cell(UsageColumn::Cost).clone();
    let cost_explanation = cost_explanation(&cost, &usage.records);
    let input = total.cell(UsageColumn::Input);
    let tokens = if *input == UsageFigure::Unreported {
        UsageFigure::Unreported
    } else {
        let total_tokens = usage.records.iter().fold(0_u64, |total, record| {
            total
                .saturating_add(record.input_tokens)
                .saturating_add(record.output_tokens)
        });
        let is_lower_bound =
            input.is_lower_bound() || total.cell(UsageColumn::Output).is_lower_bound();

        UsageFigure::tokens(total_tokens, is_lower_bound)
    };

    UsageSummary {
        cache: cache_share(&usage.records),
        context: context_summary(usage),
        cost,
        cost_explanation,
        requests: total.cell(UsageColumn::Requests).clone(),
        tokens,
        turns: usage.turn_count.to_string(),
    }
}

/// Explains the session cost figure in a short phrase.
fn cost_explanation(cost: &UsageFigure, records: &[UsageRecord]) -> &'static str {
    match cost {
        UsageFigure::CostPair { .. } => "estimated, plus API-equivalent, plan-billed",
        UsageFigure::Cost(CostFigure {
            is_api_equivalent: true,
            ..
        }) => "API-equivalent, plan-billed",
        UsageFigure::Cost(CostFigure {
            is_lower_bound: true,
            is_upper_bound: true,
            ..
        }) => "lower and upper bound",
        UsageFigure::Cost(CostFigure {
            is_lower_bound: true,
            ..
        }) => "lower bound",
        UsageFigure::Cost(CostFigure {
            is_upper_bound: true,
            ..
        }) => "upper bound",
        UsageFigure::Cost(_) | UsageFigure::Known { .. } => match combined_cost_basis(records) {
            Some(CostBasis::ListPrice) => "from list prices",
            Some(CostBasis::HostPrice) => "from configured prices",
            Some(CostBasis::AgentReported) => "as the agent reported",
            Some(CostBasis::EndpointReported) => "as the endpoint reported",
            Some(CostBasis::Mixed) | None => "from several price sources",
        },
        UsageFigure::Unpriced => "no price for these models",
        UsageFigure::NotRecorded | UsageFigure::Unreported => "not recorded",
    }
}

/// Returns the one basis every charged record shares, or
/// [`CostBasis::Mixed`] when they differ.
fn combined_cost_basis(records: &[UsageRecord]) -> Option<CostBasis> {
    records
        .iter()
        .filter_map(|record| record.cost_basis)
        .reduce(CostBasis::combine)
}

/// Returns the share of input served from cache over the records that
/// report cache reads, when any of them had input.
fn cache_share(records: &[UsageRecord]) -> Option<String> {
    let (cached, input) = cached_input(records);
    if input == 0 {
        return None;
    }
    let is_partial = records
        .iter()
        .any(|record| record.cache_read_tokens.is_none() && record.input_tokens > 0);
    let scope = if is_partial {
        " (models that report it)"
    } else {
        ""
    };

    Some(format!(
        "{} of input served from cache{scope}",
        format_percent(cached.min(input), input)
    ))
}

/// Sums the cache reads and the input of the records that report cache
/// reads.
fn cached_input<'a>(records: impl IntoIterator<Item = &'a UsageRecord>) -> (u64, u64) {
    records
        .into_iter()
        .filter_map(|record| {
            record
                .cache_read_tokens
                .map(|cached| (cached, record.input_tokens))
        })
        .fold(
            (0_u64, 0_u64),
            |(cached, input), (record_cached, record_input)| {
                (
                    cached.saturating_add(record_cached),
                    input.saturating_add(record_input),
                )
            },
        )
}

/// Builds the context line from the latest fill and the largest peak.
fn context_summary(usage: &SessionUsage) -> Option<ContextSummary> {
    let peak = peak_context(&usage.records).map(|(peak, window)| fill_figure(peak, window, ""));
    let (gauge_filled, now, now_percent) = match usage.context {
        Some(ContextNow {
            tokens,
            window_tokens,
        }) => {
            let window = window_tokens.filter(|window| *window > 0);

            (
                window.map(|window| gauge_filled(tokens, window)),
                Some(fill_figure(tokens, window_tokens, " now")),
                window.map(|window| {
                    u64::try_from(rounded_percent(tokens, window)).unwrap_or(u64::MAX)
                }),
            )
        }
        None => (None, None, None),
    };
    if now.is_none() && peak.is_none() {
        return None;
    }

    Some(ContextSummary {
        gauge_filled,
        now,
        now_percent,
        peak,
    })
}

/// Formats a fill as `tokens / window<suffix> (pct)`, or `tokens<suffix>`
/// when the window is unknown.
fn fill_figure(tokens: u64, window: Option<u64>, suffix: &str) -> String {
    let tokens_label = text_util::format_token_count(tokens);
    match window.filter(|window| *window > 0) {
        Some(window) => format!(
            "{tokens_label} / {}{suffix} ({})",
            text_util::format_token_count(window),
            format_percent(tokens, window)
        ),
        None => format!("{tokens_label}{suffix}"),
    }
}

/// Returns the gauge cells `tokens` fills of `window`.
fn gauge_filled(tokens: u64, window: u64) -> u64 {
    let filled = (u128::from(tokens) * u128::from(CONTEXT_GAUGE_CELLS) + u128::from(window) / 2)
        / u128::from(window);

    u64::try_from(filled)
        .unwrap_or(CONTEXT_GAUGE_CELLS)
        .min(CONTEXT_GAUGE_CELLS)
}

/// Builds one note per figure state that appears in the rows, totals, or
/// summary.
fn usage_notes(
    records: &[UsageRecord],
    rows: &[UsageTableRow],
    total: &UsageTableRow,
    summary: &UsageSummary,
) -> Vec<UsageNote> {
    let figures = rows
        .iter()
        .chain(std::iter::once(total))
        .flat_map(|row| row.cells.iter())
        .chain([&summary.cost, &summary.requests, &summary.tokens])
        .collect::<Vec<_>>();
    let has_figure = |state: &UsageFigure| figures.contains(&state);
    let mut notes = Vec::new();
    let mut push_note = |mark: &'static str, label: &str, causes: Vec<String>| {
        if !causes.is_empty() {
            notes.push(UsageNote {
                is_quiet: false,
                mark,
                text: format!("{label}: {}.", causes.join("; ")),
            });
        }
    };
    // A `~` charge is explained by the lower- and upper-bound notes.
    if figures.iter().any(|figure| figure.is_lower_bound()) {
        push_note(LOWER_BOUND_MARK, "Lower bound", lower_bound_causes(records));
    }
    if figures.iter().any(|figure| figure.is_upper_bound()) {
        push_note(UPPER_BOUND_MARK, "Upper bound", upper_bound_causes(records));
    }
    if figures.iter().any(|figure| figure.has_api_equivalent()) {
        push_note(
            API_EQUIVALENT_MARK,
            "API-equivalent",
            api_equivalent_causes(records),
        );
    }
    if has_figure(&UsageFigure::Unreported) {
        push_note(UNREPORTED_TEXT, "Unreported", unreported_causes(records));
    }
    if has_figure(&UsageFigure::Unpriced) {
        push_note(UNPRICED_TEXT, "Unpriced", unpriced_causes(records));
    }
    if has_figure(&UsageFigure::NotRecorded) {
        push_note(
            NOT_RECORDED_TEXT,
            "Not recorded",
            not_recorded_causes(records),
        );
    }
    let source = combined_cost_basis(records).map(basis_source).or_else(|| {
        records
            .iter()
            .any(|record| record.api_equivalent_micro_usd.is_some())
            .then_some("at API list prices for plan-billed usage")
    });
    if let Some(source) = source {
        notes.push(UsageNote {
            is_quiet: true,
            mark: "$",
            text: format!("Costs are estimated {source}; the provider bill is authoritative."),
        });
    }
    // Earlier versions recorded this work under `other`, and stored rows are
    // never relabeled.
    if records
        .iter()
        .any(|record| record.purpose == UsagePurpose::Other)
    {
        notes.push(UsageNote {
            is_quiet: true,
            mark: OTHER_PURPOSE_LABEL,
            text: OTHER_PURPOSE_NOTE.to_string(),
        });
    }

    notes
}

/// Names why figures are lower bounds.
fn lower_bound_causes(records: &[UsageRecord]) -> Vec<String> {
    let mut causes = Vec::new();
    let unreported = records
        .iter()
        .filter(|record| record.unreported_request_count > 0)
        .collect::<Vec<_>>();
    if !unreported.is_empty() {
        let request_count = unreported.iter().fold(0_u64, |total, record| {
            total.saturating_add(record.unreported_request_count)
        });
        causes.push(format!(
            "{} ({}) reported no token counts",
            counted(request_count, "request", "requests"),
            model_list(&unreported)
        ));
    }
    let has_priced = records.iter().any(|record| !is_unpriced(record));
    let unpriced = records
        .iter()
        .filter(|record| record.unpriced_invocation_count > 0)
        .collect::<Vec<_>>();
    if has_priced && !unpriced.is_empty() {
        causes.push(format!(
            "the cost leaves out unpriced runs ({})",
            model_list(&unpriced)
        ));
    }
    let undetailed = records
        .iter()
        .filter(|record| record.undetailed_invocation_count() > 0)
        .collect::<Vec<_>>();
    if !undetailed.is_empty() {
        let run_count = undetailed.iter().fold(0_u64, |total, record| {
            total.saturating_add(record.undetailed_invocation_count())
        });
        let verb = if run_count == 1 { "was" } else { "were" };
        causes.push(format!(
            "{} ({}) {verb} recorded before detailed usage, so input may leave out cache reads",
            counted(run_count, "run", "runs"),
            model_list(&undetailed)
        ));
    }
    let has_partial_detail = [
        |record: &UsageRecord| record.cache_read_tokens,
        |record: &UsageRecord| record.cache_write_tokens,
        |record: &UsageRecord| record.reasoning_tokens,
    ]
    .into_iter()
    .any(|detail| {
        records.iter().any(|record| detail(record).is_some())
            && records.iter().any(|record| detail(record).is_none())
    });
    if has_partial_detail {
        causes.push("some models do not report every column".to_string());
    }

    causes
}

/// Names why charges are upper bounds: the share of input the affected
/// models read from cache, priced at the input price for want of a cache
/// price.
fn upper_bound_causes(records: &[UsageRecord]) -> Vec<String> {
    let upper_bound = records
        .iter()
        .filter(|record| record.cost_upper_bound)
        .collect::<Vec<_>>();

    vec![format!(
        "{} cached, no cache price for {}",
        cached_share(upper_bound.iter().copied()),
        model_list(&upper_bound)
    )]
}

/// Names the logins whose costs are API equivalents and the prices used.
fn api_equivalent_causes(records: &[UsageRecord]) -> Vec<String> {
    let mut causes = subscription_logins(records)
        .into_iter()
        .map(|login| match login {
            PlanLogin::ChatGpt => "ChatGPT plan login; priced at OpenAI API list prices",
            PlanLogin::Claude => {
                "Claude subscription login; priced from Claude Code's estimate or Anthropic API \
                 list prices"
            }
        })
        .map(str::to_string)
        .collect::<Vec<_>>();
    let has_mixed_login = records.iter().any(|record| {
        record.api_equivalent_micro_usd.is_some() && record.api_equivalent_login.is_none()
    });
    if has_mixed_login {
        causes.push(
            "usage of several subscription logins, priced at their API list prices".to_string(),
        );
    }
    let overpriced = records
        .iter()
        .filter(|record| record.api_equivalent_upper_bound)
        .collect::<Vec<_>>();
    if !overpriced.is_empty() {
        causes.push(format!(
            "{} cached input priced as uncached, with no cache price",
            cached_share(overpriced)
        ));
    }
    causes.push("a subscription bills no per-token charge".to_string());

    causes
}

/// Formats the share of input `records` read from cache.
fn cached_share<'a>(records: impl IntoIterator<Item = &'a UsageRecord>) -> String {
    let (cached, input) = cached_input(records);

    format_percent(cached.min(input), input)
}

/// Returns the subscription logins whose plan-billed usage `records` price
/// as API equivalents, once each.
fn subscription_logins(records: &[UsageRecord]) -> Vec<PlanLogin> {
    let mut logins = records
        .iter()
        .filter_map(|record| record.api_equivalent_login)
        .collect::<Vec<_>>();
    logins.sort_unstable();
    logins.dedup();

    logins
}

/// Returns the panel-title label of a subscription login.
pub(crate) fn login_label(login: PlanLogin) -> &'static str {
    match login {
        PlanLogin::ChatGpt => CHATGPT_LOGIN,
        PlanLogin::Claude => CLAUDE_LOGIN,
    }
}

/// Names the models whose figures no request reported.
fn unreported_causes(records: &[UsageRecord]) -> Vec<String> {
    let unreported = records
        .iter()
        .filter(|record| record.is_fully_unreported())
        .collect::<Vec<_>>();

    vec![format!(
        "{} reported no token counts",
        model_list(&unreported)
    )]
}

/// Names the models whose usage has no price, and says the session total
/// leaves them out when other usage is priced.
fn unpriced_causes(records: &[UsageRecord]) -> Vec<String> {
    let unpriced = records
        .iter()
        .filter(|record| is_unpriced(record) && record.detailed_invocation_count > 0)
        .collect::<Vec<_>>();
    let has_priced = records.iter().any(|record| !is_unpriced(record));
    let scope = if has_priced {
        ", which the total leaves out"
    } else {
        ""
    };

    vec![format!("no price for {}{scope}", model_list(&unpriced))]
}

/// Names why details read `—`.
fn not_recorded_causes(records: &[UsageRecord]) -> Vec<String> {
    let mut causes = Vec::new();
    let has_unreported_detail = records.iter().any(|record| {
        record.detailed_invocation_count > 0
            && !record.is_fully_unreported()
            && (record.cache_read_tokens.is_none()
                || record.cache_write_tokens.is_none()
                || record.reasoning_tokens.is_none()
                || record.context_peak_tokens.is_none())
    });
    if has_unreported_detail {
        causes.push("the agent backend does not report this figure".to_string());
    }
    if records
        .iter()
        .any(|record| record.undetailed_invocation_count() > 0)
    {
        causes.push("runs recorded before detailed usage".to_string());
    }

    causes
}

/// Names where estimated prices came from.
fn basis_source(basis: CostBasis) -> &'static str {
    match basis {
        CostBasis::ListPrice => "from built-in list prices",
        CostBasis::HostPrice => "from configured prices",
        CostBasis::AgentReported => "by the agent itself",
        CostBasis::EndpointReported => "by the model endpoint",
        CostBasis::Mixed => "from several price sources",
    }
}

/// Lists the models of `records`, which are ordered by model, once each.
fn model_list(records: &[&UsageRecord]) -> String {
    let mut models = records
        .iter()
        .map(|record| record.model.as_str())
        .collect::<Vec<_>>();
    models.dedup();

    models.join(", ")
}

/// Formats `count` with its singular or plural noun.
fn counted(count: u64, singular: &str, plural: &str) -> String {
    if count == 1 {
        return format!("1 {singular}");
    }

    format!("{count} {plural}")
}

/// Returns a context figure: a share of the window when known, else the
/// absolute token count.
fn context_figure(peak: u64, window: Option<u64>) -> UsageFigure {
    let text = match window.filter(|window| *window > 0) {
        Some(window) => format_percent(peak, window),
        None => text_util::format_token_count(peak),
    };

    UsageFigure::Known {
        is_lower_bound: false,
        text,
    }
}

/// Formats an estimated charge in micro-USD: two decimals, `<$0.01` for a
/// small nonzero charge, and three significant digits from $1,000.
fn format_money(micro_usd: u64) -> String {
    if micro_usd > 0 && micro_usd < MICRO_USD_PER_CENT / 2 {
        return "<$0.01".to_string();
    }
    let cents = micro_usd.saturating_add(MICRO_USD_PER_CENT / 2) / MICRO_USD_PER_CENT;
    if cents < CENTS_PER_THOUSAND_DOLLARS {
        return format!("${}.{:02}", cents / 100, cents % 100);
    }

    let dollars = micro_usd / MICRO_USD_PER_DOLLAR;
    let digit_count = dollars.max(1).ilog10() + 1;
    let scale = 10_u64.pow(digit_count.saturating_sub(3));
    let scale_micro_usd = scale.saturating_mul(MICRO_USD_PER_DOLLAR);
    let rounded_dollars = micro_usd.saturating_add(scale_micro_usd / 2) / scale_micro_usd * scale;

    format!("${}", group_thousands(rounded_dollars))
}

/// Formats a share of `whole` as a rounded whole percentage.
fn format_percent(part: u64, whole: u64) -> String {
    format!("{}%", rounded_percent(part, whole))
}

/// Returns `part` as a rounded whole percentage of `whole`.
fn rounded_percent(part: u64, whole: u64) -> u128 {
    if whole == 0 {
        return 0;
    }

    (u128::from(part) * 100 + u128::from(whole) / 2) / u128::from(whole)
}

/// Formats whole dollars with thousands separators.
fn group_thousands(value: u64) -> String {
    let digits = value.to_string();
    let mut grouped = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(digit);
    }

    grouped
}

#[cfg(test)]
#[path = "usage_format_test.rs"]
mod tests;
