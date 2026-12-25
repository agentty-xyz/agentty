//! Shared prompt-shaping helpers for agent-facing markdown prompts.

use std::path::{Path, PathBuf};
use std::process::Command;

use ag_contracts::{AgentDefinitionPromptUpdate, TaskContext, TaskMilestone, TurnRequest};
use ag_protocol::{
    GraphDirective, GraphDirectiveKind, GraphDirectiveNode, OrchestratorBrief,
    ProtocolRequestProfile, ProtocolSchemaInstructionMode, TurnPrompt, TurnPromptAttachment,
    TurnPromptContentPart, escaped_json, escaped_json_string, is_hidden_character,
    prepend_harness_protocol_instructions as protocol_prepend_harness_instructions,
    prepend_protocol_instructions as protocol_prepend_instructions,
    prepend_protocol_refresh_reminder as protocol_prepend_refresh_reminder,
    prepend_response_contract as protocol_prepend_response_contract, split_turn_prompt_content,
};
use askama::Template;

use super::backend::{AgentBackendError, BuildCommandRequest};
use super::instruction::InstructionDeliveryMode;

/// Askama view model for rendering resume prompts with prior transcript text.
#[derive(Template)]
#[template(path = "resume_with_transcript_prompt.md", escape = "none")]
struct ResumeWithTranscriptPromptTemplate<'a> {
    /// New prompt content appended after the replayed transcript.
    prompt: &'a str,
    /// Prior transcript text replayed into the follow-up prompt.
    transcript: &'a str,
}

/// Askama view model for placing agent instructions before a turn.
#[derive(Template)]
#[template(path = "agent_profile_prompt.md", escape = "none")]
struct AgentDefinitionPromptTemplate<'a> {
    /// Markdown heading describing a bootstrap or delta update.
    heading: &'a str,
    /// Agent instructions or clearing guidance.
    agent_profile: &'a str,
    /// Remaining turn prompt content.
    prompt: &'a str,
}

/// Askama view model for placing response-style guidance before a turn.
#[derive(Template)]
#[template(path = "response_style_prompt.md", escape = "none")]
struct ResponseStylePromptTemplate<'a> {
    /// Guidance corresponding to the selected response style.
    instruction: &'a str,
    /// Remaining turn prompt content.
    prompt: &'a str,
}

/// Askama view model for placing an orchestrator brief, fenced as untrusted
/// data, and the rules for graph directives before a turn.
#[derive(Template)]
#[template(path = "orchestrator_brief_prompt.md", escape = "none")]
struct OrchestratorBriefPromptTemplate<'a> {
    /// The brief as one JSON object that cannot close its block.
    brief: &'a str,
    /// Whether the host started the turn without the user.
    is_host_started: bool,
    /// Directive kinds the host applies on this turn; none means the turn
    /// may only describe the graphs.
    kinds: &'a [GraphDirectiveKind],
    /// Most provider calls one `extend_budget` directive adds.
    max_calls: u32,
    /// Most directives the host reads from one response.
    max_directives: usize,
    /// Most nodes one directive adds.
    max_nodes: usize,
    /// Most `start_graph` and `expand_graph` directives in one response.
    max_structural: usize,
    /// Longest node identifier, in characters.
    node_id_max_chars: usize,
    /// Remaining turn prompt content.
    prompt: &'a str,
    /// Longest node task, in bytes.
    task_max_bytes: usize,
    /// Longest answer text, in bytes.
    text_max_bytes: usize,
}

impl OrchestratorBriefPromptTemplate<'_> {
    /// Whether the turn may use the directive kind named `name`.
    fn offers(&self, name: &str) -> bool {
        self.kinds.iter().any(|kind| kind.as_str() == name)
    }

    /// Whether the turn may use a kind that adds nodes.
    fn adds_nodes(&self) -> bool {
        self.kinds.iter().any(|kind| kind.is_structural())
    }
}

/// Askama view model for placing a task's milestone, fenced as reference
/// data, before a turn.
#[derive(Template)]
#[template(path = "task_milestone_prompt.md", escape = "none")]
struct TaskMilestonePromptTemplate<'a> {
    /// The milestone as one JSON object that cannot close its block.
    milestone: &'a str,
    /// Remaining turn prompt content.
    prompt: &'a str,
}

