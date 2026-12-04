//! Sends the corpus through a private throwaway repository and saves what
//! GitHub rendered and did.
//!
//! Each case goes out twice, cleaned and raw as the control, and each time in
//! three pull requests so that an effect names the channel that caused it:
//! the text is the title of one, the body of another, and the message of a
//! pushed commit in the third. Every other field of a pull request is a
//! placeholder. Before each merge the two target issues are reopened, so a
//! closing shows. Progress is saved after every step, and a run resumes where
//! it stopped.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use serde_json::{Value, json};
use tracing::info;

use crate::forge_text::confine::{self, Repository};
use crate::forge_text::corpus::{Case, Cleaned, Corpus};
use crate::forge_text::github::{Github, excerpt};
use crate::forge_text::host::{Host, Output};
use crate::forge_text::state::{
    CommitSnapshot, Merge, PullSnapshot, Record, Role, Sent, State, Variant, WorkflowRun,
};
use crate::validation::error_text;

/// The target issues the cases refer to and close.
const TARGET_ISSUES: [&str; 2] = ["1", "2"];

/// Attempts to push a commit, and to read a merge commit back.
const ATTEMPTS: u64 = 5;

/// Seconds to let the last merge settle before the timelines are read.
const SETTLE_SECONDS: u64 = 40;

/// Pull request fields read before the merge.
const PULL_QUERY: &str = "query($owner:String!,$name:String!,$number:Int!){repository(owner:\
                          $owner,name:$name){pullRequest(number:$number){
 titleHTML bodyHTML isDraft state
 closingIssuesReferences(first:10){nodes{number}}
 commits(first:5){nodes{commit{oid messageHeadlineHTML messageBodyHTML}}}}}}";

/// Commit fields read after the merge.
const COMMIT_QUERY: &str = "query($owner:String!,$name:String!,$oid:GitObjectID!\
                            ){repository(owner:$owner,name:$name){
 object(oid:$oid){... on Commit{oid messageHeadlineHTML messageBodyHTML}}}}";

/// What one `collect` run sends and where it keeps its files.
pub(super) struct Job {
    /// What the cleaners made of each case, with the real names.
    pub(super) cleaned: Cleaned,
    /// A clone of the throwaway repository whose `origin` is it.
    pub(super) clone: PathBuf,
    /// The corpus.
    pub(super) corpus: Corpus,
    /// The cases to send; all of them when empty.
    pub(super) only: Vec<String>,
    /// The throwaway repository.
    pub(super) repository: Repository,
    /// The state file of this run.
    pub(super) state: PathBuf,
    /// Added to branch names, for a second run of a case.
    pub(super) suffix: String,
    /// The variants to send.
    pub(super) variants: Vec<Variant>,
}

impl Job {
    fn selects(&self, id: &str) -> bool {
        self.only.iter().all(String::is_empty) || self.only.iter().any(|only| only == id)
    }
}

