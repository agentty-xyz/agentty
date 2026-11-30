//! Generation and `--check` orchestration for the generated blocks of the
//! API reference pages.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::io;
use std::path::{Component, Path, PathBuf};

use clap::Args;
use pulldown_cmark::{Event, Options as MarkdownOptions, Parser};
use serde_json::Value;
use tracing::info;

use crate::api_doc::block::{self, Block};
use crate::api_doc::module_tree::{ModuleFile, module_files};
use crate::api_doc::{render, source};

/// Directory whose opted-in pages hold generated blocks, relative to the
/// repository root.
const CONTENT: &str = "docs/site/content";

/// Command that regenerates the blocks.
const REGENERATE: &str = "cargo run -q --locked -p ag-xtask -- api-docs";

/// Options for `api-docs`.
#[derive(Args)]
pub(crate) struct Options {
    /// Fail when a generated block is stale instead of writing it.
    #[arg(long)]
    check: bool,
}

/// Writes or checks the generated blocks of every page whose front matter
/// sets `[extra] api_reference = true`.
///
/// # Errors
/// Returns an error for an unreadable page or source, a malformed marker,
/// a table that cannot be rendered, or, under `--check`, a stale block.
pub(crate) fn run(options: &Options) -> Result<(), String> {
    let summary = ApiDocs { host: &RealHost }.run(Path::new("."), options.check)?;
    info!("{summary}");

    Ok(())
}

/// Filesystem operations used by generation and checks.
trait Host {
    /// Returns the files with `extension` below `directory`, recursively,
    /// sorted.
    fn files(&self, directory: &Path, extension: &str) -> io::Result<Vec<PathBuf>>;
    fn read(&self, path: &Path) -> io::Result<String>;
    fn write(&self, path: &Path, contents: &str) -> io::Result<()>;
}

/// Reference page policy, independent of the host filesystem.
struct ApiDocs<'host> {
    host: &'host dyn Host,
}

impl ApiDocs<'_> {
    /// Returns a summary of what was generated or checked.
    fn run(&self, root: &Path, check: bool) -> Result<String, String> {
        let content = root.join(CONTENT);
        let pages = self
            .host
            .files(&content, "md")
            .map_err(|error| format!("Failed to list {}: {error}", content.display()))?;
        let mut sources = BTreeMap::new();
        let mut errors = Vec::new();
        let (mut opted_in, mut block_count) = (0, 0);
        for path in pages {
            let name = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .display()
                .to_string();
            let page = self.read(&path)?;
            if !opted_in_page(&page).map_err(|error| format!("{name}: {error}"))? {
                errors.extend(block::marker_lines(&page).into_iter().map(|line| {
                    format!(
                        "{name}:{line}: `api-docs` marker on a page whose front matter does not \
                         start with `+++` and set `api_reference = true` under `[extra]`"
                    )
                }));
                continue;
            }
            opted_in += 1;
            let blocks = match block::blocks(&page) {
                Ok(blocks) => blocks,
                Err(block_errors) => {
                    errors.extend(
                        block_errors
                            .into_iter()
                            .map(|error| format!("{name}:{error}")),
                    );
                    continue;
                }
            };
            block_count += blocks.len();
            let mut replacements = Vec::new();
            for block in &blocks {
                let generated = match self.render(root, block, &mut sources) {
                    Ok(table) => format!("\n\n{table}\n\n"),
                    Err(error) => {
                        errors.push(format!("{name}:{}: {error}", block.line));
                        continue;
                    }
                };
                if rendered(&page[block.body.clone()]) == rendered(&generated) {
                    continue;
                }
                if check {
                    let source = match &block.target {
                        Some(target) => format!("{}#{target}", block.source),
                        None => block.source.clone(),
                    };
                    errors.push(format!(
                        "{name}:{}: block `{} {source}` is stale or was edited by hand; run \
                         `{REGENERATE}`. Text inside a generated block is overwritten: change its \
                         source instead.",
                        block.line, block.renderer
                    ));
                }
                replacements.push((block.body.clone(), generated));
            }
            if !check && !replacements.is_empty() {
                let mut written = page;
                for (body, generated) in replacements.iter().rev() {
                    written.replace_range(body.clone(), generated);
                }
                self.host
                    .write(&path, &written)
                    .map_err(|error| format!("Failed to write {name}: {error}"))?;
            }
        }
        if !errors.is_empty() {
            return Err(errors.join("\n"));
        }
        let verb = if check { "are current" } else { "generated" };

        Ok(format!(
            "API reference tables {verb} ({block_count} blocks on {opted_in} pages)."
        ))
    }

    /// Renders the table of `block` from its source, reading each schema,
    /// and each crate's Rust sources, once.
    fn render(
        &self,
        root: &Path,
        block: &Block,
        sources: &mut BTreeMap<String, Source>,
    ) -> Result<String, String> {
        let relative = Path::new(&block.source);
        let components: Vec<Component<'_>> = relative.components().collect();
        let extension = relative.extension().and_then(OsStr::to_str);
        let key = match (components.as_slice(), extension) {
            ([crates, _, schema, _], Some("json"))
                if *crates == Component::Normal("crates".as_ref())
                    && *schema == Component::Normal("schema".as_ref()) =>
            {
                block.source.clone()
            }
            ([crates, name, sources, rest @ ..], Some("rs"))
                if *crates == Component::Normal("crates".as_ref())
                    && *sources == Component::Normal("src".as_ref())
                    && !rest.is_empty()
                    && rest
                        .iter()
                        .all(|component| matches!(component, Component::Normal(_))) =>
            {
                format!("crates/{}/src", name.as_os_str().to_string_lossy())
            }
            _ => {
                return Err(format!(
                    "source {} is neither a `.json` file in a `crates/<crate>/schema/` directory \
                     nor a `.rs` file under a `crates/<crate>/src/` directory",
                    block.source
                ));
            }
        };
        if !sources.contains_key(&key) {
            let source = if extension == Some("json") {
                let text = self.read(&root.join(relative))?;
                Source::Schema(
                    serde_json::from_str(&text)
                        .map_err(|error| format!("{} is not JSON: {error}", block.source))?,
                )
            } else {
                Source::Rust(self.crate_files(root, &key)?)
            };
            sources.insert(key.clone(), source);
        }

        match &sources[&key] {
            Source::Schema(schema) => render::render(
                &block.renderer,
                schema,
                block.target.as_deref(),
                &block.omit,
            ),
            Source::Rust(files) => source::render(block, files),
        }
    }

    /// Reads the module tree of the crate whose sources are in `directory`,
    /// relative to the repository root.
    fn crate_files(&self, root: &Path, directory: &str) -> Result<Vec<ModuleFile>, String> {
        let listed: BTreeSet<String> = self
            .host
            .files(&root.join(directory), "rs")
            .map_err(|error| format!("Failed to list {directory}: {error}"))?
            .iter()
            .map(|path| {
                path.strip_prefix(root)
                    .unwrap_or(path)
                    .display()
                    .to_string()
            })
            .collect();

        module_files(directory, &listed, &mut |name| self.read(&root.join(name)))
    }

    fn read(&self, path: &Path) -> Result<String, String> {
        self.host
            .read(path)
            .map_err(|error| format!("Failed to read {}: {error}", path.display()))
    }
}

