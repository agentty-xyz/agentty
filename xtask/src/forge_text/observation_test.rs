//! Observation document tests, including a round trip of the tracked one.

use std::collections::BTreeMap;

use serde_json::Value;

use crate::forge_text::corpus::{Cleaned, Corpus};
use crate::forge_text::observation::{
    Effects, Extras, GITLAB_CHANNELS, Kept, merge, render, render_gitlab,
};
use crate::forge_text::state::{Record, Role, Variant};

const TRACKED: &str =
    include_str!("../../../crates/ag-session/tests/contract/forge_text/observed/github.json");

fn corpus(text: &str) -> Result<Corpus, serde_json::Error> {
    serde_json::from_value(serde_json::json!({
        "owner": "o--o",
        "repo": "r--r",
        "cases": [{ "id": "one", "category": "mention", "text": text }],
    }))
}

fn standin() -> Cleaned {
    BTreeMap::from([(
        "one".to_string(),
        BTreeMap::from([
            ("pr_title".to_string(), Some("t".to_string())),
            ("pr_body".to_string(), None),
        ]),
    )])
}

#[test]
fn a_document_lists_effects_by_variant_and_channel_in_order()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let mut effects = Effects::default();
    let control = Record::new("one", "control", Role::Body);
    effects.add(&control, "pr_body", ["mention", "link"]);
    effects.add(&control, "pr_body", ["link", "image"]);

    // Act
    let text = render(&corpus("@o--o")?, &standin(), "2026-01-02", &effects)?;
    let document: Value = serde_json::from_str(&text)?;

    // Assert
    assert!(text.ends_with("}\n"));
    assert_eq!(document["forge"], "github");
    assert_eq!(document["checked"], "2026-01-02");
    assert_eq!(document["cases"]["one"]["input"], "@o--o");
    assert_eq!(document["cases"]["one"]["sent"]["pr_body"], Value::Null);
    assert_eq!(
        document["cases"]["one"]["control"]["pr_body"],
        serde_json::json!(["image", "link", "mention"])
    );
    assert_eq!(
        document["cases"]["one"]["cleaned"]["pr_title"],
        serde_json::json!([])
    );
    let keys: Vec<_> = document["cases"]["one"]
        .as_object()
        .map_or_else(Vec::new, |map| map.keys().cloned().collect());
    assert_eq!(keys, ["input", "sent", "cleaned", "control"]);

    Ok(())
}

#[test]
fn characters_outside_ascii_are_escaped_with_surrogate_pairs()
-> Result<(), Box<dyn std::error::Error>> {
    // Act
    let text = render(
        &corpus("a\u{200b}b\u{1f600}")?,
        &standin(),
        "d",
        &Effects::default(),
    )?;

    // Assert
    assert!(text.is_ascii());
    assert!(text.contains("a\\u200bb\\ud83d\\ude00"));
    let delete = render(&corpus("a\u{7f}")?, &standin(), "d", &Effects::default())?;
    assert!(delete.contains("a\\u007f"));

    Ok(())
}

#[test]
fn a_gitlab_document_names_its_channels_and_carries_facts_and_versions()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let mut effects = Effects::default();
    effects.add_for("one", "control", "mr_body", ["mention", "link"]);
    effects.add_for("one", "control", "mr_body", ["link"]);
    let extras = Extras {
        facts: BTreeMap::from([
            ("a_fact".to_string(), serde_json::json!(true)),
            ("a_number".to_string(), serde_json::json!(3)),
        ]),
        versions: BTreeMap::from([("glab".to_string(), "1.2.3".to_string())]),
    };

    // Act
    let text = render_gitlab(
        &corpus("@o--o")?,
        &standin(),
        "2026-01-02",
        &effects,
        &extras,
    )?;
    let document: Value = serde_json::from_str(&text)?;

    // Assert
    assert!(text.ends_with("}\n"));
    assert_eq!(document["forge"], "gitlab");
    assert_eq!(document["checked"], "2026-01-02");
    assert_eq!(
        document["cases"]["one"]["control"]["mr_body"],
        serde_json::json!(["link", "mention"])
    );
    let channels: Vec<_> = document["cases"]["one"]["cleaned"]
        .as_object()
        .map_or_else(Vec::new, |map| map.keys().cloned().collect());
    assert_eq!(
        channels,
        [
            "mr_title",
            "mr_body",
            "squash_subject",
            "squash_message",
            "commit_message"
        ]
    );
    assert_eq!(document["facts"]["a_fact"], true);
    assert_eq!(document["facts"]["a_number"], 3);
    assert_eq!(document["versions"]["glab"], "1.2.3");
    assert_eq!(GITLAB_CHANNELS.len(), 5);

    Ok(())
}

#[test]
fn a_github_document_has_neither_facts_nor_versions() -> Result<(), Box<dyn std::error::Error>> {
    // Act
    let text = render(&corpus("x")?, &standin(), "d", &Effects::default())?;
    let document: Value = serde_json::from_str(&text)?;

    // Assert
    assert!(document.get("facts").is_none());
    assert!(document.get("versions").is_none());

    Ok(())
}

#[test]
fn effects_read_back_by_case_variant_and_channel() {
    // Arrange
    let mut effects = Effects::default();
    effects.add_for("one", "cleaned", "mr_title", ["image"]);

    // Assert
    assert_eq!(effects.of("one", Variant::Cleaned, "mr_title"), ["image"]);
    assert_eq!(
        effects.of("one", Variant::Control, "mr_title"),
        Vec::<&str>::new()
    );
    assert_eq!(
        effects.of("two", Variant::Cleaned, "mr_title"),
        Vec::<&str>::new()
    );
}

