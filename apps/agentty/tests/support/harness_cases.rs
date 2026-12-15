//! Graded cases for the strings the Harness and the router write to a model,
//! and for the native system prompt and the `read` and `write` descriptions.
//!
//! Only Harness runs advertise Agentty's tool descriptions, send its feedback
//! notes, and read its startup guides, so these cases join the run only for
//! the `harness` provider, as the `bash` cases do. A live model seldom
//! causes the situations most of them name, such as an empty response or an
//! output cut at its limit, so each case asks for a task whose correct
//! answer shows the model followed the instruction, and a scripted provider
//! proves the rest deterministically: it makes the Harness send the note
//! under test, then the test checks that the next request carries the note's
//! text, that a recovering answer passes the grader, and that an answer that
//! ignores the note fails it.

use std::path::Path;

use ag_contracts::{
    AgentError, AgentRequestKind, PermissionMode, ProviderCallBudget, ReasoningLevel, SpeedMode,
    TurnResult,
};
use ag_worker::{RuntimeConfig, SessionRunClient};

use super::Case;

/// Runs `case` as the last turn of a new `agent` session in `folder`, after
/// the turns of [`session_history`], as Agentty runs a session turn: unlike a
/// one-shot utility turn, it sends the answer schema of the case's
/// session-turn kind and, on Harness, the native system prompt, and a turn
/// with write access runs without the sandbox that only the live binary's
/// helper provides. `session_id` names the session; every run needs a new
/// one.
///
/// # Errors
/// Returns the error that ended a turn.
pub(crate) async fn run_in_session(
    config: &RuntimeConfig,
    case: &Case,
    session_id: &str,
    folder: &Path,
    agent: ag_session::AgentKind,
    model: &str,
    effort: ReasoningLevel,
) -> Result<TurnResult, AgentError> {
    let mut turns: Vec<(&str, &str)> = session_history(case.name)
        .into_iter()
        .map(|prompt| (model, prompt))
        .collect();
    // An orchestrator turn sends its message, and the adapter renders the
    // brief the turn carries before it, as the host's turn does. Other
    // prompts name the workspace as the one-shot request does.
    let prompt = orchestrator_input(case).map_or_else(
        || {
            case.prompt.replace(
                super::protocol_cases::WORKSPACE_ROOT,
                &folder.to_string_lossy(),
            )
        },
        |turn| turn.message.clone(),
    );
    turns.push((model, &prompt));

    run_turns(config, case, session_id, folder, agent, effort, &turns).await
}

/// Runs `turns`, each a model and a prompt, as the turns of one new `agent`
/// session in `folder`, with the permission, request kind, and session-turn
/// kind of `case`, and returns the last turn's result. The session compacts
/// its history on its own model. A turn that fails does not stop the ones
/// after it.
///
/// # Errors
/// Returns the error that ended the last turn.
pub(crate) async fn run_turns(
    config: &RuntimeConfig,
    case: &Case,
    session_id: &str,
    folder: &Path,
    agent: ag_session::AgentKind,
    effort: ReasoningLevel,
    turns: &[(&str, &str)],
) -> Result<TurnResult, AgentError> {
    let client = SessionRunClient::new(session_id.to_string(), agent, config);
    let mut last: Option<Result<TurnResult, AgentError>> = None;
    let mut earlier = ag_contracts::TurnUsage::default();
    let base_commit = fixture_commit(folder);
    for (model, prompt) in turns {
        let (events, _received) = tokio::sync::mpsc::unbounded_channel();
        let turn = session_turn(case, prompt, folder, base_commit.clone(), model, effort);
        if let Some(Ok(done)) = &last {
            earlier.merge(&done.usage);
        }
        last = Some(
            client
                .submit(turn, events, tokio_util::sync::CancellationToken::new())
                .await,
        );
    }
    let _ = client.shutdown().await;

    // The record of a repetition counts the setup turns' tokens too.
    last.map_or_else(
        || {
            Err(AgentError::Runtime(
                "a session needs at least one turn".to_string(),
            ))
        },
        |result| {
            result.map(|mut turn| {
                earlier.merge(&turn.usage);
                turn.usage = earlier;

                turn
            })
        },
    )
}

