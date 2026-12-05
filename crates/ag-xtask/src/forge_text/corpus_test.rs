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

fn forge_corpus() -> Result<Corpus, serde_json::Error> {
    serde_json::from_value(serde_json::json!({
        "owner": "so--o",
        "repo": "sr--r",
        "cases": [
            { "id": "everywhere", "category": "mention", "text": "a" },
            { "id": "github_only", "category": "mention", "text": "b", "forges": ["github"] },
            { "id": "gitlab_only", "category": "mention", "text": "c", "forges": ["gitlab"] },
            { "id": "both", "category": "mention", "text": "d", "forges": ["github", "gitlab"] },
            { "id": "none", "category": "mention", "text": "e", "forges": [] },
        ],
    }))
}

#[test]
fn a_forge_keeps_the_cases_that_run_on_it() -> Result<(), serde_json::Error> {
    // Arrange
    let ids = |corpus: Corpus| {
        corpus
            .cases
            .into_iter()
            .map(|case| case.id)
            .collect::<Vec<_>>()
    };

    // Act
    let github = ids(forge_corpus()?.for_forge("github"));
    let gitlab = ids(forge_corpus()?.for_forge("gitlab"));

    // Assert
    assert_eq!(github, ["everywhere", "github_only", "both"]);
    assert_eq!(gitlab, ["everywhere", "gitlab_only", "both"]);

    Ok(())
}

#[test]
fn control_texts_are_the_raw_text_with_the_title_on_one_line() -> Result<(), serde_json::Error> {
    // Arrange
    let corpus: Corpus = serde_json::from_value(serde_json::json!({
        "owner": "so--o",
        "repo": "sr--r",
        "cases": [
            { "id": "multi", "category": "mention", "text": "@so--o\nin  sr--r\u{1f}done\t " },
        ],
    }))?;

    // Act
    let texts = corpus.control_texts(&corpus.cases[0], "me", "mine");

    // Assert
    let raw = "@me\nin  mine\u{1f}done\t ";
    assert_eq!(texts["commit_message"].as_deref(), Some(raw));
    assert_eq!(texts["pr_body"].as_deref(), Some(raw));
    assert_eq!(texts["pr_title"].as_deref(), Some("@me in mine done"));
    assert_eq!(texts.len(), 3);

    Ok(())
}
