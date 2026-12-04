//! The one step only a person can do: edit a merge request's description in
//! GitLab's rich text editor and save it, to show whether the escaped
//! line-leading slashes of cleaned text survive an edit and run no quick
//! action when it is saved.
//!
//! The first run opens the merge request and stops, naming what the owner does;
//! a later run reads the result.

use std::path::PathBuf;

use tracing::info;

use crate::forge_text::checkout::Checkout;
use crate::forge_text::confine::Repository;
use crate::forge_text::corpus::{Cleaned, Corpus};
use crate::forge_text::gitlab::api::Gitlab;
use crate::forge_text::gitlab::collect::snapshot;
use crate::forge_text::gitlab::state::{Rich, RichResult, Snapshot, State};
use crate::forge_text::host::Host;

/// The case category whose cleaned descriptions the owner edits.
const CATEGORY: &str = "quick_action";

/// The branch of the merge request.
const BRANCH: &str = "c-rich-edit";

/// What the run reads and writes.
pub(in crate::forge_text) struct Job {
    /// What the cleaners made of each case, with the real names.
    pub(in crate::forge_text) cleaned: Cleaned,
    /// A clone of the throwaway project whose `origin` is it.
    pub(in crate::forge_text) clone: PathBuf,
    /// The corpus.
    pub(in crate::forge_text) corpus: Corpus,
    /// The throwaway project.
    pub(in crate::forge_text) repository: Repository,
    /// The state file of this run.
    pub(in crate::forge_text) state: PathBuf,
}

/// Opens the merge request for the owner's edit, or reads what the edit did.
///
/// # Errors
/// Returns an error naming the owner's step while the edit is missing, and
/// when a call fails.
pub(in crate::forge_text) fn rich(host: &dyn Host, job: &Job) -> Result<(), String> {
    let gitlab = Gitlab::new(host, &job.repository);
    let mut state = State::load(&job.state)?;
    let url = |number: u64| {
        format!(
            "https://gitlab.com/{}/-/merge_requests/{number}",
            job.repository.slug()
        )
    };
    let Some(rich) = state.rich.as_mut() else {
        let number = open(host, job, &gitlab)?;
        state.rich = Some(Rich {
            before: snapshot(&gitlab, number)?,
            number,
            result: None,
        });
        state.save(&job.state)?;

        return Err(waiting(&url(number)));
    };
    if rich.result.is_some() {
        info!("the edit was already read");

        return Ok(());
    }
    let after = snapshot(&gitlab, rich.number)?;
    if after.description == rich.before.description {
        return Err(waiting(&url(rich.number)));
    }
    rich.result = Some(result(&rich.before, &after));
    state.save(&job.state)?;
    info!("the edit was read");

    Ok(())
}

/// What the owner does, as the error that stops the run.
fn waiting(url: &str) -> String {
    format!(
        "waiting for the owner: open {url}, choose Edit, switch the description to the rich text \
         editor, type one letter at the end of its first line, save, and run this again"
    )
}

/// Pushes the branch and opens the merge request whose description is every
/// cleaned quick-action case.
fn open(host: &dyn Host, job: &Job, gitlab: &Gitlab<'_>) -> Result<u64, String> {
    let checkout = Checkout::new(host, job.clone.clone(), job.repository.slug());
    checkout.check()?;
    checkout.git(&["fetch", "-q", "origin", "main"], "")?;
    let base = checkout.git(&["rev-parse", "origin/main"], "")?;
    checkout.commit_case(BRANCH, &base, "cases", (BRANCH, "Add the case file"))?;
    let bodies = job
        .corpus
        .cases
        .iter()
        .filter(|case| case.category == CATEGORY)
        .filter_map(|case| job.cleaned.get(&case.id)?.get("pr_body")?.clone())
        .collect::<Vec<_>>()
        .join("\n\n");
    let payload = serde_json::json!({
        "source_branch": BRANCH, "target_branch": "main", "title": "Edit by hand",
        "description": format!("Add a letter to this line.\n\n{bodies}"),
    });
    let request = gitlab.rest("POST", "merge_requests", Some(&payload))?;

    request["iid"]
        .as_u64()
        .ok_or_else(|| "The new merge request has no number".to_string())
}

/// What the edit did: the escapes it kept and whether a quick action ran.
fn result(before: &Snapshot, after: &Snapshot) -> RichResult {
    let escapes = |snapshot: &Snapshot| snapshot.description.matches("\\/").count();

    RichResult {
        escapes_kept: escapes(after) >= escapes(before),
        quick_action: before.labels != after.labels
            || before.state != after.state
            || before.target_branch != after.target_branch
            || before.title != after.title
            || before.draft != after.draft,
    }
}

#[cfg(test)]
#[path = "rich_test.rs"]
mod tests;
