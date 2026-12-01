//! Harness model choices offered to users and the default for new sessions.

use crate::AgentModel;

/// Smallest context window, in tokens, a local server may run a model with
/// for harness turns. The system prompt, tool definitions, output schema,
/// and response reservation leave too little room for a conversation below
/// it, and Ollama fills a smaller window by silently dropping the start of
/// the conversation.
pub const MINIMUM_RUNNING_CONTEXT_WINDOW: u64 = 16_384;

/// Who pays for a harness model's tokens and, for a hosted model, its price
/// class as the `ag-harness` provider catalog declares it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ModelCost {
    /// A local or self-hosted server runs the model at no per-token cost.
    Local,
    /// A hosted provider bills at most $2.50 per million output tokens,
    /// suited to simple tasks such as titles and commit messages.
    Cheap,
    /// A hosted provider bills between the cheap and premium bounds.
    Standard,
    /// A hosted provider bills at least $15 per million output tokens.
    Premium,
    /// The user's subscription plan, such as `ChatGPT`'s, covers the model's
    /// usage within its limits instead of per-token API billing.
    Plan,
}

impl ModelCost {
    /// Returns whether a hosted provider bills the model's tokens, per token
    /// or through the user's plan.
    #[must_use]
    pub fn is_paid(self) -> bool {
        self != Self::Local
    }

    /// Returns the price-class label of a paid model, such as `cheap`,
    /// `plan` for one the user's plan covers, or `free` for a local one.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Local => "free",
            Self::Cheap => "cheap",
            Self::Standard => "standard",
            Self::Premium => "premium",
            Self::Plan => "plan",
        }
    }
}

/// Whether a harness model can run a turn now.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HarnessModelStatus {
    /// The provider is configured and, for a served model, offers tool calls.
    Ready,
    /// The user must paste an API key for the named provider, such as
    /// `kimi`, before the provider can serve requests.
    ApiKeyRequired(&'static str),
    /// The named environment variable must be set before the provider can
    /// serve requests.
    MissingConfiguration(&'static str),
    /// The user must sign in with the named command, such as
    /// `ag-harness login chatgpt`, before the provider can serve requests.
    SignInRequired(&'static str),
    /// The server reports that the model cannot call tools, which every
    /// harness turn needs.
    NoToolSupport,
}

/// Context window in tokens turns use on a model of a local server that
/// reports no window for it, or whose reported window the user overrides.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConfiguredContextWindow {
    /// The user declared the window with `OPENAI_COMPATIBLE_CONTEXT_WINDOW`.
    Declared(u64),
    /// Nothing declares the window, so the harness assumes its default.
    Default(u64),
}

/// One harness model a user can choose, with its cost, readiness, and
/// context window.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HarnessModelOption {
    /// Who pays for the model's tokens, and how much.
    pub cost: ModelCost,
    /// Context window in tokens the model supports, when the server reports
    /// it.
    pub context_window: Option<u64>,
    /// Context window turns use in place of a reported one, or `None` for a
    /// hosted model, for a model whose reported window applies, and for an
    /// Ollama model not loaded yet, whose running window is read from the
    /// server before each turn.
    pub configured_context_window: Option<ConfiguredContextWindow>,
    /// Context window in tokens the server currently runs the model with,
    /// when it reports one. It can be smaller than
    /// [`Self::context_window`], such as Ollama's 4,096-token default.
    pub loaded_context_window: Option<u64>,
    /// Model sessions run.
    pub model: AgentModel,
    /// Provider or server display name, such as `Ollama` or `Kimi`.
    pub provider: String,
    /// Whether the model can run a turn now.
    pub status: HarnessModelStatus,
    /// Whether the provider may train its models on the prompts and
    /// completions, which its discounted contributor tier requires.
    pub trains_on_prompts: bool,
}

impl HarnessModelOption {
    /// Returns whether the model can run a turn now.
    #[must_use]
    pub fn is_ready(&self) -> bool {
        self.status == HarnessModelStatus::Ready
    }
}

/// Returns the model new harness sessions start on.
///
/// The user's last explicit choice, `remembered`, wins while it can run, and
/// a remembered local model wins even while its server is unreachable, so a
/// stopped server never moves new sessions onto a paid provider. Without one,
/// the first ready local model is preferred over the first ready paid model.
/// A model that still needs a key or a sign-in is never chosen, so without a
/// ready model this returns `None` and the harness offers no default.
#[must_use]
pub fn default_harness_model(
    options: &[HarnessModelOption],
    remembered: Option<AgentModel>,
) -> Option<AgentModel> {
    let remembered_option =
        remembered.and_then(|model| options.iter().find(|option| option.model == model));
    match (remembered, remembered_option) {
        (Some(model), Some(option)) if option.is_ready() => return Some(model),
        (Some(model @ AgentModel::OpenAiCompatible(_)), None) => return Some(model),
        _ => {}
    }

    let first_ready = |is_paid: bool| {
        options
            .iter()
            .find(|option| option.cost.is_paid() == is_paid && option.is_ready())
    };

    first_ready(false)
        .or_else(|| first_ready(true))
        .map(|option| option.model)
}

#[cfg(test)]
#[path = "harness_model_test.rs"]
mod tests;
