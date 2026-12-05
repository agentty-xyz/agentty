//! What a real forge did with the texts the cleaners produce, recorded in
//! `forge_text/observed/` by a live run of the `verify-forge-text` skill and
//! checked here without a network: every corpus case was observed on every
//! forge it runs on, its cleaned text had no effect, its raw control had one,
//! the cleaners still produce what was sent, and the recorded files hold
//! derived facts only.

use std::collections::{BTreeMap, BTreeSet};

use ag_session::{clean_forge_commit_message, clean_forge_markdown, clean_forge_title};
use serde::Deserialize;
use serde_json::Value;

const CORPUS: &str = include_str!("forge_text/corpus.json");

/// The forges a live run was made on, with what each recorded and the
/// channels its observations name.
const FORGES: [Forge; 2] = [
    Forge {
        channels: [
            "commit_message",
            "pr_body",
            "pr_title",
            "squash_message",
            "squash_subject",
        ],
        name: "github",
        observed: include_str!("forge_text/observed/github.json"),
    },
    Forge {
        channels: [
            "commit_message",
            "mr_body",
            "mr_title",
            "squash_message",
            "squash_subject",
        ],
        name: "gitlab",
        observed: include_str!("forge_text/observed/gitlab.json"),
    },
];

/// What a forge can do with text that the cleaners must keep from happening.
const EFFECTS: [&str; 12] = [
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
    "quick_action",
];

/// A forge a live run was made on: the channels a text was sent through (a
/// request's title and body, the squash commit that a merge made of the title
/// and of the body, and a pushed commit message) and what it recorded.
struct Forge {
    channels: [&'static str; 5],
    name: &'static str,
    observed: &'static str,
}

impl Forge {
    fn observed(&self) -> Result<Observed, serde_json::Error> {
        serde_json::from_str(self.observed)
    }

    /// The cases that run on this forge.
    fn cases<'corpus>(&self, corpus: &'corpus Corpus) -> impl Iterator<Item = &'corpus Case> {
        let name = self.name;

        corpus.cases.iter().filter(move |case| {
            case.forges
                .as_ref()
                .is_none_or(|forges| forges.iter().any(|forge| forge == name))
        })
    }

    /// Whether `effects` holds a known effect for every channel and nothing
    /// else.
    fn is_complete(&self, effects: &BTreeMap<String, BTreeSet<String>>) -> bool {
        effects.keys().map(String::as_str).eq(self.channels)
            && effects
                .values()
                .flatten()
                .all(|effect| EFFECTS.contains(&effect.as_str()))
    }
}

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
    /// The forges the case runs on; every forge when absent.
    forges: Option<Vec<String>>,
    /// Effects a live run found that the cleaners do not stop yet, by forge
    /// and channel: known gaps, each of which the run must still show, so
    /// fixing one means deleting its entry.
    #[serde(default)]
    gaps: BTreeMap<String, BTreeMap<String, BTreeSet<String>>>,
    id: String,
    /// The forges that ignore the raw text too.
    #[serde(default)]
    inert: BTreeSet<String>,
    /// Text that must stay visible once rendered, which the live run reads.
    needle: Option<String>,
    text: String,
}

impl Case {
    /// The effects of `channel` on `forge` that are known gaps.
    fn gaps_on(&self, forge: &str, channel: &str) -> BTreeSet<String> {
        self.gaps
            .get(forge)
            .and_then(|channels| channels.get(channel))
            .cloned()
            .unwrap_or_default()
    }
}

/// What the live run saw: one record per corpus case.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Observed {
    cases: BTreeMap<String, Observation>,
    checked: String,
    /// Yes-or-no facts and small numbers that belong to no case.
    #[serde(default)]
    facts: BTreeMap<String, Value>,
    forge: String,
    /// The versions of the tools and of the forge.
    #[serde(default)]
    versions: BTreeMap<String, String>,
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

