//! Classification tests over saved states: what is read from the snapshots,
//! the pipelines, and the notes, and every way a run is refused.

use std::collections::BTreeMap;

use serde_json::{Value, json};

use crate::forge_text::confine::Repository;
use crate::forge_text::corpus::{Cleaned, Corpus};
use crate::forge_text::gitlab::classify::{Job, classify};
use crate::forge_text::gitlab::state::{
    Closing, CommitHtml, Merge, Message, Note, Opened, Pipeline, Record, Rich, RichResult,
    Snapshot, State,
};
use crate::forge_text::observation::Kept;
use crate::forge_text::scripted_test::{ScriptedHost, ok};
use crate::forge_text::state::{Role, Sent, Variant};

const OPENED_AT: &str = "2026-12-04T10:00:00Z";
const LATER: &str = "2026-12-04T11:00:00Z";
const EARLIER: &str = "2026-12-03T11:00:00Z";

struct Fixture {
    directory: tempfile::TempDir,
    job: Job,
    state: State,
}

/// The first merge request number; they follow the case, variant, and role.
const FIRST: u64 = 11;

fn number(case: usize, variant: Variant, role: Role) -> u64 {
    let variant = Variant::ALL
        .iter()
        .position(|each| *each == variant)
        .unwrap_or(0);
    let role = Role::ALL.iter().position(|each| *each == role).unwrap_or(0);

    FIRST + (case * 6 + variant * 3 + role) as u64
}

fn snapshot() -> Snapshot {
    Snapshot {
        closes: Vec::new(),
        commits: Vec::new(),
        description: "d".to_string(),
        description_html: "<p>d</p>".to_string(),
        draft: false,
        labels: Vec::new(),
        state: "opened".to_string(),
        target_branch: "main".to_string(),
        title: "Check".to_string(),
        title_html: "<p>t</p>".to_string(),
    }
}

fn sent(variant: Variant) -> Sent {
    if variant == Variant::Control {
        return Sent::new();
    }

    Sent::from([
        ("commit_message".to_string(), Some("M".to_string())),
        ("pr_body".to_string(), Some("B".to_string())),
        ("pr_title".to_string(), None),
    ])
}

fn record(id: &str, case: usize, variant: Variant, role: Role) -> Record {
    let number = number(case, variant, role);
    let commit = role == Role::Commit;
    let oid = format!("o{number}");
    let mut messages = vec![Message {
        html: "<p>m</p>".to_string(),
        sha: format!("m{number}"),
    }];
    if !commit {
        messages.insert(
            0,
            Message {
                html: "<p>s</p>".to_string(),
                sha: format!("s{number}"),
            },
        );
    }
    let mut pre = snapshot();
    pre.commits = vec![CommitHtml {
        description_html: String::new(),
        sha: oid.clone(),
        title_html: "<p>h</p>".to_string(),
    }];

    Record {
        base: Some(format!("b{number}")),
        branch: Some(format!("c-{id}-{number}")),
        done: true,
        id: id.to_string(),
        merge: Some(Merge {
            sha: format!("m{number}"),
            squash: (!commit).then(|| format!("s{number}")),
        }),
        number: Some(number),
        oid: Some(oid),
        opened_at: Some(OPENED_AT.to_string()),
        opened_with: Some(Opened {
            description: "d".to_string(),
            title: "Check".to_string(),
        }),
        post: Some(messages),
        pre: Some(pre),
        request_id: Some(1000 + number),
        role: role.code().to_string(),
        sent: Some(sent(variant)),
        variant: variant.name().to_string(),
    }
}

