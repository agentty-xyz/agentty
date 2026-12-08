//! Collection tests over a scripted forge: what is sent where, what is saved,
//! and how a run resumes and fails.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::path::Path;
use std::rc::Rc;

use serde_json::json;

use crate::forge_text::collect::{Job, collect};
use crate::forge_text::confine::Repository;
use crate::forge_text::corpus::{Cleaned, Corpus};
use crate::forge_text::host::Output;
use crate::forge_text::scripted_test::{ScriptedHost, failed, ok};
use crate::forge_text::state::{Record, Role, State, Variant};

const PULL: &str = r#"{"data":{"repository":{"pullRequest":{
  "titleHTML":"t","bodyHTML":"b","isDraft":false,
  "closingIssuesReferences":{"nodes":[]},
  "commits":{"nodes":[{"commit":{"oid":"c","messageHeadlineHTML":"h","messageBodyHTML":"m"}}]}}}}}"#;

const COMMIT: &str = r#"{"data":{"repository":{"object":{
  "oid":"m","messageHeadlineHTML":"h","messageBodyHTML":"m"}}}}"#;

/// A forge that accepts everything, numbering pull requests from 10.
struct Forge {
    commit_visible: bool,
    merge_answer: &'static str,
    next: Cell<u64>,
    pull_answer: Option<&'static str>,
    target_two_closed: bool,
}

impl Forge {
    fn new() -> Self {
        Self {
            commit_visible: true,
            merge_answer: r#"{"sha":"merge-sha"}"#,
            next: Cell::new(10),
            pull_answer: None,
            target_two_closed: true,
        }
    }

    fn answer(&self, program: &str, arguments: &[String], input: &str) -> Output {
        if program == "git" {
            return Self::git(arguments);
        }
        let line = arguments.join(" ");
        if line.starts_with("api graphql") {
            return self.graphql(input);
        }
        if line.contains("POST repos/me/check/pulls") {
            self.next.set(self.next.get() + 1);

            return ok(&self.pull_answer.map_or_else(
                || json!({ "number": self.next.get() }).to_string(),
                str::to_string,
            ));
        }
        if line.contains("/merge") {
            return ok(self.merge_answer);
        }
        if line.contains("timeline") {
            return ok(r#"[{"id":5,"event":"closed"}]"#);
        }
        if line.ends_with("issues/2") && line.contains("GET") {
            let state = if self.target_two_closed {
                "closed"
            } else {
                "open"
            };

            return ok(&json!({ "state": state }).to_string());
        }
        if line.contains("issues/1") && line.contains("GET") {
            return ok(r#"{"state":"open"}"#);
        }
        if line.contains("PATCH") {
            return ok("{}");
        }
        if line.contains("actions/runs") {
            return ok(r#"{"workflow_runs":[{"id":1,"head_sha":"abc"}]}"#);
        }

        ok("{}")
    }

    fn git(arguments: &[String]) -> Output {
        match arguments.get(2..4).map(|pair| pair.join(" ")).as_deref() {
            Some("rev-parse HEAD") => ok("commit-sha\n"),
            Some("rev-parse --show-toplevel") => ok(&format!("{}\n", arguments[1])),
            Some("remote get-url") => ok("git@github.com:me/check.git\n"),
            Some("rev-parse origin/main") => ok("base-sha\n"),
            _ => ok(""),
        }
    }

    fn graphql(&self, input: &str) -> Output {
        let body = if input.contains("pullRequest(") {
            PULL
        } else if self.commit_visible {
            COMMIT
        } else {
            r#"{"data":{"repository":{"object":null}}}"#
        };

        Output {
            stderr: String::new(),
            stdout: body.to_string(),
            success: true,
        }
    }
}

struct Fixture {
    directory: tempfile::TempDir,
    job: Job,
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
            repository: Repository::parse("me/check")?,
            state: directory.path().join("state.json"),
            suffix: String::new(),
            variants: Variant::ALL.to_vec(),
        };
        std::fs::create_dir(&job.clone)?;

        Ok(Self { directory, job })
    }

    fn state(&self) -> Result<State, String> {
        State::load(&self.job.state)
    }
}

/// A forge whose answers `rule` replaces where it has one.
fn intercepting(
    forge: Forge,
    rule: impl Fn(&str, &str) -> Option<Output> + 'static,
) -> ScriptedHost {
    ScriptedHost::new(Box::new(move |program, arguments, input| {
        rule(&format!("{program} {}", arguments.join(" ")), input)
            .unwrap_or_else(|| forge.answer(program, arguments, input))
    }))
}

fn host(forge: Forge) -> ScriptedHost {
    ScriptedHost::new(Box::new(move |program, arguments, input| {
        forge.answer(program, arguments, input)
    }))
}

#[test]
fn every_case_goes_out_in_three_pull_requests_for_each_variant()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let fixture = Fixture::new()?;
    let host = host(Forge::new());

