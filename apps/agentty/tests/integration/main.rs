//! Integration tests of the `agentty` library and binary that need no
//! terminal, built as one test binary so the package links its dependencies
//! once instead of once per suite. Each suite is a module. The PTY scenarios,
//! the protocol compliance run, the live prompt evaluation, the live
//! benchmark, and the marketing assets stay separate targets: see the
//! `[[test]]` entries in `Cargo.toml`.

mod auth;
mod fs;
mod headless_run;
mod live_benchmark;
#[path = "../prompt_evaluation/grader.rs"]
mod prompt_evaluation_grader;
mod sandbox_helper;
mod self_update;
mod telemetry;
