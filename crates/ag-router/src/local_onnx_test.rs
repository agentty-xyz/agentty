//! Local ONNX embedding provider unit tests.

use std::sync::mpsc;
use std::time::Duration;

use tempfile::TempDir;

use crate::embedding::{EmbeddingError, EmbeddingProvider, EmbeddingRequest, EmbeddingRouter};
use crate::local_onnx::test_support::{
    INPUTS, VOCABULARY, model_onnx, onnx_model, onnx_model_with, sha256, table, tokenizer_json,
    tokenizer_value, write, write_fixture,
};
use crate::local_onnx::{
    LocalOnnxError, LocalOnnxFiles, LocalOnnxProvider, feature_edits, on_own_thread,
};

fn texts(texts: &[&str]) -> Vec<String> {
    texts.iter().map(ToString::to_string).collect()
}

fn model(width: u32) -> crate::embedding::EmbeddingModel {
    crate::embedding::EmbeddingModel::new(
        "local/fixture",
        "r1",
        std::num::NonZeroU32::new(width).expect("fixture is not zero"),
        std::num::NonZeroU32::new(512).expect("fixture is not zero"),
    )
    .expect("valid model")
}

/// Loads the four-number fixture from a fresh directory.
fn fixture() -> (TempDir, LocalOnnxProvider) {
    let directory = TempDir::new().expect("temporary directory");
    let files = write_fixture(directory.path(), 4).expect("fixture is written");
    let provider = LocalOnnxProvider::load(model(4), &files).expect("fixture loads");

    (directory, provider)
}

fn assert_close(actual: &[f32], expected: &[f32]) {
    assert_eq!(actual.len(), expected.len());
    for (left, right) in actual.iter().zip(expected) {
        assert!((left - right).abs() < 1e-6, "{actual:?} != {expected:?}");
    }
}

/// Loads a fixture with `tokenizer` and `model` in a fresh directory.
fn load_with(
    tokenizer: &[u8],
    model_bytes: &[u8],
    width: u32,
) -> Result<LocalOnnxProvider, LocalOnnxError> {
    let directory = TempDir::new().expect("temporary directory");
    let files = write(directory.path(), tokenizer, model_bytes).expect("fixture is written");

    LocalOnnxProvider::load(model(width), &files)
}

#[tokio::test]
async fn embeds_the_unit_mean_of_the_hidden_states_of_every_token() {
    // Arrange
    let (_directory, provider) = fixture();
    let input = texts(&["Plan SEARCHES", "search", "zzz"]);

    // Act
    let answer = provider.embed(&input).await.expect("embeds");

    // Assert
    let root_26 = 26_f32.sqrt();
    assert_close(
        &answer.vectors()[0],
        &[1.0 / root_26, 3.0 / root_26, 0.0, 4.0 / root_26],
    );
    assert_close(&answer.vectors()[1], &[0.0, 1.0, 0.0, 0.0]);
    assert_close(&answer.vectors()[2], &[0.0, 0.0, 1.0, 0.0]);
    assert_eq!(answer.input_tokens(), 5 + 3 + 3);
    assert_eq!(
        format!("{provider:?}"),
        "LocalOnnxProvider { model: \"local/fixture@r1\", .. }"
    );
}

#[tokio::test]
async fn a_special_token_written_in_the_text_is_plain_text() {
    // Arrange
    let vocabulary = ["[PAD]", "[UNK]", "[CLS]", "[SEP]", "cls", "[", "]"];
    let table = vec![
        0.0, 0.0, 0.0, 0.0, // [PAD]
        0.0, 0.0, 0.0, 0.0, // [UNK]
        0.0, 0.0, 0.0, 0.0, // [CLS]
        0.0, 0.0, 0.0, 0.0, // [SEP]
        0.0, 0.0, 0.0, 1.0, // cls
        0.0, 0.0, 2.0, 0.0, // [
        0.0, 0.0, 2.0, 0.0, // ]
    ];
    let tokenizer = tokenizer_value(&vocabulary).to_string().into_bytes();
    let provider =
        load_with(&tokenizer, &onnx_model(&INPUTS, &[7, 4], &table), 4).expect("fixture loads");

    // Act
    let answer = provider.embed(&texts(&["[CLS]"])).await.expect("embeds");

    // Assert
    assert_eq!(answer.input_tokens(), 5);
    assert_close(
        &answer.vectors()[0],
        &[0.0, 0.0, 4.0 / 17_f32.sqrt(), 1.0 / 17_f32.sqrt()],
    );
}

