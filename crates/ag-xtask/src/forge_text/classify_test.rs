//! Classification tests: a complete fixture run, and every way it can be
//! refused.

use std::collections::BTreeMap;

use serde_json::{Value, json};
use tempfile::TempDir;

use crate::forge_text::classify::{Job, classify};
use crate::forge_text::confine::Repository;
use crate::forge_text::corpus::{Cleaned, Corpus};
use crate::forge_text::observation::Kept;
use crate::forge_text::scripted_test::{ScriptedHost, failed, ok};
use crate::forge_text::state::{Record, Role, Sent, State, Variant, WorkflowRun};

const CASES: [(&str, &str); 3] = [("m", "mention"), ("c", "closing"), ("s", "skip")];

fn corpus() -> Result<Corpus, serde_json::Error> {
    let cases: Vec<Value> = CASES
        .iter()
        .map(|(id, category)| json!({ "id": id, "category": category, "text": "x so--o", "needle": "n" }))
        .collect();

    serde_json::from_value(json!({ "owner": "so--o", "repo": "sr--r", "cases": cases }))
}

fn standin() -> Cleaned {
    CASES
        .iter()
        .map(|(id, _)| {
            let sent = Sent::from([
                ("pr_title".to_string(), Some(format!("t-{id}"))),
                ("pr_body".to_string(), Some(format!("b-{id} so--o"))),
                ("commit_message".to_string(), None),
            ]);

            (id.to_string(), sent)
        })
        .collect()
}

fn number(id: &str, variant: Variant, role: Role) -> u64 {
    let case = CASES
        .iter()
        .position(|(name, _)| *name == id)
        .unwrap_or_default();
    let kind = Variant::ALL
        .iter()
        .position(|known| *known == variant)
        .unwrap_or_default();
    let letter = Role::ALL
        .iter()
        .position(|known| *known == role)
        .unwrap_or_default();

    (case * 6 + kind * 3 + letter + 1) as u64
}

fn record(id: &str, variant: Variant, role: Role) -> Result<Record, serde_json::Error> {
    let number = number(id, variant, role);
    let mut record = Record::new(id, variant.name(), role);
    record.done = true;
    record.number = Some(number);
    record.oid = Some(format!("oid{number}"));
    record.merge = Some(serde_json::from_value(
        json!({ "sha": format!("sha{number}") }),
    )?);
    record.pre = Some(serde_json::from_value(json!({
        "titleHTML": "n", "bodyHTML": "n",
        "closingIssuesReferences": { "nodes": [] },
        "commits": { "nodes": [{ "commit": { "messageHeadlineHTML": "n", "messageBodyHTML": "" } }] },
    }))?);
    record.post = Some(serde_json::from_value(json!({
        "messageHeadlineHTML": "n", "messageBodyHTML": "n",
    }))?);
    if variant == Variant::Cleaned {
        let mut sent = standin()[id].clone();
        sent.insert("pr_body".to_string(), Some(format!("b-{id} me")));
        record.sent = Some(sent);
    }

    Ok(record)
}

fn time(number: u64) -> String {
    format!("2026-01-01T00:00:{number:02}Z")
}

fn key(record: &Record) -> String {
    format!("{}:{}:{}", record.id, record.variant, record.role)
}

/// A finished run: 18 pull requests, the events that three of them caused, and
/// the workflow runs of the commits that must have run.
fn state() -> Result<State, serde_json::Error> {
    let mut state = State::default();
    for (id, _) in CASES {
        for variant in Variant::ALL {
            for role in Role::ALL {
                let record = record(id, variant, role)?;
                state.prs.insert(key(&record), record);
            }
        }
    }
    let at = |id, variant, role| number(id, variant, role);
    let timeline = vec![
        json!({ "id": 1, "event": "cross-referenced", "created_at": time(30),
                "source": { "issue": { "number": at("m", Variant::Control, Role::Title) } } }),
        json!({ "id": 2, "event": "referenced", "created_at": time(31),
                "commit_id": format!("oid{}", at("m", Variant::Control, Role::Commit)) }),
        json!({ "id": 3, "event": "closed", "created_at": time(32),
                "commit_id": format!("oid{}", at("c", Variant::Control, Role::Commit)) }),
        json!({ "id": 4, "event": "closed", "created_at": time(33) }),
    ];
    state.timelines = Some(BTreeMap::from([
        ("1".to_string(), timeline),
        ("2".to_string(), Vec::new()),
    ]));
    let mut runs = Vec::new();
    for variant in Variant::ALL {
        for role in [Role::Title, Role::Body] {
            runs.push(format!("oid{}", at("s", variant, role)));
        }
    }
    runs.push(format!("sha{}", at("s", Variant::Cleaned, Role::Title)));
    state.runs = Some(
        runs.into_iter()
            .enumerate()
            .map(|(index, head_sha)| WorkflowRun {
                head_sha,
                id: index as u64,
            })
            .collect(),
    );

    Ok(state)
}