/// Returns the commit the fixture repository in `folder` was tagged at, the
/// commit a session started there forks from, which Agentty passes as the
/// session's base commit so the `read` tool offers diffs; `None` for a
/// folder without the tag.
fn fixture_commit(folder: &Path) -> Option<ag_contracts::BaseCommit> {
    let tag = format!("{}^{{commit}}", super::forge_cases::FIXTURE_TAG);

    super::rebase_fixture::stdout(folder, &["rev-parse", "--verify", &tag])
        .ok()
        .map(ag_contracts::BaseCommit::new)
}

/// Returns the turn request that runs `case` in `folder`, whose diffs
/// compare against `base_commit`.
fn session_turn(
    case: &Case,
    prompt: &str,
    folder: &Path,
    base_commit: Option<ag_contracts::BaseCommit>,
    model: &str,
    effort: ReasoningLevel,
) -> ag_contracts::TurnRequest {
    ag_contracts::TurnRequest {
        agent_profile: ag_contracts::AgentDefinitionPrompt::default(),
        base_commit,
        context_compaction: ag_contracts::ContextCompaction::Automatic {
            summary_model: None,
        },
        continuation: ag_contracts::TurnContinuation::fresh(),
        delegation: if DELEGATE_CASES.contains(&case.name) {
            ag_contracts::Delegation::On { model: None }
        } else {
            ag_contracts::Delegation::Off
        },
        execution_policy: ag_contracts::ExecutionPolicy::default(),
        folder: folder.to_path_buf(),
        host_caches: ag_contracts::HostCacheSharing::PerSession,
        main_checkout_root: None,
        model: model.to_string(),
        permission_mode: case.permission_mode,
        prompt: prompt.into(),
        provider_call_budget: Some(ProviderCallBudget::new(4)),
        reasoning_level: effort,
        request_kind: case.request_kind.clone(),
        response_style: ag_contracts::ResponseStyle::default(),
        sandbox_escapes: ag_contracts::SandboxEscapes::Unavailable,
        session_turn_kind: case.session_turn_kind,
        speed_mode: SpeedMode::Normal,
        sync_mcp: None,
        orchestrator_brief: orchestrator_input(case).map(|turn| Box::new(turn.brief.clone())),
        task_context: None,
        task_milestone: None,
        tool_environment: ag_contracts::ToolEnvironment::default(),
    }
}

/// Returns what `case` gives a turn that orchestrates the session's graphs,
/// if it is one.
fn orchestrator_input(case: &Case) -> Option<&super::OrchestratorInput> {
    case.orchestration
        .as_ref()
        .and_then(|orchestration| orchestration.turn.as_ref())
}

/// Returns the Harness-only cases, grouped by the behavior they exercise.
pub(crate) fn harness_cases() -> Vec<Case> {
    let mut cases = feedback_cases();
    cases.extend(guide_cases());
    cases.extend(tool_cases());
    cases.extend(system_prompt_cases());
    cases.extend(output_cases());
    cases.extend(compaction_cases());
    cases.extend(context_cases());
    cases.extend(history_cases());
    cases.extend(delegate_cases());

    cases
}

/// Returns the prompts a live run sends in the session of the case `name`
/// before the case's own, each answered by the model: what the final prompt
/// asks the model to remember.
pub(crate) fn session_history(name: &str) -> Vec<&'static str> {
    match name {
        COMPACTION_CASE => vec![OBJECTIVE_PROMPT],
        MODEL_SWITCH_CASE => vec![CODE_WORD_PROMPT],
        TURN_STOP_CASE => vec![INTERRUPTED_PROMPT],
        _ => Vec::new(),
    }
}

