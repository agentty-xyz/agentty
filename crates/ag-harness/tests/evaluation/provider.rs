//! The scripted provider: a server that answers as a test says, and what a
//! case's turns sent it.

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

use ag_harness::provider::ModelProvider;
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::agent::{self, Model, Setup};
use crate::case::{self, Case};

/// Model the scripted provider plays unless a test names another.
pub(crate) const MUSE: Model<'static> = (ModelProvider::Muse, "muse-spark-1.3");

/// What the turns of a case produced and what the provider received.
pub(crate) struct Played {
    /// The last turn's answer, or the error that ended it.
    pub(crate) answer: Result<String, String>,
    /// JSON bodies of the requests the provider received, in order.
    pub(crate) bodies: Vec<Value>,
    /// The repository the turns ran in.
    pub(crate) folder: tempfile::TempDir,
    /// The input tokens every turn together reported.
    pub(crate) input_tokens: u64,
}

impl Played {
    /// Returns the answer, failing the test when the turn ended in an error.
    pub(crate) fn response(&self) -> &str {
        self.answer.as_ref().expect("the scripted turn answers")
    }

    /// Returns whether request `index` carries every literal text of
    /// `template`, an instruction file whose `{{ ... }}` and `{% ... %}`
    /// parts are filled in at run time.
    pub(crate) fn carries(&self, index: usize, template: &str) -> bool {
        body_carries(&self.bodies[index], template)
    }