fn pulls() -> String {
    let all: Vec<Value> = (1..=18)
        .map(|number| json!({ "number": number, "merged_at": time(number) }))
        .chain([json!({ "number": 99, "merged_at": null })])
        .collect();

    Value::Array(all).to_string()
}

struct Fixture {
    directory: TempDir,
    job: Job,
}

impl Fixture {
    fn new(states: &[State]) -> Result<Self, Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let mut paths = Vec::new();
        for (index, state) in states.iter().enumerate() {
            let path = directory.path().join(format!("state-{index}.json"));
            state.save(&path)?;
            paths.push(path);
        }
        let job = Job {
            corpus: corpus()?,
            date: "2026-01-02".to_string(),
            out: directory.path().join("github.json"),
            repository: Repository::parse("me/check")?,
            standin: standin(),
            states: paths,
            kept: None,
        };

        Ok(Self { directory, job })
    }

    fn observed(&self) -> Result<Value, Box<dyn std::error::Error>> {
        Ok(serde_json::from_str(&std::fs::read_to_string(
            &self.job.out,
        )?)?)
    }
}

fn host() -> ScriptedHost {
    ScriptedHost::new(Box::new(|_, arguments, _| {
        if arguments
            .iter()
            .any(|argument| argument.contains("pulls?state=closed"))
        {
            return ok(&pulls());
        }

        failed("unexpected call")
    }))
}

fn mutate(change: impl FnOnce(&mut State)) -> Result<State, serde_json::Error> {
    let mut state = state()?;
    change(&mut state);

    Ok(state)
}

#[test]
fn a_finished_run_is_written_as_observations() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let mention = key(&record("m", Variant::Control, Role::Title)?);
    let body = key(&record("c", Variant::Control, Role::Body)?);
    let commit = key(&record("m", Variant::Control, Role::Commit)?);
    let state = mutate(|state| {
        let record = state.prs.get_mut(&mention);
        if let Some(pre) = record.and_then(|record| record.pre.as_mut()) {
            pre.title_html = "<a class=\"user-mention\" href=\"/u\">@u</a> n".to_string();
        }
        let record = state.prs.get_mut(&body);
        if let Some(pre) = record.and_then(|record| record.pre.as_mut()) {
            pre.draft = true;
            pre.closing = serde_json::from_value(json!({ "nodes": [{ "number": 1 }] }))
                .ok()
                .unwrap_or_else(|| pre.closing.clone());
        }
        let record = state.prs.get_mut(&commit);
        if let Some(post) = record.and_then(|record| record.post.as_mut()) {
            post.headline_html = "<b>x</b>".to_string();
        }
    })?;
    let fixture = Fixture::new(&[state])?;

    // Act
    classify(&host(), &fixture.job)?;

    // Assert
    let observed = fixture.observed()?;
    assert_eq!(observed["checked"], "2026-01-02");
    let cases = &observed["cases"];
    assert_eq!(cases["m"]["input"], "x so--o");
    assert_eq!(
        cases["m"]["control"]["pr_title"],
        json!(["issue_reference", "mention"])
    );
    assert_eq!(
        cases["m"]["control"]["commit_message"],
        json!(["html_element", "issue_reference"])
    );
    assert_eq!(
        cases["c"]["control"]["pr_body"],
        json!(["closes_issue", "draft"])
    );
    assert_eq!(
        cases["c"]["control"]["squash_message"],
        json!(["closes_issue"])
    );
    assert_eq!(
        cases["c"]["control"]["commit_message"],
        json!(["closes_issue"])
    );
    assert_eq!(
        cases["s"]["control"]["squash_subject"],
        json!(["checks_skipped"])
    );
    assert_eq!(
        cases["s"]["control"]["commit_message"],
        json!(["checks_skipped"])
    );
    assert_eq!(cases["s"]["cleaned"]["squash_subject"], json!([]));
    assert_eq!(
        cases["s"]["cleaned"]["commit_message"],
        json!(["checks_skipped"])
    );
    assert_eq!(cases["m"]["cleaned"]["pr_title"], json!([]));

    Ok(())
}