/// Whether every `@` of `text` that starts a name names exactly `owner`: a
/// broken mention, `@` and a space, names nobody.
fn names_no_other_account(text: &str, owner: &str) -> bool {
    ["@", "&#64;"].iter().all(|marker| {
        text.match_indices(marker).all(|(index, _)| {
            let rest = text[index + marker.len()..].trim_start_matches('\u{200b}');

            !rest.starts_with(is_name_character)
                || rest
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
            || (matches!(
                host,
                "github.com" | "www.github.com" | "gitlab.com" | "www.gitlab.com"
            ) && path.starts_with(&repository))
    };

    !lower.contains("mailto:")
        && lower.match_indices("//").all(|(index, marker)| {
            host_is_allowed(
                lower[index + marker.len()..]
                    .split_whitespace()
                    .next()
                    .unwrap_or_default(),
            )
        })
        && lower
            .match_indices("www.")
            .filter(|(index, _)| !lower[..*index].ends_with("//"))
            .all(|(index, _)| {
                host_is_allowed(lower[index..].split_whitespace().next().unwrap_or_default())
            })
}

/// Whether every issue reference of `text` names issue 1 or 2 of the
/// throwaway repository, or merge request 1, bare or qualified with exactly
/// its name, and every issue path names one of them, in any case.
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

            let rest = &lower[index + marker.len()..];
            let character_reference = marker == "#" && word.ends_with('&');
            let numbered = rest.starts_with(|character: char| character.is_ascii_digit());
            let qualified_marker = marker == "#" || (marker == "!" && numbered);

            character_reference
                || (number_ok(rest) && (!qualified_marker || word.is_empty() || word == qualified))
        })
    };
    let path_ok = |marker: &str| {
        lower
            .match_indices(marker)
            .all(|(index, _)| number_ok(&lower[index + marker.len()..]))
    };

    ["#", "!", "gh-", "gl-", "[issue:", "[work_item:"]
        .iter()
        .all(|marker| sign_ok(marker))
        && [
            "/issues/",
            "/issues/incident/",
            "/work_items/",
            "/pull/",
            "/pulls/",
            "/discussions/",
        ]
        .iter()
        .all(|marker| path_ok(marker))
}

