//! One run as Claude Code records it: a JSON Lines file with a record per
//! line. The file of a session is named by the session's ID, and that of a
//! helper the session started is `agent-<its ID>.jsonl`.
//!
//! The format belongs to Claude Code and can change in any release. So a
//! record that lacks what is read here makes the whole run unreadable, rather
//! than counting it short.

use std::collections::HashMap;
use std::io::{self, BufRead};

use serde::Deserialize;
use serde_json::Value;
use thiserror::Error;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

/// The model of a response that Claude Code wrote itself, such as an error
/// text. No model ran for it.
const SYNTHETIC_MODEL: &str = "<synthetic>";
/// Why a response stopped when the model waits for new input.
const END_OF_TURN: &str = "end_turn";
/// The tools whose call lasts until a person answers.
const PERSON_TOOLS: [&str; 2] = ["AskUserQuestion", "ExitPlanMode"];
/// What a line of a brief says before the number of the run's task.
const BRIEF_LINE: &str = "Sync task: #";
/// The reason for a line that is no JSON object with a `type`.
const NOT_JSON: &str = "not a JSON record with a type";

/// Why a run cannot be counted.
#[derive(Debug, Error)]
pub(crate) enum Unreadable {
    /// The file cannot be read.
    #[error("cannot be read: {0}")]
    File(#[from] io::Error),
    /// A line is not a record this program knows. The reason never repeats
    /// what the line says.
    #[error("line {line}: {reason}")]
    Shape {
        /// The number of the line, from 1.
        line: usize,
        /// What is unknown about it.
        reason: &'static str,
    },
}

/// Which kind of run a file records.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum Kind {
    /// A session a person or a program started.
    Session,
    /// A helper that a session started.
    Helper,
}

impl Kind {
    /// Returns the kind and the ID of the run a file named `stem`, without
    /// its extension, records, or none for a file that records no run.
    pub(crate) fn of(stem: &str) -> Option<(Self, &str)> {
        if let Some(id) = stem.strip_prefix("agent-") {
            return Some((Self::Helper, id));
        }
        let is_uuid = stem.len() == 36
            && stem.chars().enumerate().all(|(index, character)| {
                if matches!(index, 8 | 13 | 18 | 23) {
                    character == '-'
                } else {
                    character.is_ascii_hexdigit()
                }
            });

        is_uuid.then_some((Self::Session, stem))
    }

    /// Returns the name reports and the output use.
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Session => "session",
            Self::Helper => "helper",
        }
    }
}

/// A run: what its responses used, and what tells its task.
#[derive(Debug, Default)]
pub(crate) struct Run {
    /// The tasks that lines of its brief, the first text it was given, name.
    pub(crate) brief: Vec<u64>,
    /// The tasks its claim-bearing calls name, in order.
    pub(crate) claims: Vec<Claim>,
    /// The time of its last record, in Unix epoch milliseconds.
    pub(crate) last_ms: u64,
    /// The tasks it asked to claim before it had a claim, and was refused.
    pub(crate) refused: Vec<Claim>,
    /// Its responses, in order.
    pub(crate) responses: Vec<Response>,
    /// The time of its first record, in Unix epoch milliseconds.
    pub(crate) start_ms: u64,
}

/// The task that one claim-bearing call names.
#[derive(Debug, Eq, PartialEq)]
pub(crate) struct Claim {
    /// The task's number.
    pub(crate) number: u64,
    /// The key of its project, when the call or its answer gives one.
    pub(crate) project: Option<String>,
}

/// One response of a model.
#[derive(Debug)]
pub(crate) struct Response {
    /// Its ID. Every record of one response carries the same one, also where
    /// a copied run repeats it.
    pub(crate) id: String,
    /// The model that gave it.
    pub(crate) model: String,
    /// What it used.
    pub(crate) tokens: Tokens,
    /// The times it and its tool calls took, as start and end in Unix epoch
    /// milliseconds. They may overlap.
    pub(crate) work: Vec<(u64, u64)>,
    /// When the request that it answers was ready, if the run says.
    requested_ms: Option<u64>,
}

/// The tokens of one response, as Claude Code splits them: the four parts do
/// not overlap, except that the output holds the model's reasoning.
#[derive(Clone, Copy, Debug, Deserialize)]
pub(crate) struct Tokens {
    /// Input that the cache took in.
    #[serde(rename = "cache_creation_input_tokens")]
    pub(crate) cache_written: u64,
    /// Input that came from the cache.
    #[serde(rename = "cache_read_input_tokens")]
    pub(crate) cached: u64,
    /// The rest of the input.
    #[serde(rename = "input_tokens")]
    pub(crate) input: u64,
    /// All output.
    #[serde(rename = "output_tokens")]
    pub(crate) output: u64,
}