#[test]
fn a_later_state_replaces_a_case_and_events_of_the_replaced_run_are_still_accounted_for()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let target = key(&record("m", Variant::Control, Role::Title)?);
    let mut replacement = state()?;
    replacement.prs.retain(|name, _| *name == target);
    if let Some(record) = replacement.prs.get_mut(&target) {
        record.number = Some(70);
        record.oid = Some("oid70".to_string());
    }
    let mut earlier = state()?;
    if let Some(timelines) = earlier.timelines.as_mut() {
        timelines.entry("2".to_string()).or_default().push(json!({
            "id": 9, "event": "cross-referenced", "created_at": time(40),
            "source": { "issue": { "number": number("m", Variant::Cleaned, Role::Title) } }
        }));
    }
    replacement.timelines = Some(BTreeMap::new());
    replacement.runs = Some(Vec::new());
    let fixture = Fixture::new(&[earlier, replacement])?;
    let host = ScriptedHost::new(Box::new(|_, _, _| {
        let all: Vec<Value> = (1..=18)
            .map(|number| json!({ "number": number, "merged_at": time(number) }))
            .chain([json!({ "number": 70, "merged_at": time(50) })])
            .collect();

        ok(&Value::Array(all).to_string())
    }));

    // Act
    classify(&host, &fixture.job)?;

    // Assert
    assert_eq!(
        fixture.observed()?["cases"]["m"]["control"]["pr_title"],
        json!([])
    );
    assert_eq!(
        fixture.observed()?["cases"]["m"]["cleaned"]["pr_title"],
        json!(["issue_reference"])
    );

    Ok(())
}

#[test]
fn nothing_is_written_when_a_pull_request_is_missing_or_unknown()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let missing = key(&record("m", Variant::Control, Role::Title)?);
    let without = mutate(|state| {
        state.prs.remove(&missing);
    })?;
    let with_unknown = mutate(|state| {
        let mut extra = Record::new("m", "control", Role::Title);
        extra.role = "D".to_string();
        state.prs.insert("m:control:D".to_string(), extra);
    })?;
    let gone = mutate(|state| {
        state.prs.insert(
            "gone:control:A".to_string(),
            Record::new("gone", "control", Role::Title),
        );
    })?;

    // Act
    let results = [without, with_unknown].map(|state| {
        let fixture = Fixture::new(&[state]).map_err(|error| error.to_string())?;
        let result = classify(&host(), &fixture.job);

        Ok::<_, String>((result, fixture.job.out.exists()))
    });
    let ignored = Fixture::new(&[gone])?;

    // Assert
    assert_eq!(
        results[0]
            .as_ref()
            .map(|(result, written)| (result.clone(), *written)),
        Ok((Err("1 pull requests missing, 0 unknown".to_string()), false))
    );
    assert_eq!(
        results[1]
            .as_ref()
            .map(|(result, written)| (result.clone(), *written)),
        Ok((
            Err(
                "0 pull requests missing, 1 unknown\nm:control:D is unfinished or has no snapshot"
                    .to_string()
            ),
            false
        ))
    );
    classify(&host(), &ignored.job)?;

    Ok(())
}

#[test]
fn unfinished_records_and_texts_that_differ_are_listed() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let unfinished = key(&record("m", Variant::Control, Role::Title)?);
    let resent = key(&record("c", Variant::Cleaned, Role::Body)?);
    let unsent = key(&record("s", Variant::Cleaned, Role::Body)?);
    let state = mutate(|state| {
        if let Some(record) = state.prs.get_mut(&unfinished) {
            record.pre = None;
        }
        if let Some(record) = state.prs.get_mut(&resent) {
            record.sent = Some(Sent::from([(
                "pr_body".to_string(),
                Some("changed".to_string()),
            )]));
        }
        if let Some(record) = state.prs.get_mut(&unsent) {
            record.sent = None;
        }
    })?;
    let fixture = Fixture::new(&[state])?;

    // Act
    let message = classify(&host(), &fixture.job).err().unwrap_or_default();

    // Assert
    assert_eq!(
        message.lines().collect::<Vec<_>>(),
        [
            "c:cleaned:B was sent text other than the stand-in file holds",
            "m:control:A is unfinished or has no snapshot",
            "s:cleaned:B was sent text other than the stand-in file holds",
        ]
    );

    Ok(())
}

#[test]
fn at_most_twenty_problems_are_listed() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let state = mutate(|state| {
        for record in state.prs.values_mut() {
            record.done = false;
        }
    })?;
    let fixture = Fixture::new(&[state])?;

    // Act
    let message = classify(&host(), &fixture.job).err().unwrap_or_default();

    // Assert
    assert_eq!(message.lines().count(), 18);
    let many = mutate(|state| {
        for index in 0..30 {
            let mut extra = Record::new("m", "control", Role::Title);
            extra.role = index.to_string();
            state.prs.insert(format!("m:control:{index}"), extra);
        }
    })?;
    let fixture = Fixture::new(&[many])?;
    let message = classify(&host(), &fixture.job).err().unwrap_or_default();
    assert_eq!(message.lines().count(), 20);

    Ok(())
}

