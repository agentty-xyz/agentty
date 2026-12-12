//! An embedding provider that runs a BERT-style ONNX model in process, behind
//! the `local-onnx` feature.
//!
//! The model and its `WordPiece` tokenizer are read from a directory the host
//! names, after both files match the SHA-256 checksums the host gives. The
//! crate downloads nothing. Inference runs on tract's pure-Rust runtime on a
//! thread of its own.
//!
//! ```no_run
//! use std::sync::Arc;
//!
//! use ag_router::{
//!     EmbeddingProvider, EmbeddingRequest, EmbeddingRouter, LocalOnnxFiles, LocalOnnxProvider,
//! };
//!
//! async fn embed() -> Result<(), Box<dyn std::error::Error>> {
//!     let files = LocalOnnxFiles::new(
//!         "/models/mxbai-embed-xsmall-v1",
//!         "952f996d8cf46c311ee8654a750fa942b71c8b94aabe69d043dbb2bcaff5528e",
//!         "da0e79933b9ed51798a3ae27893d3c5fa4a201126cef75586296df9b4d2c62a0",
//!     );
//!     let provider =
//!         tokio::task::spawn_blocking(move || LocalOnnxProvider::mxbai_embed_xsmall_v1_int8(&files))
//!             .await??;
//!     println!("storing vectors as {}", provider.identifier());
//!     let provider: Arc<dyn EmbeddingProvider> = Arc::new(provider);
//!     let router = EmbeddingRouter::new([provider]);
//!
//!     let answer = router
//!         .embed(&EmbeddingRequest::new(
//!             "local/mxbai-embed-xsmall-v1-int8",
//!             ["first text", "second"],
//!         ))
//!         .await?;
//!     println!("{} vectors", answer.vectors().len());
//!
//!     Ok(())
//! }
//! ```

use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use bytes::Bytes;
use prost::Message;
use sha2::{Digest, Sha256};
use tokio::sync::{Semaphore, oneshot};
use tract_onnx::pb::ModelProto;
use tract_onnx::prelude::{
    Framework, InferenceModelExt, IntoRunnable, Tensor, TypedRunnableModel, tvec,
};
use tract_onnx::tract_core::internal::tract_linalg::knobs;

use crate::embedding::{EmbeddingError, EmbeddingModel, EmbeddingProvider, ProviderEmbeddings};
use crate::wordpiece::WordPiece;

/// Where the ONNX model is, relative to the model directory.
const MODEL_FILE: &str = "onnx/model_int8.onnx";

/// Where the tokenizer is, relative to the model directory.
const TOKENIZER_FILE: &str = "tokenizer.json";

/// The inputs the model takes, in its order.
const INPUTS: [&str; 2] = ["input_ids", "attention_mask"];

/// How many tokens one input holds, `[CLS]` and `[SEP]` included.
const MAX_TOKENS: u32 = 512;

/// The numbers in a vector of `mxbai-embed-xsmall-v1`, 384 of them.
const MXBAI_DIMENSIONS: NonZeroU32 = NonZeroU32::MIN.saturating_add(383);

/// The tokens the model takes: [`MAX_TOKENS`].
const MXBAI_INPUT_TOKENS: NonZeroU32 = NonZeroU32::MIN.saturating_add(MAX_TOKENS - 1);

/// The files of a local model and the checksums the host expects of them.
///
/// The model directory holds `onnx/model_int8.onnx` and `tokenizer.json`.
/// Each checksum is the 64 hexadecimal digits of the file's SHA-256, as
/// `sha256sum` prints them.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LocalOnnxFiles {
    directory: PathBuf,
    model_sha256: String,
    tokenizer_sha256: String,
}

impl LocalOnnxFiles {
    /// Names the model directory and the checksums of `onnx/model_int8.onnx`
    /// and `tokenizer.json` in it.
    pub fn new(
        directory: impl Into<PathBuf>,
        model_sha256: impl Into<String>,
        tokenizer_sha256: impl Into<String>,
    ) -> Self {
        Self {
            directory: directory.into(),
            model_sha256: model_sha256.into(),
            tokenizer_sha256: tokenizer_sha256.into(),
        }
    }
}