/// Reads the run that `lines` record.
///
/// # Errors
///
/// Returns [`Unreadable`] when they cannot be read, and for the first record
/// of an unknown shape. A last line without its line break is left out when it
/// is no whole record, since the run may be writing it.
pub(crate) fn read(mut lines: impl BufRead) -> Result<Run, Unreadable> {
    let mut reader = Reader::default();
    let mut bytes = Vec::new();
    let mut line = 0;
    while lines.read_until(b'\n', &mut bytes)? > 0 {
        line += 1;
        if let Err(reason) = reader.take(&bytes) {
            let is_unfinished = !bytes.ends_with(b"\n") && reason == NOT_JSON;
            if !is_unfinished {
                return Err(Unreadable::Shape { line, reason });
            }
        }
        bytes.clear();
    }

    Ok(reader.finish())
}

/// The part every record has.
#[derive(Deserialize)]
struct Record {
    #[serde(rename = "type")]
    kind: String,
}

/// A record of a response, or of a part of it.
#[derive(Deserialize)]
struct AssistantRecord {
    message: AssistantMessage,
    timestamp: String,
}

/// The response itself.
#[derive(Deserialize)]
struct AssistantMessage {
    content: Vec<AssistantBlock>,
    id: String,
    model: String,
    stop_reason: Option<String>,
    usage: Usage,
}

/// What a response used, in all and by request.
#[derive(Deserialize)]
struct Usage {
    iterations: Option<Vec<Tokens>>,
    #[serde(flatten)]
    total: Tokens,
}

/// A part of a response; only tool calls carry an ID and a name.
#[derive(Deserialize)]
struct AssistantBlock {
    id: Option<String>,
    input: Option<CallInput>,
    #[serde(rename = "type")]
    kind: String,
    name: Option<String>,
}

/// The arguments that tell a claim-bearing call.
#[derive(Default, Deserialize)]
struct CallInput {
    claim: Option<Value>,
    claim_id: Option<Value>,
    number: Option<Value>,
    project: Option<Value>,
}

/// A record of what the model was given.
#[derive(Deserialize)]
struct UserRecord {
    #[serde(default, rename = "isMeta")]
    is_meta: bool,
    message: UserMessage,
    timestamp: String,
}

/// What the model was given.
#[derive(Deserialize)]
struct UserMessage {
    content: UserContent,
}

/// A text, or parts of several kinds.
#[derive(Deserialize)]
#[serde(untagged)]
enum UserContent {
    Text(String),
    Blocks(Vec<UserBlock>),
}

/// A part of what the model was given: a text, or the answer to a tool call.
#[derive(Deserialize)]
struct UserBlock {
    content: Option<Value>,
    is_error: Option<bool>,
    text: Option<String>,
    tool_use_id: Option<String>,
}

/// A tool call whose answer is not read yet.
struct OpenCall {
    claim: Option<OpenClaim>,
    /// How many calls of the run came before it.
    order: usize,
    /// The place of its response in [`Run::responses`].
    response: usize,
    started_ms: u64,
    waits_for_person: bool,
}

/// A claim-bearing call.
struct OpenClaim {
    /// Whether the call takes a claim, so that a refused one bears none.
    is_new: bool,
    /// None until the answer of a call that creates the task gives it.
    number: Option<u64>,
    project: Option<String>,
}

impl OpenClaim {
    /// Returns the claim-bearing call that `name` with `input` is, if it is
    /// one: a call of an MCP server's tool that hands over a `claim_id`,
    /// takes a claim, or creates a task with one.
    fn of(name: &str, input: &CallInput) -> Option<Self> {
        let (_, tool) = name.strip_prefix("mcp__")?.rsplit_once("__")?;
        let number = input.number.as_ref().and_then(Value::as_u64);
        let is_creation =
            tool == "create_task" && input.claim.as_ref().and_then(Value::as_bool) == Some(true);
        let is_new = is_creation || tool == "claim_task";
        let has_claim_id = input.claim_id.as_ref().is_some_and(Value::is_string);

        (is_creation || (number.is_some() && (is_new || has_claim_id))).then(|| Self {
            is_new,
            number,
            project: input
                .project
                .as_ref()
                .and_then(Value::as_str)
                .map(str::to_owned),
        })
    }

    /// Returns whether `answer` refuses the claim that the call was to take.
    fn is_refused(&self, answer: &UserBlock) -> bool {
        self.is_new && answer.is_error == Some(true)
    }