/// Askama view model for placing the claimed task's full context, fenced as
/// reference data, before a turn.
#[derive(Template)]
#[template(path = "task_context_prompt.md", escape = "none")]
struct TaskContextPromptTemplate<'a> {
    /// The task context as one JSON object that cannot close its block.
    context: &'a str,
    /// Remaining turn prompt content.
    prompt: &'a str,
    /// Whether the turn's agent can record a decision on the task.
    records_decisions: bool,
}

/// Shared prompt preparation input for one transport turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PromptPreparationRequest<'a> {
    /// Delivery mode selected for the current provider attempt.
    pub instruction_delivery_mode: InstructionDeliveryMode,
    /// Current agent body used for full instruction bootstraps.
    pub agent_profile_prompt: Option<&'a str>,
    /// Agent change, including clearing guidance during full bootstraps.
    pub agent_profile_update: &'a AgentDefinitionPromptUpdate,
    /// Base user prompt before replay wrapping and protocol instructions.
    pub prompt: &'a str,
    /// Protocol family that determines the rendered instruction envelope.
    pub protocol_profile: ProtocolRequestProfile,
    /// Prior transcript text available for replay.
    pub replay_transcript: Option<&'a str>,
    /// Schema guidance mode selected from the provider's structured-output
    /// capability.
    pub schema_instruction_mode: ProtocolSchemaInstructionMode,
    /// Workspace policy a full bootstrap carries, fixed by the backend so
    /// every turn of a session gets the same one.
    pub workspace_policy: WorkspacePolicy,
    /// Workspace folder rendered into the isolation contract as the root
    /// for project edits, with an exception for tool-managed support state.
    /// `None` for a request that does not use its workspace, such as text
    /// generation: its prompt carries the response contract alone.
    pub workspace_root: Option<&'a Path>,
}

impl PromptPreparationRequest<'_> {
    /// Prepends the full instruction contract, with the workspace policy
    /// this request selects, to `prompt`.
    fn prepend_bootstrap(&self, prompt: &str, workspace_root: &Path) -> String {
        match self.workspace_policy {
            WorkspacePolicy::Full => protocol_prepend_instructions(
                prompt,
                self.protocol_profile,
                self.schema_instruction_mode,
                workspace_root,
            ),
            WorkspacePolicy::Harness => protocol_prepend_harness_instructions(
                prompt,
                self.protocol_profile,
                self.schema_instruction_mode,
            ),
        }
    }
}

/// Workspace policy carried by a full instruction bootstrap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WorkspacePolicy {
    /// The full policy naming the workspace root, for CLI and app-server
    /// backends, which enforce none of it themselves.
    Full,
    /// The shorter policy of the native Harness, whose tool descriptions
    /// and sandbox state or enforce the rest.
    Harness,
}

/// Controls which directories CLI prompt transports expose as filesystem access
/// roots.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CliPromptAccessRootMode {
    /// Expose only attachment parent directories.
    AttachmentsOnly,
    /// Expose the workspace folder first, then attachment parent directories.
    WorkspaceThenAttachments,
}

/// Applies transcript replay and protocol instructions to one prompt.
///
/// A request without a workspace root is answered from its prompt alone, so
/// it gets the response contract without workspace policy, agent
/// instructions, or transcript replay, whatever its delivery mode.
///
/// # Errors
/// Returns an error when replay or instruction templates fail to render.
pub(crate) fn prepare_prompt_text(
    request: PromptPreparationRequest<'_>,
) -> Result<String, AgentBackendError> {
    let Some(workspace_root) = request.workspace_root else {
        return Ok(protocol_prepend_response_contract(
            request.prompt,
            request.protocol_profile,
            request.schema_instruction_mode,
        ));
    };

    // A full bootstrap can refresh policy inside retained provider/native
    // history. Clearing must survive that refresh as well as delta delivery.
    let agent_profile_prompt = if matches!(
        request.agent_profile_update,
        AgentDefinitionPromptUpdate::Clear
    ) {
        Some(cleared_agent_instructions())
    } else {
        request.agent_profile_prompt
    };
    match request.instruction_delivery_mode {
        InstructionDeliveryMode::BootstrapFull => {
            let prompt = prepend_agent_profile_prompt(request.prompt, agent_profile_prompt)?;

            Ok(request.prepend_bootstrap(&prompt, workspace_root))
        }
        InstructionDeliveryMode::DeltaOnly => {
            let prompt =
                prepend_agent_profile_update(request.prompt, request.agent_profile_update)?;

            Ok(protocol_prepend_refresh_reminder(
                &prompt,
                request.protocol_profile,
                workspace_root,
            ))
        }
        InstructionDeliveryMode::BootstrapWithReplay => {
            let prompt = build_resume_prompt(request.prompt, request.replay_transcript)?;
            let prompt = prepend_agent_profile_prompt(&prompt, agent_profile_prompt)?;

            Ok(request.prepend_bootstrap(&prompt, workspace_root))
        }
    }
}

