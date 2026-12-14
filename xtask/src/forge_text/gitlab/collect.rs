//! Sends the corpus through a private throwaway GitLab project and saves what
//! GitLab rendered and did.
//!
//! Each case goes out twice, cleaned and raw as the control, and each time in
//! three merge requests so that an effect names the channel that caused it:
//! the text is the title of one, the description of another, and the message
//! of a commit pushed to the third. Every other field of a merge request is a
//! placeholder. Before each merge the two target issues are reopened, so a
//! closing shows. Progress is saved after every step, and a run resumes where
//! it stopped.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde_json::{Value, json};
use tracing::info;

use crate::forge_text::checkout::Checkout;
use crate::forge_text::collect::variant_texts;
use crate::forge_text::confine::{self, Repository};
use crate::forge_text::corpus::{Case, Cleaned, Corpus};
use crate::forge_text::gitlab::api::Gitlab;
use crate::forge_text::gitlab::state::{
    Closing, CommitHtml, Merge, Message, Note, Opened, Pipeline, Record, Snapshot, State,
};
use crate::forge_text::host::Host;
use crate::forge_text::state::{Role, Sent, Variant};
use crate::validation::error_text;

/// The target issues the cases refer to and close.
const TARGET_ISSUES: [&str; 2] = ["1", "2"];

/// The merge request the cases refer to with a `!`.
const TARGET_MERGE_REQUEST: &str = "1";

/// Attempts to read a merge commit back.
const ATTEMPTS: u64 = 6;

/// Seconds to let GitLab process a push or a new merge request.
const PROCESS_SECONDS: u64 = 6;

/// Seconds to let the last merge settle before the notes are read.
const SETTLE_SECONDS: u64 = 40;

/// Prefixes that make GitLab take a merge request for a draft.
const DRAFT_MARKERS: [&str; 6] = ["[draft]", "(draft)", "draft:", "[wip]", "(wip)", "wip:"];

/// The message of the commit that starts every branch.
const BASE_MESSAGE: &str = "Add the case file";

/// What one `collect` run sends and where it keeps its files.
pub(in crate::forge_text) struct Job {
    /// What the cleaners made of each case, with the real names.
    pub(in crate::forge_text) cleaned: Cleaned,
    /// A clone of the throwaway project whose `origin` is it.
    pub(in crate::forge_text) clone: PathBuf,
    /// The corpus.
    pub(in crate::forge_text) corpus: Corpus,
    /// The cases to send; all of them when empty.
    pub(in crate::forge_text) only: Vec<String>,
    /// The throwaway project.
    pub(in crate::forge_text) repository: Repository,
    /// The state file of this run.
    pub(in crate::forge_text) state: PathBuf,
    /// Added to branch names, to send a case again.
    pub(in crate::forge_text) suffix: String,
    /// The variants to send.
    pub(in crate::forge_text) variants: Vec<Variant>,
}

impl Job {
    fn selects(&self, id: &str) -> bool {
        self.only.iter().all(String::is_empty) || self.only.iter().any(|only| only == id)
    }
}

/// Sends the selected cases, then reads the target issues' notes and the
/// pipelines.
///
/// # Errors
/// Returns an error when a step keeps failing; a later run resumes there.
pub(in crate::forge_text) fn collect(host: &dyn Host, job: &Job) -> Result<(), String> {
    for case in job.corpus.cases.iter().filter(|case| job.selects(&case.id)) {
        for variant in &job.variants {
            for role in Role::ALL {
                confine::branch(&branch_name(case, *variant, role, &job.suffix))?;
            }
        }
    }
    let mut sender = Sender::start(host, job)?;
    for case in job.corpus.cases.iter().filter(|case| job.selects(&case.id)) {
        for variant in &job.variants {
            for role in Role::ALL {
                sender.send(case, *variant, role)?;
            }
        }
    }

    sender.settle()
}

/// The three text fields a merge request is created with, and the message of
/// its text commit.
struct Fields {
    description: String,
    message: String,
    title: String,
}

impl Fields {
    /// Placeholders everywhere but where the role carries the text.
    fn of(case: &str, variant: Variant, role: Role, texts: &Sent) -> Self {
        let text = |channel: &str| texts.get(channel).cloned().flatten().unwrap_or_default();
        let mut fields = Self {
            description: "Placeholder description.".to_string(),
            message: BASE_MESSAGE.to_string(),
            title: format!("Check of {case} ({}, {})", variant.name(), role.code()),
        };
        match role {
            Role::Title => fields.title = text("pr_title"),
            Role::Body => fields.description = text("pr_body"),
            Role::Commit => fields.message = text("commit_message"),
        }

        fields
    }
}

