//! Measures the question pairs behind the floor of earlier decisions with the
//! released model, whose files no test run downloads. After `sync-server model
//! fetch`, name their directory and run the ignored test:
//!
//! ```sh
//! SYNC_MODEL_DIR=<directory> cargo nextest run -p sync-server \
//!     --run-ignored only -E 'test(question_pairs)'
//! ```

use std::path::Path;
use std::sync::Arc;

use ag_sync::domain::search::cosine;
use ag_sync::embedding::Embedder;
use ag_sync::embedding::routed::Routed;

use crate::model::{RELEASED_CHECKSUMS, load};

/// The pairs with the similarity each was measured at.
const PAIRS: &str = include_str!("../../../crates/ag-sync/src/domain/question_pairs.tsv");

/// How far a measured similarity may be from the recorded one: more than its
/// rounding, less than moves the counts the floor was chosen by.
const TOLERANCE: f64 = 0.005;

#[tokio::test]
#[ignore = "needs the released model's files; its module documentation says how to run it"]
async fn the_released_model_gives_each_pair_its_recorded_similarity() {
    // Arrange
    let directory = std::env::var("SYNC_MODEL_DIR").expect("SYNC_MODEL_DIR names the model files");
    let provider = load(Path::new(&directory), RELEASED_CHECKSUMS).expect("the model loads");
    let model = Routed::new(Arc::new(provider), "measured".to_owned());
    let pairs = PAIRS.lines().filter(|line| !line.starts_with('#'));

    for pair in pairs {
        let fields: Vec<&str> = pair.split('\t').collect();
        let recorded: f64 = fields[0].parse().expect("a similarity is a number");

        // Act
        let left = model.embed(fields[2]).await.expect("the model answers");
        let right = model.embed(fields[3]).await.expect("the model answers");
        let measured = cosine(&left, &right).expect("both vectors have one length");

        // Assert
        assert!(
            (measured - recorded).abs() <= TOLERANCE,
            "{pair}: measured {measured:.3}"
        );
    }
}