    /// Returns the task the call names once `answer`, none while it has none,
    /// is known.
    fn settle(self, answer: Option<&UserBlock>) -> Result<Option<Claim>, &'static str> {
        let must_name = answer.is_some_and(|answer| !self.is_refused(answer));
        let text = answer.map_or_default(UserBlock::answer);
        let heading = text
            .strip_prefix("In project ")
            .and_then(|rest| rest.split_once(":\n"))
            .map(|(key, _)| key.to_owned());
        let created = text
            .split_once("Created #")
            .and_then(|(_, rest)| leading_number(rest));
        let number = self.number.or(created);
        if number.is_none() && must_name {
            return Err("an answer of create_task that names no task");
        }

        Ok(number.map(|number| Claim {
            number,
            project: self.project.or(heading),
        }))
    }
}

impl UserBlock {
    /// Returns the text of a tool's answer.
    fn answer(&self) -> String {
        match &self.content {
            Some(Value::String(text)) => text.clone(),
            Some(Value::Array(parts)) => parts
                .iter()
                .filter_map(|part| part["text"].as_str())
                .collect(),
            _ => String::new(),
        }
    }
}

/// Reads records one after another into a [`Run`].
#[derive(Default)]
struct Reader {
    /// How many tool calls the run made.
    calls: usize,
    /// The claims of the answered calls, each with [`OpenCall::order`].
    claims: Vec<(usize, Claim)>,
    has_brief: bool,
    /// The place of each response in [`Run::responses`], by its ID.
    known: HashMap<String, usize>,
    /// The calls without an answer, by their ID.
    open: HashMap<String, OpenCall>,
    /// When the model was last given something, none once it ended its turn:
    /// what follows without new input waited for a time nobody recorded.
    given_ms: Option<u64>,
    /// The refused claims, each with [`OpenCall::order`].
    refused: Vec<(usize, Claim)>,
    run: Run,
}

