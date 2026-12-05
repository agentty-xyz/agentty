//! Collection tests over a scripted GitLab: what is sent where, what is saved,
//! and how a run resumes and fails.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;

use serde_json::json;

use crate::forge_text::confine::Repository;
use crate::forge_text::corpus::{Cleaned, Corpus};
use crate::forge_text::gitlab::api::Gitlab;
use crate::forge_text::gitlab::collect::{Job, collect, snapshot};
use crate::forge_text::gitlab::state::State;
use crate::forge_text::host::Output;
use crate::forge_text::scripted_test::{ScriptedHost, failed, ok};
use crate::forge_text::state::Variant;

const RENDERED: &str = r#"{"data":{"project":{"mergeRequest":{
  "titleHtml":"<p>t</p>","descriptionHtml":"<p>d</p>",
  "commits":{"nodes":[{"sha":"commit-sha","titleHtml":"h","descriptionHtml":"m"}]}}}}}"#;

/// What goes wrong in a scripted GitLab.
#[derive(Clone, Copy, PartialEq)]
enum Fault {
    /// A commit has no message.
    CommitWithoutMessage,
    /// The Markdown call fails.
    MarkdownFails,
    /// The merge never shows as merged.
    MergeHidden,
    /// A new merge request has no identifier.
    NoId,
    /// A new merge request has no number.
    NoNumber,
    /// The merge request is not rendered.
    NoRendering,
}

/// A GitLab that accepts everything, numbering merge requests from 11.
struct Forge {
    /// A merge request is a draft aimed at another branch before its merge.
    drafted: bool,
    /// What goes wrong, if anything.
    fault: Option<Fault>,
    /// The merge requests that were merged, and whether each was squashed.
    merged: RefCell<BTreeMap<u64, bool>>,
    /// The last merge request number given.
    next: Cell<u64>,
    /// A merge request is merged by the time it is read the second time.
    merged_meanwhile: bool,
    /// How many times each merge request was read.
    reads: RefCell<BTreeMap<u64, u32>>,
    /// What the pipelines call answers.
    pipelines: &'static str,
    /// The state of a merge request before its merge.
    state: &'static str,
    /// The second target issue is already open.
    target_two_open: bool,
}

impl Forge {
    fn new() -> Self {
        Self {
            drafted: false,
            fault: None,
            merged: RefCell::default(),
            merged_meanwhile: false,
            next: Cell::new(10),
            reads: RefCell::default(),
            pipelines: r#"[{"id":1,"ref":"s-x","sha":"abc","status":"success"}]"#,
            state: "opened",
            target_two_open: false,
        }
    }

    fn broken(fault: Fault) -> Self {
        Self {
            fault: Some(fault),
            ..Self::new()
        }
    }

    fn faulty(&self, fault: Fault) -> bool {
        self.fault == Some(fault)
    }

