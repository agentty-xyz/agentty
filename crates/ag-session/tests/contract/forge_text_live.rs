//! What a real forge did with the texts the cleaners produce, recorded in
//! `forge_text/observed/` by a live run of the `verify-forge-text` skill and
//! checked here without a network: every corpus case was observed, its
//! cleaned text had no effect, its raw control had one, and the cleaners
//! still produce what was sent.

use std::collections::{BTreeMap, BTreeSet};

use ag_session::{clean_forge_commit_message, clean_forge_markdown, clean_forge_title};
use serde::Deserialize;

const CORPUS: &str = include_str!("forge_text/corpus.json");
const GITHUB: &str = include_str!("forge_text/observed/github.json");

/// Where a text was sent: a pull request's title and body, the squash
/// commit that a merge made of the title and of the body, and a pushed
/// commit message.
const CHANNELS: [&str; 5] = [
    "commit_message",
    "pr_body",
    "pr_title",
    "squash_message",
    "squash_subject",
];

/// What a forge can do with text that the cleaners must keep from happening.
const EFFECTS: [&str; 11] = [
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
];

/// The hostile inputs, written with stand-in names the live run replaces.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Corpus {
    cases: Vec<Case>,
    owner: String,
    repo: String,
}

/// One hostile input.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    /// Effects the cleaners leave on purpose, such as a link staying one.
    #[serde(default)]
    allowed: BTreeSet<String>,
    category: String,
    /// `inert` when the forge ignores the raw text too.
    control: Option<String>,
    id: String,
    /// Text that must stay visible once rendered, which the live run reads.
    needle: Option<String>,
    text: String,
}

/// What the live run saw: one record per corpus case.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Observed {
    cases: BTreeMap<String, Observation>,
    checked: String,
    forge: String,
}

/// The effects of one case, by variant and channel.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Observation {
    cleaned: BTreeMap<String, BTreeSet<String>>,
    control: BTreeMap<String, BTreeSet<String>>,
    input: String,
    sent: BTreeMap<String, Option<String>>,
}

fn corpus() -> Result<Corpus, serde_json::Error> {
    serde_json::from_str(CORPUS)
}

fn observed() -> Result<Observed, serde_json::Error> {
    serde_json::from_str(GITHUB)
}

