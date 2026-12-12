//! Deterministic checks of the manual live benchmark's scoring, summary, and
//! spend limit.
//!
//! The `live_benchmark` target makes live model calls and never runs in CI,
//! so this target includes its scoring, summary, and spend modules and tests
//! them without a model, scoring against this checkout's expected answers. It
//! also fails when this checkout no longer declares an item a case expects,
//! before a live run can report that case as stale.

#[path = "live_benchmark/answer.rs"]
mod answer;
#[path = "live_benchmark/case.rs"]
mod case;
#[path = "live_benchmark/case_test.rs"]
mod case_test;
#[path = "live_benchmark/spend.rs"]
mod spend;
#[path = "live_benchmark/spend_test.rs"]
mod spend_test;
#[path = "live_benchmark/summary.rs"]
mod summary;
#[path = "live_benchmark/summary_test.rs"]
mod summary_test;
