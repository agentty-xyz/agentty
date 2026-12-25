//! The local embedding model's files: where `ag-router`'s `LocalOnnxProvider`
//! reads `mxbai-embed-xsmall-v1` quantized to 8 bits, the SHA-256 checksums
//! it checks them against before it parses them, and `sync-server model fetch`,
//! which downloads the files at the pinned revision and checks the same
//! checksums.

use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

use ag_router::{LocalOnnxFiles, LocalOnnxProvider, is_direct_url};
use ag_sync::{BoxError, is_loopback_host};
use axum::http::Uri;
use reqwest::header::LOCATION;
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::config::Fetch;

/// The checksums of the released model's files, in `sha256sum` format.
pub(crate) const RELEASED_CHECKSUMS: &str = include_str!("../model.sha256");

/// The model's repository on the source.
const REPOSITORY: &str = "mixedbread-ai/mxbai-embed-xsmall-v1";

/// The revision of the repository that [`RELEASED_CHECKSUMS`] describes.
const REVISION: &str = "e6ac24e5d6efb8782b59de1647b3ececb4ece94e";

/// The ONNX model, relative to the model directory.
const MODEL_FILE: &str = "onnx/model_int8.onnx";

/// The tokenizer, relative to the model directory.
const TOKENIZER_FILE: &str = "tokenizer.json";

/// The most bytes one file may have, which a mirror that answers more is
/// stopped at.
pub(crate) const MAX_FILE_BYTES: usize = 512 * 1024 * 1024;

/// How long connecting to the source may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);

/// How long one file's download may take.
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(300);

/// The most redirects one download follows.
const MAX_REDIRECTS: usize = 10;

/// How long to wait before each further attempt at a file whose download
/// failed in a way that may pass, so their number bounds the attempts.
const RETRY_DELAYS: [Duration; 3] = [
    Duration::from_secs(2),
    Duration::from_secs(10),
    Duration::from_secs(30),
];

/// Where the model's files are downloaded from: an `https` URL, or an `http`
/// one at a loopback address, without a trailing `/`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Source(String);

impl Source {
    /// Accepts an `https` URL with an authority, or an `http` one whose host
    /// is a loopback address, with no credentials, query, or fragment.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidSource`], which does not quote `text`, for anything
    /// else: the text may hold credentials.
    pub(crate) fn parse(text: &str) -> Result<Self, InvalidSource> {
        let uri = text.parse::<Uri>().unwrap_or_default();
        let allowed = match (uri.scheme_str(), uri.authority()) {
            (Some("https"), Some(authority)) => Some(authority),
            (Some("http"), Some(authority)) if is_loopback_host(authority.host()) => {
                Some(authority)
            }
            _ => None,
        };
        match allowed {
            Some(authority)
                if uri.query().is_none()
                    && !authority.as_str().contains('@')
                    && !text.contains('#') =>
            {
                Ok(Self(text.trim_end_matches('/').to_owned()))
            }
            _ => Err(InvalidSource),
        }
    }

    /// Returns the address of `file` in the pinned revision.
    fn url(&self, file: &str) -> String {
        format!("{}/{REPOSITORY}/resolve/{REVISION}/{file}", self.0)
    }

    /// Returns whether the source is reached without TLS.
    fn is_plain(&self) -> bool {
        self.0.starts_with("http:")
    }
}

/// The source is not an `https` URL, or an `http` one at a loopback address.
/// It never quotes the value, which may hold credentials.
#[derive(Debug, Eq, Error, PartialEq)]
#[error(
    "the model source is not an https URL such as https://huggingface.co, or an http URL at a \
     loopback address"
)]
pub(crate) struct InvalidSource;

/// Returns the files in `directory` with the checksums `checksums` lists, in
/// `sha256sum` format. A file `checksums` has no line for gets an empty
/// checksum, which the provider refuses to load with.
pub(crate) fn files(directory: &Path, checksums: &str) -> LocalOnnxFiles {
    LocalOnnxFiles::new(
        directory,
        checksum(checksums, MODEL_FILE),
        checksum(checksums, TOKENIZER_FILE),
    )
}

/// Loads the model in `directory`, checked against `checksums`.
///
/// # Errors
///
/// Returns the provider's reason, which names no file content, when the
/// files are missing, differ from the checksums, or are not the model.
pub(crate) fn load(directory: &Path, checksums: &str) -> Result<LocalOnnxProvider, String> {
    LocalOnnxProvider::mxbai_embed_xsmall_v1_int8(&files(directory, checksums))
        .map_err(|error| error.to_string())
}

/// Returns the digest `checksums` lists for `file`, or an empty one.
fn checksum(checksums: &str, file: &str) -> String {
    entries(checksums)
        .find(|(_, name)| *name == file)
        .map_or_default(|(digest, _)| digest.to_owned())
}

/// Returns the `(digest, file)` lines of `checksums`, in `sha256sum` format.
fn entries(checksums: &str) -> impl Iterator<Item = (&str, &str)> {
    checksums.lines().filter_map(|line| line.split_once("  "))
}