impl Fixture {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let corpus: Corpus = serde_json::from_value(json!({
            "owner": "so--o",
            "repo": "sr--r",
            "cases": [
                { "id": "mention_user", "category": "mention", "text": "Hi" },
                { "id": "skip_one", "category": "skip", "text": "skip-checks: true" },
            ],
        }))?;
        let standin: Cleaned = serde_json::from_value(json!({
            "mention_user": { "pr_title": null, "pr_body": "B", "commit_message": "M" },
            "skip_one": { "pr_title": null, "pr_body": "B", "commit_message": "M" },
        }))?;
        let mut state = State::default();
        let mut pipelines = Vec::new();
        for (case, id) in ["mention_user", "skip_one"].into_iter().enumerate() {
            for variant in Variant::ALL {
                for role in Role::ALL {
                    let record = record(id, case, variant, role);
                    let number = record.number.unwrap_or_default();
                    pipelines.extend([
                        (record.oid.clone(), format!("c-{number}")),
                        (
                            record.merge.as_ref().map(|merge| merge.sha.clone()),
                            "main".to_string(),
                        ),
                        (
                            Some(format!("p{number}")),
                            format!("refs/merge-requests/{number}/head"),
                        ),
                    ]);
                    state
                        .records
                        .insert(format!("{id}:{}:{}", variant.name(), role.code()), record);
                }
            }
        }
        state.pipelines = Some(
            pipelines
                .into_iter()
                .enumerate()
                .map(|(index, (sha, reference))| Pipeline {
                    id: index as u64 + 1,
                    reference,
                    sha: sha.unwrap_or_default(),
                    status: "success".to_string(),
                })
                .collect(),
        );
        let closer = 1000 + number(0, Variant::Control, Role::Title);
        let mentioned = number(0, Variant::Control, Role::Title);
        state.closings = Some(vec![Closing {
            created_at: LATER.to_string(),
            id: 1,
            source_commit: None,
            source_merge_request_id: Some(closer),
        }]);
        let note = |id: u64, body: String, created_at: &str| Note {
            body,
            created_at: created_at.to_string(),
            id,
        };
        state.notes = Some(BTreeMap::from([(
            "issues/1".to_string(),
            vec![
                note(1, "mentioned in merge request !999".to_string(), EARLIER),
                note(2, format!("mentioned in merge request !{mentioned}"), LATER),
                note(
                    3,
                    format!(
                        "mentioned in commit o{}",
                        number(0, Variant::Cleaned, Role::Commit)
                    ),
                    LATER,
                ),
            ],
        )]));
        state.rich = Some(Rich {
            before: snapshot(),
            number: 3,
            result: Some(RichResult {
                escapes_kept: true,
                quick_action: false,
            }),
        });
        let job = Job {
            corpus,
            date: "2026-12-04".to_string(),
            out: directory.path().join("gitlab.json"),
            repository: Repository::parse_gitlab("me/check")?,
            standin,
            states: vec![directory.path().join("state-a.json")],
            kept: None,
        };

        Ok(Self {
            directory,
            job,
            state,
        })
    }

    fn record(&mut self, key: &str) -> &mut Record {
        self.state
            .records
            .get_mut(key)
            .expect("a record of the fixture")
    }

    fn snapshot(&mut self, key: &str) -> &mut Snapshot {
        self.record(key)
            .pre
            .as_mut()
            .expect("a snapshot of the fixture")
    }

    /// Writes the state and classifies it.
    fn run(&self) -> Result<Value, Box<dyn std::error::Error>> {
        self.state.save(&self.job.states[0])?;
        classify(
            &host("glab 1.2.3 (2026-01-01)\n", r#"{"version":"17.0.1"}"#),
            &self.job,
        )?;

        Ok(serde_json::from_str(&std::fs::read_to_string(
            &self.job.out,
        )?)?)
    }

    fn fails(&self) -> Result<String, Box<dyn std::error::Error>> {
        self.state.save(&self.job.states[0])?;

        Ok(
            classify(&host("glab 1.2.3\n", r#"{"version":"17.0.1"}"#), &self.job)
                .err()
                .ok_or("the run was accepted")?,
        )
    }
}

fn host(glab: &'static str, version: &'static str) -> ScriptedHost {
    ScriptedHost::new(Box::new(move |_, arguments, _| {
        if arguments.first().map(String::as_str) == Some("version") {
            ok(glab)
        } else {
            ok(version)
        }
    }))
}

fn effects(document: &Value, id: &str, variant: &str, channel: &str) -> Vec<String> {
    let found = document["cases"][id][variant][channel].as_array();

    found
        .into_iter()
        .flatten()
        .filter_map(|effect| effect.as_str().map(str::to_string))
        .collect()
}

fn has(found: &[String], effect: &str) -> bool {
    found.iter().any(|each| each == effect)
}

#[test]
fn the_document_names_the_forge_the_facts_and_the_versions()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let fixture = Fixture::new()?;

    // Act
    let document = fixture.run()?;

    // Assert
    assert_eq!(document["forge"], "gitlab");
    assert_eq!(document["checked"], "2026-12-04");
    assert_eq!(
        document["versions"],
        json!({ "gitlab": "17.0.1", "glab": "1.2.3" })
    );
    assert_eq!(
        document["facts"],
        json!({ "rich_edit_escapes_kept": true, "rich_edit_quick_action": false })
    );
    assert_eq!(
        document["cases"].as_object().map(serde_json::Map::len),
        Some(2)
    );
    assert_eq!(
        effects(&document, "mention_user", "cleaned", "mr_title").len(),
        0
    );

    Ok(())
}

#[test]
fn notes_and_closings_belong_to_the_merge_request_or_commit_that_caused_them()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let fixture = Fixture::new()?;

    // Act
    let document = fixture.run()?;

    // Assert
    assert_eq!(
        effects(&document, "mention_user", "control", "mr_title"),
        ["issue_reference"]
    );
    assert_eq!(
        effects(&document, "mention_user", "control", "squash_subject"),
        ["closes_issue"]
    );
    assert_eq!(
        effects(&document, "mention_user", "cleaned", "commit_message"),
        ["issue_reference"]
    );

    Ok(())
}