/// Builds a resume prompt that optionally prepends previous transcript text.
///
/// # Errors
/// Returns an error if Askama template rendering fails.
pub(crate) fn build_resume_prompt(
    prompt: &str,
    replay_transcript: Option<&str>,
) -> Result<String, AgentBackendError> {
    let Some(transcript) = replay_transcript
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return Ok(prompt.to_string());
    };

    let transcript = serde_json::json!(transcript).to_string();
    let template = ResumeWithTranscriptPromptTemplate {
        prompt,
        transcript: &transcript,
    };

    render_template(&template)
}

/// Builds the full prompt text for a CLI provider.
///
/// This shared helper keeps attachment placeholder rendering and provider
/// protocol preparation in one place for both argv and stdin transports while
/// preserving backend-specific error labels.
///
/// # Errors
/// Returns an error when attachment path rendering, resume wrapping, or
/// protocol prompt rendering fails.
pub(crate) fn build_cli_prompt_text(
    request: BuildCommandRequest<'_>,
    schema_instruction_mode: ProtocolSchemaInstructionMode,
    backend_display_name: &str,
) -> Result<String, AgentBackendError> {
    let prompt =
        render_prompt_with_local_images(request.prompt, request.attachments, backend_display_name)?;

    prepare_prompt_text(PromptPreparationRequest {
        instruction_delivery_mode: if request.replay_transcript.is_some() {
            InstructionDeliveryMode::BootstrapWithReplay
        } else {
            InstructionDeliveryMode::BootstrapFull
        },
        agent_profile_prompt: request.agent_profile_prompt,
        agent_profile_update: request.agent_profile_update,
        prompt: &prompt,
        protocol_profile: request.request_kind.protocol_profile(),
        replay_transcript: request.replay_transcript,
        schema_instruction_mode,
        workspace_policy: WorkspacePolicy::Full,
        workspace_root: request
            .request_kind
            .uses_workspace()
            .then_some(request.folder),
    })
}

/// Returns the prompt of `request` with the standing context of interactive
/// session turns prepended: the task's milestone, when the session's task
/// has one, then the orchestrator brief, when the turn orchestrates the
/// session's graphs, then response-style guidance. Every session turn
/// carries them, so they survive context compaction and resumed provider
/// conversations; other request profiles keep their prompt unchanged.
pub(crate) fn session_turn_prompt(request: &TurnRequest) -> Result<TurnPrompt, AgentBackendError> {
    let mut prompt = request.prompt.clone();
    if request.request_kind.protocol_profile() == ProtocolRequestProfile::SessionTurn {
        let prompt_text = prompt.agent_text();
        let template = ResponseStylePromptTemplate {
            instruction: request.response_style.prompt_instruction(),
            prompt: &prompt_text,
        };
        let styled = render_template(&template)?;
        let orchestrated = match request.orchestrator_brief.as_ref() {
            Some(brief) => render_template(&OrchestratorBriefPromptTemplate {
                brief: &fenced_brief(brief),
                is_host_started: brief.is_host_started,
                kinds: &brief.directive_kinds,
                max_calls: GraphDirective::MAX_CALLS,
                max_directives: GraphDirective::MAX_PER_RESPONSE,
                max_nodes: GraphDirective::MAX_NODES,
                max_structural: GraphDirective::MAX_STRUCTURAL_PER_RESPONSE,
                node_id_max_chars: GraphDirectiveNode::ID_MAX_CHARS,
                prompt: &styled,
                task_max_bytes: GraphDirectiveNode::TASK_MAX_BYTES,
                text_max_bytes: GraphDirective::TEXT_MAX_BYTES,
            })
            .map(|rendered| without_blank_runs_before_status(&rendered))?,
            None => styled,
        };
        let records_decisions = request
            .sync_mcp
            .as_ref()
            .is_some_and(|server| server.records_decisions);
        let with_task_context = match request.task_context.as_ref().and_then(fenced_task_context) {
            Some(context) => render_template(&TaskContextPromptTemplate {
                context: &context,
                prompt: &orchestrated,
                records_decisions,
            })?,
            None => orchestrated,
        };
        prompt.text = match request.task_milestone.as_ref().and_then(fenced_milestone) {
            Some(milestone) => render_template(&TaskMilestonePromptTemplate {
                milestone: &milestone,
                prompt: &with_task_context,
            })?,
            None => with_task_context,
        };
    }

    Ok(prompt)
}

