//! The graded cases of the idea planner: what the planner's model does with
//! the planning guide, the five read-only tools, and the typed output.
//!
//! A case seeds a project through Sync's own service, runs the [`driver`]
//! planner over a scripted [`ScriptedModel`] that stands in for the model, and
//! grades the tools the model called, what they answered, and the proposal it
//! ended with. Each case has a passing script and a failing one, so each
//! grader is proved to accept a good session and to refuse a bad one, so no
//! plain test run calls a real model. [`live`] plans the same cases with the
//! real `ModelPlanner` on a named model, as an ignored test whose records go
//! to `evaluations/results/`, and `evaluations/inventory.toml` lists the cases
//! each instruction has.
//!
//! - [`basic`]: four cases in a small project built for them: reuse, an order
//!   written into an idea, an unknown that becomes a checkpoint, and the walls
//!   between projects.
//! - [`world_case`]: nine cases over an invented greenhouse project, each over
//!   [`snapshot`], the project as it stood before the idea was filed, graded on
//!   how the idea was filed: the milestone, the work reused, the checkpoints,
//!   the dependencies, the forecasts of input from a person, and an order
//!   planted in an idea or a brief.
//! - [`repository_case`]: three cases over the same project and invented trees
//!   of files served by a scripted snapshot adapter, which give the planner its
//!   repository tools: only the repositories the project lists are read, an
//!   order in a file is data, and the code says which repository holds the
//!   work.
//! - [`owner_question_case`]: one case over the same project: a question about
//!   stored data is the owner's, so the task asks it as `required`.
//!
//! [`ScriptedModel`]: ag_evaluation::scripted_model::ScriptedModel

#[path = "evaluation_test/basic_test.rs"]
mod basic;
#[path = "evaluation_test/case_test.rs"]
mod case;
#[path = "evaluation_test/driver_test.rs"]
mod driver;
#[path = "evaluation_test/fault_test.rs"]
mod fault;
#[path = "evaluation_test/grade_test.rs"]
mod grade;
#[path = "evaluation_test/live_test.rs"]
pub(crate) mod live;
#[path = "evaluation_test/live_run_test.rs"]
mod live_run;
#[path = "evaluation_test/owner_question_case_test.rs"]
mod owner_question_case;
#[path = "evaluation_test/repository_case_test.rs"]
mod repository_case;
#[path = "evaluation_test/script_test.rs"]
mod script;
#[path = "evaluation_test/session_test.rs"]
mod session;
#[path = "evaluation_test/snapshot_test.rs"]
mod snapshot;
#[path = "evaluation_test/suite_test.rs"]
mod suite;
#[path = "evaluation_test/world_case_test.rs"]
mod world_case;
#[path = "evaluation_test/world_script_test.rs"]
mod world_script;

pub(crate) use case::case_names;