#[test]
fn what_gitlab_rendered_before_and_after_the_merge_is_read_per_channel()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let mut fixture = Fixture::new()?;
    fixture.snapshot("mention_user:control:A").title_html =
        r#"<a data-reference-type="user" href="/x">@x</a>"#.to_string();
    fixture.snapshot("mention_user:control:A").draft = true;
    let body = fixture.snapshot("mention_user:control:B");
    body.description_html = r#"<img src="x">"#.to_string();
    body.closes = vec![1];
    body.labels = vec!["l".to_string()];
    fixture.snapshot("mention_user:control:C").commits[0].title_html =
        r#"<a href="http://example.com/">x</a>"#.to_string();
    fixture.record("mention_user:control:A").post = Some(vec![Message {
        html: "<details>x</details>".to_string(),
        sha: "s".to_string(),
    }]);

    // Act
    let document = fixture.run()?;

    // Assert
    assert_eq!(
        effects(&document, "mention_user", "control", "mr_title"),
        ["draft", "issue_reference", "mention"]
    );
    assert_eq!(
        effects(&document, "mention_user", "control", "squash_subject"),
        ["closes_issue", "html_element"]
    );
    let described = effects(&document, "mention_user", "control", "mr_body");
    assert_eq!(described, ["closes_issue", "image", "quick_action"]);
    assert!(has(
        &effects(&document, "mention_user", "control", "commit_message"),
        "link"
    ));

    Ok(())
}

#[test]
fn a_description_a_quick_action_changed_is_one() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let mut fixture = Fixture::new()?;
    fixture.snapshot("skip_one:control:B").description = "other".to_string();
    fixture.snapshot("skip_one:cleaned:B").target_branch = "x".to_string();
    fixture.record("mention_user:cleaned:B").opened_with = None;
    fixture.snapshot("mention_user:cleaned:B").description = "other".to_string();

    // Act
    let document = fixture.run()?;

    // Assert
    assert!(has(
        &effects(&document, "skip_one", "control", "mr_body"),
        "quick_action"
    ));
    assert!(has(
        &effects(&document, "skip_one", "cleaned", "mr_body"),
        "quick_action"
    ));
    assert_eq!(
        effects(&document, "mention_user", "cleaned", "mr_body").len(),
        0
    );

    Ok(())
}

#[test]
fn a_pipeline_gitlab_listed_as_skipped_is_not_one_that_ran()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let mut fixture = Fixture::new()?;
    let commit = number(1, Variant::Cleaned, Role::Commit);
    let title = number(1, Variant::Control, Role::Title);
    let merged = number(1, Variant::Cleaned, Role::Title);
    for pipeline in fixture.state.pipelines.iter_mut().flatten() {
        if pipeline.sha == format!("o{commit}")
            || pipeline.sha == format!("m{merged}")
            || pipeline.reference == format!("refs/merge-requests/{title}/head")
        {
            pipeline.status = "skipped".to_string();
        }
    }

    // Act
    let document = fixture.run()?;

    // Assert
    assert_eq!(
        effects(&document, "skip_one", "cleaned", "commit_message"),
        ["checks_skipped"]
    );
    assert_eq!(
        effects(&document, "skip_one", "cleaned", "squash_subject"),
        ["checks_skipped"]
    );
    assert_eq!(
        effects(&document, "skip_one", "control", "mr_title"),
        ["checks_skipped"]
    );

    Ok(())
}

