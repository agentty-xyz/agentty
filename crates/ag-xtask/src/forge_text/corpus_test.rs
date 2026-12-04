//! Corpus and cleaned-corpus reading tests.

use crate::forge_text::corpus::{Corpus, load_cleaned};

#[test]
fn the_tracked_corpus_parses_and_names_real_owners() -> Result<(), String> {
    // Act
    let corpus = Corpus::load(std::path::Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../ag-session/tests/contract/forge_text/corpus.json"
    )))?;

    // Assert
    assert!(!corpus.cases.is_empty());
    assert_eq!(
        corpus.real("a forgecheck--owner/forgecheck--repo", "me", "mine"),
        "a me/mine"
    );

    Ok(())
}

#[test]
fn real_names_replace_the_stand_ins() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("corpus.json");
    std::fs::write(
        &path,
        r#"{"owner":"so--o","repo":"sr--r","cases":[{"id":"a","category":"mention","text":"@so--o sr--r"}]}"#,
    )?;

    // Act
    let corpus = Corpus::load(&path)?;

    // Assert
    assert_eq!(corpus.real(&corpus.cases[0].text, "me", "mine"), "@me mine");
    assert!(corpus.cases[0].needle.is_none());

    Ok(())
}

#[test]
fn cleaned_texts_load_with_missing_channels_as_none() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("cleaned.json");
    std::fs::write(&path, r#"{"a":{"pr_title":"t","pr_body":null}}"#)?;

    // Act
    let cleaned = load_cleaned(&path)?;

    // Assert
    assert_eq!(cleaned["a"]["pr_title"].as_deref(), Some("t"));
    assert_eq!(cleaned["a"]["pr_body"], None);
    assert!(load_cleaned(&directory.path().join("missing.json")).is_err());
    assert!(Corpus::load(&path).is_err());

    Ok(())
}
