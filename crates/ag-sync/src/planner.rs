//! The planner: the port that turns an idea into a proposal, the guide, the
//! read-only tools, and the answer schema a model-backed planner uses, the
//! model that plans on any `provider/model` of `ag-harness` through those
//! tools, and the background worker that plans each submitted idea.

pub mod answer;
pub mod choice;
pub mod model;
mod port;
pub mod prompt;
pub mod tool;
pub mod worker;

pub use port::{PlanFailure, Planner, PlanningInput};

#[cfg(test)]
#[path = "planner/evaluation_test.rs"]
mod evaluation;

#[cfg(test)]
#[path = "planner/inventory_test.rs"]
mod inventory;

#[cfg(test)]
#[path = "planner_test_support_test.rs"]
pub(crate) mod test_support;

#[cfg(test)]
#[path = "planner_test.rs"]
mod tests;