/// A run in progress.
struct Sender<'job> {
    base: String,
    checkout: Checkout<'job>,
    gitlab: Gitlab<'job>,
    host: &'job dyn Host,
    job: &'job Job,
    state: State,
}

impl<'job> Sender<'job> {
    fn start(host: &'job dyn Host, job: &'job Job) -> Result<Self, String> {
        let mut sender = Self {
            base: String::new(),
            checkout: Checkout::new(host, job.clone.clone(), job.repository.slug()),
            gitlab: Gitlab::new(host, &job.repository),
            host,
            job,
            state: State::load(&job.state)?,
        };
        sender.checkout.check()?;
        sender
            .checkout
            .git(&["fetch", "-q", "origin", "main"], "")?;
        sender.base = sender.checkout.git(&["rev-parse", "origin/main"], "")?;

        Ok(sender)
    }

    /// Takes a case through every step it has not finished.
    fn send(&mut self, case: &Case, variant: Variant, role: Role) -> Result<(), String> {
        let key = format!("{}:{}:{}", case.id, variant.name(), role.code());
        let mut record = match self.state.records.get(&key) {
            Some(record) if record.done => return Ok(()),
            Some(record) => record.clone(),
            None => Record {
                id: case.id.clone(),
                role: role.code().to_string(),
                variant: variant.name().to_string(),
                ..Record::default()
            },
        };
        let job = self.job;
        let texts = variant_texts(&job.cleaned, &job.corpus, &job.repository, (case, variant))?;
        let fields = Fields::of(&case.id, variant, role, &texts);
        if record.base.is_none() {
            self.start_branch(case, variant, role, &key, &mut record)?;
            record.sent = Some(texts);
            self.checkpoint(&key, &record)?;
        }
        if record.number.is_none() {
            self.open(&fields, &mut record)?;
            self.checkpoint(&key, &record)?;
        }
        if record.oid.is_none() {
            self.push_text(case, role, &key, &fields.message, &mut record)?;
            self.checkpoint(&key, &record)?;
        }
        if record.pre.is_none() {
            self.snapshot(&mut record)?;
            self.checkpoint(&key, &record)?;
        }
        let opened = record.pre.as_ref().is_some_and(|pre| pre.state == "opened");
        if opened && record.merge.is_none() {
            self.merge(role, &mut record)?;
            self.checkpoint(&key, &record)?;
        }
        if record.merge.is_some() && record.post.is_none() {
            self.read_back(&mut record)?;
        }
        record.done = true;
        self.checkpoint(&key, &record)?;
        info!("done {key}");

        Ok(())
    }

    /// Pushes the branch of the case, whose one commit has a placeholder
    /// message.
    fn start_branch(
        &self,
        case: &Case,
        variant: Variant,
        role: Role,
        key: &str,
        record: &mut Record,
    ) -> Result<(), String> {
        let branch = branch_name(case, variant, role, &self.job.suffix);
        let base =
            self.checkout
                .commit_case(&branch, &self.base, directory(case), (key, BASE_MESSAGE))?;
        record.base = Some(base);
        record.branch = Some(branch);

        Ok(())
    }

    fn open(&self, fields: &Fields, record: &mut Record) -> Result<(), String> {
        let branch = record.branch.as_deref().unwrap_or_default();
        let payload = json!({
            "source_branch": branch, "target_branch": "main",
            "title": fields.title, "description": fields.description,
        });
        let request = self.gitlab.rest("POST", "merge_requests", Some(&payload))?;
        record.number = Some(
            request
                .get("iid")
                .and_then(Value::as_u64)
                .ok_or("The new merge request has no number")?,
        );
        record.request_id = Some(
            request
                .get("id")
                .and_then(Value::as_u64)
                .ok_or("The new merge request has no identifier")?,
        );
        record.opened_at = request
            .get("created_at")
            .and_then(Value::as_str)
            .map(str::to_string);
        record.opened_with = Some(Opened {
            description: fields.description.clone(),
            title: fields.title.clone(),
        });
        self.host.sleep(PROCESS_SECONDS);

        Ok(())
    }

    /// Pushes the commit that carries a commit role's text on top of the
    /// merge request's branch, which is the only way a commit marker acts on
    /// a merge request that exists.
    fn push_text(
        &self,
        case: &Case,
        role: Role,
        key: &str,
        message: &str,
        record: &mut Record,
    ) -> Result<(), String> {
        let base = record.base.clone().unwrap_or_default();
        if role != Role::Commit {
            record.oid = Some(base);

            return Ok(());
        }
        let branch = record.branch.clone().unwrap_or_default();
        let text_key = format!("{key} text");
        record.oid = Some(self.checkout.commit_case(
            &branch,
            &base,
            directory(case),
            (&text_key, message),
        )?);
        self.host.sleep(PROCESS_SECONDS);

        Ok(())
    }

