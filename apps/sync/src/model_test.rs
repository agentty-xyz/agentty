use std::fmt::Write as _;
use std::path::Path;
use std::time::Duration;

use clap::Parser;
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::config::{Cli, Command, Fetch, ModelCommand};
use crate::model::{
    Downloader, FetchError, InvalidSource, RELEASED_CHECKSUMS, Source, fetch_files, files, load,
    run_fetch,
};

/// The two files the tests serve, each as `(name, content)`.
const FILES: [(&str, &str); 2] = [
    ("onnx/model_int8.onnx", "model bytes of the test"),
    ("tokenizer.json", "{\"tokenizer\": \"of the test\"}"),
];

/// Returns the checksums of [`FILES`], in `sha256sum` format.
fn checksums() -> String {
    FILES
        .iter()
        .fold(String::new(), |mut lines, (name, content)| {
            let _ = writeln!(
                lines,
                "{}  {name}",
                hex::encode(Sha256::digest(content.as_bytes()))
            );

            lines
        })
}

/// Returns the address of `file` in the pinned revision, as a source serves it.
fn route(file: &str) -> String {
    format!("/{}/resolve/{}/{file}", super::REPOSITORY, super::REVISION)
}

/// Starts a source that serves [`FILES`].
async fn serving() -> MockServer {
    let server = MockServer::start().await;
    for (name, content) in FILES {
        Mock::given(method("GET"))
            .and(path(route(name)))
            .respond_with(ResponseTemplate::new(200).set_body_string(content))
            .mount(&server)
            .await;
    }

    server
}

/// Returns how many requests `server` answered.
async fn requests(server: &MockServer) -> usize {
    server.received_requests().await.map_or(0, |all| all.len())
}

/// Returns the source `server` is.
fn source(server: &MockServer) -> Source {
    Source::parse(&server.uri()).expect("a loopback address is a source")
}

/// Returns the downloader for `source`.
fn downloader_of(source: &Source) -> Downloader {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();

    Downloader::new(source).expect("the clients build")
}

/// Returns the downloader for `source` whose downloads each take at most
/// `timeout`.
fn downloader_within(source: &Source, timeout: Duration) -> Downloader {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();

    Downloader::with_builder(source, timeout, reqwest::Client::builder).expect("the clients build")
}

#[test]
fn a_source_is_an_https_url_or_a_loopback_http_url_without_credentials() {
    // Arrange
    let accepted = [
        "https://huggingface.co",
        "https://mirror.example.invalid/models/",
        "http://127.0.0.1:8080",
        "http://localhost:8080/",
        "http://[::1]:8080",
    ];
    let rejected = [
        "http://mirror.example.invalid",
        "http://192.0.2.1",
        "ftp://mirror.example.invalid",
        "https://user:pass@mirror.example.invalid",
        "https://mirror.example.invalid/?token=1",
        "https://mirror.example.invalid/#fragment",
        "mirror.example.invalid",
        "",
    ];

    // Act
    let accepted = accepted.map(Source::parse);
    let rejected = rejected.map(Source::parse);

    // Assert
    assert_eq!(
        accepted[0]
            .as_ref()
            .map(|source| source.url("tokenizer.json")),
        Ok(format!(
            "https://huggingface.co/mixedbread-ai/mxbai-embed-xsmall-v1/resolve/{}/tokenizer.json",
            super::REVISION
        ))
    );
    assert_eq!(
        accepted[1].as_ref().map(|source| source.0.as_str()),
        Ok("https://mirror.example.invalid/models")
    );
    for source in &accepted[2..] {
        assert!(source.is_ok(), "{source:?}");
    }
    for source in rejected {
        assert_eq!(source, Err(InvalidSource));
    }
}

#[test]
fn the_released_checksums_name_the_two_files_the_provider_loads() {
    // Arrange
    let directory = Path::new("models");

    // Act
    let named = files(directory, RELEASED_CHECKSUMS);
    let unnamed = files(directory, "");

    // Assert
    assert_eq!(RELEASED_CHECKSUMS.lines().count(), 2);
    assert_ne!(named, unnamed);
    for line in RELEASED_CHECKSUMS.lines() {
        let (digest, file) = line.split_once("  ").expect("sha256sum format");
        assert_eq!(digest.len(), 64);
        assert!(file == super::MODEL_FILE || file == super::TOKENIZER_FILE);
    }
}

