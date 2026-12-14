//! Graded cases for the review prompt, its three scope sentences, its tool
//! descriptions, and its output schema.
//!
//! A case is a pull request of a small invented repository and the scope its
//! review reads. [`run`] reviews it through the production `ReviewAgent`,
//! with the prompt [`crate::prompt::review_prompt`] renders and the tree tools
//! over a real directory, and a grader reads the typed answer and the tools it
//! called. The tests script a model through `ScriptedModel` and prove each
//! grader with a passing and a failing answer, so no test calls a real model.
//! [`inventory`] compares the instructions with `evaluations/inventory.toml`,
//! which lists the cases each one has.

#[path = "evaluation_test/case_test.rs"]
pub(crate) mod case;
#[path = "evaluation_test/grade_test.rs"]
pub(crate) mod grade;
#[path = "evaluation_test/inventory_test.rs"]
mod inventory;
#[path = "evaluation_test/run_test.rs"]
pub(crate) mod run;
#[path = "evaluation_test/script_test.rs"]
mod script;