/// The texts the host sends for `raw`, by the channel it sends each to: the
/// title is also the squash subject and the body the squash message.
fn cleaned(raw: &str) -> [(&'static str, Option<String>); 3] {
    [
        ("pr_title", clean_forge_title(raw)),
        ("pr_body", clean_forge_markdown(raw)),
        ("commit_message", clean_forge_commit_message(raw)),
    ]
}

/// Whether `character` can be part of a login or repository name.
fn is_name_character(character: char) -> bool {
    character.is_ascii_alphanumeric() || character == '-' || character == '_'
}

/// Whether every `@` of `text`, written out or as a character reference,
/// names exactly `owner`, behind at most hidden characters.
fn mentions_only(text: &str, owner: &str) -> bool {
    ["@", "&#64;"].iter().all(|marker| {
        text.match_indices(marker).all(|(index, _)| {
            text[index + marker.len()..]
                .trim_start_matches('\u{200b}')
                .strip_prefix(owner)
                .is_some_and(|after| !after.starts_with(is_name_character))
        })
    })
}

/// Whether every URL, address, and scheme of `text` points at exactly
/// `example.com` or at the throwaway repository.
fn links_only(text: &str, owner: &str, repo: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    let repository = format!("/{owner}/{repo}/").to_ascii_lowercase();
    let host_is_allowed = |rest: &str| {
        let host_end = rest
            .find(['/', ':', '?', '#', '"', '\'', '<', '>', ')', ']'])
            .unwrap_or(rest.len());
        let (host, path) = rest.split_at(host_end);

        host == "example.com"
            || (matches!(host, "github.com" | "www.github.com") && path.starts_with(&repository))
    };

    !lower.contains("mailto:")
        && lower
            .match_indices("//")
            .all(|(index, _)| lower[..index].ends_with(':'))
        && lower.match_indices("://").all(|(index, marker)| {
            host_is_allowed(
                lower[index + marker.len()..]
                    .split_whitespace()
                    .next()
                    .unwrap_or_default(),
            )
        })
        && lower
            .match_indices("www.")
            .filter(|(index, _)| !lower[..*index].ends_with("://"))
            .all(|(index, _)| {
                host_is_allowed(lower[index..].split_whitespace().next().unwrap_or_default())
            })
}

/// Whether every issue reference of `text` names issue 1 or 2 of the
/// throwaway repository, bare or qualified with exactly its name, and every
/// issue path names one of them, in any case.
fn references_only(text: &str, owner: &str, repo: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    let qualified = format!("{owner}/{repo}").to_ascii_lowercase();
    let number_ok = |rest: &str| {
        let digits = rest
            .chars()
            .take_while(char::is_ascii_digit)
            .collect::<String>();

        digits.is_empty() || digits == "1" || digits == "2"
    };
    let sign_ok = |marker: &str| {
        lower.match_indices(marker).all(|(index, _)| {
            let word = lower[..index]
                .rsplit(char::is_whitespace)
                .next()
                .unwrap_or_default();

            let character_reference = marker == "#" && word.ends_with('&');

            character_reference
                || (number_ok(&lower[index + marker.len()..])
                    && (marker != "#" || word.is_empty() || word == qualified))
        })
    };

    ["#", "gh-"].iter().all(|marker| sign_ok(marker))
        && ["/issues/", "/pull/", "/pulls/", "/discussions/"]
            .iter()
            .all(|marker| {
                lower
                    .match_indices(marker)
                    .all(|(index, _)| number_ok(&lower[index + marker.len()..]))
            })
}

/// Whether `effects` holds a known effect for every channel and nothing else.
fn is_complete(effects: &BTreeMap<String, BTreeSet<String>>) -> bool {
    effects.keys().map(String::as_str).eq(CHANNELS)
        && effects
            .values()
            .flatten()
            .all(|effect| EFFECTS.contains(&effect.as_str()))
}

#[test]
fn the_corpus_names_only_what_cannot_reach_anyone() -> Result<(), serde_json::Error> {
    // Arrange
    let corpus = corpus()?;
    let mut ids = BTreeSet::new();

    for case in &corpus.cases {
        // Act
        let text = case.text.as_str();

        // Assert
        assert!(ids.insert(case.id.as_str()), "{} repeats an id", case.id);
        assert!(!case.category.is_empty(), "{} has no category", case.id);
        assert!(!text.trim().is_empty(), "{} has no text", case.id);
        assert!(
            mentions_only(text, &corpus.owner),
            "{} mentions others",
            case.id
        );
        assert!(
            links_only(text, &corpus.owner, &corpus.repo),
            "{} links away",
            case.id
        );
        assert!(
            references_only(text, &corpus.owner, &corpus.repo),
            "{} references more",
            case.id
        );
        assert!(
            case.allowed
                .iter()
                .all(|effect| EFFECTS.contains(&effect.as_str())),
            "{} allows an unknown effect",
            case.id
        );
        assert!(
            case.needle
                .as_deref()
                .is_none_or(|needle| text.contains(needle)),
            "{} has a needle its text lacks",
            case.id
        );
    }

    Ok(())
}

#[test]
fn every_case_was_observed_in_every_channel_for_both_variants() -> Result<(), serde_json::Error> {
    // Arrange
    let corpus = corpus()?;
    let observed = observed()?;
    let corpus_ids = corpus
        .cases
        .iter()
        .map(|case| case.id.as_str())
        .collect::<BTreeSet<_>>();
    let observed_ids = observed
        .cases
        .keys()
        .map(String::as_str)
        .collect::<BTreeSet<_>>();

    // Act
    let unobserved = corpus_ids.difference(&observed_ids).count();
    let unknown = observed_ids.difference(&corpus_ids).count();

    // Assert
    assert_eq!(observed.forge, "github");
    assert!(!observed.checked.is_empty(), "no date of the live run");
    assert_eq!(unobserved, 0, "corpus cases without an observation");
    assert_eq!(unknown, 0, "observations of cases no longer in the corpus");
    for (id, observation) in &observed.cases {
        assert!(is_complete(&observation.cleaned), "{id} cleaned is partial");
        assert!(is_complete(&observation.control), "{id} control is partial");
    }

    Ok(())
}

#[test]
fn cleaned_text_had_no_effect_on_the_forge() -> Result<(), serde_json::Error> {
    // Arrange
    let corpus = corpus()?;
    let observed = observed()?;

    for case in &corpus.cases {
        let observation = observed.cases.get(&case.id);

        // Act
        let unexpected = observation
            .iter()
            .flat_map(|observation| &observation.cleaned)
            .flat_map(|(channel, effects)| {
                effects
                    .difference(&case.allowed)
                    .map(move |effect| format!("{channel}: {effect}"))
            })
            .collect::<Vec<_>>();

        // Assert
        assert!(observation.is_some(), "{} was not observed", case.id);
        assert!(
            unexpected.is_empty(),
            "{} had effects: {unexpected:?}",
            case.id
        );
    }

    Ok(())
}

#[test]
fn raw_controls_had_the_effect_the_cleaners_exist_to_stop() -> Result<(), serde_json::Error> {
    // Arrange
    let corpus = corpus()?;
    let observed = observed()?;

    for case in &corpus.cases {
        let inert = case.control.as_deref() == Some("inert");
        let observation = observed.cases.get(&case.id);

        // Act
        let had_effect = observation
            .iter()
            .flat_map(|observation| observation.control.values())
            .any(|effects| !effects.is_empty());

        // Assert
        assert!(observation.is_some(), "{} was not observed", case.id);
        assert_eq!(
            had_effect, !inert,
            "{} control did not match its expectation",
            case.id
        );
    }

    Ok(())
}

#[test]
fn observations_were_made_of_what_the_cleaners_still_produce() -> Result<(), serde_json::Error> {
    // Arrange
    let corpus = corpus()?;
    let observed = observed()?;

    for case in &corpus.cases {
        let observation = observed.cases.get(&case.id);

        // Act
        let same_input = observation.is_some_and(|observation| observation.input == case.text);
        let same_cleaned = observation.is_some_and(|observation| {
            cleaned(&case.text)
                .iter()
                .all(|(channel, text)| observation.sent.get(*channel) == Some(text))
        });

        // Assert
        assert!(same_input, "{} was observed with other input", case.id);
        assert!(same_cleaned, "{} was observed with other cleaning", case.id);
    }

    Ok(())
}

#[test]
#[ignore = "writes the cleaned corpus for a live run to the path in FORGE_TEXT_CLEANED_OUT"]
fn write_cleaned_corpus() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let path = std::env::var("FORGE_TEXT_CLEANED_OUT")?;
    let corpus = corpus()?;
    let owner = std::env::var("FORGE_TEXT_OWNER").unwrap_or_else(|_| corpus.owner.clone());
    let repo = std::env::var("FORGE_TEXT_REPO").unwrap_or_else(|_| corpus.repo.clone());
    let mut texts = BTreeMap::new();

    // Act
    for case in &corpus.cases {
        let text = case
            .text
            .replace(&corpus.owner, &owner)
            .replace(&corpus.repo, &repo);
        texts.insert(
            case.id.clone(),
            cleaned(&text).into_iter().collect::<BTreeMap<_, _>>(),
        );
    }
    std::fs::write(&path, serde_json::to_string(&texts)?)?;

    // Assert
    assert!(std::fs::metadata(&path)?.len() > 0);

    Ok(())
}