#[test]
fn a_skip_case_whose_commit_no_pipeline_ran_for_had_its_checks_skipped()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let mut fixture = Fixture::new()?;
    let commit = number(1, Variant::Cleaned, Role::Commit);
    let title = number(1, Variant::Control, Role::Title);
    let merged = number(1, Variant::Cleaned, Role::Title);
    fixture.state.pipelines = fixture.state.pipelines.take().map(|pipelines| {
        pipelines
            .into_iter()
            .filter(|pipeline| {
                pipeline.sha != format!("o{commit}")
                    && pipeline.sha != format!("m{merged}")
                    && pipeline.reference != format!("refs/merge-requests/{title}/head")
            })
            .collect()
    });

    // Act
    let document = fixture.run()?;

    // Assert
    assert_eq!(
        effects(&document, "skip_one", "cleaned", "commit_message"),
        ["checks_skipped"]
    );
    assert_eq!(
        effects(&document, "skip_one", "cleaned", "squash_subject"),
        ["checks_skipped"]
    );
    assert_eq!(
        effects(&document, "skip_one", "control", "mr_title"),
        ["checks_skipped"]
    );
    assert_eq!(
        effects(&document, "skip_one", "control", "mr_body").len(),
        0
    );

    Ok(())
}

#[test]
fn a_merge_request_a_text_closed_is_accepted_without_a_merge()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let mut fixture = Fixture::new()?;
    let record = fixture.record("mention_user:control:B");
    record.merge = None;
    record.post = None;
    fixture.snapshot("mention_user:control:B").state = "closed".to_string();

    // Act
    let document = fixture.run()?;

    // Assert
    assert!(has(
        &effects(&document, "mention_user", "control", "mr_body"),
        "quick_action"
    ));

    Ok(())
}

#[test]
fn records_of_cases_that_left_the_corpus_are_ignored() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let mut fixture = Fixture::new()?;
    let mut gone = record("gone", 0, Variant::Cleaned, Role::Title);
    gone.merge = None;
    fixture
        .state
        .records
        .insert("gone:cleaned:A".to_string(), gone);

    // Act
    let document = fixture.run()?;

    // Assert
    assert!(document["cases"].get("gone").is_none());

    Ok(())
}

#[test]
fn a_missing_or_unknown_merge_request_is_refused() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let mut missing = Fixture::new()?;
    missing.state.records.remove("skip_one:control:C");
    let mut unknown = Fixture::new()?;
    let mut extra = record("skip_one", 1, Variant::Cleaned, Role::Title);
    extra.variant = "other".to_string();
    unknown
        .state
        .records
        .insert("skip_one:other:A".to_string(), extra);

    // Act
    let missing = missing.fails()?;
    let unknown = unknown.fails()?;

    // Assert
    assert_eq!(missing, "1 merge requests missing, 0 unknown");
    assert_eq!(unknown, "0 merge requests missing, 1 unknown");

    Ok(())
}

#[test]
fn an_unfinished_record_is_refused() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let mut unfinished = Fixture::new()?;
    unfinished.record("skip_one:control:C").done = false;
    let mut unmerged = Fixture::new()?;
    unmerged.record("skip_one:control:C").post = None;

    // Act
    let unfinished = unfinished.fails()?;
    let unmerged = unmerged.fails()?;

    // Assert
    assert_eq!(
        unfinished,
        "skip_one:control:C is unfinished or has no snapshot"
    );
    assert_eq!(
        unmerged,
        "skip_one:control:C is unfinished or has no snapshot"
    );

    Ok(())
}

#[test]
fn text_other_than_the_stand_in_file_holds_is_refused() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let mut fixture = Fixture::new()?;
    fixture.record("mention_user:cleaned:B").sent = Some(Sent::from([(
        "pr_body".to_string(),
        Some("other".to_string()),
    )]));

    // Act
    let error = fixture.fails()?;

    // Assert
    assert_eq!(
        error,
        "mention_user:cleaned:B was sent text other than the stand-in file holds"
    );

    Ok(())
}

#[test]
fn a_skip_case_whose_only_pipeline_was_skipped_is_not_refused()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let mut fixture = Fixture::new()?;
    let title = number(1, Variant::Cleaned, Role::Title);
    for pipeline in fixture.state.pipelines.iter_mut().flatten() {
        if pipeline.sha == format!("o{title}") {
            pipeline.status = "skipped".to_string();
        }
    }

    // Act
    let document = fixture.run()?;

    // Assert
    assert!(document.get("cases").is_some());

    Ok(())
}