/// Sends the selected cases, then reads the target issues' timelines and the
/// workflow runs.
///
/// # Errors
/// Returns an error when a step keeps failing; a later run resumes there.
pub(super) fn collect(host: &dyn Host, job: &Job) -> Result<(), String> {
    for case in job.corpus.cases.iter().filter(|case| job.selects(&case.id)) {
        for variant in &job.variants {
            for role in Role::ALL {
                confine::branch(&branch_name(&case.id, *variant, role, &job.suffix))?;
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

/// The three text fields a pull request is created with.
struct Fields {
    body: String,
    message: String,
    title: String,
}

impl Fields {
    /// Placeholders everywhere but where the role carries the text.
    fn of(case: &str, variant: Variant, role: Role, texts: &Sent) -> Self {
        let text = |channel: &str| texts.get(channel).cloned().flatten().unwrap_or_default();
        let mut fields = Self {
            body: "Placeholder body.".to_string(),
            message: "Add the case file".to_string(),
            title: format!("Check of {case} ({}, {})", variant.name(), role.code()),
        };
        match role {
            Role::Title => fields.title = text("pr_title"),
            Role::Body => fields.body = text("pr_body"),
            Role::Commit => fields.message = text("commit_message"),
        }

        fields
    }
}

/// A run in progress.
struct Sender<'job> {
    base: String,
    github: Github<'job>,
    host: &'job dyn Host,
    job: &'job Job,
    state: State,
}

impl<'job> Sender<'job> {
    fn start(host: &'job dyn Host, job: &'job Job) -> Result<Self, String> {
        let mut sender = Self {
            base: String::new(),
            github: Github::new(host),
            host,
            job,
            state: State::load(&job.state)?,
        };
        sender.check_clone()?;
        sender.base = sender.git(&["rev-parse", "origin/main"], "")?;

        Ok(sender)
    }

    /// Refuses a clone that is not a repository of its own whose `origin` is
    /// the throwaway repository, since the run pushes there and merges there.
    fn check_clone(&self) -> Result<(), String> {
        let top = self.git(&["rev-parse", "--show-toplevel"], "")?;
        let top = PathBuf::from(top).canonicalize().map_err(error_text)?;
        if top != self.job.clone.canonicalize().map_err(error_text)? {
            return Err(format!(
                "{} is not a repository of its own",
                self.job.clone.display()
            ));
        }
        let origin = self.git(&["remote", "get-url", "origin"], "")?;
        let slug = self.job.repository.slug();
        let endings = ["/", ":"].map(|separator| format!("{separator}{slug}"));
        let names_it = endings.iter().any(|ending| {
            origin.ends_with(ending.as_str()) || origin.ends_with(&format!("{ending}.git"))
        });
        if !names_it {
            return Err(format!("The origin of the clone is not {slug}"));
        }

        Ok(())
    }

    /// Takes a case through every step it has not finished.
    fn send(&mut self, case: &Case, variant: Variant, role: Role) -> Result<(), String> {
        let key = format!("{}:{}:{}", case.id, variant.name(), role.code());
        let mut record = match self.state.prs.get(&key) {
            Some(record) if record.done => return Ok(()),
            Some(record) => record.clone(),
            None => Record::new(&case.id, variant.name(), role),
        };
        let texts = self.texts(case, variant)?;
        let fields = Fields::of(&case.id, variant, role, &texts);
        if record.oid.is_none() {
            self.push(case, variant, role, &key, &fields.message, &mut record)?;
            record.sent = Some(texts);
            self.checkpoint(&key, &record)?;
        }
        if record.number.is_none() {
            self.open(&fields, &mut record)?;
            self.checkpoint(&key, &record)?;
        }
        if record.pre.is_none() {
            self.snapshot(&mut record)?;
            self.checkpoint(&key, &record)?;
        }
        if record.merge.is_none() {
            self.merge(role, &mut record)?;
            self.checkpoint(&key, &record)?;
        }
        if record.post.is_none() {
            self.read_back(&mut record)?;
        }
        record.done = true;
        self.checkpoint(&key, &record)?;
        info!("done {key}");

        Ok(())
    }

    /// The texts a variant sends, by channel.
    fn texts(&self, case: &Case, variant: Variant) -> Result<Sent, String> {
        if variant == Variant::Cleaned {
            return self
                .job
                .cleaned
                .get(&case.id)
                .cloned()
                .ok_or_else(|| format!("No cleaned text for {}", case.id));
        }
        let repository = &self.job.repository;
        let raw = self
            .job
            .corpus
            .real(&case.text, repository.owner(), repository.name());
        let title = raw
            .split(|character: char| character.is_whitespace() || is_separator(character))
            .filter(|word| !word.is_empty())
            .collect::<Vec<_>>()
            .join(" ");

        Ok(Sent::from([
            ("commit_message".to_string(), Some(raw.clone())),
            ("pr_body".to_string(), Some(raw)),
            ("pr_title".to_string(), Some(title)),
        ]))
    }

    /// Commits the case file with `message` on a branch of its own and pushes
    /// it.
    fn push(
        &self,
        case: &Case,
        variant: Variant,
        role: Role,
        key: &str,
        message: &str,
        record: &mut Record,
    ) -> Result<(), String> {
        let branch = branch_name(&case.id, variant, role, &self.job.suffix);
        confine::branch(&branch)?;
        let directory = if case.category == "skip" {
            "skipcases"
        } else {
            "cases"
        };
        let relative = format!("{directory}/{branch}.txt");
        let file = confine::confined(&self.job.clone, &relative)?;
        self.git(&["checkout", "-q", "-B", &branch, &self.base], "")?;
        fs::create_dir_all(self.job.clone.join(directory)).map_err(error_text)?;
        fs::write(&file, format!("{key}\n")).map_err(error_text)?;
        self.git(&["add", "--", &relative], "")?;
        self.git(&["commit", "-q", "--cleanup=verbatim", "-F", "-"], message)?;
        record.oid = Some(self.git(&["rev-parse", "HEAD"], "")?);
        self.push_branch(&branch)?;
        record.branch = Some(branch);

        Ok(())
    }

    fn push_branch(&self, branch: &str) -> Result<(), String> {
        let refspec = format!("{branch}:refs/heads/{branch}");
        let mut stderr = String::new();
        for attempt in 0..ATTEMPTS {
            let output = self.run_git(&["push", "-q", "origin", &refspec], "")?;
            if output.success {
                return Ok(());
            }
            stderr = output.stderr;
            self.host.sleep(5 * (attempt + 1));
        }

        Err(format!("push kept failing: {}", tail(&stderr, 300)))
    }

    fn open(&self, fields: &Fields, record: &mut Record) -> Result<(), String> {
        let branch = record.branch.as_deref().unwrap_or_default();
        let payload = json!({
            "title": fields.title, "head": branch, "base": "main", "body": fields.body,
        });
        let pull = self
            .github
            .api("POST", &self.path("pulls"), Some(&payload))?;
        let number = pull.get("number").and_then(Value::as_u64);
        record.number = Some(number.ok_or("The new pull request has no number")?);
        self.host.sleep(3);

        Ok(())
    }

    fn snapshot(&self, record: &mut Record) -> Result<(), String> {
        let data = self.github.graphql(
            PULL_QUERY,
            &json!({
                "owner": self.job.repository.owner(),
                "name": self.job.repository.name(),
                "number": record.number,
            }),
        )?;
        record.pre = Some(typed::<PullSnapshot>(&data, "/repository/pullRequest")?);

        Ok(())
    }

    /// Reopens the target issues, so a closing shows, and merges.
    fn merge(&self, role: Role, record: &mut Record) -> Result<(), String> {
        for issue in TARGET_ISSUES {
            let path = self.path(&format!("issues/{issue}"));
            let issue = self.github.api("GET", &path, None)?;
            if issue.get("state").and_then(Value::as_str) != Some("open") {
                self.github
                    .api("PATCH", &path, Some(&json!({ "state": "open" })))?;
            }
        }
        let path = self.path(&format!(
            "pulls/{}/merge",
            record.number.unwrap_or_default()
        ));
        let merged = self.github.api(
            "PUT",
            &path,
            Some(&json!({ "merge_method": role.merge_method() })),
        )?;
        record.merge = Some(serde_json::from_value::<Merge>(merged).map_err(error_text)?);
        self.host.sleep(5);

        Ok(())
    }

    /// Reads the merge commit as GitHub rendered it, once it is visible.
    fn read_back(&self, record: &mut Record) -> Result<(), String> {
        let sha = record.merge.as_ref().map(|merge| merge.sha.clone());
        for attempt in 0..=ATTEMPTS {
            let data = self.github.graphql(
                COMMIT_QUERY,
                &json!({
                    "owner": self.job.repository.owner(),
                    "name": self.job.repository.name(),
                    "oid": sha,
                }),
            )?;
            if data
                .pointer("/repository/object/messageHeadlineHTML")
                .is_some()
            {
                record.post = Some(typed::<CommitSnapshot>(&data, "/repository/object")?);

                return Ok(());
            }
            self.host.sleep(5 * (attempt + 1));
        }

        Err("the merge commit is not visible".to_string())
    }

    fn checkpoint(&mut self, key: &str, record: &Record) -> Result<(), String> {
        self.state.prs.insert(key.to_string(), record.clone());

        self.state.save(&self.job.state)
    }

    /// Reads the target issues' timelines and the workflow runs, once the last
    /// merge settled.
    fn settle(mut self) -> Result<(), String> {
        self.host.sleep(SETTLE_SECONDS);
        let slug = self.job.repository.slug();
        let mut timelines = BTreeMap::new();
        for issue in TARGET_ISSUES {
            let events = self
                .github
                .paginated(&slug, &format!("issues/{issue}/timeline"), None)?;
            timelines.insert(issue.to_string(), events);
        }
        let runs = self
            .github
            .paginated(&slug, "actions/runs", Some("workflow_runs"))?;
        self.state.timelines = Some(timelines);
        self.state.runs = Some(
            serde_json::from_value::<Vec<WorkflowRun>>(Value::Array(runs)).map_err(error_text)?,
        );
        self.state.save(&self.job.state)?;
        info!("collected");

        Ok(())
    }

    fn path(&self, tail: &str) -> String {
        format!("repos/{}/{tail}", self.job.repository.slug())
    }

    /// Runs `git` in the clone and returns its trimmed standard output.
    fn git(&self, arguments: &[&str], input: &str) -> Result<String, String> {
        let output = self.run_git(arguments, input)?;
        if !output.success {
            return Err(format!(
                "git {} failed: {}",
                arguments.first().copied().unwrap_or_default(),
                excerpt(&output.stderr, 500)
            ));
        }

        Ok(output.stdout.trim().to_string())
    }

    fn run_git(&self, arguments: &[&str], input: &str) -> Result<Output, String> {
        let mut full = vec![
            "-C".to_string(),
            self.job.clone.to_string_lossy().into_owned(),
        ];
        full.extend(arguments.iter().map(ToString::to_string));

        self.host.run("git", &full, input)
    }
}

/// The branch a case's commit is pushed to.
fn branch_name(id: &str, variant: Variant, role: Role, suffix: &str) -> String {
    format!(
        "c-{}-{}-{}{suffix}",
        id.replace('_', "-"),
        variant.name(),
        role.code().to_lowercase()
    )
}

/// The separators Python's `str.split` also splits on, which Rust's
/// whitespace does not include.
fn is_separator(character: char) -> bool {
    ('\u{1c}'..='\u{1f}').contains(&character)
}

/// Reads the value at `pointer` of a GraphQL answer.
fn typed<Item: serde::de::DeserializeOwned>(data: &Value, pointer: &str) -> Result<Item, String> {
    serde_json::from_value(data.pointer(pointer).cloned().unwrap_or_default()).map_err(error_text)
}

/// The last `limit` characters of `text`, trimmed.
fn tail(text: &str, limit: usize) -> String {
    let text = text.trim();
    let skipped = text.chars().count().saturating_sub(limit);

    text.chars().skip(skipped).collect()
}

#[cfg(test)]
#[path = "collect_test.rs"]
mod tests;
