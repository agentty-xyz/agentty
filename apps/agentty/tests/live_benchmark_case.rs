//! Deterministic checks of the manual live benchmark's scoring and summary.
//!
//! The `live_benchmark` target makes live model calls and never runs in CI,
//! so this target includes its scoring and summary modules and tests them
//! without a model. It also fails when this checkout no longer declares an
//! item a case expects, before a live run can report that case as stale.

#[path = "live_benchmark/answer.rs"]
#[expect(
    dead_code,
    reason = "the scored cases need only the answer type, not its loading"
)]
mod answer;
#[path = "live_benchmark/case.rs"]
mod case;
#[path = "live_benchmark/case_test.rs"]
mod case_test;
#[path = "live_benchmark/summary.rs"]
mod summary;
#[path = "live_benchmark/summary_test.rs"]
mod summary_test;