    /// Returns the text of the tool results request `index` carries.
    pub(crate) fn tool_results(&self, index: usize) -> String {
        self.bodies[index]["messages"]
            .as_array()
            .expect("messages")
            .iter()
            .filter(|message| message["role"] == "tool")
            .filter_map(|message| message["content"].as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// Returns the text of the Harness instruction file `name`.
pub(crate) fn harness_template(name: &str) -> String {
    template("src/template", name)
}

/// Returns the text of the router instruction file `name`.
pub(crate) fn router_template(name: &str) -> String {
    template("../ag-router/src/template", name)
}

fn template(folder: &str, name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(folder)
        .join(name);

    std::fs::read_to_string(path).expect("an instruction file")
}

/// Runs `case` on `model` against a provider that answers its requests with
/// `replies`, in order. `environment` holds the variables the client reads
/// beside Muse's own; `{server}` in a value is the provider's address.
pub(crate) async fn play(
    case: &Case,
    model: Model<'_>,
    environment: &[(&str, String)],
    replies: Vec<ResponseTemplate>,
) -> Played {
    play_with(Setup::default(), case, model, environment, replies).await
}

/// Runs `case` as [`play`] does, with the limits and modes of `setup`. The
/// provider answers only at the endpoint of the API that serves `model`.
pub(crate) async fn play_with(
    setup: Setup,
    case: &Case,
    model: Model<'_>,
    environment: &[(&str, String)],
    replies: Vec<ResponseTemplate>,
) -> Played {
    let server = MockServer::start().await;
    let endpoint = if model.0 == ModelProvider::Anthropic {
        "/v1/messages"
    } else {
        "/chat/completions"
    };
    for (index, reply) in replies.into_iter().enumerate() {
        Mock::given(method("POST"))
            .and(path(endpoint))
            .respond_with(reply)
            .up_to_n_times(1)
            .with_priority(u8::try_from(index + 1).expect("few replies"))
            .mount(&server)
            .await;
    }

    run(&server, setup, case, environment, &[(model, &case.prompt)]).await
}

/// Runs `turns`, each a model and a prompt, as one session of `case` against
/// a provider that answers each request with the first of `rules` it matches.
pub(crate) async fn play_rules(
    setup: Setup,
    case: &Case,
    environment: &[(&str, String)],
    rules: Vec<Rule>,
    turns: &[(Model<'_>, &str)],
) -> Played {
    let server = MockServer::start().await;
    for (index, rule) in rules.into_iter().enumerate() {
        Mock::given(method("POST"))
            .and(BodyHolds {
                contains: rule.contains,
            })
            .respond_with(rule.reply)
            .with_priority(u8::try_from(index + 1).expect("few rules"))
            .mount(&server)
            .await;
    }

    run(&server, setup, case, environment, turns).await
}

/// Runs `turns` against `server` and returns what came of them.
async fn run(
    server: &MockServer,
    mut setup: Setup,
    case: &Case,
    environment: &[(&str, String)],
    turns: &[(Model<'_>, &str)],
) -> Played {
    let muse = [
        ("MODEL_API_BASE_URL", "{server}".to_string()),
        ("MODEL_API_KEY", "test-key".to_string()),
    ];
    for (name, value) in muse.iter().chain(environment) {
        setup.environment.insert(
            (*name).to_string(),
            value.replace("{server}", &server.uri()),
        );
    }
    let folder = tempfile::tempdir().expect("repository");
    case::write_fixture(folder.path(), case.name).expect("the case's files");
    let finished = agent::run_turns(&setup, case, folder.path(), turns)
        .await
        .expect("the session starts");

    Played {
        answer: finished.answer,
        bodies: server
            .received_requests()
            .await
            .expect("recorded requests")
            .iter()
            .map(|received| serde_json::from_slice(&received.body).expect("JSON body"))
            .collect(),
        folder,
        input_tokens: finished.usage.input,
    }
}

/// Returns whether `body` carries every literal text of `template`.
pub(crate) fn body_carries(body: &Value, template: &str) -> bool {
    let body = body.to_string();

    literal_parts(template)
        .iter()
        .all(|part| body.contains(&json_escaped(part)))
}

/// Returns `text` as it appears inside a JSON string.
pub(crate) fn json_escaped(text: &str) -> String {
    let quoted = Value::String(text.to_string()).to_string();

    quoted[1..quoted.len() - 1].to_string()
}

/// Returns the trimmed, nonempty text of `template` outside its `{{ ... }}`
/// and `{% ... %}` tags, each of which askama fills in or drops at run time.
pub(crate) fn literal_parts(template: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut rest = template;
    while !rest.is_empty() {
        let next = ["{{", "{%"]
            .iter()
            .filter_map(|open| rest.find(open).map(|at| (at, *open)))
            .min();
        let Some((at, open)) = next else {
            parts.push(rest.to_string());
            break;
        };
        parts.push(rest[..at].to_string());
        let close = if open == "{{" { "}}" } else { "%}" };
        rest = rest[at..]
            .find(close)
            .map_or("", |end| &rest[at + end + close.len()..]);
    }

    parts
        .into_iter()
        .map(|part| part.trim().to_string())
        .filter(|part| !part.is_empty())
        .collect()
}

/// A Chat Completions reply that finishes with `message`.
pub(crate) fn completion(finish_reason: &str, message: Value) -> ResponseTemplate {
    let mut choice = json!({"finish_reason": finish_reason});
    choice["message"] = message;

    ResponseTemplate::new(200).set_body_json(json!({
        "choices": [choice],
        "usage": {"prompt_tokens": 30, "completion_tokens": 7, "total_tokens": 37}
    }))
}

/// A reply whose structured answer is `text`.
pub(crate) fn answer(text: &str) -> ResponseTemplate {
    completion(
        "stop",
        json!({"content": json!({"answer": text}).to_string()}),
    )
}

/// A reply with neither an answer nor a tool call.
pub(crate) fn empty() -> ResponseTemplate {
    completion("stop", json!({"content": null}))
}

/// A reply that calls the tool `name` with `arguments`.
pub(crate) fn call(name: &str, arguments: &Value) -> ResponseTemplate {
    tool_reply("tool_calls", name, arguments)
}

/// A reply the output limit cut while it called the tool `name`.
pub(crate) fn cut_call(name: &str, arguments: &Value) -> ResponseTemplate {
    tool_reply("length", name, arguments)
}

/// A reply with one call of `name` that ends for `finish_reason`. Each call
/// gets an identifier of its own, as a provider's calls do.
fn tool_reply(finish_reason: &str, name: &str, arguments: &Value) -> ResponseTemplate {
    static CALLS: AtomicUsize = AtomicUsize::new(0);
    let id = CALLS.fetch_add(1, Ordering::Relaxed);

    tool_reply_with_id(finish_reason, &format!("call-{id}"), name, arguments)
}

/// A reply that calls `name` under the identifier `id`, so a rule can tell
/// from the next request which call it answers.
pub(crate) fn call_with_id(id: &str, name: &str, arguments: &Value) -> ResponseTemplate {
    tool_reply_with_id("tool_calls", id, name, arguments)
}

fn tool_reply_with_id(
    finish_reason: &str,
    id: &str,
    name: &str,
    arguments: &Value,
) -> ResponseTemplate {
    completion(
        finish_reason,
        json!({"content": null, "tool_calls": [{
            "id": id,
            "type": "function",
            "function": {"name": name, "arguments": arguments.to_string()}
        }]}),
    )
}

/// A reply the output limit cut after `partial` of its text.
pub(crate) fn cut_text(partial: &str) -> ResponseTemplate {
    completion("length", json!({"content": partial}))
}

/// A reply that streams `text` as its answer's JSON, in many small events.
pub(crate) fn streamed(text: &str) -> ResponseTemplate {
    let mut body = String::new();
    for piece in text.as_bytes().chunks(6) {
        let delta = json!({"choices": [{
            "index": 0,
            "delta": {"content": String::from_utf8_lossy(piece)},
            "finish_reason": null
        }]});
        let event = format!("data: {delta}\n\n");
        body.push_str(&event);
    }
    body.push_str("data: [DONE]\n\n");

    ResponseTemplate::new(200).set_body_raw(body, "text/event-stream")
}

/// A scripted reply that answers every request whose body holds all of
/// `contains`.
pub(crate) struct Rule {
    pub(crate) contains: Vec<String>,
    pub(crate) reply: ResponseTemplate,
}

impl Rule {
    /// Answers a request holding every text of `contains`.
    pub(crate) fn when(contains: &[&str], reply: ResponseTemplate) -> Self {
        Self {
            contains: contains.iter().map(ToString::to_string).collect(),
            reply,
        }
    }
}

/// Matches a request by the text of its body.
struct BodyHolds {
    contains: Vec<String>,
}

impl wiremock::Match for BodyHolds {
    fn matches(&self, request: &wiremock::Request) -> bool {
        let body = String::from_utf8_lossy(&request.body);

        self.contains
            .iter()
            .all(|text| body.contains(text.as_str()))
    }
}

/// Returns a `read` call of `README.md`.
pub(crate) fn read_readme() -> Value {
    json!({"action": "file", "path": "README.md"})
}