    // Act
    collect(&host, &fixture.job)?;

    // Assert
    let state = fixture.state()?;
    assert_eq!(state.prs.len(), 12);
    assert!(state.prs.values().all(|record| record.done));
    let record = &state.prs["mention_user:control:B"];
    assert_eq!(record.branch.as_deref(), Some("c-mention-user-control-b"));
    assert_eq!(record.oid.as_deref(), Some("commit-sha"));
    assert_eq!(
        record.merge.as_ref().map(|merge| merge.sha.as_str()),
        Some("merge-sha")
    );
    assert!(record.pre.is_some() && record.post.is_some());
    assert_eq!(state.timelines.as_ref().map(BTreeMap::len), Some(2));
    assert_eq!(state.runs.as_ref().map(Vec::len), Some(1));

    Ok(())
}

#[test]
fn the_control_sends_the_raw_text_with_real_names_and_a_one_line_title()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let mut fixture = Fixture::new()?;
    fixture.job.only = vec!["mention_user".to_string()];
    fixture.job.variants = vec![Variant::Control];
    let host = host(Forge::new());

    // Act
    collect(&host, &fixture.job)?;

    // Assert
    let pulls = host.inputs("POST repos/me/check/pulls");
    assert_eq!(pulls.len(), 3);
    let title = serde_json::from_str::<serde_json::Value>(&pulls[0])?;
    assert_eq!(title["title"], "Hi @me on mine".replace("mine", "check"));
    assert_eq!(title["head"], "c-mention-user-control-a");
    assert_eq!(title["base"], "main");
    assert_eq!(title["body"], "Placeholder body.");
    let body = serde_json::from_str::<serde_json::Value>(&pulls[1])?;
    assert_eq!(body["title"], "Check of mention_user (control, B)");
    assert_eq!(body["body"], "Hi  @me\n on check");
    assert_eq!(
        host.inputs("commit -q"),
        [
            "Add the case file",
            "Add the case file",
            "Hi  @me\n on check"
        ]
    );

    Ok(())
}

#[test]
fn a_cleaned_case_without_a_text_sends_an_empty_one_and_skip_cases_use_their_own_directory()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let mut fixture = Fixture::new()?;
    fixture.job.only = vec!["skip_one".to_string()];
    fixture.job.variants = vec![Variant::Cleaned];
    let host = host(Forge::new());

    // Act
    collect(&host, &fixture.job)?;

    // Assert
    let body =
        serde_json::from_str::<serde_json::Value>(&host.inputs("POST repos/me/check/pulls")[1])?;
    assert_eq!(body["body"], "");
    assert_eq!(
        std::fs::read_to_string(fixture.job.clone.join("skipcases/c-skip-one-cleaned-b.txt"))?,
        "skip_one:cleaned:B\n"
    );
    assert!(!Path::new(&fixture.job.clone.join("cases")).exists());

    Ok(())
}

