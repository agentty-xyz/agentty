//! Deterministic static graph dispatch through host-owned worker adapters.

mod executor;
mod model;
mod utility;

pub use executor::{
    GraphEnvironmentLease, GraphExecutor, GraphPass, GraphResources, GraphWriterUse,
};
pub use model::{
    GraphAdmission, GraphAdmissionGate, GraphClaimDemand, GraphDispatch, GraphDispatchRepository,
    GraphEnvDemand, GraphEnvLocation, GraphEnvResolver, GraphExecutionRecord, GraphInputValue,
    GraphNodeRunner, GraphRunRequest,
};
pub use utility::GraphUtilityRunner;

#[cfg(test)]
#[path = "graph/support_test.rs"]
mod support_test;