#[test]
fn the_model_loads_from_files_that_match_and_not_from_missing_or_changed_ones() {
    // Arrange
    let directory = TempDir::new().expect("temporary directory");
    let checksums = crate::fixture::write(directory.path()).expect("fixture is written");
    let changed = checksums.replace('a', "b").replace('1', "2");

    // Act
    let loaded = load(directory.path(), &checksums);
    let wrong_checksums = load(directory.path(), &changed);
    let missing = load(&directory.path().join("absent"), &checksums);

    // Assert
    assert_eq!(
        loaded.expect("the fixture loads").identifier(),
        "mxbai-embed-xsmall-v1-int8@e6ac24e5"
    );
    assert!(wrong_checksums.is_err());
    assert!(missing.is_err());
}

#[tokio::test]
async fn fetch_downloads_and_checks_every_file_and_keeps_those_already_there() {
    // Arrange
    let server = serving().await;
    let source = source(&server);
    let downloader = downloader_of(&source);
    let directory = TempDir::new().expect("temporary directory");

    // Act
    let first = fetch_files(
        &downloader,
        &source,
        directory.path(),
        &checksums(),
        1024,
        &[],
    )
    .await;
    let first_requests = requests(&server).await;
    let second = fetch_files(
        &downloader,
        &source,
        directory.path(),
        &checksums(),
        1024,
        &[],
    )
    .await;

    // Assert
    let first = first.expect("the first fetch succeeds");
    assert_eq!(first.downloaded, ["onnx/model_int8.onnx", "tokenizer.json"]);
    assert_eq!(first.kept, Vec::<String>::new());
    assert_eq!(first_requests, 2);
    for (name, content) in FILES {
        assert_eq!(
            std::fs::read_to_string(directory.path().join(name)).expect("file is there"),
            content
        );
    }
    let second = second.expect("the second fetch succeeds");
    assert_eq!(second.downloaded, Vec::<String>::new());
    assert_eq!(second.kept, ["onnx/model_int8.onnx", "tokenizer.json"]);
    assert_eq!(requests(&server).await, 2);
}

#[tokio::test]
async fn fetch_replaces_a_file_that_differs_from_its_checksum() {
    // Arrange
    let server = serving().await;
    let source = source(&server);
    let downloader = downloader_of(&source);
    let directory = TempDir::new().expect("temporary directory");
    std::fs::create_dir_all(directory.path().join("onnx")).expect("directory");
    std::fs::write(directory.path().join("tokenizer.json"), "cut off").expect("stale file");

    // Act
    let fetched = fetch_files(
        &downloader,
        &source,
        directory.path(),
        &checksums(),
        1024,
        &[],
    )
    .await
    .expect("fetch succeeds");

    // Assert
    assert_eq!(fetched.downloaded.len(), 2);
    assert_eq!(
        std::fs::read_to_string(directory.path().join("tokenizer.json")).expect("file is there"),
        FILES[1].1
    );
}

#[tokio::test]
async fn a_download_that_differs_from_its_checksum_never_reaches_the_directory() {
    // Arrange
    let server = serving().await;
    let source = source(&server);
    let downloader = downloader_of(&source);
    let directory = TempDir::new().expect("temporary directory");
    let wrong = checksums().replace(&hex::encode(Sha256::digest(FILES[0].1)), &"0".repeat(64));

    // Act
    let error = fetch_files(&downloader, &source, directory.path(), &wrong, 1024, &[])
        .await
        .err();

    // Assert
    assert!(matches!(&error, Some(FetchError::Mismatch { file }) if file == FILES[0].0));
    assert_eq!(
        error.map(|error| error.to_string()),
        Some("onnx/model_int8.onnx does not match its checksum".to_owned())
    );
    assert!(!directory.path().join(FILES[0].0).exists());
    assert_eq!(
        std::fs::read_dir(directory.path())
            .expect("directory")
            .count(),
        0
    );
}

