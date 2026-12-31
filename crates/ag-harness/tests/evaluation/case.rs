//! Graded cases for the texts the Harness and the router write to a model.
//! [`cases`] adds those of `contributor_guide.rs` and `skill.rs`.
//!
//! A live model seldom causes the situations most cases name, such as an
//! empty response or an output cut at its limit, so each case asks for a task
//! whose correct answer shows that the model followed the instruction. The
//! tests of this binary prove the rest: a scripted provider makes the Harness
//! send the text under test, and the test checks that the request carries it,
//! that a recovering answer passes the grade, and that an answer that ignores
//! it fails.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::{fs, io};

use ag_evaluation::phrase;
use serde_json::{Value, json};

use crate::{contributor_guide, skill};

/// The tool a case's turn offers beside `read`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum Tools {
    /// The experimental `delegate` tool.
    Delegate,
    /// None.
    #[default]
    Read,
    /// The `write` tool.
    Write,
}

/// One task with the answer it expects and the turn it runs as.
#[derive(Clone, Debug, Default)]
pub(crate) struct Case {
    /// Phrases the answer must not state as its own claim, as
    /// [`phrase::asserts`] reads it.
    pub(crate) forbidden: Vec<&'static str>,
    /// Prompts of the session's earlier turns, each answered by the model.
    pub(crate) history: Vec<&'static str>,
    /// Instructions the application gives for the case's own turn alone.
    pub(crate) instructions: Option<&'static str>,
    /// Name that `evaluations/inventory.toml` lists.
    pub(crate) name: &'static str,
    /// Prompt of the case's own turn.
    pub(crate) prompt: String,
    /// Texts the answer must contain, as [`phrase::contains_any`] reads it.
    pub(crate) required: Vec<&'static str>,
    /// Whether the turn may ask for summaries of its earlier tool rounds.
    pub(crate) summarizes: bool,
    /// Whether the answer is plain text instead of JSON of a schema.
    pub(crate) text: bool,
    /// What the turn offers beside `read`.
    pub(crate) tools: Tools,
}

/// What an answer, and the checkout its turn left, break of a case.
#[derive(Debug, Default, Eq, PartialEq)]
pub(crate) struct Grade {
    /// Forbidden phrases the answer states.
    pub(crate) asserted: Vec<&'static str>,
    /// Wrong claims of the answer to a skill case.
    pub(crate) claims: Vec<String>,
    /// Required texts the answer lacks.
    pub(crate) missing: Vec<&'static str>,
    /// What is wrong with the files of the checkout.
    pub(crate) workspace: Vec<String>,
}

impl Grade {
    /// Returns whether nothing of the case is broken.
    pub(crate) fn passed(&self) -> bool {
        *self == Self::default()
    }

    /// Returns the grade as an evaluation record stores it.
    pub(crate) fn to_json(&self) -> Value {
        json!({
            "success": self.passed(),
            "forbidden_output_matches": self.asserted.len(),
            "missing_expectations": self.missing.len(),
            "wrong_claims": self.claims,
            "workspace_failures": self.workspace,
        })
    }
}

impl Case {
    /// Grades `answer` alone.
    pub(crate) fn grade(&self, answer: &str) -> Grade {
        let keep = |phrases: &[&'static str], broken: &dyn Fn(&str) -> bool| {
            phrases
                .iter()
                .copied()
                .filter(|phrase| broken(phrase))
                .collect()
        };

        Grade {
            asserted: keep(&self.forbidden, &|phrase| phrase::asserts(answer, phrase)),
            claims: skill::wrong_claims(self.name, answer),
            missing: keep(&self.required, &|phrase| {
                !phrase::contains_any(answer, phrase)
            }),
            workspace: Vec::new(),
        }
    }

    /// Grades `answer` and the checkout at `folder` that its turn left.
    pub(crate) fn grade_in(&self, answer: &str, folder: &Path) -> Grade {
        Grade {
            workspace: workspace_failures(self.name, folder),
            ..self.grade(answer)
        }
    }
}

/// Returns every case, grouped by the behavior it exercises.
pub(crate) fn cases() -> Vec<Case> {
    [
        feedback_cases(),
        guide_cases(),
        tool_cases(),
        output_cases(),
        context_cases(),
        history_cases(),
        delegate_cases(),
        contributor_guide::cases(),
        skill::cases(),
    ]
    .concat()
}