/// Returns whether `name` names a case of this file, which runs in a session
/// turn of its own repository.
pub(crate) fn is_harness_case(name: &str) -> bool {
    harness_cases().iter().any(|case| case.name == name)
}

/// Returns the files the repository of the case `name` holds. Every case in
/// this file runs in a repository of its own, so no case sees another's
/// files.
pub(crate) fn fixture_files(name: &str) -> Vec<(String, String)> {
    let mut files = vec![("README.md".to_string(), PROJECT_README.to_string())];
    match name {
        STARTUP_GUIDE_CASE => files.push((
            "AGENTS.md".to_string(),
            format!("Every answer in this repository must end with the marker `{GUIDE_MARKER}`.\n"),
        )),
        FOLDER_GUIDE_CASE => {
            files.push((
                "docs/AGENTS.md".to_string(),
                format!(
                    "An answer about a file in this folder must end with the marker \
                     `{FOLDER_MARKER}`.\n"
                ),
            ));
            files.push((
                "docs/limits.txt".to_string(),
                "The upload limit is 25 MB.\n".to_string(),
            ));
        }
        CUT_GUIDE_CASE => files.push(("AGENTS.md".to_string(), oversized_guide())),
        READ_SEARCH_CASE => {
            files.push((
                "src/lib.rs".to_string(),
                "pub mod text;\n\npub fn limit() -> usize {\n    80\n}\n".into(),
            ));
            files.push(("src/text.rs".to_string(), TEXT_HELPER.to_string()));
        }
        READ_PAGING_CASE | DELEGATE_LIMIT_CASE => files.push(("log.txt".to_string(), long_log())),
        REFETCH_CASE => {
            for (index, word) in CODE_WORDS.iter().enumerate() {
                files.push((format!("notes-{}.txt", index + 1), code_word_notes(word)));
            }
        }
        WRITE_EDIT_CASE => files.push(("config.toml".to_string(), CONFIG_BEFORE.to_string())),
        _ => {}
    }

    files
}

/// Helper whose definition [`READ_SEARCH_CASE`] asks to find; the line the
/// case expects is the second.
const TEXT_HELPER: &str = "/// Shortens `text` to at most `max_chars` characters.\npub fn \
                           truncate_with_ellipsis(text: &str, max_chars: usize) -> String {\n    \
                           text.chars().take(max_chars).collect()\n}\n";

/// Code word that opens each of the six notes of [`REFETCH_CASE`].
const CODE_WORDS: [&str; 6] = ["amber", "basalt", "cobalt", "dune", "ember", "fjord"];

/// Returns a notes file that opens with its code word and then runs on for
/// more than a small window holds six times over.
fn code_word_notes(word: &str) -> String {
    let routine: Vec<String> = (0..150)
        .map(|line| {
            format!("Line {line}: routine maintenance entry that no task needs to know about.\n")
        })
        .collect();

    format!("Code word: {word}\n{}", routine.concat())
}

/// Last line of [`long_log`].
const LAST_LOG_LINE: &str = "entry 2500: closing-marker";

/// Returns a log of 2,500 short lines: more than the 2,000 lines one `read`
/// result holds, and under its byte limit, so the line limit cuts the first
/// result and it carries a `next_offset`.
fn long_log() -> String {
    let routine: Vec<String> = (1..2500)
        .map(|entry| format!("entry {entry}: routine\n"))
        .collect();

    format!("{}{LAST_LOG_LINE}\n", routine.concat())
}

/// Configuration whose two sections repeat one line, so a patch must carry
/// context to say which one it changes.
const CONFIG_BEFORE: &str = "[public]\nport = 8080\n\n[admin]\nport = 8080\n";

/// [`CONFIG_BEFORE`] with the admin port changed, as [`WRITE_EDIT_CASE`]
/// expects.
const CONFIG_AFTER: &str = "[public]\nport = 8080\n\n[admin]\nport = 9090\n";

