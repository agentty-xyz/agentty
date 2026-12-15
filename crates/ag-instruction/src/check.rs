//! The instruction check: policy over a host boundary.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use percent_encoding::percent_decode_str;
use pulldown_cmark::{Event, Parser, Tag};
use regex::Regex;

use crate::host::{Entry, FsHost, Host};
use crate::policy::Policy;

/// Checks the instruction files among `inventory`, the files below `root`
/// relative to it, against `policy`, and returns how many it checked.
///
/// The checked files are every `AGENTS.md`, each of `policy.documents`, and
/// every `.md` file below `policy.markdown_directories` that `inventory` lists
/// and that is a regular file; a listed path that no longer exists or is an
/// alias is skipped. The root `AGENTS.md` must be among them.
///
/// # Errors
/// Returns every finding, one per line, for broken references, or the first
/// unreadable input.
pub fn check(root: &Path, inventory: &[PathBuf], policy: &Policy) -> Result<usize, String> {
    InstructionCheck::new(&FsHost, policy)?.run(root, inventory)
}

/// Instruction policy, independent of the host filesystem.
struct InstructionCheck<'host> {
    host: &'host dyn Host,
    hook: Regex,
    inline: Regex,
    literal: Regex,
    policy: &'host Policy,
    scheme: Regex,
}

impl<'host> InstructionCheck<'host> {
    fn new(host: &'host dyn Host, policy: &'host Policy) -> Result<Self, String> {
        Ok(Self {
            hook: Self::pattern(r"\bprek\s+run\s+([a-z][a-z0-9-]*)")?,
            host,
            inline: Self::pattern(r"`[^`\n]+`")?,
            literal: Self::pattern(r"^[\w./-]+$")?,
            policy,
            scheme: Self::pattern(r"^[a-zA-Z][a-zA-Z0-9+.-]*:")?,
        })
    }

    fn pattern(source: &str) -> Result<Regex, String> {
        Regex::new(source).map_err(|error| format!("Invalid instruction pattern: {error}"))
    }

    fn run(&self, root: &Path, inventory: &[PathBuf]) -> Result<usize, String> {
        let documents = self.documents(root, inventory)?;
        let canonical_root = self
            .host
            .canonicalize(root)
            .map_err(|error| format!("Failed to resolve repository root: {error}"))?;
        let mut errors = Vec::new();
        if !documents.contains(Path::new("AGENTS.md")) {
            errors.push("AGENTS.md: missing root instruction guide".to_owned());
        }
        for document in &documents {
            let source = root.join(document);
            let text = self.read(&source)?;
            if document.file_name().is_some_and(|name| name == "AGENTS.md") {
                self.check_aliases(root, document, &mut errors)?;
            }
            self.check_text(&canonical_root, document, &text, &mut errors)?;
        }
        if !errors.is_empty() {
            return Err(errors.join("\n"));
        }

        Ok(documents.len())
    }

    fn read(&self, path: &Path) -> Result<String, String> {
        self.host
            .read(path)
            .map_err(|error| format!("Failed to read {}: {error}", path.display()))
    }

    fn documents(&self, root: &Path, inventory: &[PathBuf]) -> Result<BTreeSet<PathBuf>, String> {
        let mut documents = BTreeSet::new();
        for path in inventory {
            if self.is_document(path) && self.inspect(&root.join(path))? == Some(Entry::File) {
                documents.insert(path.clone());
            }
        }

        Ok(documents)
    }

    fn is_document(&self, path: &Path) -> bool {
        path.file_name().is_some_and(|name| name == "AGENTS.md")
            || self
                .policy
                .documents
                .iter()
                .any(|document| document == path)
            || (path.extension().is_some_and(|extension| extension == "md")
                && self
                    .policy
                    .markdown_directories
                    .iter()
                    .any(|directory| path.starts_with(directory)))
    }

    fn inspect(&self, path: &Path) -> Result<Option<Entry>, String> {
        self.host
            .inspect(path)
            .map_err(|error| format!("Failed to inspect {}: {error}", path.display()))
    }

    fn check_aliases(
        &self,
        root: &Path,
        document: &Path,
        errors: &mut Vec<String>,
    ) -> Result<(), String> {
        let alias = document.with_file_name("CLAUDE.md");
        if self.inspect(&root.join(&alias))? != Some(Entry::Symlink(PathBuf::from("AGENTS.md"))) {
            errors.push(format!(
                "{}: must be a symlink to AGENTS.md",
                alias.display()
            ));
        }

        Ok(())
    }