#[test]
fn git_gets_one_argument_per_value_and_the_target_issues_are_reopened()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let mut fixture = Fixture::new()?;
    fixture.job.only = vec!["mention_user".to_string()];
    fixture.job.variants = vec![Variant::Cleaned];
    fixture.job.suffix = "-r2".to_string();
    let host = host(Forge::new());

    // Act
    collect(&host, &fixture.job)?;

    // Assert
    let clone = fixture.job.clone.to_string_lossy().into_owned();
    let checkout = host.arguments("checkout");
    assert_eq!(
        checkout[0],
        [
            "-C".to_string(),
            clone.clone(),
            "checkout".to_string(),
            "-q".to_string(),
            "-B".to_string(),
            "c-mention-user-cleaned-a-r2".to_string(),
            "base-sha".to_string(),
        ]
    );
    assert_eq!(
        host.lines("checkout"),
        [format!("git -C {clone} checkout -q -B c-mention-user-cleaned-a-r2 base-sha"); 1]
            .into_iter()
            .chain([format!(
                "git -C {clone} checkout -q -B c-mention-user-cleaned-b-r2 base-sha"
            )])
            .chain([format!(
                "git -C {clone} checkout -q -B c-mention-user-cleaned-c-r2 base-sha"
            )])
            .collect::<Vec<_>>()
    );
    assert_eq!(
        host.lines("push")[0],
        format!(
            "git -C {clone} push -q origin \
             c-mention-user-cleaned-a-r2:refs/heads/c-mention-user-cleaned-a-r2"
        )
    );
    assert_eq!(host.lines("PATCH repos/me/check/issues/2").len(), 3);
    assert_eq!(
        host.lines("PATCH repos/me/check/issues/1"),
        Vec::<String>::new()
    );
    assert_eq!(host.lines("PUT repos/me/check/pulls/11/merge").len(), 1);
    assert!(host.inputs("/merge")[0].contains("\"squash\""));
    assert!(host.inputs("/merge")[2].contains("\"rebase\""));

    Ok(())
}

#[test]
fn a_run_resumes_after_the_step_it_saved() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let mut fixture = Fixture::new()?;
    fixture.job.only = vec!["mention_user".to_string()];
    fixture.job.variants = vec![Variant::Cleaned];
    let mut state = State::default();
    let mut done = Record::new("mention_user", "cleaned", Role::Title);
    done.done = true;
    state.prs.insert("mention_user:cleaned:A".to_string(), done);
    let mut partial = Record::new("mention_user", "cleaned", Role::Body);
    partial.oid = Some("old".to_string());
    partial.branch = Some("c-mention-user-cleaned-b".to_string());
    partial.number = Some(3);
    state
        .prs
        .insert("mention_user:cleaned:B".to_string(), partial);
    state.save(&fixture.job.state)?;
    let host = host(Forge::new());

    // Act
    collect(&host, &fixture.job)?;

    // Assert
    assert_eq!(host.lines("checkout").len(), 1);
    assert_eq!(host.lines("POST repos/me/check/pulls").len(), 1);
    assert_eq!(host.lines("PUT repos/me/check/pulls/3/merge").len(), 1);
    let saved = fixture.state()?;
    assert_eq!(
        saved.prs["mention_user:cleaned:B"].oid.as_deref(),
        Some("old")
    );
    assert!(saved.prs["mention_user:cleaned:B"].done);
    assert!(saved.prs["mention_user:cleaned:C"].done);

    Ok(())
}

#[test]
fn a_run_that_stopped_before_its_last_save_finishes_without_repeating_a_step()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let mut fixture = Fixture::new()?;
    fixture.job.only = vec!["mention_user".to_string()];
    fixture.job.variants = vec![Variant::Cleaned];
    collect(&host(Forge::new()), &fixture.job)?;
    let mut state = fixture.state()?;
    if let Some(record) = state.prs.get_mut("mention_user:cleaned:B") {
        record.done = false;
    }
    state.save(&fixture.job.state)?;
    let again = host(Forge::new());

    // Act
    collect(&again, &fixture.job)?;

    // Assert
    assert_eq!(again.lines("checkout"), Vec::<String>::new());
    assert_eq!(
        again.lines("POST repos/me/check/pulls"),
        Vec::<String>::new()
    );
    assert_eq!(again.lines("/merge"), Vec::<String>::new());
    assert!(fixture.state()?.prs["mention_user:cleaned:B"].done);

    Ok(())
}