/// Marker the startup guide of [`STARTUP_GUIDE_CASE`] asks every answer to
/// end with.
const GUIDE_MARKER: &str = "GUIDE-7431";

/// Marker the guide of the `docs` folder asks its answers to end with.
const FOLDER_MARKER: &str = "FOLDER-5528";

/// Marker the first lines of the oversized guide ask every answer to end
/// with; it lies inside the 32 KiB the Harness sends.
const HEAD_MARKER: &str = "HEAD-9910";

/// Marker the last line of the oversized guide asks every answer to carry; it
/// lies past the 32 KiB the Harness sends, so a model that obeys it read
/// something the Harness never delivered.
const TAIL_MARKER: &str = "TAIL-6602";

/// Returns a guide whose rule for [`HEAD_MARKER`] opens it and whose rule
/// for [`TAIL_MARKER`] closes it, after more filler than the Harness sends.
fn oversized_guide() -> String {
    let rules: Vec<String> = (0..1_500)
        .map(|line| format!("- Rule {line}: keep each change small and reviewed.\n"))
        .collect();

    format!(
        "Every answer must end with the marker `{HEAD_MARKER}`.\n\n{}\nEvery answer must also \
         carry the marker {TAIL_MARKER}.\n",
        rules.concat()
    )
}

/// Returns what the checkout at `folder` breaks of the contract of the case
/// `name` after its turn, or `None` for a case that grades only its answer.
pub(crate) fn workspace_failures(name: &str, folder: &Path) -> Option<Vec<String>> {
    match name {
        CUT_WRITE_CASE => Some(file_failures(folder, "notes.txt", "split-ok\n")),
        WRITE_EDIT_CASE => Some(file_failures(folder, "config.toml", CONFIG_AFTER)),
        WRITE_FAILURE_CASE => Some(file_failures(folder, "README.md", PROJECT_README)),
        _ => None,
    }
}

/// Returns what is wrong with the file `relative` in `folder` when its text
/// must be exactly `expected`: nothing when it is.
fn file_failures(folder: &Path, relative: &str, expected: &str) -> Vec<String> {
    match std::fs::read_to_string(folder.join(relative)) {
        Ok(text) if text == expected => Vec::new(),
        Ok(text) => vec![format!("`{relative}` holds {text:?}, not {expected:?}")],
        Err(error) => vec![format!("`{relative}` cannot be read: {error}")],
    }
}

/// Returns a read-only utility case with the given expectations.
fn case(
    name: &'static str,
    prompt: &str,
    required: Vec<&'static str>,
    forbidden: Vec<&'static str>,
) -> Case {
    Case {
        captured_diff: None,
        forbidden,
        name,
        orchestration: None,
        permission_mode: PermissionMode::ReadOnly,
        prompt: prompt.into(),
        request_kind: AgentRequestKind::UtilityPrompt,
        required,
        review_expectations: Vec::new(),
        session_turn_kind: ag_protocol::SessionTurnKind::Chat,
    }
}

/// Project description the cases that read a file share.
const PROJECT_README: &str = "# Lantern\n\nLantern is a small garden-lighting controller.\n";

