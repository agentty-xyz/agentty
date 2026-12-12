//! Deterministic checks of the manual live benchmark's delegation modes.
//!
//! The `live_benchmark` target makes live model calls and never runs in CI,
//! so this target includes its delegation module and tests it without a
//! model.

#[path = "live_benchmark/delegation.rs"]
mod delegation;
#[path = "live_benchmark/delegation_test.rs"]
mod delegation_test;