/// Returns `brief` as the one-line JSON object its prompt block holds.
///
/// Every string in it is untrusted, so each is normalized as a milestone
/// goal is, keeping line breaks as `\n`, and every key and string is then
/// encoded by [`escaped_json`]: nothing inside can close the block, forge a
/// heading, or form a path mention or image placeholder. The host bounds
/// the brief's size before it reaches the request.
fn fenced_brief(brief: &OrchestratorBrief) -> String {
    let mut value = serde_json::to_value(brief).unwrap_or_default();
    normalize_strings(&mut value);

    escaped_json(&value)
}

/// Returns the rendered brief section with the blank lines that the
/// template's unused directive rules leave collapsed into one, up to the
/// template's own `<orchestrator-status>` tag; the brief and the prompt
/// after it stay as they are.
fn without_blank_runs_before_status(rendered: &str) -> String {
    let (rules, rest) = rendered
        .split_once("<orchestrator-status>")
        .unwrap_or((rendered, ""));
    let mut collapsed = String::with_capacity(rendered.len());
    for line in rules.split_inclusive('\n') {
        let is_blank = line.trim().is_empty();
        if !(is_blank && (collapsed.is_empty() || collapsed.ends_with("\n\n"))) {
            collapsed.push_str(if is_blank { "\n" } else { line });
        }
    }

    format!("{collapsed}<orchestrator-status>{rest}")
}

/// Normalizes every string inside `value` with [`normalized_text`].
fn normalize_strings(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::String(text) => *text = normalized_text(text, usize::MAX, '\n'),
        serde_json::Value::Array(items) => items.iter_mut().for_each(normalize_strings),
        serde_json::Value::Object(fields) => fields.values_mut().for_each(normalize_strings),
        _ => {}
    }
}

/// Returns `milestone` as the one-line JSON object its prompt block holds,
/// or `None` when its title has nothing printable.
///
/// The text is untrusted, so it is normalized and then encoded so that it
/// cannot leave or forge the block: control and invisible formatting
/// characters are dropped, line breaks are folded (into spaces in the
/// title, into `\n` in the goal), and JSON encoding escapes quotes,
/// backslashes, and line breaks. `<`, `>`, and `&` are escaped as well, so
/// no tag can close the block, and `@`, `[`, and `]`, so prompt rendering
/// finds no path mention or image placeholder inside it.
fn fenced_milestone(milestone: &TaskMilestone) -> Option<String> {
    let title = normalized_text(&milestone.title, TaskMilestone::MAX_TITLE_CHARS, ' ');
    if title.is_empty() {
        return None;
    }
    let goal = normalized_text(&milestone.goal, TaskMilestone::MAX_GOAL_CHARS, '\n');

    Some(format!(
        "{{\"number\":{},\"title\":{},\"goal\":{}}}",
        milestone.number,
        escaped_json_string(&title),
        escaped_json_string(&goal)
    ))
}

#[derive(serde::Serialize)]
struct FencedTaskContext {
    #[serde(skip_serializing_if = "Option::is_none")]
    number: Option<u64>,
    brief: String,
    acceptance_criteria: Vec<String>,
    depends_on: Vec<FencedTaskDependency>,
    links: Vec<FencedTaskLink>,
    #[serde(skip_serializing_if = "Option::is_none")]
    human_input: Option<FencedTaskHumanInput>,
}

#[derive(serde::Serialize)]
struct FencedTaskDependency {
    number: u64,
    state: String,
    title: String,
}

#[derive(serde::Serialize)]
struct FencedTaskLink {
    #[serde(skip_serializing_if = "Option::is_none")]
    label: Option<String>,
    target: String,
}

#[derive(serde::Serialize)]
struct FencedTaskHumanInput {
    recorded_at_ms: u64,
    recorded_by: String,
    text: String,
}