#[tokio::test]
async fn a_source_that_refuses_or_answers_too_much_or_is_gone_fails_naming_the_file() {
    // Arrange
    let server = MockServer::start().await;
    let source = source(&server);
    let downloader = downloader_of(&source);
    let directory = TempDir::new().expect("temporary directory");
    Mock::given(method("GET"))
        .and(path(route(FILES[0].0)))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(route(FILES[1].0)))
        .respond_with(ResponseTemplate::new(200).set_body_string(FILES[1].1))
        .mount(&server)
        .await;

    // Act
    let refused = fetch_files(
        &downloader,
        &source,
        directory.path(),
        &checksums(),
        1024,
        &[],
    )
    .await;
    let too_long = fetch_files(
        &downloader,
        &source,
        directory.path(),
        &checksums().lines().skip(1).collect::<Vec<_>>().join("\n"),
        4,
        &[Duration::ZERO; 3],
    )
    .await;
    let answered = requests(&server).await;
    // Nothing can listen on port 0, whereas another test's server can take a
    // port freed after binding.
    let nowhere = Source::parse("http://127.0.0.1:0").expect("a loopback address is a source");
    let gone = fetch_files(
        &downloader,
        &nowhere,
        directory.path(),
        &checksums(),
        1024,
        &[],
    )
    .await;

    // Assert
    assert_eq!(answered, 2, "neither file is asked for again");
    assert!(
        matches!(&refused, Err(FetchError::Status { file, status: 404 }) if file == FILES[0].0)
    );
    assert_eq!(
        refused.err().map(|error| error.to_string()),
        Some("the source answered 404 for onnx/model_int8.onnx".to_owned())
    );
    assert!(matches!(&too_long, Err(FetchError::TooLong { file, limit: 4 }) if file == FILES[1].0));
    assert_eq!(
        too_long.err().map(|error| error.to_string()),
        Some("tokenizer.json is longer than 4 bytes".to_owned())
    );
    assert!(matches!(&gone, Err(FetchError::Download { file, .. }) if file == FILES[0].0));
    assert!(
        gone.err()
            .map(|error| error.to_string())
            .is_some_and(|message| message.starts_with("downloading onnx/model_int8.onnx failed"))
    );
}

#[tokio::test]
async fn a_download_is_tried_again_after_an_answer_that_may_pass() {
    // Arrange
    let server = serving().await;
    for status in [504, 429] {
        Mock::given(method("GET"))
            .and(path(route(FILES[0].0)))
            .respond_with(ResponseTemplate::new(status))
            .up_to_n_times(1)
            .with_priority(1)
            .mount(&server)
            .await;
    }
    let source = source(&server);
    let downloader = downloader_of(&source);
    let directory = TempDir::new().expect("temporary directory");

    // Act
    let fetched = fetch_files(
        &downloader,
        &source,
        directory.path(),
        &checksums(),
        1024,
        &[Duration::ZERO; 3],
    )
    .await
    .expect("the third attempt succeeds");

    // Assert
    assert_eq!(
        fetched.downloaded,
        ["onnx/model_int8.onnx", "tokenizer.json"]
    );
    assert_eq!(requests(&server).await, 4);
}

#[tokio::test]
async fn a_download_gives_up_after_its_last_attempt_and_at_once_on_a_lasting_refusal() {
    // Arrange
    let directory = TempDir::new().expect("temporary directory");
    let mut attempts = Vec::new();

    // Act
    for status in [504, 404] {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(status))
            .mount(&server)
            .await;
        let source = source(&server);
        let error = fetch_files(
            &downloader_of(&source),
            &source,
            directory.path(),
            &checksums(),
            1024,
            &[Duration::ZERO; 3],
        )
        .await
        .err()
        .map(|error| error.to_string());
        attempts.push((error, requests(&server).await));
    }

    // Assert
    assert_eq!(
        attempts,
        [
            (
                Some("the source answered 504 for onnx/model_int8.onnx".to_owned()),
                4
            ),
            (
                Some("the source answered 404 for onnx/model_int8.onnx".to_owned()),
                1
            ),
        ]
    );
}

#[tokio::test]
async fn a_download_is_tried_again_after_a_connection_that_broke_off() {
    // Arrange
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a free port");
    let address = listener.local_addr().expect("address");
    let source = Source::parse(&format!("http://{address}")).expect("a loopback address");
    let downloader = downloader_of(&source);
    let directory = TempDir::new().expect("temporary directory");
    let checksums = checksums();
    let fetch = fetch_files(
        &downloader,
        &source,
        directory.path(),
        &checksums,
        1024,
        &[Duration::ZERO; 2],
    );
    let hang_up = async {
        for _ in 0..3 {
            drop(listener.accept().await.expect("a connection"));
        }
    };

    // Act
    let (fetched, ()) = tokio::join!(fetch, hang_up);

    // Assert
    assert!(
        matches!(&fetched, Err(FetchError::Download { file, .. }) if file == FILES[0].0),
        "{fetched:?}"
    );
}