#[tokio::test]
async fn a_text_over_510_tokens_is_cut_to_510() {
    // Arrange
    let (_directory, provider) = fixture();
    let long = format!("{} search", "plan ".repeat(510));
    let exact = "plan ".repeat(510);

    // Act
    let answer = provider.embed(&[long, exact]).await.expect("embeds");

    // Assert
    assert_eq!(answer.input_tokens(), 512 + 512);
    assert_close(&answer.vectors()[0], &[1.0, 0.0, 0.0, 0.0]);
    assert_close(&answer.vectors()[1], &[1.0, 0.0, 0.0, 0.0]);
}

#[tokio::test]
async fn the_models_input_limit_decides_where_a_text_is_cut() {
    // Arrange
    let directory = TempDir::new().expect("temporary directory");
    let files = write_fixture(directory.path(), 4).expect("fixture is written");
    let limited = |limit: u32| {
        let model = crate::embedding::EmbeddingModel::new(
            "local/fixture",
            "r1",
            std::num::NonZeroU32::new(4).expect("fixture is not zero"),
            std::num::NonZeroU32::new(limit).expect("fixture is not zero"),
        )
        .expect("valid model");

        LocalOnnxProvider::load(model, &files).expect("fixture loads")
    };
    let input = texts(&["plan plan search"]);

    // Act
    let five = limited(5).embed(&input).await.expect("embeds");
    let four = limited(4).embed(&input).await.expect("embeds");

    // Assert
    assert_eq!(five.input_tokens(), 5);
    assert_close(
        &five.vectors()[0],
        &[2.0 / 13_f32.sqrt(), 3.0 / 13_f32.sqrt(), 0.0, 0.0],
    );
    assert_eq!(four.input_tokens(), 4);
    assert_close(&four.vectors()[0], &[1.0, 0.0, 0.0, 0.0]);
}

#[tokio::test]
async fn a_text_without_tokens_has_no_direction_and_fails_the_call() {
    // Arrange
    let (_directory, provider) = fixture();

    // Act
    let empty = provider.embed(&texts(&["", "plan"])).await;
    let unmarked = provider.embed(&texts(&["\u{0}\u{200b}"])).await;

    // Assert
    assert!(matches!(
        empty,
        Err(EmbeddingError::Provider { status: None })
    ));
    assert!(matches!(
        unmarked,
        Err(EmbeddingError::Provider { status: None })
    ));
}

#[tokio::test]
async fn serves_a_router_and_one_call_at_a_time() {
    // Arrange
    let (_directory, provider) = fixture();
    let provider = std::sync::Arc::new(provider);
    let router = EmbeddingRouter::new([std::sync::Arc::clone(&provider) as _]);
    let request = EmbeddingRequest::new("local/fixture", ["plan", "search"]);
    let single = texts(&["plan"]);

    // Act
    let (first, second) = tokio::join!(router.embed(&request), provider.embed(&single));

    // Assert
    let first = first.expect("routed");
    assert_eq!(first.model().stable_id(), "local/fixture@r1");
    assert_close(&first.vectors()[1], &[0.0, 1.0, 0.0, 0.0]);
    assert_eq!(second.expect("embeds").input_tokens(), 3);
}

#[test]
fn the_mxbai_model_is_named_for_its_quantization_and_revision() {
    // Arrange
    let directory = TempDir::new().expect("temporary directory");
    let files = write_fixture(directory.path(), 384).expect("fixture is written");

    // Act
    let provider = LocalOnnxProvider::mxbai_embed_xsmall_v1_int8(&files).expect("fixture loads");

    // Assert
    assert_eq!(provider.identifier(), "mxbai-embed-xsmall-v1-int8@e6ac24e5");
    assert_eq!(
        provider.model().stable_id(),
        "local/mxbai-embed-xsmall-v1-int8@e6ac24e5"
    );
    assert_eq!(provider.model().dimensions().get(), 384);
    assert_eq!(provider.model().max_input_tokens().get(), 512);
}