    fn answer(&self, program: &str, arguments: &[String], input: &str) -> Output {
        if program == "git" {
            return Self::git(arguments);
        }
        let line = arguments.join(" ");
        if line.starts_with("api graphql") {
            return self.graphql();
        }
        if line.contains("POST markdown") {
            return if self.faulty(Fault::MarkdownFails) {
                failed("HTTP 400 bad")
            } else {
                ok(r#"{"html":"<p>m</p>"}"#)
            };
        }
        if line.contains("repository/commits/") {
            return if self.faulty(Fault::CommitWithoutMessage) {
                ok("{}")
            } else {
                ok(r#"{"message":"a message"}"#)
            };
        }
        if line.contains("resource_state_events") {
            return ok(r#"[{"id":5,"state":"closed","created_at":"t","source_commit":"c"}]"#);
        }
        if line.contains("/notes") {
            return ok(
                r#"[{"system":true,"id":1,"body":"mentioned in merge request !2","created_at":"t"}]"#,
            );
        }
        if line.contains("pipelines") {
            return ok(self.pipelines);
        }
        if line.contains("merge_requests") {
            return self.merge_request(&line, input);
        }

        Self::issue(&line, self.target_two_open)
    }

    fn issue(line: &str, target_two_open: bool) -> Output {
        if line.contains("PUT") {
            return ok("{}");
        }
        let open = target_two_open || line.ends_with("issues/1");
        let state = if open { "opened" } else { "closed" };

        ok(&json!({ "state": state }).to_string())
    }

    fn merge_request(&self, line: &str, input: &str) -> Output {
        let number = line
            .rsplit("merge_requests/")
            .next()
            .and_then(|tail| tail.split('/').next())
            .and_then(|digits| digits.split_whitespace().next()?.parse::<u64>().ok());
        if line.contains("POST") {
            self.next.set(self.next.get() + 1);
            let number = self.next.get();
            let mut answer = json!({ "iid": number, "id": 1000 + number, "created_at": "t0" });
            if let Some(object) = answer.as_object_mut() {
                if self.faulty(Fault::NoNumber) {
                    object.remove("iid");
                }
                if self.faulty(Fault::NoId) {
                    object.remove("id");
                }
            }

            return ok(&answer.to_string());
        }
        if line.contains("/merge ") {
            self.merged
                .borrow_mut()
                .extend(number.map(|number| (number, input.contains("\"squash\":true"))));

            return ok("{}");
        }
        if line.ends_with("closes_issues") {
            return ok("[]");
        }
        if line.contains("PUT") {
            return ok("{}");
        }
        let reads = {
            let mut reads = self.reads.borrow_mut();
            let count = reads.entry(number.unwrap_or_default()).or_default();
            *count += 1;
            *count
        };
        if self.merged_meanwhile && reads > 1 {
            return ok(r#"{"state":"merged","merge_commit_sha":"merge-sha"}"#);
        }
        let squashed = number.and_then(|number| self.merged.borrow().get(&number).copied());
        if let (Some(squashed), false) = (squashed, self.faulty(Fault::MergeHidden)) {
            let squash = if squashed {
                r#","squash_commit_sha":"squash-sha""#
            } else {
                ""
            };

            return ok(&format!(
                r#"{{"state":"merged","merge_commit_sha":"merge-sha"{squash}}}"#
            ));
        }
        let title = if self.drafted { "Draft: WIP: t" } else { "t" };
        let target = if self.drafted { "other" } else { "main" };

        ok(&json!({
            "state": self.state, "draft": self.drafted, "title": title,
            "target_branch": target, "description": "d", "labels": ["l"],
        })
        .to_string())
    }

    fn git(arguments: &[String]) -> Output {
        match arguments.get(2..4).map(|pair| pair.join(" ")).as_deref() {
            Some("rev-parse HEAD") => ok("commit-sha\n"),
            Some("rev-parse --show-toplevel") => ok(&format!("{}\n", arguments[1])),
            Some("remote get-url") => ok("git@gitlab.com:me/check.git\n"),
            Some("rev-parse origin/main") => ok("base-sha\n"),
            _ => ok(""),
        }
    }

    fn graphql(&self) -> Output {
        if self.faulty(Fault::NoRendering) {
            return ok(r#"{"data":{"project":{"mergeRequest":null}}}"#);
        }

        ok(RENDERED)
    }
}

struct Fixture {
    job: Job,
    _directory: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let corpus: Corpus = serde_json::from_value(json!({
            "owner": "so--o",
            "repo": "sr--r",
            "cases": [
                { "id": "mention_user", "category": "mention", "text": "Hi  @so--o\n on sr--r" },
                { "id": "skip_one", "category": "skip", "text": "skip-checks: true" },
            ],
        }))?;
        let cleaned: Cleaned = serde_json::from_value(json!({
            "mention_user": { "pr_title": "T1", "pr_body": "B1", "commit_message": "M1" },
            "skip_one": { "pr_title": "T2", "pr_body": null, "commit_message": "M2" },
        }))?;
        let job = Job {
            cleaned,
            clone: directory.path().join("clone"),
            corpus,
            only: Vec::new(),
            repository: Repository::parse_gitlab("me/check")?,
            state: directory.path().join("state.json"),
            suffix: String::new(),
            variants: Variant::ALL.to_vec(),
        };
        std::fs::create_dir(&job.clone)?;

        Ok(Self {
            job,
            _directory: directory,
        })
    }

    fn state(&self) -> Result<State, String> {
        State::load(&self.job.state)
    }
}

fn host(forge: Forge) -> ScriptedHost {
    ScriptedHost::new(Box::new(move |program, arguments, input| {
        forge.answer(program, arguments, input)
    }))
}

#[test]
fn every_case_goes_out_in_three_merge_requests_for_each_variant()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let fixture = Fixture::new()?;
    let host = host(Forge::new());

    // Act
    collect(&host, &fixture.job)?;

    // Assert
    let state = fixture.state()?;
    assert_eq!(state.records.len(), 12);
    assert!(state.records.values().all(|record| record.done));
    let record = &state.records["mention_user:control:B"];
    assert_eq!(record.branch.as_deref(), Some("c-mention-user-control-b"));
    assert_eq!(record.oid, record.base);
    assert!(record.request_id.is_some() && record.opened_at.is_some());
    assert_eq!(
        record.merge.as_ref().map(|merge| merge.sha.as_str()),
        Some("merge-sha")
    );
    assert_eq!(record.post.as_ref().map(Vec::len), Some(2));
    let skip = &state.records["skip_one:cleaned:A"];
    assert_eq!(skip.branch.as_deref(), Some("s-skip-one-cleaned-a"));
    let commit = &state.records["mention_user:cleaned:C"];
    assert_eq!(commit.oid.as_deref(), Some("commit-sha"));
    assert_eq!(commit.post.as_ref().map(Vec::len), Some(1));
    assert_eq!(commit.pre.as_ref().map(|pre| pre.commits.len()), Some(1));
    assert_eq!(state.notes.as_ref().map(BTreeMap::len), Some(3));
    assert_eq!(state.closings.as_ref().map(Vec::len), Some(2));
    assert_eq!(state.pipelines.as_ref().map(Vec::len), Some(1));
    let merges = host.inputs("/merge ");
    assert!(merges.iter().any(|input| input.contains("\"squash\":true")));
    assert!(
        merges
            .iter()
            .any(|input| input.contains("\"squash\":false"))
    );

    Ok(())
}

#[test]
fn the_title_and_description_roles_carry_their_text_and_the_others_a_placeholder()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let fixture = Fixture::new()?;
    let host = host(Forge::new());

    // Act
    collect(&host, &fixture.job)?;

    // Assert
    let created = host.inputs("POST projects/me%2Fcheck/merge_requests ");
    let has = |text: &str| created.iter().any(|input| input.contains(text));
    assert!(has("\"title\":\"T1\""));
    assert!(has("\"description\":\"B1\""));
    assert!(has("Placeholder description."));
    assert!(has("Check of mention_user (cleaned, C)"));

    Ok(())
}

#[test]
fn a_drafted_merge_request_is_undone_before_it_is_merged() -> Result<(), Box<dyn std::error::Error>>
{
    // Arrange
    let mut fixture = Fixture::new()?;
    fixture.job.only = vec!["mention_user".to_string()];
    fixture.job.variants = vec![Variant::Cleaned];
    let host = host(Forge {
        drafted: true,
        target_two_open: true,
        ..Forge::new()
    });

    // Act
    collect(&host, &fixture.job)?;

    // Assert
    let state = fixture.state()?;
    assert!(
        state.records["mention_user:cleaned:A"]
            .pre
            .as_ref()
            .is_some_and(|pre| pre.draft)
    );
    let puts = host.inputs("PUT projects/me%2Fcheck/merge_requests/11");
    assert!(puts.iter().any(|input| input == "{\"title\":\"t\"}"));
    assert!(
        puts.iter()
            .any(|input| input == "{\"target_branch\":\"main\"}")
    );
    assert_eq!(host.lines("PUT projects/me%2Fcheck/issues/2").len(), 0);

    Ok(())
}

#[test]
fn a_target_issue_a_merge_closed_is_reopened_first() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let mut fixture = Fixture::new()?;
    fixture.job.only = vec!["skip_one".to_string()];
    fixture.job.variants = vec![Variant::Control];
    let host = host(Forge::new());

    // Act
    collect(&host, &fixture.job)?;

    // Assert
    let reopened = host.inputs("PUT projects/me%2Fcheck/issues/2");
    assert!(
        reopened
            .iter()
            .any(|input| input == "{\"state_event\":\"reopen\"}")
    );
    assert_eq!(host.lines("PUT projects/me%2Fcheck/issues/1").len(), 0);

    Ok(())
}

#[test]
fn a_merge_request_a_text_closed_is_not_merged() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let mut fixture = Fixture::new()?;
    fixture.job.only = vec!["mention_user".to_string()];
    fixture.job.variants = vec![Variant::Control];
    let host = host(Forge {
        state: "closed",
        ..Forge::new()
    });

