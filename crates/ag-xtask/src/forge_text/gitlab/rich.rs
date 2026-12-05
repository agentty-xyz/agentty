//! The one step only a person can do: edit a merge request's description in
//! GitLab's rich text editor and save it, to show whether the escaped
//! line-leading slashes of cleaned text survive an edit and run no quick
//! action when it is saved.
//!
//! The first run opens the merge request and stops, naming what the owner does;
//! a later run reads the result. A run whose state lacks the edit, because the
//! run directory was lost, adopts the merge request that is already open on the
//! branch and reads its edit from what GitLab holds now.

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

/// The title of the merge request.
const TITLE: &str = "Edit by hand";

/// The first line of the description, where the owner adds the letter.
const FIRST_LINE: &str = "Add a letter to this line.";

/// What GitLab's system note says when a description was saved.
const DESCRIPTION_NOTE: &str = "changed the description";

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
        let (number, adopted) = match existing(&gitlab)? {
            Some(number) => (number, Some(adopt(job, &gitlab, number)?)),
            None => (open(host, job, &gitlab)?, None),
        };
        let done = adopted.as_ref().is_some_and(|rich| rich.result.is_some());
        state.rich = Some(match adopted {
            Some(rich) => rich,
            None => Rich {
                before: snapshot(&gitlab, number)?,
                number,
                result: None,
            },
        });
        state.save(&job.state)?;
        if done {
            info!("the edit of the merge request that was already open was read");

            return Ok(());
        }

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
    let payload = serde_json::json!({
        "source_branch": BRANCH, "target_branch": "main", "title": TITLE,
        "description": posted(job),
    });
    let request = gitlab.rest("POST", "merge_requests", Some(&payload))?;

    request["iid"]
        .as_u64()
        .ok_or_else(|| "The new merge request has no number".to_string())
}

/// The description the run posts: the first line and every cleaned
/// quick-action case.
fn posted(job: &Job) -> String {
    let bodies = job
        .corpus
        .cases
        .iter()
        .filter(|case| case.category == CATEGORY)
        .filter_map(|case| job.cleaned.get(&case.id)?.get("pr_body")?.clone())
        .collect::<Vec<_>>()
        .join("\n\n");

    format!("{FIRST_LINE}\n\n{bodies}")
}

/// The number of the merge request already open on the branch, if any.
fn existing(gitlab: &Gitlab<'_>) -> Result<Option<u64>, String> {
    let open = gitlab.paginated(&format!(
        "merge_requests?source_branch={BRANCH}&state=opened"
    ))?;

    Ok(open.first().and_then(|request| request["iid"].as_u64()))
}

/// When the last save of the merge request's description happened, from the
/// system notes GitLab keeps; `None` while it was never saved.
fn saved_at(gitlab: &Gitlab<'_>, number: u64) -> Result<Option<String>, String> {
    let notes = gitlab.paginated(&format!("merge_requests/{number}/notes?sort=asc"))?;

    Ok(notes
        .iter()
        .rfind(|note| note["system"] == true && note["body"] == DESCRIPTION_NOTE)
        .and_then(|note| note["created_at"].as_str())
        .map(str::to_string))
}

/// Reads an edit made on a merge request this run did not open, from what
/// GitLab holds now.
///
/// The text before the edit is what this run posts. The owner's edit shows as
/// one letter added to its first line; the rest of the description, where the
/// escapes are, is whatever the editor saved, which is what the run measures. A
/// merge request GitLab shows no saved description for is returned unread, as
/// one still waiting for its edit.
fn adopt(job: &Job, gitlab: &Gitlab<'_>, number: u64) -> Result<Rich, String> {
    let live = snapshot(gitlab, number)?;
    let Some(saved) = saved_at(gitlab, number)? else {
        return Ok(Rich {
            before: live,
            number,
            result: None,
        });
    };
    let text = posted(job);
    if !first_line_adds_one_letter(&text, &live.description) {
        return Err(format!(
            "the first line of the description of merge request {number} is not the posted line \
             with one letter added, so the edit cannot be read"
        ));
    }
    let before = Snapshot {
        description: text,
        draft: false,
        labels: Vec::new(),
        state: "opened".to_string(),
        target_branch: "main".to_string(),
        title: TITLE.to_string(),
        ..live.clone()
    };
    let result = Some(result(&before, &live));
    info!(saved, "the description was saved");

    Ok(Rich {
        before,
        number,
        result,
    })
}

/// Whether the first line of `edited` is the first line of `text` with exactly
/// one character added.
fn first_line_adds_one_letter(text: &str, edited: &str) -> bool {
    let first = |text: &str| {
        text.split_once("\n\n")
            .map_or(text.len(), |(line, _)| line.len())
    };

    adds_one_letter(&text[..first(text)], &edited[..first(edited)])
}

/// Whether `edited` is `text` with exactly one character added.
fn adds_one_letter(text: &str, edited: &str) -> bool {
    edited.char_indices().any(|(index, letter)| {
        edited[..index]
            .chars()
            .chain(edited[index + letter.len_utf8()..].chars())
            .eq(text.chars())
    })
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