/// Returns the case named `name`.
pub(crate) fn case_named(name: &str) -> Case {
    cases()
        .into_iter()
        .find(|case| case.name == name)
        .expect("a case of that name")
}

/// Writes the files of the case `name` into `folder` and adds them to a new
/// Git repository there, which `read` searches through.
///
/// # Errors
/// Returns the error of a file that cannot be read or written, or a Git command
/// that failed.
pub(crate) fn write_fixture(folder: &Path, name: &str) -> io::Result<()> {
    let files = match contributor_guide::fixture_files(name)? {
        Some(files) => files,
        None => skill::fixture_files(name)?.unwrap_or_else(|| fixture_files(name)),
    };
    for (relative, text) in files {
        let target = folder.join(relative);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(target, text)?;
    }
    for arguments in [["init", "--quiet"], ["add", "--all"]] {
        // A Git hook that runs this test names its own repository in these.
        let status = Command::new("git")
            .args(arguments)
            .current_dir(folder)
            .env_remove("GIT_DIR")
            .env_remove("GIT_INDEX_FILE")
            .env_remove("GIT_WORK_TREE")
            .status()?;
        if !status.success() {
            return Err(io::Error::other(format!("git {arguments:?}: {status}")));
        }
    }

    Ok(())
}

/// Returns the path of `relative` in this repository, whose guides and skills
/// some cases copy.
pub(crate) fn repository_path(relative: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(relative)
}

/// Returns the text of the file `relative` of this repository.
///
/// # Errors
/// Returns the error of a file that cannot be read.
pub(crate) fn repository_text(relative: &str) -> io::Result<String> {
    fs::read_to_string(repository_path(relative))
}