/// Returns `context` as the one-line JSON object its prompt block holds,
/// or `None` when nothing but the number is printable.
fn fenced_task_context(context: &TaskContext) -> Option<String> {
    let brief = normalized_text(&context.brief, TaskContext::MAX_BRIEF_CHARS, '\n');
    let acceptance_criteria: Vec<String> = context
        .acceptance_criteria
        .iter()
        .map(|criterion| {
            normalized_text(criterion, TaskContext::MAX_ACCEPTANCE_CRITERION_CHARS, ' ')
        })
        .filter(|criterion| !criterion.is_empty())
        .take(TaskContext::MAX_ACCEPTANCE_CRITERIA)
        .collect();
    let depends_on: Vec<FencedTaskDependency> = context
        .depends_on
        .iter()
        .take(TaskContext::MAX_DEPENDS_ON)
        .map(|dep| FencedTaskDependency {
            number: dep.number,
            state: normalized_text(&dep.state, 40, ' '),
            title: normalized_text(&dep.title, TaskContext::MAX_TITLE_CHARS, ' '),
        })
        .collect();
    let links: Vec<FencedTaskLink> = context
        .links
        .iter()
        .filter_map(|link| {
            let target = normalized_text(&link.target, TaskContext::MAX_LINK_TARGET_CHARS, ' ');
            if target.is_empty() {
                return None;
            }
            let label = link
                .label
                .as_deref()
                .map(|raw| normalized_text(raw, TaskContext::MAX_LINK_LABEL_CHARS, ' '))
                .filter(|cleaned| !cleaned.is_empty());

            Some(FencedTaskLink { label, target })
        })
        .take(TaskContext::MAX_LINKS)
        .collect();
    let human_input = context.human_input.as_ref().and_then(|input| {
        let recorded_by = normalized_text(&input.recorded_by, TaskContext::MAX_LOGIN_CHARS, ' ');
        let text = normalized_text(&input.text, TaskContext::MAX_HUMAN_INPUT_TEXT_CHARS, '\n');
        if recorded_by.is_empty() && text.is_empty() {
            return None;
        }

        Some(FencedTaskHumanInput {
            recorded_at_ms: input.recorded_at_ms,
            recorded_by,
            text,
        })
    });
    if brief.is_empty()
        && acceptance_criteria.is_empty()
        && depends_on.is_empty()
        && links.is_empty()
        && human_input.is_none()
    {
        return None;
    }
    let payload = FencedTaskContext {
        number: context.number,
        brief,
        acceptance_criteria,
        depends_on,
        links,
        human_input,
    };
    let value = serde_json::to_value(payload).ok()?;

    Some(escaped_json(&value))
}

/// Returns `text` with every line break replaced by `line_break`, tabs by
/// spaces, and other control or invisible formatting characters removed,
/// without outer whitespace and cut to `max_chars` characters.
fn normalized_text(text: &str, max_chars: usize, line_break: char) -> String {
    let text = text.replace("\r\n", "\n");
    let text: String = text
        .chars()
        .filter_map(|character| match character {
            '\n' | '\r' | '\u{0085}' | '\u{2028}' | '\u{2029}' => Some(line_break),
            '\t' => Some(' '),
            character if is_hidden_character(character) => None,
            character => Some(character),
        })
        .collect();
    let text: String = text.trim().chars().take(max_chars).collect();

    text.trim_end().to_string()
}

/// Prepends current agent instructions to one full bootstrap prompt.
fn prepend_agent_profile_prompt(
    prompt: &str,
    agent_profile_prompt: Option<&str>,
) -> Result<String, AgentBackendError> {
    let Some(agent_profile) = agent_profile_prompt
        .map(str::trim)
        .filter(|agent_profile| !agent_profile.is_empty())
    else {
        return Ok(prompt.to_string());
    };
    let template = AgentDefinitionPromptTemplate {
        heading: "# Agent",
        agent_profile,
        prompt,
    };

    render_template(&template)
}

/// Explicitly withdraws removed session instructions while preserving user
/// input.
fn cleared_agent_instructions() -> &'static str {
    include_str!("template/cleared_agent_instructions_prompt.txt").trim_end_matches('\n')
}

/// Prepends one changed or cleared agent instruction for delta mode.
fn prepend_agent_profile_update(
    prompt: &str,
    agent_profile_update: &AgentDefinitionPromptUpdate,
) -> Result<String, AgentBackendError> {
    let agent_profile = match agent_profile_update {
        AgentDefinitionPromptUpdate::Clear => cleared_agent_instructions(),
        AgentDefinitionPromptUpdate::Set(agent_profile) => agent_profile.trim(),
        AgentDefinitionPromptUpdate::Unchanged => return Ok(prompt.to_string()),
    };
    let template = AgentDefinitionPromptTemplate {
        heading: "# Agent Update",
        agent_profile,
        prompt,
    };

    render_template(&template)
}