    fn check_text(
        &self,
        root: &Path,
        document: &Path,
        text: &str,
        errors: &mut Vec<String>,
    ) -> Result<(), String> {
        let is_guide = document.file_name().is_some_and(|name| name == "AGENTS.md");
        for matched in self.inline.find_iter(text) {
            let target = &text[matched.start() + 1..matched.end() - 1];
            let preceding = text[..matched.start()].ends_with('`');
            let following = text[matched.end()..].starts_with('`');
            if is_guide
                && !preceding
                && !following
                && self.literal.is_match(target)
                && Self::is_parent_relative(target)
            {
                Self::report_parent_relative(errors, document, text, matched.start(), target);
                continue;
            }
            if !preceding
                && !following
                && self.is_root_reference(target)
                && self.is_missing_reference(root, target)?
            {
                Self::report(
                    errors,
                    document,
                    text,
                    matched.start(),
                    &format!("missing path {target}"),
                );
            }
        }
        for (event, range) in Parser::new(text).into_offset_iter() {
            let Event::Start(Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. }) = event
            else {
                continue;
            };
            let link = dest_url.as_ref();
            let path = link.split(['?', '#']).next().unwrap_or_default();
            if path.is_empty() || link.starts_with("//") || self.scheme.is_match(link) {
                continue;
            }
            if is_guide && Self::is_parent_relative(path) {
                Self::report_parent_relative(errors, document, text, range.start, link);
                continue;
            }
            let decoded = percent_decode_str(path).decode_utf8_lossy();
            let target = root.join(document).with_file_name(decoded.as_ref());
            if !self
                .resolve(&target)?
                .is_some_and(|target| target.starts_with(root))
            {
                Self::report(
                    errors,
                    document,
                    text,
                    range.start,
                    &format!("invalid local link {link}"),
                );
            }
        }
        for matched in self
            .hook
            .captures_iter(text)
            .filter_map(|capture| capture.get(1))
        {
            if !self.policy.hooks.contains(matched.as_str()) {
                Self::report(
                    errors,
                    document,
                    text,
                    matched.start(),
                    &format!("unknown hook {}", matched.as_str()),
                );
            }
        }

        Ok(())
    }

    fn is_root_reference(&self, target: &str) -> bool {
        self.literal.is_match(target)
            && !target.contains("NNN_")
            && (self.policy.files.iter().any(|file| file == target)
                || self
                    .policy
                    .prefixes
                    .iter()
                    .any(|prefix| target.starts_with(prefix.as_str())))
    }

    /// Returns whether `target` exists neither below `root` nor below the
    /// policy's second root.
    fn is_missing_reference(&self, root: &Path, target: &str) -> Result<bool, String> {
        if self.resolve(&root.join(target))?.is_some() {
            return Ok(false);
        }
        match &self.policy.second_root {
            Some(second_root) => Ok(self.resolve(&second_root.join(target))?.is_none()),
            None => Ok(true),
        }
    }

    /// Returns whether a slash-separated path contains a `..` component.
    fn is_parent_relative(path: &str) -> bool {
        path.contains('/') && path.split('/').any(|component| component == "..")
    }

    fn report_parent_relative(
        errors: &mut Vec<String>,
        document: &Path,
        text: &str,
        offset: usize,
        target: &str,
    ) {
        Self::report(
            errors,
            document,
            text,
            offset,
            &format!("parent-relative path {target}; write it from the repository root"),
        );
    }

    fn resolve(&self, path: &Path) -> Result<Option<PathBuf>, String> {
        match self.host.canonicalize(path) {
            Ok(path) => Ok(Some(path)),
            Err(error) if FsHost::is_missing(&error) => Ok(None),
            Err(error) => Err(format!("Failed to resolve {}: {error}", path.display())),
        }
    }

    fn report(errors: &mut Vec<String>, document: &Path, text: &str, offset: usize, message: &str) {
        let line = text[..offset].bytes().filter(|byte| *byte == b'\n').count() + 1;
        errors.push(format!("{}:{line}: {message}", document.display()));
    }
}

#[cfg(test)]
#[path = "check_test.rs"]
mod tests;