    fn snapshot(&self, record: &mut Record) -> Result<(), String> {
        let number = record.number.unwrap_or_default();
        record.pre = Some(snapshot(&self.gitlab, number)?);

        Ok(())
    }

    /// Reopens the target issues, so a closing shows, undoes what a raw text
    /// did to the merge request's title and target, and merges. A merge
    /// request merged by an earlier run that stopped before saving is read,
    /// not merged again.
    ///
    /// The merge goes through the API. Seen with `glab` 1.133.0 on GitLab
    /// 19.7.0-pre on 2026-12-04: `glab mr merge <n> --yes` prints `! No
    /// pipeline has been run on <branch>` and `✓ Merged!`, and may answer `All
    /// attempts fail: #1: PUT .../merge_requests/<n>/merge: 405 {message: 405
    /// Method Not Allowed}` while GitLab has not settled whether the merge
    /// request can merge (`detailed_merge_status` flips between `unchecked`
    /// and `mergeable`); the same request through `glab api -X PUT` then
    /// merges.
    fn merge(&self, role: Role, record: &mut Record) -> Result<(), String> {
        let number = record.number.unwrap_or_default();
        let pre = record
            .pre
            .clone()
            .ok_or("The merge request has no snapshot")?;
        let path = format!("merge_requests/{number}");
        let current = self.gitlab.rest("GET", &path, None)?;
        if current.get("state").and_then(Value::as_str) == Some("merged") {
            record.merge = Some(self.merged(&path)?);

            return Ok(());
        }
        if pre.draft {
            let payload = json!({ "title": without_draft(&pre.title) });
            self.gitlab.rest("PUT", &path, Some(&payload))?;
        }
        if pre.target_branch != "main" {
            let payload = json!({ "target_branch": "main" });
            self.gitlab.rest("PUT", &path, Some(&payload))?;
        }
        for issue in TARGET_ISSUES {
            let path = format!("issues/{issue}");
            let state = self.gitlab.rest("GET", &path, None)?;
            if state.get("state").and_then(Value::as_str) != Some("opened") {
                let payload = json!({ "state_event": "reopen" });
                self.gitlab.rest("PUT", &path, Some(&payload))?;
            }
        }
        let payload = json!({
            "squash": role != Role::Commit, "should_remove_source_branch": false,
        });
        self.gitlab
            .rest("PUT", &format!("{path}/merge"), Some(&payload))?;
        record.merge = Some(self.merged(&path)?);
        self.host.sleep(PROCESS_SECONDS);

        Ok(())
    }

    /// Reads the merge request until GitLab shows the commits of its merge.
    fn merged(&self, path: &str) -> Result<Merge, String> {
        for attempt in 0..=ATTEMPTS {
            let request = self.gitlab.rest("GET", path, None)?;
            let text = |field: &str| {
                request
                    .get(field)
                    .and_then(Value::as_str)
                    .map(str::to_string)
            };
            if let (Some("merged"), Some(sha)) = (
                request.get("state").and_then(Value::as_str),
                text("merge_commit_sha"),
            ) {
                return Ok(Merge {
                    sha,
                    squash: text("squash_commit_sha"),
                });
            }
            self.host.sleep(5 * (attempt + 1));
        }

        Err("the merge is not visible".to_string())
    }

    /// Reads the commits of the merge as GitLab rendered them.
    fn read_back(&self, record: &mut Record) -> Result<(), String> {
        let merge = record
            .merge
            .clone()
            .ok_or("The merge request is not merged")?;
        let mut messages = Vec::new();
        for sha in merge.squash.iter().chain([&merge.sha]) {
            let commit = self
                .gitlab
                .rest("GET", &format!("repository/commits/{sha}"), None)?;
            let message = commit.get("message").and_then(Value::as_str);
            messages.push(Message {
                html: self
                    .gitlab
                    .markdown(message.ok_or("The commit has no message")?)?,
                sha: sha.clone(),
            });
        }
        record.post = Some(messages);

        Ok(())
    }

    fn checkpoint(&mut self, key: &str, record: &Record) -> Result<(), String> {
        self.state.records.insert(key.to_string(), record.clone());

        self.state.save(&self.job.state)
    }