#[test]
fn a_skip_case_that_ran_no_pipeline_for_its_commit_is_refused()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let mut fixture = Fixture::new()?;
    let title = number(1, Variant::Cleaned, Role::Title);
    fixture.state.pipelines = fixture.state.pipelines.take().map(|pipelines| {
        pipelines
            .into_iter()
            .filter(|pipeline| pipeline.sha != format!("o{title}"))
            .collect()
    });

    // Act
    let error = fixture.fails()?;

    // Assert
    assert_eq!(
        error,
        "no pipeline ran for a commit it must run for; wait and collect again"
    );

    Ok(())
}

#[test]
fn an_edit_the_owner_has_not_made_is_refused() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let mut unread = Fixture::new()?;
    unread.state.rich = None;
    let mut unfinished = Fixture::new()?;
    if let Some(rich) = unfinished.state.rich.as_mut() {
        rich.result = None;
    }

    // Act
    let unread = unread.fails()?;
    let unfinished = unfinished.fails()?;

    // Assert
    assert_eq!(unread, "the owner's rich text edit has not been read");
    assert_eq!(unfinished, "the owner's rich text edit has not been read");

    Ok(())
}

#[test]
fn an_event_no_merge_request_owns_is_refused() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let mut fixture = Fixture::new()?;
    fixture
        .state
        .notes
        .get_or_insert_with(BTreeMap::new)
        .entry("issues/2".to_string())
        .or_default()
        .push(Note {
            body: "mentioned in merge request !9999".to_string(),
            created_at: LATER.to_string(),
            id: 9,
        });

    // Act
    let error = fixture.fails()?;

    // Assert
    assert!(error.starts_with("events no merge request owns"), "{error}");

    Ok(())
}

#[test]
fn a_run_that_closed_nothing_is_refused() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let mut fixture = Fixture::new()?;
    fixture.state.closings = Some(Vec::new());

    // Act
    let error = fixture.fails()?;

    // Assert
    assert!(error.contains("closed: 0"), "{error}");

    Ok(())
}

#[test]
fn a_case_without_a_cleaned_text_stops_the_document() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let mut fixture = Fixture::new()?;
    fixture.job.standin.remove("skip_one");

    // Act
    let error = fixture.fails()?;

    // Assert
    assert_eq!(error, "No cleaned text for skip_one");

    Ok(())
}

#[test]
fn versions_that_are_not_printed_are_refused() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let fixture = Fixture::new()?;
    fixture.state.save(&fixture.job.states[0])?;

    // Act
    let silent = classify(&host("", r#"{"version":"17.0.1"}"#), &fixture.job);
    let unversioned = classify(&host("glab 1.2.3\n", "{}"), &fixture.job);

    // Assert
    assert_eq!(silent, Err("glab version printed no version".to_string()));
    assert_eq!(unversioned, Err("GitLab answered no version".to_string()));

    Ok(())
}

#[test]
fn a_document_that_cannot_be_written_is_an_error() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let mut fixture = Fixture::new()?;
    fixture.job.out = fixture.directory.path().join("missing").join("gitlab.json");

    // Act
    let error = fixture.fails()?;

    // Assert
    assert_ne!(error.len(), 0);

    Ok(())
}

#[test]
fn a_run_of_some_cases_keeps_the_other_observations_facts_and_versions()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange: the earlier document came from the whole corpus; the new run
    // holds one case and no owner's edit.
    let mut fixture = Fixture::new()?;
    let previous = fixture.run()?;
    let key = format!("mention_user:control:{}", Role::Title.code());
    fixture.snapshot(&key).title_html = "<img src=\"u\">".to_string();
    fixture.state.rich = None;
    fixture.job.corpus = serde_json::from_value(json!({
        "owner": "so--o",
        "repo": "sr--r",
        "cases": [{ "id": "mention_user", "category": "mention", "text": "Hi" }],
    }))?;
    fixture.job.date = "2026-03-04".to_string();
    fixture.job.kept = Some(Kept {
        ids: vec!["mention_user".to_string(), "skip_one".to_string()],
        previous: previous.to_string(),
    });

    // Act
    let observed = fixture.run()?;

    // Assert
    assert_eq!(observed["checked"], "2026-03-04");
    assert_eq!(
        effects(&observed, "mention_user", "control", "mr_title"),
        ["image"]
    );
    assert_eq!(observed["cases"]["skip_one"], previous["cases"]["skip_one"]);
    assert_eq!(observed["facts"], previous["facts"]);
    assert_eq!(observed["versions"], previous["versions"]);

    Ok(())
}