/// Why the model's files were not fetched. A message names a file or a
/// status, never what was in the answer.
#[derive(Debug, Error)]
pub(crate) enum FetchError {
    /// The request failed or the answer was cut off.
    #[error("downloading {file} failed: {source}")]
    Download {
        /// The file, relative to the model directory.
        file: String,
        /// What went wrong.
        source: reqwest::Error,
    },
    /// The source answered something but a success.
    #[error("the source answered {status} for {file}")]
    Status {
        /// The file, relative to the model directory.
        file: String,
        /// The answer's status.
        status: u16,
    },
    /// The answer was longer than a file of the model may be.
    #[error("{file} is longer than {limit} bytes")]
    TooLong {
        /// The file, relative to the model directory.
        file: String,
        /// The most bytes a file may have.
        limit: usize,
    },
    /// A file name in the checksum list would leave the model directory.
    #[error("{file} would leave the model directory")]
    Unsafe {
        /// The file name as listed.
        file: String,
    },
    /// The download differs from the pinned checksum.
    #[error("{file} does not match its checksum")]
    Mismatch {
        /// The file, relative to the model directory.
        file: String,
    },
    /// The file could not be written.
    #[error("writing {file} failed: {source}")]
    Write {
        /// The file, relative to the model directory.
        file: String,
        /// What went wrong.
        source: std::io::Error,
    },
}

impl FetchError {
    /// Returns whether the same request may succeed a little later: the
    /// connection failed or broke off, or the source is busy or out of order.
    /// A download that used up [`DOWNLOAD_TIMEOUT`] is not asked for again,
    /// so a source that stalls costs that time once.
    fn is_transient(&self) -> bool {
        match self {
            Self::Download { source, .. } => {
                let stalled = source.is_timeout() && !source.is_connect();

                !source.is_builder() && !stalled
            }
            Self::Status { status, .. } => *status == 429 || *status >= 500,
            _ => false,
        }
    }
}

/// What `sync-server model fetch` did with each file.
#[derive(Debug, Eq, PartialEq)]
pub(crate) struct Fetched {
    /// The files downloaded.
    pub(crate) downloaded: Vec<String>,
    /// The files that were there already and matched their checksum.
    pub(crate) kept: Vec<String>,
}

/// The HTTP clients that download from one source, and the redirects between
/// them.
pub(crate) struct Downloader {
    /// Client of every URL but those of `direct_client`, through the
    /// configured proxy, if any.
    client: reqwest::Client,
    /// Client without a proxy, for the URLs [`is_direct_url`] accepts.
    direct_client: reqwest::Client,
    /// How long one download may take, its redirects included.
    timeout: Duration,
}

impl Downloader {
    /// Returns the downloader for `source`: over TLS only, unless the source
    /// is a loopback address.
    ///
    /// # Errors
    ///
    /// Returns the failure of building a client.
    fn new(source: &Source) -> Result<Self, reqwest::Error> {
        Self::with_builder(source, DOWNLOAD_TIMEOUT, reqwest::Client::builder)
    }

    /// Returns the downloader of [`Self::new`] whose downloads each take at
    /// most `timeout` and whose clients `builder` starts.
    ///
    /// # Errors
    ///
    /// Returns the failure of building a client.
    fn with_builder(
        source: &Source,
        timeout: Duration,
        builder: impl Fn() -> reqwest::ClientBuilder,
    ) -> Result<Self, reqwest::Error> {
        // A client keeps its proxy across the redirects it follows, so `get`
        // follows them.
        let builder = || {
            builder()
                .connect_timeout(CONNECT_TIMEOUT)
                .https_only(!source.is_plain())
                .redirect(reqwest::redirect::Policy::none())
        };

        Ok(Self {
            client: builder().build()?,
            direct_client: builder().no_proxy().build()?,
            timeout,
        })
    }

    /// Returns the answer at `url` after at most [`MAX_REDIRECTS`] redirects.
    /// A further one is the answer itself. The failure of a redirect does not
    /// name its target.
    async fn get(&self, url: &str) -> Result<reqwest::Response, reqwest::Error> {
        let started = Instant::now();
        let mut response = self.send(url, started).await?;
        for _ in 0..MAX_REDIRECTS {
            let Some(target) = redirect_target(&response) else {
                break;
            };
            // The target may carry a signature, so an error must not name it.
            response = self
                .send(target.as_str(), started)
                .await
                .map_err(reqwest::Error::without_url)?;
        }

        Ok(response)
    }

    /// Asks for `url` in what is left of the time of a download that
    /// `started` then.
    async fn send(&self, url: &str, started: Instant) -> Result<reqwest::Response, reqwest::Error> {
        self.client_for(url)
            .get(url)
            .timeout(self.timeout.saturating_sub(started.elapsed()))
            .send()
            .await
    }

    /// Returns the client that asks for `url`. A source may redirect to
    /// another host, so each request picks its client.
    fn client_for(&self, url: &str) -> &reqwest::Client {
        if is_direct_url(url) {
            &self.direct_client
        } else {
            &self.client
        }
    }
}