#[test]
fn a_model_whose_vectors_differ_from_the_declared_dimensions_is_refused() {
    // Arrange
    let directory = TempDir::new().expect("temporary directory");
    let files = write_fixture(directory.path(), 4).expect("fixture is written");

    // Act
    let mxbai = LocalOnnxProvider::mxbai_embed_xsmall_v1_int8(&files);
    let wider = LocalOnnxProvider::load(model(5), &files);

    // Assert
    assert_eq!(
        mxbai.err(),
        Some(LocalOnnxError::Malformed("onnx/model_int8.onnx"))
    );
    assert_eq!(
        wider.err(),
        Some(LocalOnnxError::Malformed("onnx/model_int8.onnx"))
    );
}

#[test]
fn checksums_must_be_sha256_digests_in_hexadecimal() {
    // Arrange
    let directory = TempDir::new().expect("temporary directory");
    let files = write_fixture(directory.path(), 4).expect("fixture is written");
    let model_sha = sha256(&model_onnx(4));
    let tokenizer_sha = sha256(&tokenizer_json());
    let load = |model_digest: &str, tokenizer_digest: &str| {
        LocalOnnxProvider::load(
            model(4),
            &LocalOnnxFiles::new(directory.path(), model_digest, tokenizer_digest),
        )
        .err()
    };

    // Act
    let short_tokenizer = load(&model_sha, "abcd");
    let not_hex_model = load(&"zz".repeat(32), &tokenizer_sha);
    let padded = load(&format!(" {model_sha}\n"), &format!("{tokenizer_sha}\n"));

    // Assert
    assert_eq!(
        short_tokenizer,
        Some(LocalOnnxError::InvalidChecksum("tokenizer.json"))
    );
    assert_eq!(
        not_hex_model,
        Some(LocalOnnxError::InvalidChecksum("onnx/model_int8.onnx"))
    );
    assert_eq!(padded, None);
    assert_eq!(files.clone(), files);
}

#[test]
fn a_file_is_checked_before_it_is_parsed() {
    // Arrange
    let directory = TempDir::new().expect("temporary directory");
    let files = write_fixture(directory.path(), 4).expect("fixture is written");
    let other = sha256(b"other");
    let with = |model_digest: &str, tokenizer_digest: &str| {
        LocalOnnxProvider::load(
            model(4),
            &LocalOnnxFiles::new(directory.path(), model_digest, tokenizer_digest),
        )
        .err()
    };
    let model_sha = sha256(&model_onnx(4));
    let tokenizer_sha = sha256(&tokenizer_json());
    assert!(LocalOnnxProvider::load(model(4), &files).is_ok());

    // Act
    let tokenizer_changed = with(&model_sha, &other);
    let model_changed = with(&other, &tokenizer_sha);

    // Assert
    assert_eq!(
        tokenizer_changed,
        Some(LocalOnnxError::Changed("tokenizer.json"))
    );
    assert_eq!(
        model_changed,
        Some(LocalOnnxError::Changed("onnx/model_int8.onnx"))
    );
}

#[test]
fn files_that_are_missing_or_unreadable_are_reported_by_name() {
    // Arrange
    let empty = TempDir::new().expect("temporary directory");
    let digest = sha256(b"x");
    let no_files = LocalOnnxFiles::new(empty.path(), &digest, &digest);
    let no_model = TempDir::new().expect("temporary directory");
    let tokenizer = tokenizer_json();
    std::fs::write(no_model.path().join("tokenizer.json"), &tokenizer).expect("written");
    let unreadable = TempDir::new().expect("temporary directory");
    std::fs::create_dir(unreadable.path().join("tokenizer.json")).expect("created");

    // Act
    let missing_tokenizer = LocalOnnxProvider::load(model(4), &no_files).err();
    let missing_model = LocalOnnxProvider::load(
        model(4),
        &LocalOnnxFiles::new(no_model.path(), &digest, sha256(&tokenizer)),
    )
    .err();
    let directory_instead = LocalOnnxProvider::load(
        model(4),
        &LocalOnnxFiles::new(unreadable.path(), &digest, &digest),
    )
    .err();

    // Assert
    assert_eq!(
        missing_tokenizer,
        Some(LocalOnnxError::Missing("tokenizer.json"))
    );
    assert_eq!(
        missing_model,
        Some(LocalOnnxError::Missing("onnx/model_int8.onnx"))
    );
    assert_eq!(
        directory_instead,
        Some(LocalOnnxError::Unreadable("tokenizer.json"))
    );
    assert_eq!(
        LocalOnnxError::Changed("tokenizer.json").to_string(),
        "tokenizer.json does not match its checksum"
    );
}

