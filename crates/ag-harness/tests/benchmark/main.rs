//! Manually executed, real-model context and token-estimate benchmarks.
//!
//! The end-to-end compatibility benchmark drives `agentty run` and lives in
//! the `agentty` crate as its `live_benchmark` test.

mod context;
mod estimate;
mod summary;

use std::path::Path;
use std::{env, io};

use ag_harness::Repository;
use ag_harness::model::ModelClient;
use ag_harness::provider::{KimiConfig, MUSE_SPARK_1_3, MuseConfig, QWEN_PLUS, QwenConfig};

type DynError = Box<dyn std::error::Error + Send + Sync>;

const MODEL_API_BASE_URL: &str = "https://api.meta.ai/v1";
const GIT_EXECUTABLE_ENV: &str = "AG_HARNESS_GIT_EXECUTABLE";
const SUITE_ENV: &str = "AG_HARNESS_BENCHMARK_SUITE";

#[tokio::main]
async fn main() -> Result<(), DynError> {
    match env::var(SUITE_ENV).as_deref() {
        Ok("context") => context::run().await,
        Ok("estimate") => estimate::run().await,
        _ => Err(format!(
            "set {SUITE_ENV} to context or estimate; the compatibility benchmark is the agentty \
             crate's live_benchmark test"
        )
        .into()),
    }
}

fn benchmark_repository(root: &Path) -> Result<Repository, DynError> {
    let git_executable = env::var_os(GIT_EXECUTABLE_ENV).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("{GIT_EXECUTABLE_ENV} must select the host Git executable"),
        )
    })?;

    Repository::new(root, git_executable).map_err(Into::into)
}

#[derive(Clone, Copy)]
enum Provider {
    Kimi,
    Muse,
    Qwen,
}

impl Provider {
    const ALL: [Self; 3] = [Self::Kimi, Self::Muse, Self::Qwen];

    fn client(self) -> Result<ModelClient, DynError> {
        match self {
            Self::Kimi => Ok(ModelClient::kimi(KimiConfig {
                api_key: env::var("KIMI_API_KEY")?,
                base_url: env::var("KIMI_BASE_URL")?,
                model: env::var("KIMI_MODEL")?,
            })?),
            Self::Muse => Ok(ModelClient::muse(MuseConfig {
                api_key: env::var("MODEL_API_KEY")?,
                base_url: env::var("MODEL_API_BASE_URL")
                    .unwrap_or_else(|_| MODEL_API_BASE_URL.to_string()),
                model: self.model(),
            })?),
            Self::Qwen => Ok(ModelClient::qwen(QwenConfig {
                api_key: env::var("DASHSCOPE_API_KEY")?,
                base_url: env::var("DASHSCOPE_BASE_URL")?,
                model: self.model(),
            })?),
        }
    }

    fn model(self) -> String {
        match self {
            Self::Kimi => env::var("KIMI_MODEL").unwrap_or_default(),
            Self::Muse => {
                env::var("MODEL_API_MODEL").unwrap_or_else(|_| MUSE_SPARK_1_3.to_string())
            }
            Self::Qwen => env::var("QWEN_MODEL").unwrap_or_else(|_| QWEN_PLUS.to_string()),
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Kimi => "kimi",
            Self::Muse => "muse",
            Self::Qwen => "qwen",
        }
    }
}
