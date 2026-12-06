//! Errors of reading and writing evaluation records.

use std::path::PathBuf;

/// A failure to encode, write, read, or parse evaluation records.
#[derive(Debug, thiserror::Error)]
pub enum EvaluationError {
    /// A record could not be encoded as JSON.
    #[error("cannot encode an evaluation record: {0}")]
    Encode(#[source] serde_json::Error),
    /// An inventory file is not valid.
    #[error("the inventory is not valid: {source}")]
    Inventory {
        /// The TOML error.
        #[source]
        source: toml::de::Error,
    },
    /// A records file could not be read or written.
    #[error("cannot access `{}`: {source}", path.display())]
    Io {
        /// The file or directory that failed.
        path: PathBuf,
        /// The filesystem error.
        #[source]
        source: std::io::Error,
    },
    /// A line of a records file is not a record.
    #[error("`{}` line {line} is not an evaluation record: {source}", path.display())]
    Parse {
        /// One-based number of the offending line.
        line: usize,
        /// The records file.
        path: PathBuf,
        /// The JSON error.
        #[source]
        source: serde_json::Error,
    },
}
