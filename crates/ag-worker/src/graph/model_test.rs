//! Default dispatch repository behavior tests.

use std::num::NonZeroU64;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use ag_contracts::OneShotError;
use ag_session::ExecutionGraph;
use async_trait::async_trait;

use super::{
    GraphAdmission, GraphAdmissionGate, GraphClaimDemand, GraphDispatch, GraphDispatchRepository,
    GraphEnvLocation, GraphExecutionRecord,
};
use crate::graph::support_test::dispatch;

/// Repository that relies on the default `claim_gated` and claims every
/// node it is asked to, counting those claims.
#[derive(Default)]
struct PlainRepository {
    claims: AtomicUsize,
}

#[async_trait]
impl GraphDispatchRepository for PlainRepository {
    async fn graph(
        &self,
        _id: &str,
        _revision: NonZeroU64,
    ) -> Result<ExecutionGraph, OneShotError> {
        Err(OneShotError::new("unused"))
    }

    async fn claim(
        &self,
        _graph_id: &str,
        _revision: NonZeroU64,
        _node_id: &str,
        _execution_id: &str,
        _location: &GraphEnvLocation,
    ) -> Result<GraphAdmission, OneShotError> {
        self.claims.fetch_add(1, Ordering::SeqCst);

        Ok(GraphAdmission::Claimed(Box::new(dispatch())))
    }

    async fn finish(&self, _dispatch: &GraphDispatch, _body: &str) -> Result<(), OneShotError> {
        Ok(())
    }

    async fn fail(&self, _record: &GraphExecutionRecord, _error: &str) -> Result<(), OneShotError> {
        Ok(())
    }
}

/// Gate that always gives the same answer.
struct FixedGate(bool);

impl GraphAdmissionGate for FixedGate {
    fn admit(&self, demand: &GraphClaimDemand) -> bool {
        // The default asks without a demand it cannot read.
        assert_eq!(*demand, GraphClaimDemand::default());

        self.0
    }
}

#[tokio::test]
async fn default_gated_claims_ask_the_gate_before_claiming() {
    // Arrange
    let repository = PlainRepository::default();
    let location = GraphEnvLocation::Folder("workspace".into());
    let claim = |admits: bool| {
        repository.claim_gated(
            "graph",
            NonZeroU64::MIN,
            "node",
            "execution",
            &location,
            Arc::new(FixedGate(admits)),
        )
    };

    // Act
    let refused = claim(false).await.expect("refusal");
    let claims_after_refusal = repository.claims.load(Ordering::SeqCst);
    let admitted = claim(true).await.expect("claim");

    // Assert
    assert_eq!(refused, GraphAdmission::Blocked);
    assert_eq!(claims_after_refusal, 0);
    assert!(matches!(admitted, GraphAdmission::Claimed(_)));
    assert_eq!(repository.claims.load(Ordering::SeqCst), 1);
}
