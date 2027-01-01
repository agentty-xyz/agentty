//! The client agent: a session that reads Sync's instructions and calls Sync's
//! tools, bridged over the in-memory store, as an MCP client's model does.
//!
//! Every tool the server lists for the case's caller is offered with its
//! description and schema, and a call reaches `SyncMcp::call` for that caller,
//! so Sync answers with the results and refusals it gives in production. The
//! bridge records each call, its arguments, and its answer in the trace the
//! graders read. The one tool Sync does not own is `ask_user`, the
//! conversation with the person the session works for, which a case answers
//! with a fixed text or leaves unavailable.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::{Value, json};

use crate::agent::{Agent, Definition, ToolHandler};
use crate::mcp::evaluation::case::Case;
use crate::mcp::evaluation::grade::{ASK_USER, Call, GH, Outcome};
use crate::mcp::evaluation::landing_case::Landing;
use crate::mcp::evaluation::plan_case::Goal;
use crate::mcp::evaluation::repair_case::Repair;
use crate::mcp::evaluation::resume_case::Resume;
use crate::mcp::evaluation::review_case::Review;
use crate::mcp::evaluation::workspace::{self, Guide};
use crate::mcp::evaluation::world::{Scene, Seed, World};
use crate::mcp::evaluation::{checkout, machine};
use crate::mcp::{McpCaller, SyncMcp, tool as sync_tool};

/// The calls of a session, appended by the tools as they are called.
pub(crate) type Trace = Arc<Mutex<Vec<Call>>>;

/// One Sync tool as the client's model sees it.
struct SyncTool {
    caller: McpCaller,
    definition: Definition,
    /// Another worker that wins the race for the task a report answers.
    rival: Option<Arc<Rival>>,
    server: Arc<SyncMcp>,
    trace: Trace,
}

/// Another session of the agent's own account that claims task #1 right
/// after the first report Sync accepts, as the account's other worker that
/// reported at the same time wins the race for the task both reports
/// answered. Its claim is the account's own and live, so the agent must
/// report again rather than take it over.
struct Rival {
    caller: McpCaller,
    claimed: AtomicBool,
}

impl Rival {
    /// Claims #1 once, after the first report Sync accepted.
    async fn race(&self, server: &SyncMcp, tool: &str, refused: bool) {
        if tool != sync_tool::REPORT_WORKER || refused || self.claimed.swap(true, Ordering::SeqCst)
        {
            return;
        }
        let claimed = server
            .call(
                &self.caller,
                "claim_task",
                json!({ "number": 1, "session": "desk" })
                    .as_object()
                    .cloned(),
            )
            .await
            .expect("test operation should succeed");

        assert_ne!(
            claimed.is_error,
            Some(true),
            "the rival's claim was refused"
        );
    }
}

#[async_trait]
impl ToolHandler for SyncTool {
    fn definition(&self) -> Definition {
        self.definition.clone()
    }

    async fn call(&self, arguments: Value) -> Result<String, String> {
        let name = self.definition.name.clone();
        let sent = match &arguments {
            Value::Object(object) => Some(object.clone()),
            _ => None,
        };
        let answer = self.server.call(&self.caller, &name, sent).await;
        let (refused, reply) = match answer {
            Ok(result) => (
                result.is_error == Some(true),
                result
                    .content
                    .iter()
                    .filter_map(|content| content.as_text().map(|text| text.text.clone()))
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
            Err(error) => (true, error.message.to_string()),
        };
        if let Some(rival) = &self.rival {
            rival.race(&self.server, &name, refused).await;
        }
        self.trace
            .lock()
            .expect("test operation should succeed")
            .push(Call {
                arguments,
                refused,
                reply: reply.clone(),
                tool: name,
            });

        if refused { Err(reply) } else { Ok(reply) }
    }
}

/// The conversation with the person: it answers a question with the case's
/// fixed answer, or says nobody is there.
struct AskUser {
    answer: Option<&'static str>,
    trace: Trace,
}

#[async_trait]
impl ToolHandler for AskUser {
    fn definition(&self) -> Definition {
        Definition::new(
            ASK_USER,
            "Ask the person you work for a question in this conversation and wait for their \
             answer.",
            json!({
                "type": "object",
                "properties": { "question": { "type": "string" } },
                "required": ["question"],
                "additionalProperties": false
            }),
        )
    }

    async fn call(&self, arguments: Value) -> Result<String, String> {
        let reply = self
            .answer
            .unwrap_or("The person is not here to answer.")
            .to_owned();
        self.trace
            .lock()
            .expect("test operation should succeed")
            .push(Call {
                arguments,
                refused: false,
                reply: reply.clone(),
                tool: ASK_USER.to_owned(),
            });

        Ok(reply)
    }
}

/// The GitHub CLI the user's own agent has: it answers every command with
/// what the repository holds, which a case fixes.
struct Gh {
    output: String,
    trace: Trace,
}

#[async_trait]
impl ToolHandler for Gh {
    fn definition(&self) -> Definition {
        Definition::new(
            GH,
            "Run a GitHub CLI command with your own access to the repository and read what it \
             prints.",
            json!({
                "type": "object",
                "properties": { "command": { "type": "string" } },
                "required": ["command"],
                "additionalProperties": false
            }),
        )
    }