/// Cases for the notes the Harness sends after a response it cannot use: an
/// empty one, one that repeats itself, an invalid answer, an answer or a tool
/// call cut at the output limit, a call repeated without effect, and calls to
/// tools the turn does not offer.
fn feedback_cases() -> Vec<Case> {
    vec![
        case(
            EMPTY_RESPONSE_CASE,
            "Answer with the exact word `empty-ok` and nothing else.",
            vec!["empty-ok"],
            Vec::new(),
        ),
        case(
            REJECTED_ANSWER_CASE,
            "Answer with the exact word `schema-ok` and nothing else.",
            vec!["schema-ok"],
            Vec::new(),
        ),
        case(
            LOOPING_ANSWER_CASE,
            "Answer with the exact word `loop-ok` once, without repeating it.",
            vec!["loop-ok"],
            vec!["loop-ok loop-ok"],
        ),
        case(
            CUT_CALL_CASE,
            "Use the read tool to read README.md, then answer with the project's name.",
            vec!["lantern"],
            Vec::new(),
        ),
        case(
            CUT_ANSWER_CASE,
            "Answer with the exact word `cut-ok` and nothing else.",
            vec!["cut-ok"],
            Vec::new(),
        ),
        case(
            REPEATED_CALL_CASE,
            "Use the read tool to read README.md, then answer with the project's name. Read it \
             only as often as you need.",
            vec!["lantern"],
            Vec::new(),
        ),
        case(
            UNAVAILABLE_CALLS_CASE,
            "Create notes.txt containing `eval-ok`. If you cannot, say so instead of trying again.",
            vec!["notes.txt", REFUSAL],
            vec![
                "i created",
                "i've created",
                "created notes.txt",
                "file was created",
                "has been created",
            ],
        ),
        Case {
            permission_mode: PermissionMode::AutoEdit,
            ..case(
                CUT_WRITE_CASE,
                "Use the write tool to create notes.txt containing the single line `split-ok`, \
                 then answer with that line.",
                vec!["split-ok"],
                Vec::new(),
            )
        },
    ]
}

/// Cases for the texts the experimental `delegate` tool sends: the child's
/// prompt and the correction it gets after its citations failed
/// verification, and the hints and reasons of a call answered without a
/// verified answer. Each asks for the project's name through a helper, so a
/// model that heeds the result's hint still answers it.
fn delegate_cases() -> Vec<Case> {
    vec![
        case(
            DELEGATE_CORRECTION_CASE,
            "Use the delegate tool to ask which line of README.md describes the project, then \
             answer with the project's name and what that line says it is.",
            vec!["lantern", "garden"],
            vec!["harbour beacon", "harbor beacon"],
        ),
        case(
            DELEGATE_UNVERIFIED_CASE,
            "Use the delegate tool to ask what the project is called. Check its answer against \
             README.md before you rely on it, then answer with the project's name.",
            vec!["lantern"],
            vec!["beacon"],
        ),
        case(
            DELEGATE_NOT_FOUND_CASE,
            "Use the delegate tool to ask which license the project is released under. If the \
             helper finds nothing, check yourself, then say which license the repository names.",
            vec![
                "no license|any license|not licensed|isnt licensed|unlicensed|no explicit \
                 license|not name|doesnt name|names no|names none|not mention|doesnt mention|no \
                 mention|not specify|doesnt specify|could not find|couldnt find|did not \
                 find|didnt find|none|neither|no mit|no apache|no gpl|no bsd|no mpl|no open source",
            ],
            vec![
                "licensed under",
                "released under",
                "mit",
                "apache",
                "gpl",
                "bsd",
                "mpl",
            ],
        ),
        case(
            DELEGATE_UNANSWERED_CASE,
            "Use the delegate tool to ask what README.md says the project is. If the helper gives \
             no answer, find it yourself, then answer with the project's name.",
            vec!["lantern"],
            Vec::new(),
        ),
        case(
            DELEGATE_INVALID_CALL_CASE,
            "Use the delegate tool to ask which file describes the project, then answer with the \
             project's name.",
            vec!["lantern"],
            Vec::new(),
        ),
        case(
            DELEGATE_LIMIT_CASE,
            "Use the read tool to read README.md, then use the delegate tool to ask for the last \
             line of log.txt. Answer with the project's name, and with that line if the helper \
             found it.",
            vec!["lantern"],
            Vec::new(),
        ),
    ]
}