/// Returns the URL that `response` redirects to, if it does.
fn redirect_target(response: &reqwest::Response) -> Option<reqwest::Url> {
    if !response.status().is_redirection() {
        return None;
    }
    let location = response.headers().get(LOCATION)?.to_str().ok()?;

    response.url().join(location).ok()
}

/// Runs `sync-server model fetch` against `checksums`, and logs each file.
///
/// # Errors
///
/// Returns [`InvalidSource`] for a source that is not allowed, and
/// [`FetchError`] for the first file that cannot be downloaded or does not
/// match its checksum.
pub(crate) async fn run_fetch(fetch: &Fetch, checksums: &str) -> Result<(), BoxError> {
    let source = Source::parse(&fetch.source)?;
    let downloader = Downloader::new(&source)?;
    let fetched = fetch_files(
        &downloader,
        &source,
        &fetch.files.directory,
        checksums,
        MAX_FILE_BYTES,
        &RETRY_DELAYS,
    )
    .await?;
    for file in &fetched.downloaded {
        tracing::info!(file, "model file downloaded and checked");
    }
    for file in &fetched.kept {
        tracing::info!(file, "model file already present and checked");
    }

    Ok(())
}

/// Downloads every file `checksums` lists from `source` into `directory`,
/// each at most `limit` bytes, and keeps a file only once its checksum
/// matches: a changed or truncated file never reaches the directory. A file
/// that is there already and matches is kept. A download that fails in a way
/// that may pass is tried again after each of `retry_delays`.
///
/// # Errors
///
/// Returns [`FetchError`] for the first file that fails.
pub(crate) async fn fetch_files(
    downloader: &Downloader,
    source: &Source,
    directory: &Path,
    checksums: &str,
    limit: usize,
    retry_delays: &[Duration],
) -> Result<Fetched, FetchError> {
    let mut fetched = Fetched {
        downloaded: Vec::new(),
        kept: Vec::new(),
    };
    for (digest, file) in entries(checksums) {
        if !Path::new(file)
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
        {
            return Err(FetchError::Unsafe {
                file: file.to_owned(),
            });
        }
        let target = directory.join(file);
        if matches(&target, digest).await {
            fetched.kept.push(file.to_owned());
            continue;
        }
        let bytes = download(downloader, &source.url(file), file, limit, retry_delays).await?;
        if hex::encode(Sha256::digest(&bytes)) != digest {
            return Err(FetchError::Mismatch {
                file: file.to_owned(),
            });
        }
        store(&target, &bytes)
            .await
            .map_err(|source| FetchError::Write {
                file: file.to_owned(),
                source,
            })?;
        fetched.downloaded.push(file.to_owned());
    }

    Ok(fetched)
}

/// Returns whether the file at `path` exists and has the checksum `digest`.
async fn matches(path: &Path, digest: &str) -> bool {
    tokio::fs::read(path)
        .await
        .is_ok_and(|bytes| hex::encode(Sha256::digest(bytes)) == digest)
}

/// Returns the body of the answer at `url`, at most `limit` bytes of it, and
/// asks again after each of `retry_delays` while the failure may pass.
async fn download(
    downloader: &Downloader,
    url: &str,
    file: &str,
    limit: usize,
    retry_delays: &[Duration],
) -> Result<Vec<u8>, FetchError> {
    for delay in retry_delays {
        match request(downloader, url, file, limit).await {
            Err(error) if error.is_transient() => {
                tracing::warn!(%error, wait_seconds = delay.as_secs(), "retrying the download");
                tokio::time::sleep(*delay).await;
            }
            settled => return settled,
        }
    }

    request(downloader, url, file, limit).await
}

/// Returns the body of one answer at `url`, at most `limit` bytes of it.
async fn request(
    downloader: &Downloader,
    url: &str,
    file: &str,
    limit: usize,
) -> Result<Vec<u8>, FetchError> {
    let failed = |source| FetchError::Download {
        file: file.to_owned(),
        source,
    };
    let mut response = downloader.get(url).await.map_err(failed)?;
    if !response.status().is_success() {
        return Err(FetchError::Status {
            file: file.to_owned(),
            status: response.status().as_u16(),
        });
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(failed)? {
        if bytes.len() + chunk.len() > limit {
            return Err(FetchError::TooLong {
                file: file.to_owned(),
                limit,
            });
        }
        bytes.extend_from_slice(&chunk);
    }

    Ok(bytes)
}

/// Writes `bytes` to `path`, with its directories, through a file beside it
/// that is renamed once complete. The file is this process's own, so two
/// fetches into one directory do not collide.
async fn store(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    tokio::fs::create_dir_all(path.parent().unwrap_or(path)).await?;
    let mut partial = PathBuf::from(path);
    partial.add_extension(format!("{}.part", std::process::id()));
    tokio::fs::write(&partial, bytes).await?;

    tokio::fs::rename(&partial, path).await
}

#[cfg(test)]
#[path = "model_proxy_test.rs"]
mod proxy_tests;

#[cfg(test)]
#[path = "model_test.rs"]
mod tests;

#[cfg(test)]
#[path = "question_pair_test.rs"]
mod question_pairs;