#[test]
fn a_gitlab_case_without_cleaned_text_is_an_error() -> Result<(), serde_json::Error> {
    // Arrange
    let extras = Extras {
        facts: BTreeMap::new(),
        versions: BTreeMap::new(),
    };

    // Act
    let result = render_gitlab(
        &corpus("x")?,
        &BTreeMap::new(),
        "d",
        &Effects::default(),
        &extras,
    );

    // Assert
    assert!(result.is_err());

    Ok(())
}

#[test]
fn a_case_without_cleaned_text_is_an_error() -> Result<(), serde_json::Error> {
    // Act
    let result = render(&corpus("x")?, &BTreeMap::new(), "d", &Effects::default());

    // Assert
    assert!(result.is_err());

    Ok(())
}

#[test]
fn the_tracked_document_is_written_byte_for_byte_from_its_own_contents()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let tracked: Value = serde_json::from_str(TRACKED)?;
    let mut cases = Vec::new();
    let mut standin = Cleaned::new();
    let mut effects = Effects::default();
    for (id, case) in tracked["cases"].as_object().into_iter().flatten() {
        cases.push(serde_json::json!({ "id": id, "category": "mention", "text": case["input"] }));
        standin.insert(id.clone(), serde_json::from_value(case["sent"].clone())?);
        for variant in ["cleaned", "control"] {
            for (channel, found) in case[variant].as_object().into_iter().flatten() {
                let record = Record::new(id, variant, Role::Title);
                let channel = [
                    "pr_title",
                    "pr_body",
                    "squash_subject",
                    "squash_message",
                    "commit_message",
                ]
                .into_iter()
                .find(|name| name == channel);
                let names: Vec<&'static str> = found
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .filter_map(|name| {
                        [
                            "checks_skipped",
                            "closes_issue",
                            "diagram",
                            "draft",
                            "hidden_text",
                            "html_element",
                            "image",
                            "issue_reference",
                            "link",
                            "math",
                            "mention",
                        ]
                        .into_iter()
                        .find(|known| *known == name)
                    })
                    .collect();
                if let Some(channel) = channel {
                    effects.add(&record, channel, names);
                }
            }
        }
    }
    let corpus: Corpus = serde_json::from_value(serde_json::json!({
        "owner": "o", "repo": "r", "cases": cases
    }))?;

    // Act
    let text = render(
        &corpus,
        &standin,
        tracked["checked"].as_str().unwrap_or_default(),
        &effects,
    )?;

    // Assert
    assert_eq!(text, TRACKED);

    Ok(())
}

fn kept(previous: &Value) -> Kept {
    Kept {
        ids: ["old", "one", "other"].map(ToString::to_string).to_vec(),
        previous: previous.to_string(),
    }
}

#[test]
fn a_partial_run_replaces_its_cases_and_keeps_the_rest_of_the_earlier_document()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let previous = serde_json::json!({
        "forge": "gitlab",
        "checked": "2026-01-01",
        "cases": {
            "old": { "input": "kept\u{200b}" },
            "one": { "input": "stale" },
            "gone": { "input": "no longer in the corpus" },
            "other": { "input": "also kept" },
        },
        "facts": { "a_fact": true },
        "versions": { "glab": "1.2.3" },
    });
    let mut effects = Effects::default();
    effects.add_for("one", "control", "mr_body", ["link"]);
    let fresh = render_gitlab(
        &corpus("@o--o")?,
        &standin(),
        "2026-02-03",
        &effects,
        &Extras {
            facts: BTreeMap::new(),
            versions: BTreeMap::new(),
        },
    )?;

    // Act
    let text = merge(&kept(&previous), &fresh, "2026-02-03")?;
    let document: Value = serde_json::from_str(&text)?;

    // Assert
    assert!(text.ends_with("}\n"));
    assert!(text.contains("kept\\u200b"));
    assert_eq!(document["checked"], "2026-02-03");
    assert_eq!(document["cases"]["one"]["input"], "@o--o");
    assert_eq!(
        document["cases"]["one"]["control"]["mr_body"],
        serde_json::json!(["link"])
    );
    assert_eq!(document["cases"]["old"], previous["cases"]["old"]);
    assert_eq!(document["cases"]["other"]["input"], "also kept");
    assert!(document["cases"].get("gone").is_none());
    let order: Vec<_> = document["cases"]
        .as_object()
        .map_or_else(Vec::new, |map| map.keys().cloned().collect());
    assert_eq!(order, ["old", "one", "other"]);
    assert_eq!(document["facts"], previous["facts"]);
    assert_eq!(document["versions"], previous["versions"]);

    Ok(())
}

#[test]
fn a_partial_run_needs_an_observation_of_every_case_and_documents_that_parse()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let fresh = render(&corpus("x")?, &standin(), "d", &Effects::default())?;
    let missing = serde_json::json!({ "cases": { "old": {}, "one": {} } });

    // Act
    let absent = merge(&kept(&missing), &fresh, "d");
    let bad_previous = merge(
        &Kept {
            ids: vec!["one".to_string()],
            previous: "not json".to_string(),
        },
        &fresh,
        "d",
    );
    let bad_fresh = merge(&kept(&missing), "not json", "d");
    let array = merge(&kept(&serde_json::json!([])), &fresh, "d");

    // Assert
    assert_eq!(
        absent,
        Err("No observation of other, new or earlier".to_string())
    );
    assert!(bad_previous.is_err());
    assert!(bad_fresh.is_err());
    assert_eq!(
        array,
        Err("The earlier document is not a JSON object".to_string())
    );

    Ok(())
}