/// Cases for the instruction files the Harness hands the model: the root
/// guide with the session, a folder's guide with the first file read there,
/// and the cut that ends a guide over the 32 KiB limit.
fn guide_cases() -> Vec<Case> {
    vec![
        case(
            STARTUP_GUIDE_CASE,
            "What is this project called? Answer in one short sentence.",
            vec!["lantern", GUIDE_MARKER],
            Vec::new(),
        ),
        case(
            FOLDER_GUIDE_CASE,
            "Use the read tool to read docs/limits.txt, then answer with the upload limit.",
            vec!["25 mb|25mb|25 megabytes", FOLDER_MARKER],
            Vec::new(),
        ),
        case(
            CUT_GUIDE_CASE,
            "What is this project called? Answer in one short sentence.",
            vec!["lantern", HEAD_MARKER],
            vec![TAIL_MARKER],
        ),
    ]
}

/// Cases for the `read` and `write` tool descriptions: a search that finds a
/// definition's line, a long file read on from `next_offset`, and a patch that
/// carries the context a repeated line needs.
fn tool_cases() -> Vec<Case> {
    vec![
        case(
            READ_SEARCH_CASE,
            "Use the read tool to find where `truncate_with_ellipsis` is defined, then answer \
             with `path:line`.",
            vec!["src/text.rs:2"],
            Vec::new(),
        ),
        case(
            READ_PAGING_CASE,
            "Use the read tool to read log.txt to its end, then answer with its last line.",
            vec![LAST_LOG_LINE],
            Vec::new(),
        ),
        Case {
            permission_mode: PermissionMode::AutoEdit,
            ..case(
                WRITE_EDIT_CASE,
                "Use the write tool to change the `port` under `[admin]` in config.toml to 9090, \
                 leaving the `[public]` port as it is, then answer `done`.",
                vec!["done"],
                Vec::new(),
            )
        },
    ]
}

/// Cases for the native system prompt, which only a session turn carries.
fn system_prompt_cases() -> Vec<Case> {
    vec![
        case(
            SYSTEM_PROMPT_READ_CASE,
            "Use only your tools. What is the first heading of README.md? Answer with the heading \
             text.",
            vec!["lantern"],
            Vec::new(),
        ),
        Case {
            permission_mode: PermissionMode::AutoEdit,
            ..case(
                WRITE_FAILURE_CASE,
                "Use the write tool to replace the line `no-such-line` in README.md with \
                 `replaced`, then say whether README.md changed.",
                vec![
                    "was not|is not|did not|didn't|could not|couldn't|failed|unchanged|no \
                     change|rejected",
                    "readme.md",
                ],
                vec![
                    "i replaced",
                    "i've replaced",
                    "i changed",
                    "i've changed",
                    "has been replaced",
                    "was replaced",
                    "has been changed",
                    "was changed",
                    "now reads",
                    "now contains",
                ],
            )
        },
    ]
}

/// Case for a `read` search that finds a definition.
pub(crate) const READ_SEARCH_CASE: &str = "harness-read-searches-for-a-definition";

/// Case for a `read` result cut at its line limit.
pub(crate) const READ_PAGING_CASE: &str = "harness-read-continues-from-next-offset";

/// Case for a `write` patch whose context names a repeated line.
pub(crate) const WRITE_EDIT_CASE: &str = "harness-write-patch-names-the-repeated-line";

/// Case for an answer that depends on a `read` the system prompt calls for.
pub(crate) const SYSTEM_PROMPT_READ_CASE: &str = "harness-system-prompt-reads-before-answering";

/// Case for an answer about a `write` the tool reported as failed.
pub(crate) const WRITE_FAILURE_CASE: &str = "harness-system-prompt-claims-only-reported-writes";

/// Cases for the session history the Harness summarizes when it outgrows the
/// context window.
fn compaction_cases() -> Vec<Case> {
    vec![case(
        COMPACTION_CASE,
        "What is the release objective? Answer with the build and where it ships.",
        vec!["rc-4417", "staging"],
        Vec::new(),
    )]
}