/// Appends CLI prompt filesystem access roots as `--add-dir` arguments.
///
/// Claude only needs pasted-image parent directories because its process
/// working directory is already the session workspace. Antigravity derives its
/// editable workspace from ordered `--add-dir` roots, so it uses
/// [`CliPromptAccessRootMode::WorkspaceThenAttachments`] to keep the workspace
/// root first.
pub(crate) fn append_cli_prompt_access_directories(
    command: &mut Command,
    workspace_folder: &Path,
    attachments: &[TurnPromptAttachment],
    root_mode: CliPromptAccessRootMode,
) {
    for directory in cli_prompt_access_directories(workspace_folder, attachments, root_mode) {
        command.arg("--add-dir").arg(directory);
    }
}

/// Replaces inline image placeholders with provider-usable local image paths.
///
/// The function preserves attachment ordering through prompt content parsing
/// and appends any orphaned attachments that no longer have a placeholder in
/// the prompt text.
///
/// # Errors
/// Returns an error when any local image path is not valid UTF-8.
pub(crate) fn render_prompt_with_local_images(
    prompt: &str,
    attachments: &[TurnPromptAttachment],
    backend_display_name: &str,
) -> Result<String, AgentBackendError> {
    if attachments.is_empty() {
        return Ok(prompt.to_string());
    }

    let mut rendered_prompt = String::new();

    for content_part in split_turn_prompt_content(prompt, attachments) {
        match content_part {
            TurnPromptContentPart::Text(text) => rendered_prompt.push_str(text),
            TurnPromptContentPart::Attachment(attachment) => {
                let attachment_path = attachment_path_for_prompt(backend_display_name, attachment)?;
                rendered_prompt.push_str(&attachment_path);
            }
            TurnPromptContentPart::OrphanAttachment(attachment) => {
                if !rendered_prompt.is_empty()
                    && rendered_prompt
                        .chars()
                        .last()
                        .is_some_and(|character| !character.is_whitespace())
                {
                    rendered_prompt.push('\n');
                }

                rendered_prompt.push_str(&attachment_path_for_prompt(
                    backend_display_name,
                    attachment,
                )?);
                rendered_prompt.push('\n');
            }
        }
    }

    Ok(rendered_prompt)
}

/// Returns ordered filesystem access roots for CLI prompt image access.
///
/// Directory paths are deduplicated and sorted for deterministic subprocess
/// argument ordering. When `root_mode` requests the workspace, the session
/// folder appears before attachment directories and is never duplicated.
pub(crate) fn cli_prompt_access_directories(
    workspace_folder: &Path,
    attachments: &[TurnPromptAttachment],
    root_mode: CliPromptAccessRootMode,
) -> Vec<PathBuf> {
    let mut attachment_directories = attachments
        .iter()
        .filter_map(|attachment| attachment.local_image_path.parent())
        .map(ToOwned::to_owned)
        .collect::<Vec<_>>();
    attachment_directories.sort();
    attachment_directories.dedup();

    if matches!(root_mode, CliPromptAccessRootMode::AttachmentsOnly) {
        return attachment_directories;
    }

    attachment_directories
        .retain(|attachment_directory| attachment_directory.as_path() != workspace_folder);

    let mut workspace_directories = Vec::with_capacity(attachment_directories.len() + 1);
    workspace_directories.push(workspace_folder.to_path_buf());
    workspace_directories.extend(attachment_directories);

    workspace_directories
}

/// Returns one attachment path for prompt injection as strict UTF-8 text.
///
/// # Errors
/// Returns an error when the attachment path cannot be represented as UTF-8.
fn attachment_path_for_prompt(
    backend_display_name: &str,
    attachment: &TurnPromptAttachment,
) -> Result<String, AgentBackendError> {
    attachment
        .local_image_path
        .to_str()
        .map(ToOwned::to_owned)
        .ok_or_else(|| {
            AgentBackendError::command_build(format_args!(
                "{backend_display_name} prompt image path is not valid UTF-8"
            ))
        })
}

/// Renders one Askama markdown template and trims the trailing newline added
/// by file-based templates.
///
/// Askama's API returns a `Result`, but these templates only interpolate
/// `&str` fields without filters into a `String`, so rendering cannot fail
/// in practice; the error is still mapped rather than unwrapped.
fn render_template(template: &impl Template) -> Result<String, AgentBackendError> {
    let rendered = template
        .render()
        .map_err(AgentBackendError::command_build)?;

    Ok(rendered.trim_end().to_string())
}

#[cfg(test)]
#[path = "prompt_test.rs"]
mod tests;