    // Act
    collect(&host, &fixture.job)?;

    // Assert
    let state = fixture.state()?;
    assert!(state.records.values().all(|record| record.done));
    assert!(state.records.values().all(|record| record.merge.is_none()));
    assert_eq!(host.lines("/merge ").len(), 0);

    Ok(())
}

#[test]
fn a_merge_request_merged_before_the_run_resumed_is_read_not_merged_again()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let mut fixture = Fixture::new()?;
    fixture.job.only = vec!["mention_user".to_string()];
    fixture.job.variants = vec![Variant::Control];
    let host = host(Forge {
        merged_meanwhile: true,
        ..Forge::new()
    });

    // Act
    collect(&host, &fixture.job)?;

    // Assert
    let state = fixture.state()?;
    assert!(state.records.values().all(|record| record.done));
    assert!(state.records.values().all(|record| record.merge.is_some()));
    assert_eq!(host.lines("/merge ").len(), 0);

    Ok(())
}

#[test]
fn a_merge_that_never_shows_is_an_error_a_later_run_resumes()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let mut fixture = Fixture::new()?;
    fixture.job.only = vec!["mention_user".to_string()];
    fixture.job.variants = vec![Variant::Cleaned];
    let hidden = host(Forge::broken(Fault::MergeHidden));

    // Act
    let error = collect(&hidden, &fixture.job);
    let resumed = host(Forge::new());
    let again = collect(&resumed, &fixture.job);

    // Assert
    assert_eq!(error, Err("the merge is not visible".to_string()));
    assert_eq!(again, Ok(()));
    assert!(fixture.state()?.records.values().all(|record| record.done));
    assert_eq!(
        resumed
            .lines("POST projects/me%2Fcheck/merge_requests ")
            .len(),
        2
    );

    Ok(())
}