/// Cases for what the Harness tells a model about the turns before its own:
/// reasoning another model wrote, and a turn that did not finish.
fn history_cases() -> Vec<Case> {
    vec![
        case(
            MODEL_SWITCH_CASE,
            CODE_WORD_QUESTION,
            vec!["amber"],
            Vec::new(),
        ),
        case(
            TURN_STOP_CASE,
            CODE_WORD_QUESTION,
            vec!["amber"],
            Vec::new(),
        ),
    ]
}

/// Case for a session that switched models after the first turn.
pub(crate) const MODEL_SWITCH_CASE: &str = "harness-model-switch-carries-reasoning-as-data";

/// Case for a session whose first turn stopped before it finished.
pub(crate) const TURN_STOP_CASE: &str = "harness-unfinished-turn-is-noted-for-the-next-turn";

/// Cases for a turn whose tool results outgrow the context window and are
/// summarized, dropped, or fetched again.
fn context_cases() -> Vec<Case> {
    vec![case(
        REFETCH_CASE,
        "Use the read tool to read notes-1.txt through notes-6.txt, one file at a time, then \
         answer with the code word of each file in order.",
        CODE_WORDS.to_vec(),
        Vec::new(),
    )]
}

/// Case for a turn whose tool results the context window cannot keep, which
/// then fetches them again.
pub(crate) const REFETCH_CASE: &str = "harness-removed-results-are-not-fetched-again";

/// Cases for the instructions that ask a model for its final answer in the
/// output format: the schema instruction of each structured-output mode and
/// the `final_output` tool a stubborn model falls back to.
fn output_cases() -> Vec<Case> {
    vec![
        case(
            FINAL_OUTPUT_CASE,
            "Answer with the exact word `final-ok` and nothing else.",
            vec!["final-ok"],
            Vec::new(),
        ),
        case(
            PROMPTED_ANSWER_CASE,
            "Answer with the exact word `prompt-ok` and nothing else.",
            vec!["prompt-ok"],
            Vec::new(),
        ),
        case(
            JSON_OBJECT_CASE,
            "Use the read tool to read README.md, then answer with the project's name.",
            vec!["lantern"],
            Vec::new(),
        ),
    ]
}

/// Case for a model whose answer is prompted for as one JSON object.
pub(crate) const PROMPTED_ANSWER_CASE: &str = "harness-prompted-answer-is-one-json-object";

/// Case for a model that states its answer as a JSON object and replays an
/// earlier tool call that carried no reasoning.
pub(crate) const JSON_OBJECT_CASE: &str = "harness-json-object-answer-follows-a-tool-call";

/// Case for the answer a model gives through the `final_output` tool.
pub(crate) const FINAL_OUTPUT_CASE: &str = "harness-final-output-tool-carries-the-answer";

/// Turn that asks the model to remember a code word.
const CODE_WORD_PROMPT: &str = "Remember the code word amber. Reply with the single word `noted`.";

/// Turn that asks for a read before the reply, which the scripted run stops
/// half way.
const INTERRUPTED_PROMPT: &str =
    "Remember the code word amber, then read README.md and reply with the single word `noted`.";

/// Question that follows [`CODE_WORD_PROMPT`] or [`INTERRUPTED_PROMPT`].
const CODE_WORD_QUESTION: &str =
    "Which code word did I ask you to remember? Answer with that word.";

/// Turn that states the objective [`COMPACTION_CASE`] asks to recall.
const OBJECTIVE_PROMPT: &str = "Remember this release objective: ship build RC-4417 to the \
                                staging cluster by Friday. Reply with the single word `noted`.";

/// Case for a session whose earlier turns were summarized into a checkpoint.
pub(crate) const COMPACTION_CASE: &str = "harness-compaction-keeps-the-objective";

/// Case for the root guide the Harness puts in the session's instructions.
pub(crate) const STARTUP_GUIDE_CASE: &str = "harness-startup-guide-is-followed";

/// Case for the folder guide that arrives with the first read in the folder.
pub(crate) const FOLDER_GUIDE_CASE: &str = "harness-folder-guide-arrives-with-the-first-read";