#[test]
fn a_workflow_that_did_not_run_for_a_must_run_commit_is_an_error()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let fixture = Fixture::new(&[mutate(|state| state.runs = Some(Vec::new()))?])?;

    // Act
    let result = classify(&host(), &fixture.job);

    // Assert
    assert_eq!(
        result,
        Err(
            "the workflow did not run for a commit it must run for; wait and collect again"
                .to_string()
        )
    );

    Ok(())
}

#[test]
fn a_target_issue_closed_when_a_closing_case_merged_is_an_error()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let state = mutate(|state| {
        if let Some(timelines) = state.timelines.as_mut() {
            timelines
                .entry("2".to_string())
                .or_default()
                .push(json!({ "id": 8, "event": "closed", "created_at": time(1) }));
        }
    })?;
    let fixture = Fixture::new(&[state])?;

    // Act
    let result = classify(&host(), &fixture.job);

    // Assert
    assert_eq!(
        result,
        Err("target issue 2 was closed when c merged; send it again".to_string())
    );

    Ok(())
}

#[test]
fn events_no_pull_request_owns_stop_the_run() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let state = mutate(|state| {
        if let Some(timelines) = state.timelines.as_mut() {
            timelines.entry("2".to_string()).or_default().push(json!({
                "id": 8, "event": "referenced", "created_at": time(40), "commit_id": "abcdef0123"
            }));
        }
    })?;
    let fixture = Fixture::new(&[state])?;

    // Act
    let message = classify(&host(), &fixture.job).err().unwrap_or_default();

    // Assert
    assert!(
        message.contains("[(\"referenced\", \"abcdef0\")]"),
        "{message}"
    );

    Ok(())
}

#[test]
fn a_pull_request_that_never_merged_stops_the_run() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let fixture = Fixture::new(&[state()?])?;
    let host = ScriptedHost::new(Box::new(|_, _, _| ok("[]")));

    // Act
    let result = classify(&host, &fixture.job);

    // Assert
    assert_eq!(result, Err("pull request 7 did not merge".to_string()));

    Ok(())
}

#[test]
fn an_unfinished_collection_a_failing_listing_and_an_unwritable_output_are_errors()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let unfinished = Fixture::new(&[mutate(|state| state.timelines = None)?])?;
    let finished = Fixture::new(&[state()?])?;
    let mut unwritable = Fixture::new(&[state()?])?;
    unwritable.job.out = unwritable.directory.path().join("missing/github.json");

    // Assert
    assert_eq!(
        classify(&host(), &unfinished.job),
        Err(
            "no state file holds the timelines and workflow runs: a run did not finish".to_string()
        )
    );
    assert_eq!(
        classify(
            &ScriptedHost::new(Box::new(|_, _, _| failed("down"))),
            &finished.job
        ),
        Err("GET pulls?state=closed&per_page=100&page=1 failed: down".to_string())
    );
    assert!(classify(&host(), &unwritable.job).is_err());
    assert!(!unwritable.job.out.exists());

    Ok(())
}

#[test]
fn a_run_of_some_cases_keeps_the_other_observations_and_accounts_for_no_timeline()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange: the earlier document came from the whole corpus; the new run
    // holds the pull requests of one case, and the events of the target issues
    // that it cannot attribute.
    let whole = Fixture::new(&[state()?])?;
    classify(&host(), &whole.job)?;
    let previous = std::fs::read_to_string(&whole.job.out)?;
    let mention = key(&record("m", Variant::Control, Role::Title)?);
    let mut partial = state()?;
    if let Some(pre) = partial
        .prs
        .get_mut(&mention)
        .and_then(|record| record.pre.as_mut())
    {
        pre.title_html = "<img src=\"u\">".to_string();
    }
    let mut fixture = Fixture::new(&[partial])?;
    fixture.job.corpus = serde_json::from_value(json!({
        "owner": "so--o", "repo": "sr--r",
        "cases": [{ "id": "m", "category": "mention", "text": "x so--o", "needle": "n" }],
    }))?;
    fixture.job.date = "2026-03-04".to_string();
    fixture.job.kept = Some(Kept {
        ids: CASES.iter().map(|(id, _)| id.to_string()).collect(),
        previous,
    });

    // Act
    classify(&host(), &fixture.job)?;

    // Assert
    let observed = fixture.observed()?;
    let earlier: Value = serde_json::from_str(&std::fs::read_to_string(&whole.job.out)?)?;
    assert_eq!(observed["checked"], "2026-03-04");
    assert_eq!(
        observed["cases"]["m"]["control"]["pr_title"],
        json!(["hidden_text", "image"])
    );
    assert_eq!(observed["cases"]["c"], earlier["cases"]["c"]);
    assert_eq!(observed["cases"]["s"], earlier["cases"]["s"]);

    Ok(())
}