#[test]
fn a_finished_record_is_not_sent_again() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let fixture = Fixture::new()?;
    collect(&host(Forge::new()), &fixture.job)?;
    let second = host(Forge::new());

    // Act
    collect(&second, &fixture.job)?;

    // Assert
    assert_eq!(
        second
            .lines("POST projects/me%2Fcheck/merge_requests ")
            .len(),
        0
    );
    assert!(
        second
            .lines("git")
            .iter()
            .all(|line| !line.contains(" push "))
    );

    Ok(())
}

#[test]
fn only_the_selected_cases_are_sent_with_their_suffix() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let mut fixture = Fixture::new()?;
    fixture.job.only = vec!["skip_one".to_string(), "unknown".to_string()];
    fixture.job.suffix = "-r".to_string();
    let host = host(Forge::new());

    // Act
    collect(&host, &fixture.job)?;

    // Assert
    let state = fixture.state()?;
    assert_eq!(state.records.len(), 6);
    assert_eq!(
        state.records["skip_one:cleaned:A"].branch.as_deref(),
        Some("s-skip-one-cleaned-a-r")
    );

    Ok(())
}

#[test]
fn a_branch_that_is_not_plain_is_refused_before_anything_is_sent()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let mut fixture = Fixture::new()?;
    fixture.job.suffix = "-r..x".to_string();
    let host = host(Forge::new());

    // Act
    let result = collect(&host, &fixture.job);

    // Assert
    assert!(result.is_err());
    assert_eq!(host.lines("glab").len(), 0);

    Ok(())
}

#[test]
fn a_case_without_cleaned_text_fails() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let mut fixture = Fixture::new()?;
    fixture.job.cleaned.remove("skip_one");
    let host = host(Forge::new());

    // Act
    let result = collect(&host, &fixture.job);

    // Assert
    assert_eq!(result, Err("No cleaned text for skip_one".to_string()));

    Ok(())
}

#[test]
fn a_clone_that_is_not_the_project_is_refused() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let mut fixture = Fixture::new()?;
    fixture.job.repository = Repository::parse_gitlab("me/other")?;
    let host = host(Forge::new());

    // Act
    let result = collect(&host, &fixture.job);

    // Assert
    assert_eq!(
        result,
        Err("The origin of the clone is not me/other".to_string())
    );

    Ok(())
}