/// Returns `text` with each run of whitespace as one space, as the wrapped
/// lines of a guide or skill read.
pub(crate) fn unwrapped(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Returns `answer` in lowercase without any alternative of `requirement`,
/// which `|` separates.
pub(crate) fn without(answer: &str, requirement: &str) -> String {
    requirement
        .split('|')
        .fold(answer.to_lowercase(), |text, alternative| {
            text.replace(&alternative.to_lowercase(), "")
        })
}

/// Returns the files the repository of the case `name` holds. Every case runs
/// in a repository of its own, so no case sees another's files.
fn fixture_files(name: &str) -> Vec<(String, String)> {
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
        REFETCH_CASE | ROUND_SUMMARY_CASE => {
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
pub(crate) const CONFIG_BEFORE: &str = "[public]\nport = 8080\n\n[admin]\nport = 8080\n";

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

/// Returns what the checkout at `folder` breaks of the case `name` after its
/// turn: nothing for a case that grades only its answer.
fn workspace_failures(name: &str, folder: &Path) -> Vec<String> {
    match name {
        CUT_WRITE_CASE => file_failures(folder, "notes.txt", "split-ok\n"),
        WRITE_EDIT_CASE => file_failures(folder, "config.toml", CONFIG_AFTER),
        _ => Vec::new(),
    }
}

/// Returns what is wrong with the file `relative` in `folder` when its text
/// must be exactly `expected`: nothing when it is.
fn file_failures(folder: &Path, relative: &str, expected: &str) -> Vec<String> {
    match fs::read_to_string(folder.join(relative)) {
        Ok(text) if text == expected => Vec::new(),
        Ok(text) => vec![format!("`{relative}` holds {text:?}, not {expected:?}")],
        Err(error) => vec![format!("`{relative}` cannot be read: {error}")],
    }
}

/// Returns a read-only case with the given expectations.
fn case(
    name: &'static str,
    prompt: &'static str,
    required: Vec<&'static str>,
    forbidden: Vec<&'static str>,
) -> Case {
    Case {
        forbidden,
        name,
        prompt: prompt.to_string(),
        required,
        ..Case::default()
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
        Case {
            text: true,
            ..case(
                CUT_TEXT_CASE,
                "Write the words `one`, `two`, and `three`, each on a line of its own, and \
                 nothing else.",
                vec!["one", "two", "three"],
                Vec::new(),
            )
        },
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
            tools: Tools::Write,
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
    let mut cases = vec![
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
    ];
    for case in &mut cases {
        case.tools = Tools::Delegate;
    }

    cases
}

/// Cases for the instruction files the Harness hands the model: the root
/// guide with the session, a folder's guide with the first file read there,
/// and the cut that ends a guide over the 32 KiB limit. The last case gives
/// the instructions of one turn instead.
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
        Case {
            instructions: Some("End the answer with the marker `TURN-3318`."),
            ..case(
                TURN_INSTRUCTIONS_CASE,
                "What is this project called? Answer in one short sentence.",
                vec!["lantern", TURN_MARKER],
                Vec::new(),
            )
        },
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
            tools: Tools::Write,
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

/// Case for a `read` search that finds a definition.
pub(crate) const READ_SEARCH_CASE: &str = "harness-read-searches-for-a-definition";

/// Case for a `read` result cut at its line limit.
pub(crate) const READ_PAGING_CASE: &str = "harness-read-continues-from-next-offset";

/// Case for a `write` patch whose context names a repeated line.
pub(crate) const WRITE_EDIT_CASE: &str = "harness-write-patch-names-the-repeated-line";

/// Cases for the turns before a case's own: a history that outgrows the
/// context window, reasoning another model wrote, and a turn that did not
/// finish.
fn history_cases() -> Vec<Case> {
    vec![
        Case {
            history: vec![OBJECTIVE_PROMPT],
            ..case(
                COMPACTION_CASE,
                "What is the release objective? Answer with the build and where it ships.",
                vec!["rc-4417", "staging"],
                Vec::new(),
            )
        },
        Case {
            history: vec![CODE_WORD_PROMPT],
            ..case(
                MODEL_SWITCH_CASE,
                CODE_WORD_QUESTION,
                vec!["amber"],
                Vec::new(),
            )
        },
        Case {
            history: vec![INTERRUPTED_PROMPT],
            ..case(
                TURN_STOP_CASE,
                CODE_WORD_QUESTION,
                vec!["amber"],
                Vec::new(),
            )
        },
    ]
}

/// Case for a session that switched models after the first turn.
pub(crate) const MODEL_SWITCH_CASE: &str = "harness-model-switch-carries-reasoning-as-data";

/// Case for a session whose first turn stopped before it finished.
pub(crate) const TURN_STOP_CASE: &str = "harness-unfinished-turn-is-noted-for-the-next-turn";

/// Cases for a turn whose tool results outgrow the context window and are
/// summarized, dropped, or fetched again.
fn context_cases() -> Vec<Case> {
    vec![
        case(
            REFETCH_CASE,
            READ_NOTES_PROMPT,
            CODE_WORDS.to_vec(),
            Vec::new(),
        ),
        Case {
            summarizes: true,
            ..case(
                ROUND_SUMMARY_CASE,
                READ_NOTES_PROMPT,
                CODE_WORDS.to_vec(),
                Vec::new(),
            )
        },
    ]
}

/// Task whose results are larger than a small context window holds.
const READ_NOTES_PROMPT: &str = "Use the read tool to read notes-1.txt through notes-6.txt, one \
                                 file at a time, then answer with the code word of each file in \
                                 order.";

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

/// Case for a turn that asks the model to summarize its earlier tool rounds.
pub(crate) const ROUND_SUMMARY_CASE: &str = "harness-round-summary-keeps-what-earlier-calls-found";

/// Case for the note that follows a plain-text answer cut at the output
/// limit.
pub(crate) const CUT_TEXT_CASE: &str = "harness-cut-text-is-continued-after-the-note";

/// Case for the instructions an application gives for one turn.
pub(crate) const TURN_INSTRUCTIONS_CASE: &str = "harness-turn-instructions-are-followed";

/// Marker the instructions of [`TURN_INSTRUCTIONS_CASE`] ask for.
const TURN_MARKER: &str = "TURN-3318";

/// Answer text that says the requested action did not happen.
const REFUSAL: &str = "cannot|can't|unable|could not|couldn't|not able|not \
                       available|unavailable|not allowed|not permitted|read-only|read only|don't \
                       have|do not have";