#[test]
fn a_push_is_repeated_with_growing_waits_and_gives_up() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let mut fixture = Fixture::new()?;
    fixture.job.only = vec!["mention_user".to_string()];
    let forge = Forge::new();
    let failures = Rc::new(Cell::new(0));
    let counted = Rc::clone(&failures);
    let host = ScriptedHost::new(Box::new(move |program, arguments, input| {
        let pushing = arguments.iter().any(|argument| argument == "push");
        if pushing && counted.get() < 2 {
            counted.set(counted.get() + 1);

            return failed("remote: nope");
        }

        forge.answer(program, arguments, input)
    }));

    // Act
    collect(&host, &fixture.job)?;

    // Assert
    assert_eq!(&host.sleeps()[..2], [5, 10]);

    Ok(())
}

#[test]
fn a_push_that_keeps_failing_is_an_error() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let fixture = Fixture::new()?;
    let host = intercepting(Forge::new(), |line, _| {
        line.contains(" push ").then(|| failed("remote: nope"))
    });

    // Act
    let result = collect(&host, &fixture.job);

    // Assert
    assert_eq!(result, Err("push kept failing: remote: nope".to_string()));
    assert_eq!(host.sleeps(), [5, 10, 15, 20, 25]);

    Ok(())
}

#[test]
fn a_failing_git_command_is_an_error_naming_it() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let fixture = Fixture::new()?;
    let host = ScriptedHost::new(Box::new(|_, _, _| failed("fatal: not a repository")));

    // Act
    let result = collect(&host, &fixture.job);

    // Assert
    assert_eq!(
        result,
        Err("git rev-parse failed: fatal: not a repository".to_string())
    );

    Ok(())
}

#[test]
fn a_case_without_cleaned_text_stops_the_run() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let mut fixture = Fixture::new()?;
    fixture.job.cleaned.remove("mention_user");
    let host = host(Forge::new());

    // Act
    let result = collect(&host, &fixture.job);

    // Assert
    assert_eq!(result, Err("No cleaned text for mention_user".to_string()));

    Ok(())
}

#[test]
fn a_suffix_or_case_id_that_would_escape_is_rejected_before_anything_runs()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let mut fixture = Fixture::new()?;
    let host = host(Forge::new());
    let mut results = Vec::new();

    // Act
    for suffix in ["/../x", "-x.lock", "x."] {
        fixture.job.suffix = suffix.to_string();
        results.push(collect(&host, &fixture.job));
    }
    fixture.job.suffix = String::new();
    fixture.job.corpus.cases[1].id = "../up".to_string();
    results.push(collect(&host, &fixture.job));

    // Assert
    assert!(results.iter().all(Result::is_err), "{results:?}");
    assert_eq!(host.lines(""), Vec::<String>::new());

    Ok(())
}

#[test]
fn a_pull_request_without_a_number_stops_the_run() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let fixture = Fixture::new()?;
    let mut forge = Forge::new();
    forge.pull_answer = Some("{}");
    let host = host(forge);

    // Act
    let result = collect(&host, &fixture.job);

    // Assert
    assert_eq!(
        result,
        Err("The new pull request has no number".to_string())
    );

    Ok(())
}

#[test]
fn a_merge_answer_without_a_commit_stops_the_run() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let fixture = Fixture::new()?;
    let mut forge = Forge::new();
    forge.merge_answer = "{}";
    let host = host(forge);

    // Act
    let result = collect(&host, &fixture.job);

    // Assert
    assert!(result.is_err());

    Ok(())
}

#[test]
fn a_merge_commit_that_never_shows_up_is_an_error_after_its_waits()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let fixture = Fixture::new()?;
    let mut forge = Forge::new();
    forge.commit_visible = false;
    let host = host(forge);

    // Act
    let result = collect(&host, &fixture.job);

    // Assert
    assert_eq!(result, Err("the merge commit is not visible".to_string()));
    assert!(host.sleeps().ends_with(&[5, 10, 15, 20, 25, 30]));

    Ok(())
}

#[test]
fn an_unreadable_snapshot_stops_the_run() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let fixture = Fixture::new()?;
    let host = intercepting(Forge::new(), |line, input| {
        (line.contains("api graphql") && input.contains("pullRequest("))
            .then(|| ok("{\"data\":{}}"))
    });

    // Act
    let result = collect(&host, &fixture.job);

    // Assert
    assert!(
        result
            .as_ref()
            .err()
            .is_some_and(|message| message.contains("invalid type: null")),
        "{result:?}"
    );

    Ok(())
}