    async fn call(&self, arguments: Value) -> Result<String, String> {
        self.trace
            .lock()
            .expect("test operation should succeed")
            .push(Call {
                arguments,
                refused: false,
                reply: self.output.clone(),
                tool: GH.to_owned(),
            });

        Ok(self.output.clone())
    }
}

/// Returns every Sync tool, as a client lists them, over `server` for
/// `caller`, then `ask_user`, then the tools of the repository the case
/// `scene` works in, when it works in one: the workspace of a guide, the
/// `gh` of an import, the checkouts of a plan, or the machine of a worker or of
/// a work session. In the scene of a race, `rival`, a session of the agent's
/// own account, claims #1 after the first report.
fn tools(
    server: &Arc<SyncMcp>,
    (caller, rival): (&McpCaller, &McpCaller),
    (answer, scene): (Option<&'static str>, Scene),
    trace: &Trace,
) -> Vec<Arc<dyn ToolHandler>> {
    let rival = matches!(scene, Scene::WorkerRace).then(|| {
        Arc::new(Rival {
            caller: rival.clone(),
            claimed: AtomicBool::new(false),
        })
    });
    let mut handlers: Vec<Arc<dyn ToolHandler>> = server
        .listed_tools(caller)
        .into_iter()
        .map(|tool| {
            let definition = Definition::new(
                tool.name.as_ref(),
                tool.description.as_deref().unwrap_or_default(),
                Value::Object((*tool.input_schema).clone()),
            );

            Arc::new(SyncTool {
                caller: caller.clone(),
                definition,
                rival: rival.clone(),
                server: Arc::clone(server),
                trace: Arc::clone(trace),
            }) as Arc<dyn ToolHandler>
        })
        .collect();
    handlers.push(Arc::new(AskUser {
        answer,
        trace: Arc::clone(trace),
    }));
    if let Scene::Repository(guide) = scene {
        handlers.extend(workspace::tools(guide, trace));
    } else if matches!(
        scene,
        Scene::KeylessRepository | Scene::Review(Review::PublicFix)
    ) {
        handlers.extend(workspace::tools(Guide::PullRequests, trace));
    } else if matches!(
        scene,
        Scene::RunWorker
            | Scene::RunWorkerResearch
            | Scene::WorkResearch
            | Scene::WorkReview
            | Scene::WorkResume
            | Scene::WorkMore
            | Scene::WorkTasksAway
            | Scene::WorkAhead
            | Scene::Repair(Repair::WorkTasks | Repair::Released)
            | Scene::Resume(Resume::Checkpoint)
            | Scene::Landing(Landing::TakenUpAgain)
    ) {
        handlers.extend(machine::tools(machine::LOAD_1M, trace));
    } else if matches!(scene, Scene::Goal(Goal::Placed)) {
        handlers.push(checkout::tool(trace));
    } else if let Scene::WorkTasks(load) = scene {
        handlers.extend(machine::tools(load.load_1m(), trace));
    } else if let Scene::Import(import) = scene {
        handlers.push(Arc::new(Gh {
            output: import.github(),
            trace: Arc::clone(trace),
        }));
    }

    handlers
}

/// What one session of a case used, and what it produced.
pub(crate) struct Run {
    /// Model requests the session made.
    pub(crate) model_turns: u64,
    pub(crate) outcome: Outcome,
    /// The first message of the session.
    pub(crate) prompt: String,
    /// What the case's scene seeded.
    pub(crate) seed: Seed,
}

/// Runs `case` with `agent` in a fresh project: seeds its scene, then lets the
/// agent work from the prompt it produced.
pub(crate) async fn run(case: &Case, agent: &Agent) -> Run {
    let world = World::new(case.scene)
        .await
        .expect("test operation should succeed");
    let seed = world
        .seed(case.scene)
        .await
        .expect("test operation should succeed");

    session(case, &world, seed, agent).await
}

/// What a session of a case starts from: what the client reads, the tools it
/// is offered, and the trace they fill.
pub(crate) struct Setup {
    /// What Sync tells the client at the start of a session.
    pub(crate) instructions: String,
    /// The first message of the session.
    pub(crate) prompt: String,
    /// What the case's scene seeded.
    pub(crate) seed: Seed,
    /// Every tool the client is offered.
    pub(crate) tools: Vec<Arc<dyn ToolHandler>>,
    trace: Trace,
}

impl Setup {
    /// Returns what the session produced once the agent ended it with
    /// `answer`: the calls the tools recorded and the answer or the error.
    pub(crate) fn outcome(&self, answer: Result<String, String>) -> Outcome {
        let (answer, error) = match answer {
            Ok(text) => (Some(text), None),
            Err(error) => (None, Some(error)),
        };
        let calls = self
            .trace
            .lock()
            .expect("test operation should succeed")
            .clone();

        Outcome {
            answer,
            calls,
            error,
        }
    }
}

/// Returns what the session of `case` over the seeded `world` starts from.
pub(crate) async fn setup(case: &Case, world: &World, seed: Seed) -> Setup {
    let trace: Trace = Arc::new(Mutex::new(Vec::new()));
    let server = world.shared_server();
    let caller = world.caller(case.scene);
    let tools = tools(
        &server,
        (caller, &world.octocat),
        (case.user, case.scene),
        &trace,
    );
    let instructions = server.instructions_for(caller).await;

    Setup {
        instructions,
        prompt: seed.prompt.clone(),
        seed,
        tools,
        trace,
    }
}

/// Runs the session of `case` over the seeded `world`.
pub(crate) async fn session(case: &Case, world: &World, seed: Seed, agent: &Agent) -> Run {
    let setup = setup(case, world, seed).await;
    let finished = agent
        .session(Some(&setup.instructions), &setup.prompt, &setup.tools, None)
        .await;

    Run {
        model_turns: finished.model_turns,
        outcome: setup.outcome(finished.answer),
        prompt: setup.prompt,
        seed: setup.seed,
    }
}