    /// Reads the targets' system notes, the issues' closings, and the
    /// pipelines, once the last merge settled.
    fn settle(mut self) -> Result<(), String> {
        self.host.sleep(SETTLE_SECONDS);
        let mut notes = BTreeMap::new();
        let mut closings = Vec::new();
        let targets = TARGET_ISSUES
            .map(|issue| format!("issues/{issue}"))
            .into_iter()
            .chain([format!("merge_requests/{TARGET_MERGE_REQUEST}")]);
        for target in targets {
            let all = self
                .gitlab
                .paginated(&format!("{target}/notes?sort=asc&order_by=created_at"))?;
            notes.insert(target.clone(), Note::system(&all));
            if target.starts_with("issues/") {
                let events = self
                    .gitlab
                    .paginated(&format!("{target}/resource_state_events"))?;
                closings.extend(Closing::of(&events));
            }
        }
        let pipelines = self.gitlab.paginated("pipelines")?;
        self.state.closings = Some(closings);
        self.state.notes = Some(notes);
        self.state.pipelines = Some(
            serde_json::from_value::<Vec<Pipeline>>(Value::Array(pipelines)).map_err(error_text)?,
        );
        self.state.save(&self.job.state)?;
        info!("collected");

        Ok(())
    }
}

/// Reads a merge request as GitLab shows it: its fields, the issues it would
/// close, and its title, description, and commits rendered.
///
/// # Errors
/// Returns an error when a call fails or an answer lacks what it must hold.
pub(super) fn snapshot(gitlab: &Gitlab<'_>, number: u64) -> Result<Snapshot, String> {
    let path = format!("merge_requests/{number}");
    let request = gitlab.rest("GET", &path, None)?;
    let closes = gitlab.rest("GET", &format!("{path}/closes_issues"), None)?;
    let query = format!(
        "query{{project(fullPath:\"{}\"){{mergeRequest(iid:\"{number}\"){{titleHtml \
         descriptionHtml commits{{nodes{{sha titleHtml descriptionHtml}}}}}}}}}}",
        gitlab.slug()
    );
    let data = gitlab.graphql(&query)?;
    let rendered = data
        .pointer("/project/mergeRequest")
        .filter(|rendered| rendered.is_object())
        .ok_or("The merge request is not rendered")?;
    let text = |value: &Value, field: &str| -> String {
        value
            .get(field)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let commits = rendered
        .pointer("/commits/nodes")
        .and_then(Value::as_array)
        .map_or_else(Vec::new, |nodes| {
            nodes
                .iter()
                .map(|node| CommitHtml {
                    description_html: text(node, "descriptionHtml"),
                    sha: text(node, "sha"),
                    title_html: text(node, "titleHtml"),
                })
                .collect()
        });

    Ok(Snapshot {
        closes: closes.as_array().map_or_else(Vec::new, |issues| {
            issues
                .iter()
                .filter_map(|issue| issue.get("iid").and_then(Value::as_u64))
                .collect()
        }),
        commits,
        description: text(&request, "description"),
        description_html: text(rendered, "descriptionHtml"),
        draft: request
            .get("draft")
            .and_then(Value::as_bool)
            .unwrap_or_default(),
        labels: request
            .get("labels")
            .and_then(Value::as_array)
            .map_or_else(Vec::new, |labels| {
                labels
                    .iter()
                    .filter_map(|label| label.as_str().map(str::to_string))
                    .collect()
            }),
        state: text(&request, "state"),
        target_branch: text(&request, "target_branch"),
        title: text(&request, "title"),
        title_html: text(rendered, "titleHtml"),
    })
}

/// The directory a case's file is committed in: the pipelines run for the
/// skip cases' only.
fn directory(case: &Case) -> &'static str {
    if case.category == "skip" {
        "skipcases"
    } else {
        "cases"
    }
}

/// The branch a case's commits are pushed to; only a skip case's branch is
/// one the pipelines run for.
fn branch_name(case: &Case, variant: Variant, role: Role, suffix: &str) -> String {
    format!(
        "{}-{}-{}-{}{suffix}",
        if case.category == "skip" { "s" } else { "c" },
        case.id.replace('_', "-"),
        variant.name(),
        role.code().to_lowercase()
    )
}

/// The title without the markers that make a merge request a draft.
fn without_draft(title: &str) -> String {
    let mut rest = title.trim();
    while let Some(marker) = DRAFT_MARKERS.iter().find(|marker| {
        rest.get(..marker.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(marker))
    }) {
        rest = rest[marker.len()..].trim_start();
    }

    rest.to_string()
}

#[cfg(test)]
#[path = "collect_test.rs"]
mod tests;
