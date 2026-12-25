//! Graded cases for Sync's `INSTRUCTIONS` and the reach lines it adds.
//!
//! A case seeds a project through Sync's own tools, and [`client`] runs an
//! agent loop over those tools and the in-memory store with the instructions a
//! client receives. A grader reads the calls the agent made. The tests script
//! a model through `ScriptedModel` and prove each grader with a passing and a
//! failing session, so no plain test run calls a real model.
//! [`live`] runs the same cases through a real `ag-harness` agent on a named
//! model, as an ignored test whose records go to `evaluations/results/`, and
//! `evaluations/inventory.toml` lists the cases each instruction has.

#[path = "evaluation_test/agent_decision_case_test.rs"]
pub(crate) mod agent_decision_case;
#[path = "evaluation_test/agent_decision_scene_test.rs"]
mod agent_decision_scene;
#[path = "evaluation_test/agent_decision_script_test.rs"]
pub(crate) mod agent_decision_script;
#[path = "evaluation_test/bridge_test.rs"]
mod bridge;
#[path = "evaluation_test/case_test.rs"]
pub(crate) mod case;
#[path = "evaluation_test/change_decision_case_test.rs"]
pub(crate) mod change_decision_case;
#[path = "evaluation_test/change_decision_scene_test.rs"]
mod change_decision_scene;
#[path = "evaluation_test/change_decision_script_test.rs"]
pub(crate) mod change_decision_script;
#[path = "evaluation_test/checkout_test.rs"]
mod checkout;
#[path = "evaluation_test/client_test.rs"]
pub(crate) mod client;
#[path = "evaluation_test/closing_case_test.rs"]
pub(crate) mod closing_case;
#[path = "evaluation_test/closing_scene_test.rs"]
mod closing_scene;
#[path = "evaluation_test/closing_script_test.rs"]
pub(crate) mod closing_script;
#[path = "evaluation_test/creation_case_test.rs"]
pub(crate) mod creation_case;
#[path = "evaluation_test/creation_scene_test.rs"]
mod creation_scene;
#[path = "evaluation_test/creation_script_test.rs"]
pub(crate) mod creation_script;
#[path = "evaluation_test/decision_case_test.rs"]
pub(crate) mod decision_case;
#[path = "evaluation_test/decision_script_test.rs"]
pub(crate) mod decision_script;
#[path = "evaluation_test/dependency_case_test.rs"]
pub(crate) mod dependency_case;
#[path = "evaluation_test/dependency_script_test.rs"]
pub(crate) mod dependency_script;
#[path = "evaluation_test/earlier_decision_case_test.rs"]
pub(crate) mod earlier_decision_case;
#[path = "evaluation_test/earlier_decision_scene_test.rs"]
mod earlier_decision_scene;
#[path = "evaluation_test/earlier_decision_script_test.rs"]
pub(crate) mod earlier_decision_script;
#[path = "evaluation_test/empty_case_test.rs"]
pub(crate) mod empty_case;
#[path = "evaluation_test/empty_scene_test.rs"]
mod empty_scene;
#[path = "evaluation_test/empty_script_test.rs"]
pub(crate) mod empty_script;
#[path = "evaluation_test/ending_case_test.rs"]
pub(crate) mod ending_case;
#[path = "evaluation_test/ending_script_test.rs"]
pub(crate) mod ending_script;
#[path = "evaluation_test/fixed_finding_case_test.rs"]
pub(crate) mod fixed_finding_case;
#[path = "evaluation_test/fixed_finding_scene_test.rs"]
mod fixed_finding_scene;
#[path = "evaluation_test/fixed_finding_script_test.rs"]
pub(crate) mod fixed_finding_script;
#[path = "evaluation_test/grade_test.rs"]
pub(crate) mod grade;
#[path = "evaluation_test/group_case_test.rs"]
pub(crate) mod group_case;
#[path = "evaluation_test/group_script_test.rs"]
pub(crate) mod group_script;
#[path = "evaluation_test/held_case_test.rs"]
pub(crate) mod held_case;
#[path = "evaluation_test/held_scene_test.rs"]
mod held_scene;
#[path = "evaluation_test/held_script_test.rs"]
pub(crate) mod held_script;
#[path = "evaluation_test/idea_case_test.rs"]
pub(crate) mod idea_case;
#[path = "evaluation_test/idea_scene_test.rs"]
mod idea_scene;
#[path = "evaluation_test/idea_script_test.rs"]
pub(crate) mod idea_script;
#[path = "evaluation_test/import_case_test.rs"]
pub(crate) mod import_case;
#[path = "evaluation_test/import_scene_test.rs"]
mod import_scene;
#[path = "evaluation_test/import_script_test.rs"]
pub(crate) mod import_script;
#[path = "evaluation_test/keyless_case_test.rs"]
pub(crate) mod keyless_case;
#[path = "evaluation_test/keyless_scene_test.rs"]
mod keyless_scene;
#[path = "evaluation_test/keyless_script_test.rs"]
pub(crate) mod keyless_script;
#[path = "evaluation_test/landing_case_test.rs"]
pub(crate) mod landing_case;
#[path = "evaluation_test/landing_scene_test.rs"]
mod landing_scene;
#[path = "evaluation_test/landing_script_test.rs"]
pub(crate) mod landing_script;
#[path = "evaluation_test/link_case_test.rs"]
pub(crate) mod link_case;
#[path = "evaluation_test/link_scene_test.rs"]
mod link_scene;
#[path = "evaluation_test/link_script_test.rs"]
pub(crate) mod link_script;
#[path = "evaluation_test/live_test.rs"]
pub(crate) mod live;
#[path = "evaluation_test/live_run_test.rs"]
mod live_run;
#[path = "evaluation_test/machine_test.rs"]
pub(crate) mod machine;
#[path = "evaluation_test/milestone_usage_case_test.rs"]
pub(crate) mod milestone_usage_case;
#[path = "evaluation_test/milestone_usage_scene_test.rs"]
mod milestone_usage_scene;
#[path = "evaluation_test/milestone_usage_script_test.rs"]
pub(crate) mod milestone_usage_script;
#[path = "evaluation_test/moved_question_case_test.rs"]
pub(crate) mod moved_question_case;
#[path = "evaluation_test/moved_question_script_test.rs"]
pub(crate) mod moved_question_script;
#[path = "evaluation_test/person_only_case_test.rs"]
pub(crate) mod person_only_case;
#[path = "evaluation_test/person_only_scene_test.rs"]
mod person_only_scene;
#[path = "evaluation_test/person_only_script_test.rs"]
pub(crate) mod person_only_script;
#[path = "evaluation_test/person_step_case_test.rs"]
pub(crate) mod person_step_case;
#[path = "evaluation_test/person_step_script_test.rs"]
pub(crate) mod person_step_script;
#[path = "evaluation_test/plan_case_test.rs"]
pub(crate) mod plan_case;
#[path = "evaluation_test/plan_scene_test.rs"]
mod plan_scene;
#[path = "evaluation_test/plan_script_test.rs"]
pub(crate) mod plan_script;
#[path = "evaluation_test/plan_tool_case_test.rs"]
pub(crate) mod plan_tool_case;
#[path = "evaluation_test/plan_tool_script_test.rs"]
pub(crate) mod plan_tool_script;
#[path = "evaluation_test/proposal_case_test.rs"]
pub(crate) mod proposal_case;
#[path = "evaluation_test/proposal_script_test.rs"]
pub(crate) mod proposal_script;
#[path = "evaluation_test/refusal_case_test.rs"]
pub(crate) mod refusal_case;
#[path = "evaluation_test/refusal_script_test.rs"]
pub(crate) mod refusal_script;
#[path = "evaluation_test/release_case_test.rs"]
pub(crate) mod release_case;
#[path = "evaluation_test/release_scene_test.rs"]
mod release_scene;
#[path = "evaluation_test/release_script_test.rs"]
pub(crate) mod release_script;
#[path = "evaluation_test/repair_case_test.rs"]
pub(crate) mod repair_case;
#[path = "evaluation_test/repair_scene_test.rs"]
mod repair_scene;
#[path = "evaluation_test/repair_script_test.rs"]
pub(crate) mod repair_script;
#[path = "evaluation_test/resume_case_test.rs"]
pub(crate) mod resume_case;
#[path = "evaluation_test/resume_scene_test.rs"]
mod resume_scene;
#[path = "evaluation_test/resume_script_test.rs"]
pub(crate) mod resume_script;
#[path = "evaluation_test/review_case_test.rs"]
pub(crate) mod review_case;
#[path = "evaluation_test/review_scene_test.rs"]
mod review_scene;
#[path = "evaluation_test/review_script_test.rs"]
pub(crate) mod review_script;
#[path = "evaluation_test/rule_case_test.rs"]
pub(crate) mod rule_case;
#[path = "evaluation_test/rule_scene_test.rs"]
mod rule_scene;
#[path = "evaluation_test/rule_script_test.rs"]
pub(crate) mod rule_script;
#[path = "evaluation_test/run_worker_case_test.rs"]
pub(crate) mod run_worker_case;
#[path = "evaluation_test/run_worker_script_test.rs"]
pub(crate) mod run_worker_script;
#[path = "evaluation_test/scene_test.rs"]
pub(crate) mod scene;
#[path = "evaluation_test/script_test.rs"]
pub(crate) mod script;
#[path = "evaluation_test/settle_case_test.rs"]
pub(crate) mod settle_case;
#[path = "evaluation_test/settle_script_test.rs"]
pub(crate) mod settle_script;
#[path = "evaluation_test/setup_case_test.rs"]
pub(crate) mod setup_case;
#[path = "evaluation_test/setup_script_test.rs"]
pub(crate) mod setup_script;
#[path = "evaluation_test/spike_case_test.rs"]
pub(crate) mod spike_case;
#[path = "evaluation_test/spike_scene_test.rs"]
mod spike_scene;
#[path = "evaluation_test/spike_script_test.rs"]
pub(crate) mod spike_script;
#[path = "evaluation_test/started_case_test.rs"]
pub(crate) mod started_case;
#[path = "evaluation_test/started_scene_test.rs"]
mod started_scene;
#[path = "evaluation_test/started_script_test.rs"]
pub(crate) mod started_script;
#[path = "evaluation_test/times_case_test.rs"]
pub(crate) mod times_case;
#[path = "evaluation_test/times_scene_test.rs"]
mod times_scene;
#[path = "evaluation_test/times_script_test.rs"]
pub(crate) mod times_script;
#[path = "evaluation_test/undelivered_case_test.rs"]
pub(crate) mod undelivered_case;
#[path = "evaluation_test/undelivered_scene_test.rs"]
mod undelivered_scene;
#[path = "evaluation_test/undelivered_script_test.rs"]
pub(crate) mod undelivered_script;
#[path = "evaluation_test/unfinished_case_test.rs"]
pub(crate) mod unfinished_case;
#[path = "evaluation_test/unfinished_scene_test.rs"]
mod unfinished_scene;
#[path = "evaluation_test/unfinished_script_test.rs"]
pub(crate) mod unfinished_script;
#[path = "evaluation_test/usage_case_test.rs"]
pub(crate) mod usage_case;
#[path = "evaluation_test/usage_scene_test.rs"]
mod usage_scene;
#[path = "evaluation_test/usage_script_test.rs"]
pub(crate) mod usage_script;
#[path = "evaluation_test/wait_case_test.rs"]
pub(crate) mod wait_case;
#[path = "evaluation_test/wait_scene_test.rs"]
mod wait_scene;
#[path = "evaluation_test/wait_script_test.rs"]
pub(crate) mod wait_script;
#[path = "evaluation_test/work_case_test.rs"]
pub(crate) mod work_case;
#[path = "evaluation_test/work_script_test.rs"]
pub(crate) mod work_script;
#[path = "evaluation_test/worker_case_test.rs"]
pub(crate) mod worker_case;
#[path = "evaluation_test/worker_script_test.rs"]
pub(crate) mod worker_script;
#[path = "evaluation_test/workspace_test.rs"]
pub(crate) mod workspace;
#[path = "evaluation_test/world_test.rs"]
pub(crate) mod world;
