//! What the system notes and state events of the targets say about which
//! merge request or commit caused what.

use std::collections::{BTreeMap, BTreeSet};

use crate::forge_text::gitlab::state::{Closing, Merge, Note, Record};
use crate::forge_text::observation::Effects;
use crate::forge_text::state::Role;

/// What caused an effect.
#[derive(Debug, PartialEq)]
enum Cause {
    /// A commit.
    Commit(String),
    /// A merge request, by number.
    Number(u64),
    /// A merge request, by identifier.
    Request(u64),
    /// Nothing the run sent.
    Unknown,
}

/// The cause a "mentioned in" note names.
fn mention(body: &str) -> Option<Cause> {
    if let Some(rest) = body.strip_prefix("mentioned in merge request ") {
        let token = rest.split_whitespace().next()?;

        return Some(Cause::Number(token.rsplit('!').next()?.parse().ok()?));
    }
    let rest = body.strip_prefix("mentioned in commit ")?;
    let token = rest.split_whitespace().next()?;
    let sha = token.rsplit_once('@').map_or(token, |(_, sha)| sha);

    Some(Cause::Commit(sha.to_string()))
}

/// The cause a closing names.
fn closing(event: &Closing) -> Cause {
    match (event.source_merge_request_id, event.source_commit.as_ref()) {
        (Some(request), _) => Cause::Request(request),
        (None, Some(commit)) => Cause::Commit(commit.clone()),
        (None, None) => Cause::Unknown,
    }
}

/// A merge request of this run.
struct Landed<'record> {
    record: &'record Record,
    role: Role,
}

/// Who owns which merge request and commit.
pub(super) struct Ledger<'record> {
    by_commit: BTreeMap<&'record str, (Landed<'record>, &'static str)>,
    by_number: BTreeMap<u64, Landed<'record>>,
    by_request: BTreeMap<u64, Landed<'record>>,
    old_commits: BTreeSet<&'record str>,
    old_numbers: BTreeSet<u64>,
    old_requests: BTreeSet<u64>,
}

impl<'record> Ledger<'record> {
    /// Indexes the merge requests of this run, and the ones it replaced.
    pub(super) fn new(records: &[&'record Record], superseded: &'record [Record]) -> Self {
        let mut ledger = Self {
            by_commit: BTreeMap::new(),
            by_number: BTreeMap::new(),
            by_request: BTreeMap::new(),
            old_commits: BTreeSet::new(),
            old_numbers: BTreeSet::new(),
            old_requests: BTreeSet::new(),
        };
        for record in records {
            let Ok(role) = Role::parse(&record.role) else {
                continue;
            };
            let (before, after) = role.gitlab_channels();
            if let (Role::Commit, Some(oid)) = (role, record.oid.as_deref()) {
                ledger
                    .by_commit
                    .insert(oid, (Landed { record, role }, before));
            }
            for sha in record.merge.iter().flat_map(Self::commits) {
                ledger
                    .by_commit
                    .insert(sha, (Landed { record, role }, after));
            }
            if let Some(number) = record.number {
                ledger.by_number.insert(number, Landed { record, role });
            }
            if let Some(request) = record.request_id {
                ledger.by_request.insert(request, Landed { record, role });
            }
        }
        for record in superseded {
            ledger.old_numbers.extend(record.number);
            ledger.old_requests.extend(record.request_id);
            ledger.old_commits.extend(
                [record.base.as_deref(), record.oid.as_deref()]
                    .into_iter()
                    .flatten()
                    .chain(record.merge.iter().flat_map(Self::commits)),
            );
        }

        ledger
    }

    /// The commits a merge made, the squash commit first.
    fn commits(merge: &Merge) -> Vec<&str> {
        merge
            .squash
            .iter()
            .chain([&merge.sha])
            .map(String::as_str)
            .collect()
    }

    /// The record that caused an effect, with the channel the effect belongs
    /// to.
    fn owner(&self, effect: &str, cause: &Cause) -> Owner<'record> {
        let by_merge_request = |landed: Option<&Landed<'record>>, replaced: bool| match landed {
            Some(landed) => {
                let (before, after) = landed.role.gitlab_channels();
                let channel = if effect == "closes_issue" {
                    after
                } else {
                    before
                };

                Owner::Found(landed.record, channel)
            }
            None if replaced => Owner::Replaced,
            None => Owner::Nobody,
        };

        match cause {
            Cause::Number(number) => by_merge_request(
                self.by_number.get(number),
                self.old_numbers.contains(number),
            ),
            Cause::Request(request) => by_merge_request(
                self.by_request.get(request),
                self.old_requests.contains(request),
            ),
            Cause::Commit(sha) => match self.by_commit.get(sha.as_str()) {
                Some((landed, channel)) => Owner::Found(landed.record, channel),
                None if self.old_commits.contains(sha.as_str()) => Owner::Replaced,
                None => Owner::Nobody,
            },
            Cause::Unknown => Owner::Nobody,
        }
    }
}

enum Owner<'record> {
    Found(&'record Record, &'static str),
    Nobody,
    Replaced,
}

/// What the targets recorded, since a moment.
pub(super) struct Events<'events> {
    /// The closings of the target issues.
    pub(super) closings: &'events BTreeMap<u64, Closing>,
    /// The system notes of the targets.
    pub(super) notes: &'events BTreeMap<u64, Note>,
    /// The first moment that counts; what is older belongs to no merge
    /// request of this run.
    pub(super) since: &'events str,
}

/// How many effects of each kind were attributed.
#[derive(Debug, Default)]
struct Attributed {
    closed: usize,
    referenced: usize,
}

/// Attributes every note and closing written since the run began to the merge
/// request or commit that caused it.
///
/// # Errors
/// Returns an error when one belongs to nothing this run sent, or when a kind
/// was never seen, which means the run did not exercise it.
pub(super) fn attribute(
    effects: &mut Effects,
    ledger: &Ledger<'_>,
    events: &Events<'_>,
) -> Result<(), String> {
    let mut attributed = Attributed::default();
    let mut unowned = Vec::new();
    let mentions = events
        .notes
        .values()
        .filter(|note| note.created_at.as_str() >= events.since)
        .filter_map(|note| Some(("issue_reference", mention(&note.body)?)));
    let closings = events
        .closings
        .values()
        .filter(|event| event.created_at.as_str() >= events.since)
        .map(|event| ("closes_issue", closing(event)));
    for (effect, cause) in mentions.chain(closings) {
        match ledger.owner(effect, &cause) {
            Owner::Found(record, channel) => {
                effects.add_for(&record.id, &record.variant, channel, [effect]);
                if effect == "closes_issue" {
                    attributed.closed += 1;
                } else {
                    attributed.referenced += 1;
                }
            }
            Owner::Replaced => {}
            Owner::Nobody => unowned.push(format!("{cause:?}")),
        }
    }
    if !unowned.is_empty() || attributed.closed == 0 || attributed.referenced == 0 {
        return Err(format!(
            "events no merge request owns: {unowned:?}; attributed: {attributed:?}"
        ));
    }

    Ok(())
}

#[cfg(test)]
#[path = "notes_test.rs"]
mod tests;