#[tokio::test]
async fn a_download_that_breaks_off_midway_starts_over_and_succeeds() {
    // Arrange
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a free port");
    let address = listener.local_addr().expect("address");
    let source = Source::parse(&format!("http://{address}")).expect("a loopback address");
    let downloader = downloader_of(&source);
    let directory = TempDir::new().expect("temporary directory");
    let (name, content) = FILES[1];
    let digest = hex::encode(Sha256::digest(content.as_bytes()));
    let checksums = format!("{digest}  {name}\n");
    let fetch = fetch_files(
        &downloader,
        &source,
        directory.path(),
        &checksums,
        1024,
        &[Duration::ZERO],
    );
    let serve = async {
        for sent in [&content[..5], content] {
            let (mut stream, _) = listener.accept().await.expect("a connection");
            let mut request = [0; 4096];
            let read = stream.read(&mut request).await.expect("a request");
            assert!(read > 0);
            let answer = format!(
                "HTTP/1.1 200 OK\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{sent}",
                content.len()
            );
            stream
                .write_all(answer.as_bytes())
                .await
                .expect("the answer is sent");
            stream.shutdown().await.expect("the connection closes");
        }
    };

    // Act
    let (fetched, ()) = tokio::join!(fetch, serve);

    // Assert
    assert_eq!(
        fetched.expect("the second attempt succeeds").downloaded,
        [name]
    );
    assert_eq!(
        std::fs::read_to_string(directory.path().join(name)).expect("file is there"),
        content
    );
}

#[tokio::test]
async fn a_download_that_cannot_heal_or_used_up_its_time_is_not_tried_again() {
    // Arrange
    let looping = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(302).insert_header("location", "/again"))
        .mount(&looping)
        .await;
    let stalling = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(60)))
        .mount(&stalling)
        .await;
    let refusing = serving().await;
    let default = downloader_of(&source(&looping));
    let hasty = downloader_within(&source(&stalling), Duration::from_secs(1));
    let secure = downloader_of(&Source::parse("https://models.example").expect("a source"));
    let directory = TempDir::new().expect("temporary directory");
    let checksums = checksums();
    let mut outcomes = Vec::new();

    // Act
    for (downloader, server) in [
        (&default, &looping),
        (&hasty, &stalling),
        (&secure, &refusing),
    ] {
        // A second attempt would wait an hour, so it fails the test.
        let fetched = tokio::time::timeout(
            Duration::from_secs(30),
            fetch_files(
                downloader,
                &source(server),
                directory.path(),
                &checksums,
                1024,
                &[Duration::from_secs(3600)],
            ),
        )
        .await
        .expect("the fetch does not wait for another attempt");
        outcomes.push(match fetched {
            Err(FetchError::Status { status, .. }) => (Some(status), false, false),
            Err(FetchError::Download { source, .. }) => {
                (None, source.is_timeout(), source.is_builder())
            }
            _ => (None, false, false),
        });
    }

    // Assert
    assert_eq!(
        outcomes,
        [
            (Some(302), false, false),
            (None, true, false),
            (None, false, true),
        ]
    );
    // The first request and ten redirects.
    assert_eq!(requests(&looping).await, 11);
}

#[tokio::test]
async fn a_download_and_its_redirects_share_one_time_limit() {
    // Arrange
    let server = MockServer::start().await;
    let part = Duration::from_millis(1200);
    Mock::given(path(route(FILES[0].0)))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("location", "/moved")
                .set_delay(part),
        )
        .mount(&server)
        .await;
    Mock::given(path("/moved"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(FILES[0].1)
                .set_delay(part),
        )
        .mount(&server)
        .await;
    let source = source(&server);
    // Each answer alone is within the limit; both together are not.
    let downloader = downloader_within(&source, Duration::from_secs(2));
    let directory = TempDir::new().expect("temporary directory");

    // Act
    let error = fetch_files(
        &downloader,
        &source,
        directory.path(),
        &checksums(),
        1024,
        &[],
    )
    .await
    .err();

    // Assert
    assert!(
        matches!(&error, Some(FetchError::Download { source, .. }) if source.is_timeout()),
        "{error:?}"
    );
}