/// A source a table is rendered from.
enum Source {
    /// A committed JSON Schema.
    Schema(Value),
    /// The module tree of a crate.
    Rust(Vec<ModuleFile>),
}

/// Returns whether the TOML front matter of `page` sets
/// `[extra] api_reference = true`.
fn opted_in_page(page: &str) -> Result<bool, String> {
    let Some(front_matter) = page
        .strip_prefix("+++\n")
        .and_then(|rest| rest.split_once("\n+++"))
        .map(|(front_matter, _)| front_matter)
    else {
        return Ok(false);
    };
    let table: toml::Table =
        toml::from_str(front_matter).map_err(|error| format!("invalid front matter: {error}"))?;

    Ok(table
        .get("extra")
        .and_then(|extra| extra.get("api_reference"))
        .and_then(toml::Value::as_bool)
        == Some(true))
}

/// Returns the Markdown events of `text` with adjacent text merged, so two
/// tables that render alike compare equal whatever padding, escapes, or
/// code-span spacing `mdformat` chose.
fn rendered(text: &str) -> Vec<Event<'_>> {
    let mut events: Vec<Event<'_>> = Vec::new();
    for event in Parser::new_ext(text, MarkdownOptions::ENABLE_TABLES) {
        match (events.last_mut(), event) {
            (Some(Event::Text(previous)), Event::Text(next)) => {
                *previous = format!("{previous}{next}").into();
            }
            (_, event) => events.push(event),
        }
    }

    events
}

/// Host adapter; generation and check decisions remain in [`ApiDocs`].
struct RealHost;

impl Host for RealHost {
    fn files(&self, directory: &Path, extension: &str) -> io::Result<Vec<PathBuf>> {
        let mut files = Vec::new();
        let mut directories = vec![directory.to_path_buf()];
        while let Some(directory) = directories.pop() {
            for entry in std::fs::read_dir(directory)? {
                let path = entry?.path();
                if path.is_dir() {
                    directories.push(path);
                } else if path.extension().is_some_and(|found| found == extension) {
                    files.push(path);
                }
            }
        }
        files.sort();

        Ok(files)
    }

    fn read(&self, path: &Path) -> io::Result<String> {
        std::fs::read_to_string(path)
    }

    fn write(&self, path: &Path, contents: &str) -> io::Result<()> {
        std::fs::write(path, contents)
    }
}

#[cfg(test)]
#[path = "task_test.rs"]
mod tests;