/// Every string of `value`, its keys included.
fn strings<'value>(value: &'value Value, found: &mut Vec<&'value str>) {
    match value {
        Value::String(text) => found.push(text),
        Value::Array(items) => items.iter().for_each(|item| strings(item, found)),
        Value::Object(fields) => {
            for (key, item) in fields {
                found.push(key);
                strings(item, found);
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

/// Whether `text` holds a run of `length` or more ASCII digits.
fn has_digit_run(text: &str, length: usize) -> bool {
    text.split(|character: char| !character.is_ascii_digit())
        .any(|run| run.len() >= length)
}

#[test]
fn the_corpus_names_only_what_cannot_reach_anyone() -> Result<(), serde_json::Error> {
    // Arrange
    let corpus = corpus()?;
    let mut ids = BTreeSet::new();

    for case in &corpus.cases {
        // Act
        let text = case.text.as_str();
        let named = case
            .forges
            .iter()
            .flatten()
            .chain(&case.inert)
            .chain(case.gaps.keys());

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
        assert!(
            named
                .into_iter()
                .all(|name| FORGES.iter().any(|forge| forge.name == name)),
            "{} names an unknown forge",
            case.id
        );
    }

    Ok(())
}

#[test]
fn every_case_was_observed_in_every_channel_for_both_variants() -> Result<(), serde_json::Error> {
    for forge in &FORGES {
        // Arrange
        let corpus = corpus()?;
        let observed = forge.observed()?;
        let corpus_ids = forge
            .cases(&corpus)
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
        assert_eq!(observed.forge, forge.name);
        assert!(!observed.checked.is_empty(), "no date of the live run");
        assert_eq!(unobserved, 0, "{} cases without an observation", forge.name);
        assert_eq!(unknown, 0, "{} observations of unknown cases", forge.name);
        for (id, observation) in &observed.cases {
            assert!(forge.is_complete(&observation.cleaned), "{id} cleaned");
            assert!(forge.is_complete(&observation.control), "{id} control");
        }
    }

    Ok(())
}

#[test]
fn cleaned_text_had_no_effect_on_the_forge() -> Result<(), serde_json::Error> {
    for forge in &FORGES {
        // Arrange
        let corpus = corpus()?;
        let observed = forge.observed()?;

        for case in forge.cases(&corpus) {
            let observation = observed.cases.get(&case.id);

            // Act
            let unexpected = observation
                .iter()
                .flat_map(|observation| &observation.cleaned)
                .flat_map(|(channel, effects)| {
                    let gaps = case.gaps_on(forge.name, channel);

                    effects
                        .difference(&case.allowed)
                        .filter(move |effect| !gaps.contains(*effect))
                        .map(move |effect| format!("{channel}: {effect}"))
                })
                .collect::<Vec<_>>();

            // Assert
            assert!(observation.is_some(), "{} was not observed", case.id);
            assert!(
                unexpected.is_empty(),
                "{} had effects on {}: {unexpected:?}",
                case.id,
                forge.name
            );
        }
    }

    Ok(())
}

#[test]
fn known_gaps_are_still_observed() -> Result<(), serde_json::Error> {
    for forge in &FORGES {
        // Arrange
        let corpus = corpus()?;
        let observed = forge.observed()?;

        for case in forge.cases(&corpus) {
            let observation = observed.cases.get(&case.id);

            // Act
            let fixed = case
                .gaps
                .get(forge.name)
                .into_iter()
                .flatten()
                .flat_map(|(channel, effects)| {
                    effects
                        .iter()
                        .filter(|effect| {
                            !observation
                                .and_then(|observation| observation.cleaned.get(channel))
                                .is_some_and(|seen| seen.contains(*effect))
                        })
                        .map(move |effect| format!("{channel}: {effect}"))
                })
                .collect::<Vec<_>>();

            // Assert
            assert!(
                fixed.is_empty(),
                "{} lists gaps on {} the run no longer shows: {fixed:?}",
                case.id,
                forge.name
            );
        }
    }

    Ok(())
}

#[test]
fn raw_controls_had_the_effect_the_cleaners_exist_to_stop() -> Result<(), serde_json::Error> {
    for forge in &FORGES {
        // Arrange
        let corpus = corpus()?;
        let observed = forge.observed()?;

        for case in forge.cases(&corpus) {
            let inert = case.inert.contains(forge.name);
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
                "{} control on {} did not match its expectation",
                case.id, forge.name
            );
        }
    }

    Ok(())
}

#[test]
fn observations_were_made_of_what_the_cleaners_still_produce() -> Result<(), serde_json::Error> {
    for forge in &FORGES {
        // Arrange
        let corpus = corpus()?;
        let observed = forge.observed()?;

        for case in forge.cases(&corpus) {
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
    }

    Ok(())
}

#[test]
fn recorded_files_hold_derived_facts_and_nothing_private() -> Result<(), serde_json::Error> {
    for forge in &FORGES {
        // Arrange
        let corpus = corpus()?;
        let observed = forge.observed()?;
        let document: Value = serde_json::from_str(forge.observed)?;
        let mut texts = Vec::new();
        strings(&document, &mut texts);

        // Act
        let leaked = texts
            .iter()
            .filter(|text| {
                let lower = text.to_ascii_lowercase();

                !names_no_other_account(text, &corpus.owner)
                    || !links_only(text, &corpus.owner, &corpus.repo)
                    || has_digit_run(text, 6)
                    || ["glpat-", "ghp_", "github_pat_"]
                        .iter()
                        .any(|token| lower.contains(token))
            })
            .collect::<Vec<_>>();

        // Assert
        assert!(leaked.is_empty(), "{} holds {leaked:?}", forge.name);
        assert!(
            observed
                .facts
                .values()
                .all(|fact| fact.is_boolean() || fact.is_u64()),
            "{} holds a fact that is no yes-or-no or small number",
            forge.name
        );
        assert!(
            observed
                .versions
                .values()
                .all(|version| !version.is_empty()),
            "{} names an empty version",
            forge.name
        );
        assert_eq!(
            forge.name == "gitlab",
            !observed.versions.is_empty() && !observed.facts.is_empty(),
            "only GitLab records versions and facts"
        );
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