#[test]
fn a_tokenizer_this_provider_cannot_run_is_malformed() {
    // Arrange
    let model_bytes = model_onnx(4);
    let without = |token: &str| {
        let vocabulary: Vec<&str> = VOCABULARY
            .iter()
            .copied()
            .map(|word| if word == token { "other" } else { word })
            .collect();

        tokenizer_value(&vocabulary).to_string().into_bytes()
    };

    // Act
    let not_json = load_with(b"not json", &model_bytes, 4).err();
    let no_classify = load_with(&without("[CLS]"), &model_bytes, 4).err();
    let no_separate = load_with(&without("[SEP]"), &model_bytes, 4).err();

    // Assert
    let malformed = Some(LocalOnnxError::Malformed("tokenizer.json"));
    assert_eq!(not_json, malformed);
    assert_eq!(no_classify, malformed);
    assert_eq!(no_separate, malformed);
}

#[test]
fn a_model_this_provider_cannot_run_is_malformed() {
    // Arrange
    let tokenizer = tokenizer_json();
    let table = table(4);
    let wrong_inputs = onnx_model(&["input_ids"], &[7, 4], &table);
    let swapped_inputs = onnx_model(&["attention_mask", "input_ids"], &[7, 4], &table);
    let no_state_per_token = onnx_model(&INPUTS, &[7], &table[..7]);
    let unknown_operator = onnx_model_with("NotAnOperator", &INPUTS, &[7, 4], &table);

    // Act
    let results: Vec<_> = [
        b"not a protobuf".to_vec(),
        wrong_inputs,
        swapped_inputs,
        no_state_per_token,
        unknown_operator,
    ]
    .iter()
    .map(|bytes| load_with(&tokenizer, bytes, 4).err())
    .collect();

    // Assert
    assert_eq!(
        results,
        vec![Some(LocalOnnxError::Malformed("onnx/model_int8.onnx")); 5]
    );
}

#[tokio::test]
async fn work_runs_on_a_thread_of_its_own_and_a_panic_is_no_answer() {
    // Arrange
    let caller = std::thread::current().id();

    // Act
    let ran = on_own_thread(move || {
        (
            std::thread::current().id(),
            std::thread::current().name().map(String::from),
        )
    })
    .await;
    let panicked = on_own_thread(|| u8::try_from(300_u16).expect("the model failed")).await;

    // Assert
    let (thread, name) = ran.expect("ran");
    assert_ne!(thread, caller);
    assert_eq!(name.as_deref(), Some("ag-router-onnx"));
    assert_eq!(panicked, None);
}

#[tokio::test]
async fn a_caller_that_stops_waiting_leaves_the_thread_to_finish_alone() {
    // Arrange
    let (release, released) = mpsc::channel::<()>();
    let (finished, done) = tokio::sync::oneshot::channel::<&'static str>();

    // Act
    let waited = tokio::time::timeout(
        Duration::from_millis(50),
        on_own_thread(move || {
            let _ = released.recv();
            let _ = finished.send("finished");
        }),
    )
    .await;
    release.send(()).expect("the thread waits");
    let outcome = tokio::time::timeout(Duration::from_secs(10), done).await;

    // Assert
    assert!(waited.is_err());
    assert_eq!(outcome, Ok(Ok("finished")));
}

#[test]
fn x86_64_runs_without_avx2_and_fma_and_other_processors_keep_their_features() {
    // Arrange
    let architectures = ["x86_64", "aarch64", "riscv64"];

    // Act
    let edits = architectures.map(feature_edits);

    // Assert
    assert_eq!(edits, ["-avx2,-fma", "", ""]);
}
