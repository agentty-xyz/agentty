//! Manually executed end-to-end checks for live model providers.

type DynError = Box<dyn std::error::Error + Send + Sync>;

#[path = "../support/context_budget.rs"]
mod context_budget_fixture;
mod deepseek;
mod features;
mod gemini;
#[path = "support/greeting.rs"]
mod greeting;
mod hosted;
mod image;
mod kimi;
mod local;
mod minimax;
#[path = "../support/model_profile.rs"]
mod model_profile_fixture;
mod muse;
mod muse_read;
mod qwen;
mod tencent;
#[path = "support/vision.rs"]
mod vision;
mod zai;