#[tokio::test]
async fn a_redirect_that_fails_is_reported_without_its_address() {
    // Arrange
    let server = MockServer::start().await;
    // Nothing can listen on port 0.
    Mock::given(method("GET"))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("location", "http://127.0.0.1:0/moved?signature=sample"),
        )
        .mount(&server)
        .await;
    let source = source(&server);
    let directory = TempDir::new().expect("temporary directory");

    // Act
    let error = fetch_files(
        &downloader_of(&source),
        &source,
        directory.path(),
        &checksums(),
        1024,
        &[],
    )
    .await
    .expect_err("the redirect leads nowhere");

    // Assert
    let message = error.to_string();
    assert!(message.contains(FILES[0].0), "{message}");
    assert!(!message.contains("127.0.0.1:0"), "{message}");
    assert!(!format!("{error:?}").contains("signature"), "{error:?}");
}

#[tokio::test]
async fn a_file_name_that_would_leave_the_directory_is_refused() {
    // Arrange
    let server = serving().await;
    let source = source(&server);
    let downloader = downloader_of(&source);
    let directory = TempDir::new().expect("temporary directory");
    let digest = "0".repeat(64);

    // Act
    let parent = fetch_files(
        &downloader,
        &source,
        directory.path(),
        &format!("{digest}  ../escape\n"),
        1024,
        &[],
    )
    .await;
    let absolute = fetch_files(
        &downloader,
        &source,
        directory.path(),
        &format!("{digest}  /etc/escape\n"),
        1024,
        &[],
    )
    .await;

    // Assert
    assert!(matches!(&parent, Err(FetchError::Unsafe { file }) if file == "../escape"));
    assert!(matches!(&absolute, Err(FetchError::Unsafe { .. })));
    assert_eq!(
        parent.err().map(|error| error.to_string()),
        Some("../escape would leave the model directory".to_owned())
    );
    assert_eq!(requests(&server).await, 0);
}

#[tokio::test]
async fn a_file_that_cannot_be_written_fails_naming_the_file() {
    // Arrange
    let server = serving().await;
    let source = source(&server);
    let downloader = downloader_of(&source);
    let directory = TempDir::new().expect("temporary directory");
    let blocked = directory.path().join("models");
    std::fs::write(&blocked, "a file where the directory should be").expect("blocking file");

    // Act
    let error = fetch_files(&downloader, &source, &blocked, &checksums(), 1024, &[])
        .await
        .err();

    // Assert
    assert!(matches!(&error, Some(FetchError::Write { file, .. }) if file == FILES[0].0));
    assert!(
        error
            .map(|error| error.to_string())
            .is_some_and(|message| message.starts_with("writing onnx/model_int8.onnx failed"))
    );
}

/// Parses `sync-server model fetch` from `source` into `directory`.
fn fetch_command(source: &str, directory: &Path) -> Fetch {
    let arguments = [
        "sync-server",
        "model",
        "fetch",
        "--source",
        source,
        "--model-dir",
        directory.to_str().expect("a UTF-8 path"),
    ];
    let command = Cli::try_parse_from(arguments).expect("parses").command;

    match command {
        Command::Model {
            command: ModelCommand::Fetch(fetch),
        } => Some(fetch),
        _ => None,
    }
    .expect("`sync-server model fetch` is the fetch command")
}

#[tokio::test]
async fn run_fetch_fetches_into_the_model_directory_of_the_command_line() {
    // Arrange
    let server = serving().await;
    let directory = TempDir::new().expect("temporary directory");
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let fetch = fetch_command(&server.uri(), directory.path());
    let refused = fetch_command(
        "https://user:pw-in-the-url@mirror.invalid",
        directory.path(),
    );

    // Act
    let fetched = run_fetch(&fetch, &checksums()).await;
    let again = run_fetch(&fetch, &checksums()).await;
    let released = run_fetch(&fetch, RELEASED_CHECKSUMS).await;
    let refusal = run_fetch(&refused, &checksums()).await;

    // Assert
    assert!(fetched.is_ok(), "{fetched:?}");
    assert!(again.is_ok(), "{again:?}");
    assert!(directory.path().join("tokenizer.json").is_file());
    assert_eq!(
        released.err().map_or_default(|error| error.to_string()),
        "onnx/model_int8.onnx does not match its checksum"
    );
    let refusal = refusal.err().map_or_default(|error| error.to_string());
    assert_eq!(refusal, InvalidSource.to_string());
    assert!(!refusal.contains("pw-in-the-url"));
}