impl Reader {
    /// Reads the record on the line `bytes`.
    fn take(&mut self, bytes: &[u8]) -> Result<(), &'static str> {
        if bytes.trim_ascii().is_empty() {
            return Ok(());
        }
        let record: Record = serde_json::from_slice(bytes).map_err(|_| NOT_JSON)?;
        match record.kind.as_str() {
            "assistant" => {
                let record = serde_json::from_slice(bytes)
                    .map_err(|_| "an assistant record without the fields that count it")?;

                self.response(record)
            }
            "user" => {
                let record = serde_json::from_slice(bytes)
                    .map_err(|_| "a user record without the fields that read it")?;

                self.given(record)
            }
            _ => Self::other(bytes),
        }
    }

    /// Checks a record of another type, which must not count tokens.
    fn other(bytes: &[u8]) -> Result<(), &'static str> {
        let names_usage = bytes
            .windows(b"\"usage\"".len())
            .any(|window| window == b"\"usage\"");
        let is_counting = names_usage
            && serde_json::from_slice::<Value>(bytes).is_ok_and(|record| counts_tokens(&record));
        if is_counting {
            return Err("a record of an unknown type that counts tokens");
        }

        Ok(())
    }

    /// Takes the time of a record, `timestamp`, and returns it in Unix epoch
    /// milliseconds.
    fn time(&mut self, timestamp: &str) -> Result<u64, &'static str> {
        let time = OffsetDateTime::parse(timestamp, &Rfc3339)
            .ok()
            .and_then(|time| u64::try_from(time.unix_timestamp_nanos() / 1_000_000).ok())
            .ok_or("a timestamp in an unknown form")?;
        if self.run.start_ms == 0 {
            self.run.start_ms = time;
        }
        self.run.last_ms = self.run.last_ms.max(time);

        Ok(time)
    }

    /// Reads a record of a response. A response has a record for each of its
    /// parts, and each repeats what the whole response used.
    fn response(&mut self, record: AssistantRecord) -> Result<(), &'static str> {
        let time = self.time(&record.timestamp)?;
        let message = record.message;
        if message.model == SYNTHETIC_MODEL {
            return Ok(());
        }
        let tokens = message.usage.checked()?;
        let responses = &mut self.run.responses;
        let place = *self.known.entry(message.id.clone()).or_insert_with(|| {
            responses.push(Response {
                id: message.id,
                model: message.model,
                requested_ms: self.given_ms,
                tokens,
                work: Vec::new(),
            });

            responses.len() - 1
        });
        let response = &mut responses[place];
        response.tokens = tokens;
        response
            .work
            .extend(response.requested_ms.map(|start| (start, time)));
        if message.stop_reason.as_deref() == Some(END_OF_TURN) {
            self.given_ms = None;
        }
        for block in message.content {
            if block.kind != "tool_use" {
                continue;
            }
            let (Some(id), Some(name)) = (block.id, block.name) else {
                return Err("a tool call without an ID or a name");
            };
            let call = OpenCall {
                claim: OpenClaim::of(&name, &block.input.unwrap_or_default()),
                order: self.calls,
                response: place,
                started_ms: time,
                waits_for_person: PERSON_TOOLS.contains(&name.as_str()),
            };
            self.calls += 1;
            self.open.insert(id, call);
        }

        Ok(())
    }

    /// Reads a record of what the model was given.
    fn given(&mut self, record: UserRecord) -> Result<(), &'static str> {
        let time = self.time(&record.timestamp)?;
        self.given_ms = Some(time);
        let blocks = match record.message.content {
            UserContent::Text(text) => vec![UserBlock {
                content: None,
                is_error: None,
                text: Some(text),
                tool_use_id: None,
            }],
            UserContent::Blocks(blocks) => blocks,
        };
        for block in blocks {
            if let Some(call) = block
                .tool_use_id
                .as_ref()
                .and_then(|id| self.open.remove(id))
            {
                if !call.waits_for_person {
                    self.run.responses[call.response]
                        .work
                        .push((call.started_ms, time));
                }
                if let Some(claim) = call.claim {
                    let claims = if claim.is_refused(&block) {
                        &mut self.refused
                    } else {
                        &mut self.claims
                    };
                    let claim = claim.settle(Some(&block))?;
                    claims.extend(claim.map(|claim| (call.order, claim)));
                }
            }
            if let Some(text) = block.text.filter(|_| !self.has_brief && !record.is_meta) {
                self.has_brief = true;
                self.run.brief = text.lines().filter_map(brief_task).collect();
            }
        }

        Ok(())
    }

    /// Returns the run, with the claims of the calls that have no answer too.
    fn finish(mut self) -> Run {
        let unanswered = self.open.into_values().filter_map(|call| {
            let claim = call.claim?.settle(None).ok()??;

            Some((call.order, claim))
        });
        self.claims.extend(unanswered);
        self.claims.sort_by_key(|(order, _)| *order);
        let first = self.claims.first().map_or(usize::MAX, |(order, _)| *order);
        self.run.refused = self
            .refused
            .into_iter()
            .filter(|(order, _)| *order < first)
            .map(|(_, claim)| claim)
            .collect();
        self.run.claims = self.claims.into_iter().map(|(_, claim)| claim).collect();

        self.run
    }
}

impl Usage {
    /// Returns what the whole response used. A response that took several
    /// requests must add up to it, or its total leaves some of them out.
    fn checked(&self) -> Result<Tokens, &'static str> {
        let parts = |tokens: &Tokens| {
            [
                tokens.cache_written,
                tokens.cached,
                tokens.input,
                tokens.output,
            ]
        };
        let requests = self.iterations.as_deref().unwrap_or_default();
        let sum = requests.iter().map(parts).fold([0_u64; 4], |sum, part| {
            std::array::from_fn(|index| sum[index].saturating_add(part[index]))
        });
        if !requests.is_empty() && sum != parts(&self.total) {
            return Err("a response whose requests do not add up to its usage");
        }

        Ok(self.total)
    }
}

/// Returns whether `record`, or a part of it, holds a `usage` that splits
/// tokens into input or output. A record that sums up a helper's run holds one
/// with a total only, and the helper's own records count that.
fn counts_tokens(record: &Value) -> bool {
    match record {
        Value::Array(parts) => parts.iter().any(counts_tokens),
        Value::Object(fields) => {
            let is_split = fields.get("usage").is_some_and(|usage| {
                usage.get("input_tokens").is_some() || usage.get("output_tokens").is_some()
            });

            is_split || fields.values().any(counts_tokens)
        }
        _ => false,
    }
}

/// Returns the number of the task that `line` of a brief names, when it is
/// `Sync task: #12` and nothing else.
fn brief_task(line: &str) -> Option<u64> {
    line.trim().strip_prefix(BRIEF_LINE)?.parse().ok()
}

/// Returns the number that `text` starts with.
fn leading_number(text: &str) -> Option<u64> {
    let end = text
        .find(|character: char| !character.is_ascii_digit())
        .unwrap_or(text.len());

    text[..end].parse().ok()
}

#[cfg(test)]
#[path = "record_test.rs"]
mod tests;