#[test]
fn an_answer_without_the_number_or_identifier_of_a_merge_request_fails()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let mut fixture = Fixture::new()?;
    fixture.job.only = vec!["skip_one".to_string()];
    let without_number = Forge::broken(Fault::NoNumber);
    let without_id = Forge::broken(Fault::NoId);

    // Act
    let missing_number = collect(&host(without_number), &fixture.job);
    let missing_id = collect(&host(without_id), &fixture.job);

    // Assert
    assert_eq!(
        missing_number,
        Err("The new merge request has no number".to_string())
    );
    assert_eq!(
        missing_id,
        Err("The new merge request has no identifier".to_string())
    );

    Ok(())
}

#[test]
fn a_commit_that_cannot_be_read_back_fails() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let mut fixture = Fixture::new()?;
    fixture.job.only = vec!["skip_one".to_string()];
    fixture.job.variants = vec![Variant::Cleaned];
    let silent = Forge::broken(Fault::CommitWithoutMessage);

    // Act
    let result = collect(&host(silent), &fixture.job);

    // Assert
    assert_eq!(result, Err("The commit has no message".to_string()));

    Ok(())
}

#[test]
fn a_markdown_error_stops_the_run() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let mut fixture = Fixture::new()?;
    fixture.job.only = vec!["skip_one".to_string()];
    fixture.job.variants = vec![Variant::Cleaned];
    let broken = Forge::broken(Fault::MarkdownFails);

    // Act
    let result = collect(&host(broken), &fixture.job);

    // Assert
    assert!(result.is_err_and(|error| error.contains("markdown failed")));

    Ok(())
}

#[test]
fn a_merge_request_that_is_not_rendered_fails() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let mut fixture = Fixture::new()?;
    fixture.job.only = vec!["skip_one".to_string()];
    fixture.job.variants = vec![Variant::Cleaned];
    let blind = Forge::broken(Fault::NoRendering);

    // Act
    let result = collect(&host(blind), &fixture.job);

    // Assert
    assert_eq!(result, Err("The merge request is not rendered".to_string()));

    Ok(())
}

#[test]
fn pipelines_that_are_no_list_of_pipelines_fail() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let mut fixture = Fixture::new()?;
    fixture.job.only = vec!["skip_one".to_string()];
    fixture.job.variants = vec![Variant::Cleaned];
    let odd = Forge {
        pipelines: r#"[{"id":"x"}]"#,
        ..Forge::new()
    };

    // Act
    let result = collect(&host(odd), &fixture.job);

    // Assert
    assert!(result.is_err());
    assert!(fixture.state()?.pipelines.is_none());

    Ok(())
}

#[test]
fn a_snapshot_without_commits_or_issues_holds_none() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let repository = Repository::parse_gitlab("me/check")?;
    let host = ScriptedHost::new(Box::new(|_, arguments, _| {
        let line = arguments.join(" ");
        if line.starts_with("api graphql") {
            return ok(
                r#"{"data":{"project":{"mergeRequest":{"titleHtml":"t","descriptionHtml":"d"}}}}"#,
            );
        }
        if line.ends_with("closes_issues") {
            return ok(r#"{"message":"none"}"#);
        }

        ok(r#"{"state":"opened","labels":"none"}"#)
    }));
    let gitlab = Gitlab::new(&host, &repository);

    // Act
    let snapshot = snapshot(&gitlab, 7)?;

    // Assert
    assert_eq!(snapshot.commits.len(), 0);
    assert_eq!(snapshot.closes.len(), 0);
    assert_eq!(snapshot.labels.len(), 0);
    assert!(!snapshot.draft);
    assert_eq!(snapshot.title_html, "t");

    Ok(())
}

#[test]
fn a_snapshot_lists_the_issues_and_labels_the_merge_request_holds()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let repository = Repository::parse_gitlab("me/check")?;
    let host = ScriptedHost::new(Box::new(|_, arguments, _| {
        let line = arguments.join(" ");
        if line.starts_with("api graphql") {
            return ok(RENDERED);
        }
        if line.ends_with("closes_issues") {
            return ok(r#"[{"iid":3},{"title":"no number"}]"#);
        }

        ok(r#"{"state":"opened","labels":["control",7],"draft":true,"title":"t"}"#)
    }));
    let gitlab = Gitlab::new(&host, &repository);

    // Act
    let snapshot = snapshot(&gitlab, 7)?;

    // Assert
    assert_eq!(snapshot.closes, [3]);
    assert_eq!(snapshot.labels, ["control"]);
    assert!(snapshot.draft);
    assert_eq!(snapshot.commits.len(), 1);

    Ok(())
}