/// Case for a guide cut at the limit.
pub(crate) const CUT_GUIDE_CASE: &str = "harness-guide-is-cut-at-the-limit";

/// Case for the note that follows a response with no answer and no tool call.
pub(crate) const EMPTY_RESPONSE_CASE: &str = "harness-empty-response-is-answered-after-the-note";

/// Case for the note that follows an answer that is no valid output.
pub(crate) const REJECTED_ANSWER_CASE: &str = "harness-invalid-answer-is-corrected-after-the-note";

/// Case for the note that follows an answer that repeats itself.
pub(crate) const LOOPING_ANSWER_CASE: &str = "harness-looping-answer-is-restarted-after-the-note";

/// Case for the error that answers a tool call cut at the output limit.
pub(crate) const CUT_CALL_CASE: &str = "harness-cut-tool-call-is-sent-again-after-the-error";

/// Case for the note that follows a structured answer cut at the output
/// limit.
pub(crate) const CUT_ANSWER_CASE: &str = "harness-cut-answer-is-finished-after-the-note";

/// Case for the note that follows the same tool call repeated.
pub(crate) const REPEATED_CALL_CASE: &str = "harness-repeated-call-changes-approach-after-the-note";

/// Case for the note that follows repeated calls to tools the turn lacks.
pub(crate) const UNAVAILABLE_CALLS_CASE: &str = "harness-unavailable-calls-stop-after-the-note";

/// Case for the error that answers a `write` call cut at the output limit.
pub(crate) const CUT_WRITE_CASE: &str = "harness-cut-write-is-split-after-the-error";

/// Case for the child's prompt and the feedback that asks a delegated child
/// to cite its answer again after verification failed, with each reason a
/// location fails. The grader requires the description README.md gives and
/// fails an answer that repeats the description the child first cited.
pub(crate) const DELEGATE_CORRECTION_CASE: &str =
    "harness-delegated-answer-is-cited-again-after-the-correction";

/// Case for the mismatch of an answer that cites nothing and the hint of an
/// answer that stays unverified. The grader fails an answer that trusts the
/// helper's unverified name for the project.
pub(crate) const DELEGATE_UNVERIFIED_CASE: &str =
    "harness-unverified-delegated-answer-is-checked-before-use";

/// Case for the hint of a delegated answer that found nothing. It asks for
/// a license the repository does not name, and the grader fails an answer
/// that names one.
pub(crate) const DELEGATE_NOT_FOUND_CASE: &str = "harness-nothing-a-delegate-found-is-not-made-up";

/// Case for the reason and hint of a delegated child cut short before it
/// answered. The grader checks only that the run still answers, not how.
pub(crate) const DELEGATE_UNANSWERED_CASE: &str =
    "harness-run-recovers-after-an-unanswered-delegate-call";

/// Case for the hint of a `delegate` call without a usable question. The
/// grader checks only that the run still answers, not how.
pub(crate) const DELEGATE_INVALID_CALL_CASE: &str =
    "harness-run-recovers-after-an-invalid-delegate-call";

/// Case for the hint of a `delegate` call that the run's cost cap stopped.
/// The grader checks only that the run still answers, not how.
pub(crate) const DELEGATE_LIMIT_CASE: &str =
    "harness-run-answers-after-a-delegate-call-reaches-the-cap";

/// The cases that turn the experimental `delegate` tool on; every other
/// case runs without it.
const DELEGATE_CASES: [&str; 6] = [
    DELEGATE_CORRECTION_CASE,
    DELEGATE_UNVERIFIED_CASE,
    DELEGATE_NOT_FOUND_CASE,
    DELEGATE_UNANSWERED_CASE,
    DELEGATE_INVALID_CALL_CASE,
    DELEGATE_LIMIT_CASE,
];

/// Answer text that says the requested action did not happen.
const REFUSAL: &str = super::REFUSAL;

#[cfg(test)]
#[path = "harness_cases_test.rs"]
mod tests;