/// Why a local model did not load. A variant names a file, never its content.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
#[non_exhaustive]
pub enum LocalOnnxError {
    /// The checksum given for the file is not 64 hexadecimal digits.
    #[error("the checksum given for {0} is not a SHA-256 in hexadecimal")]
    InvalidChecksum(&'static str),
    /// The file does not exist.
    #[error("{0} is missing")]
    Missing(&'static str),
    /// The file could not be read.
    #[error("{0} could not be read")]
    Unreadable(&'static str),
    /// The file's checksum is not the one given.
    #[error("{0} does not match its checksum")]
    Changed(&'static str),
    /// The file has the given checksum but is not a model this provider
    /// runs: a tokenizer that is not a lowercasing BERT `WordPiece` one with
    /// `[CLS]` and `[SEP]`, or a model that does not take `input_ids` and
    /// `attention_mask` and answer one vector per token of the model's
    /// dimensions.
    #[error("{0} is not a model this provider runs")]
    Malformed(&'static str),
}

/// An [`EmbeddingProvider`] that embeds text in process with an ONNX model.
///
/// A text becomes `[CLS]`, at most two fewer `WordPiece` tokens than the
/// model's [`EmbeddingModel::max_input_tokens`] (510 for the 512 of
/// `mxbai-embed-xsmall-v1`), and `[SEP]`; a longer text is cut, not refused.
/// The vector is the mean of the model's last hidden states over those tokens,
/// scaled to unit length. The tokenizer lowercases, strips accents, splits on
/// whitespace and punctuation, and cuts words into the longest pieces its
/// vocabulary holds, as Hugging Face's `tokenizers` does for BERT. A special
/// token written in the text, such as `[CLS]`, is plain text.
///
/// Inference runs on a thread of its own, one text at a time across all
/// callers, not on the async runtime's threads or its blocking pool. A model
/// cannot be interrupted, so a caller that stops waiting leaves the thread to
/// finish alone, and the runtime does not wait for it when it shuts down.
///
/// `Debug` shows the model, never its files.
pub struct LocalOnnxProvider {
    model: EmbeddingModel,
    network: Arc<Network>,
    /// One embedding at a time, however many callers there are. A thread
    /// holds it until the model returns, even when its caller gave up.
    permit: Arc<Semaphore>,
}

/// The loaded tokenizer and model.
struct Network {
    /// The id of `[CLS]`, which starts every input.
    classify: i64,
    plan: Arc<TypedRunnableModel>,
    /// How many `WordPiece` tokens of a text count, the rest being cut:
    /// the model's input limit less `[CLS]` and `[SEP]`.
    max_pieces: usize,
    /// The id of `[SEP]`, which ends every input.
    separate: i64,
    tokenizer: WordPiece,
}

impl LocalOnnxProvider {
    /// Loads the model named `model` from `files`, which must produce
    /// vectors of `model`'s dimensions, and runs it once to check that it
    /// does. A text is cut to `model`'s input limit, so the limit must be
    /// one the ONNX model accepts.
    ///
    /// On x86-64, loading first makes tract run without AVX2 and FMA for the
    /// rest of the process, whatever `TRACT_CPU_ISA` says: its portable
    /// kernels give the same vectors on every processor and are much faster
    /// than its AVX2 ones on int8 models. tract detects the features once,
    /// so this holds when no other tract code ran before the first load.
    ///
    /// Loading reads, checks, parses, and optimizes the model, which takes a
    /// while and blocks: call it from a thread that may block, such as
    /// `tokio::task::spawn_blocking`.
    ///
    /// # Errors
    /// Returns [`LocalOnnxError`] when a file is missing, unreadable, or
    /// does not match its checksum, which is checked before the file is
    /// parsed, and when a file is not a model this provider runs.
    pub fn load(model: EmbeddingModel, files: &LocalOnnxFiles) -> Result<Self, LocalOnnxError> {
        pin_features();
        let tokenizer_pin = checksum(&files.tokenizer_sha256, TOKENIZER_FILE)?;
        let model_pin = checksum(&files.model_sha256, MODEL_FILE)?;
        let json = read_checked(&files.directory, TOKENIZER_FILE, &tokenizer_pin)?;
        let tokenizer =
            WordPiece::from_json(&json).ok_or(LocalOnnxError::Malformed(TOKENIZER_FILE))?;
        let (Some(classify), Some(separate)) = (tokenizer.id("[CLS]"), tokenizer.id("[SEP]"))
        else {
            return Err(LocalOnnxError::Malformed(TOKENIZER_FILE));
        };
        drop(json);

        let bytes = read_checked(&files.directory, MODEL_FILE, &model_pin)?;
        let plan = plan(bytes).ok_or(LocalOnnxError::Malformed(MODEL_FILE))?;
        let limit = usize::try_from(model.max_input_tokens().get()).unwrap_or(usize::MAX);
        let network = Network {
            classify: i64::from(classify),
            max_pieces: limit.saturating_sub(2),
            plan,
            separate: i64::from(separate),
            tokenizer,
        };
        let dimensions = usize::try_from(model.dimensions().get()).unwrap_or(usize::MAX);
        let probe = network.hidden_sum(&[]);
        if probe.is_none_or(|sum| sum.len() != dimensions) {
            return Err(LocalOnnxError::Malformed(MODEL_FILE));
        }

        Ok(Self {
            model,
            network: Arc::new(network),
            permit: Arc::new(Semaphore::new(1)),
        })
    }

    /// Loads `mxbai-embed-xsmall-v1` quantized to 8 bits, at Hugging Face
    /// revision `e6ac24e5d6efb8782b59de1647b3ececb4ece94e`, from `files`.
    ///
    /// The model is served as `local/mxbai-embed-xsmall-v1-int8` at revision
    /// `e6ac24e5`, with 384 dimensions and 512 input tokens, so
    /// [`Self::identifier`] is `mxbai-embed-xsmall-v1-int8@e6ac24e5`. The
    /// directory holds that revision's `onnx/model_int8.onnx` and
    /// `tokenizer.json`.
    ///
    /// # Errors
    /// Returns [`LocalOnnxError`] as [`Self::load`] does.
    pub fn mxbai_embed_xsmall_v1_int8(files: &LocalOnnxFiles) -> Result<Self, LocalOnnxError> {
        let model = EmbeddingModel::new(
            "local/mxbai-embed-xsmall-v1-int8",
            "e6ac24e5",
            MXBAI_DIMENSIONS,
            MXBAI_INPUT_TOKENS,
        )
        .ok()
        .ok_or(LocalOnnxError::Malformed(MODEL_FILE))?;

        Self::load(model, files)
    }

    /// Returns the identifier the provider's vectors are stored with: the
    /// model's name, without its provider, and its revision, as
    /// `name@revision`.
    pub fn identifier(&self) -> String {
        format!("{}@{}", self.model.name(), self.model.revision())
    }
}

impl std::fmt::Debug for LocalOnnxProvider {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("LocalOnnxProvider")
            .field("model", &self.model.stable_id())
            .finish_non_exhaustive()
    }
}

#[async_trait]
impl EmbeddingProvider for LocalOnnxProvider {
    fn model(&self) -> &EmbeddingModel {
        &self.model
    }

    async fn embed(&self, texts: &[String]) -> Result<ProviderEmbeddings, EmbeddingError> {
        let held = Arc::clone(&self.permit).acquire_owned().await.ok();
        let network = Arc::clone(&self.network);
        let texts = texts.to_vec();
        let embedded = on_own_thread(move || {
            let answer = network.embed_all(&texts);
            drop(held);

            answer
        })
        .await;

        embedded.unwrap_or(Err(EmbeddingError::provider(None)))
    }
}

impl Network {
    /// Returns the unit vectors of `texts`, in order, and the tokens fed to
    /// the model, or the failure of the first text that failed.
    fn embed_all(&self, texts: &[String]) -> Result<ProviderEmbeddings, EmbeddingError> {
        let mut vectors = Vec::with_capacity(texts.len());
        let mut input_tokens = 0_u64;
        for text in texts {
            let mut ids = self.tokenizer.tokenize(text);
            ids.truncate(self.max_pieces);
            input_tokens += u64::try_from(ids.len() + 2).unwrap_or(u64::MAX);
            vectors.push(self.unit_vector(&ids)?);
        }

        Ok(ProviderEmbeddings::new(vectors, input_tokens))
    }

    /// Returns the L2-normalized mean of the last hidden states of `[CLS]`,
    /// `ids`, and `[SEP]`. The sum is normalized as it is: dividing it by the
    /// token count first would change nothing but rounding.
    fn unit_vector(&self, ids: &[u32]) -> Result<Vec<f32>, EmbeddingError> {
        let sum = self.hidden_sum(ids).ok_or(EmbeddingError::provider(None))?;
        let norm = sum.iter().map(|value| value * value).sum::<f32>().sqrt();
        if norm == 0.0 || !norm.is_finite() {
            return Err(EmbeddingError::provider(None));
        }

        Ok(sum.into_iter().map(|value| value / norm).collect())
    }

    /// Returns the sum over tokens of the model's last hidden states for
    /// `[CLS]`, `ids`, and `[SEP]`, or `None` when the model fails or does
    /// not answer one state per token.
    fn hidden_sum(&self, ids: &[u32]) -> Option<Vec<f32>> {
        let input: Vec<i64> = std::iter::once(self.classify)
            .chain(ids.iter().map(|id| i64::from(*id)))
            .chain(std::iter::once(self.separate))
            .collect();
        let length = input.len();
        let tensor = |values: &[i64]| Tensor::from_shape(&[1, length], values).ok();
        let tokens = tensor(&input)?;
        let mask = tensor(&vec![1; length])?;
        let outputs = self.plan.run(tvec![tokens.into(), mask.into()]).ok()?;
        let hidden = outputs.first()?.to_plain_array_view::<f32>().ok()?;
        let [1, states, dimensions] = *hidden.shape() else {
            return None;
        };

        (states == length && dimensions > 0).then(|| {
            (0..dimensions)
                .map(|dimension| (0..states).map(|state| hidden[[0, state, dimension]]).sum())
                .collect()
        })
    }
}

/// Runs `work` on a thread of its own and returns what it returned, or
/// `None` when it panicked or no thread could start.
///
/// A model cannot be interrupted, so it stays off the runtime's blocking
/// pool, which the runtime waits for when it shuts down. Nothing waits for
/// this thread, and a caller that stops waiting leaves it to finish alone.
async fn on_own_thread<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    let (sender, receiver) = oneshot::channel();
    // When no thread starts, the closure and its sender drop, which the
    // receiver reports like a panic.
    drop(
        std::thread::Builder::new()
            .name("ag-router-onnx".into())
            .spawn(move || {
                let _ = sender.send(work());
            }),
    );

    receiver.await.ok()
}

/// Edits the features tract detects, for the rest of the process, to
/// [`feature_edits`] of this architecture.
fn pin_features() {
    knobs::TRACT_CPU_ISA.set(Some(feature_edits(std::env::consts::ARCH).to_owned()));
}

/// Returns the edits, as `TRACT_CPU_ISA` takes them, to the features tract
/// detects on `architecture`: none but on x86-64, where AVX2 and FMA are
/// switched off.
fn feature_edits(architecture: &str) -> &'static str {
    if architecture == "x86_64" {
        "-avx2,-fma"
    } else {
        ""
    }
}

/// Returns the runnable plan of the ONNX model `bytes`, or `None` when it
/// does not parse or optimize, or does not take exactly [`INPUTS`] in order.
/// The protobuf is decoded from `bytes` without copying them and dropped once
/// the model holds its weights.
fn plan(bytes: Vec<u8>) -> Option<Arc<TypedRunnableModel>> {
    let proto = ModelProto::decode(Bytes::from(bytes)).ok()?;
    let model = tract_onnx::onnx().model_for_proto_model(&proto).ok()?;
    drop(proto);
    let inputs: Vec<&str> = model
        .input_outlets()
        .ok()?
        .iter()
        .map(|outlet| model.node(outlet.node).name.as_str())
        .collect();
    if inputs != INPUTS {
        return None;
    }

    model.into_optimized().ok()?.into_runnable().ok()
}

/// Returns the 32 bytes of the hexadecimal SHA-256 `digest` given for `file`.
fn checksum(digest: &str, file: &'static str) -> Result<Vec<u8>, LocalOnnxError> {
    hex::decode(digest.trim())
        .ok()
        .filter(|bytes| bytes.len() == 32)
        .ok_or(LocalOnnxError::InvalidChecksum(file))
}

/// Reads `file` in `directory` and returns it when its SHA-256 is `expected`.
fn read_checked(
    directory: &Path,
    file: &'static str,
    expected: &[u8],
) -> Result<Vec<u8>, LocalOnnxError> {
    let bytes = std::fs::read(directory.join(file)).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            LocalOnnxError::Missing(file)
        } else {
            LocalOnnxError::Unreadable(file)
        }
    })?;
    if Sha256::digest(&bytes)[..] != *expected {
        return Err(LocalOnnxError::Changed(file));
    }

    Ok(bytes)
}

#[cfg(test)]
#[path = "local_onnx_test_support_test.rs"]
pub(crate) mod test_support;

#[cfg(test)]
#[path = "local_onnx_test.rs"]
mod tests;
