//! The inventory of instructions that evaluation cases cover.
//!
//! A repository lists every instruction a model reads, such as a prompt
//! template, an agent definition, or a contributor guide, in a TOML file of
//! `[[instruction]]` entries. [`check`] compares that file with the
//! instructions a program discovers and with the names of its cases, so an
//! instruction cannot join the repository without an owner and its cases, and
//! an edited instruction cannot go unnoticed. An instruction that no request of
//! the program can send has no case to run, so its entry says why in
//! [`Entry::unreachable`] instead.

use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::EvaluationError;

/// A parsed inventory file.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Inventory {
    /// The `[[instruction]]` entries, in file order.
    #[serde(default, rename = "instruction")]
    pub entries: Vec<Entry>,
}

/// One listed instruction.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    /// Names of the cases that evaluate it.
    #[serde(default)]
    pub cases: Vec<String>,
    /// Stable name, unique in the inventory.
    pub id: String,
    /// What kind of instruction it is, such as `template` or `skill`.
    pub kind: String,
    /// Who maintains it, such as the crate that owns the file.
    pub owner: String,
    /// [`digest`] of its text when the entry was last reviewed.
    pub sha256: String,
    /// Where it lives, unique in the inventory; a path from the repository
    /// root.
    pub source: String,
    /// Why no request of the program can send this text, so that no case
    /// can run it. An entry has either this or cases.
    #[serde(default)]
    pub unreachable: Option<String>,
}

/// An instruction found in the repository.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Discovered {
    /// [`digest`] of its text.
    pub sha256: String,
    /// Where it lives, as an [`Entry::source`].
    pub source: String,
}

/// The outcome of [`check`].
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Report {
    /// Entries marked `unreachable`: instructions that no request sends.
    pub unreachable: usize,
    /// Everything that must change before the inventory is correct.
    pub problems: Vec<String>,
}

/// Parses the text of an inventory file.
///
/// # Errors
///
/// Returns [`EvaluationError::Inventory`] when the text is not TOML or does
/// not have the shape of an [`Inventory`].
pub fn parse(text: &str) -> Result<Inventory, EvaluationError> {
    toml::from_str(text).map_err(|source| EvaluationError::Inventory { source })
}

/// Returns the lowercase hexadecimal SHA-256 of `text`, which `shasum -a 256`
/// prints for the file that holds it.
#[must_use]
pub fn digest(text: &[u8]) -> String {
    hex::encode(Sha256::digest(text))
}

/// Compares `inventory` with the `discovered` instructions and the names of
/// the `known_cases`.
///
/// The report names an instruction missing from the inventory, an entry for
/// something that is not an instruction, a text edited since its entry was
/// written, a case that does not exist, an entry with neither a case nor an
/// `unreachable` reason, an entry with both, and a repeated `id` or `source`.
#[must_use]
pub fn check(inventory: &Inventory, discovered: &[Discovered], known_cases: &[&str]) -> Report {
    let mut report = Report::default();
    let found: BTreeMap<&str, &str> = discovered
        .iter()
        .map(|item| (item.source.as_str(), item.sha256.as_str()))
        .collect();
    let known: BTreeSet<&str> = known_cases.iter().copied().collect();
    let mut ids = BTreeSet::new();
    let mut sources = BTreeSet::new();

    for entry in &inventory.entries {
        if !ids.insert(entry.id.as_str()) {
            report
                .problems
                .push(format!("id `{}` is listed twice", entry.id));
        }
        if !sources.insert(entry.source.as_str()) {
            report
                .problems
                .push(format!("`{}` is listed twice", entry.source));
        }
        if entry.owner.trim().is_empty() {
            report
                .problems
                .push(format!("entry `{}` has a blank `owner`", entry.id));
        }
        match found.get(entry.source.as_str()) {
            None => report.problems.push(format!(
                "entry `{}` names `{}`, which is not an instruction; remove the entry",
                entry.id, entry.source
            )),
            Some(actual) if *actual != entry.sha256 => report.problems.push(format!(
                "`{}` changed since entry `{}` was reviewed: review its cases, then set sha256 to \
                 {actual}",
                entry.source, entry.id
            )),
            Some(_) => {}
        }
        for case in &entry.cases {
            if !known.contains(case.as_str()) {
                report
                    .problems
                    .push(format!("entry `{}` lists unknown case `{case}`", entry.id));
            }
        }
        match (
            entry.cases.is_empty(),
            entry.unreachable.as_deref().map(str::trim),
        ) {
            (_, Some("")) => report.problems.push(format!(
                "entry `{}` has a blank `unreachable` reason",
                entry.id
            )),
            (true, None) => report.problems.push(format!(
                "entry `{}` has no case and no `unreachable` reason",
                entry.id
            )),
            (false, Some(_)) => report.problems.push(format!(
                "entry `{}` has cases and is marked `unreachable`; remove one",
                entry.id
            )),
            (true, Some(_)) => report.unreachable += 1,
            (false, None) => {}
        }
    }

    for item in discovered {
        if !sources.contains(item.source.as_str()) {
            report.problems.push(format!(
                "`{}` is an instruction missing from the inventory (sha256 {}); add an entry with \
                 an owner and its cases, or an `unreachable` reason",
                item.source, item.sha256
            ));
        }
    }

    report
}

#[cfg(test)]
#[path = "inventory_test.rs"]
mod tests;