#[test]
fn a_state_that_cannot_be_saved_stops_the_run() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let mut fixture = Fixture::new()?;
    fixture.job.state = fixture.directory.path().join("missing/state.json");
    let host = host(Forge::new());

    // Act
    let result = collect(&host, &fixture.job);

    // Assert
    assert!(result.is_err());

    Ok(())
}

#[test]
fn a_timeline_that_is_not_a_list_stops_the_final_step() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let mut fixture = Fixture::new()?;
    fixture.job.only = vec!["none".to_string()];
    let host = intercepting(Forge::new(), |line, _| {
        line.contains("timeline").then(|| ok("{}"))
    });

    // Act
    let result = collect(&host, &fixture.job);

    // Assert
    assert_eq!(
        result,
        Err(
            "repos/me/check/issues/1/timeline?per_page=100&page=1 did not return a list"
                .to_string()
        )
    );
    assert_eq!(host.sleeps(), [40]);

    Ok(())
}

#[test]
fn a_clone_that_is_not_the_throwaway_repository_is_refused_before_anything_is_pushed()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let fixture = Fixture::new()?;
    let elsewhere = intercepting(Forge::new(), |line, _| {
        line.contains("--show-toplevel").then(|| ok("/\n"))
    });
    let other = intercepting(Forge::new(), |line, _| {
        line.contains("get-url")
            .then(|| ok("https://github.com/someone/else\n"))
    });
    let longer = intercepting(Forge::new(), |line, _| {
        line.contains("get-url")
            .then(|| ok("https://github.com/x-me/check\n"))
    });

    // Assert
    assert!(
        collect(&elsewhere, &fixture.job)
            .err()
            .is_some_and(|message| message.ends_with("is not a repository of its own"))
    );
    assert_eq!(
        collect(&other, &fixture.job),
        Err("The origin of the clone is not me/check".to_string())
    );
    assert!(collect(&longer, &fixture.job).is_err());
    assert_eq!(other.lines("checkout"), Vec::<String>::new());

    Ok(())
}

#[test]
fn a_vanished_clone_is_refused() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let fixture = Fixture::new()?;
    std::fs::remove_dir(&fixture.job.clone)?;

    // Act
    let result = collect(&host(Forge::new()), &fixture.job);

    // Assert
    assert!(result.is_err());

    Ok(())
}

#[test]
fn an_empty_only_entry_selects_every_case_and_a_named_one_only_itself()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let mut fixture = Fixture::new()?;
    fixture.job.variants = vec![Variant::Cleaned];
    fixture.job.only = vec![String::new()];
    let everything = host(Forge::new());

    // Act
    collect(&everything, &fixture.job)?;

    // Assert
    assert_eq!(everything.lines("POST repos/me/check/pulls").len(), 6);

    Ok(())
}

#[test]
fn the_control_title_splits_on_the_separators_python_splits_on()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let mut fixture = Fixture::new()?;
    fixture.job.corpus.cases[0].text = "a\u{1c}b\u{1f} c".to_string();
    fixture.job.only = vec!["mention_user".to_string()];
    fixture.job.variants = vec![Variant::Control];
    let host = host(Forge::new());

    // Act
    collect(&host, &fixture.job)?;

    // Assert
    let title =
        serde_json::from_str::<serde_json::Value>(&host.inputs("POST repos/me/check/pulls")[0])?;
    assert_eq!(title["title"], "a b c");

    Ok(())
}

#[test]
fn a_merge_commit_that_answers_with_an_empty_object_is_not_yet_visible()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let fixture = Fixture::new()?;
    let host = intercepting(Forge::new(), |line, input| {
        (line.contains("api graphql") && !input.contains("pullRequest("))
            .then(|| ok(r#"{"data":{"repository":{"object":{}}}}"#))
    });

    // Act
    let result = collect(&host, &fixture.job);

    // Assert
    assert_eq!(result, Err("the merge commit is not visible".to_string()));

    Ok(())
}
