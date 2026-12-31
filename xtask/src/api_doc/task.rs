//! Writing and `--check` orchestration for the bound numbers of the API
//! reference pages.

use std::ffi::OsStr;
use std::io;
use std::ops::Range;
use std::path::{Component, Path, PathBuf};

use clap::Args;
use serde::Deserialize;
use tracing::info;

use crate::api_doc::constant::Constants;
use crate::api_doc::number;
use crate::api_doc::rust_source::parse_rust;

/// Directory whose opted-in pages hold bound numbers, relative to the
/// repository root.
const CONTENT: &str = "docs/site/content";

/// Command that rewrites the numbers.
const REGENERATE: &str = "cargo run -q --locked -p xtask -- api-docs";

/// Options for `api-docs`.
#[derive(Args)]
pub(crate) struct Options {
    /// Fail when a bound number is stale instead of writing it.
    #[arg(long)]
    check: bool,
}

/// Writes or checks the bound numbers of every page whose front matter sets
/// `[extra] api_reference = true`.
///
/// # Errors
/// Returns an error for an unreadable page or source, a malformed marker, a
/// constant that cannot be read, or, under `--check`, a stale number.
pub(crate) fn run(options: &Options) -> Result<(), String> {
    let summary = ApiDocs { host: &RealHost }.run(Path::new("."), options.check)?;
    info!("{summary}");

    Ok(())
}

/// Filesystem operations used by writing and checks.
trait Host {
    /// Returns the Markdown pages below `directory`, recursively, sorted.
    fn pages(&self, directory: &Path) -> io::Result<Vec<PathBuf>>;
    fn read(&self, path: &Path) -> io::Result<String>;
    fn write(&self, path: &Path, contents: &str) -> io::Result<()>;
}

/// Reference page policy, independent of the host filesystem.
struct ApiDocs<'host> {
    host: &'host dyn Host,
}

impl ApiDocs<'_> {
    /// Returns a summary of what was written or checked.
    fn run(&self, root: &Path, check: bool) -> Result<String, String> {
        let content = root.join(CONTENT);
        let pages = self
            .host
            .pages(&content)
            .map_err(|error| format!("Failed to list {}: {error}", content.display()))?;
        let mut errors = Vec::new();
        let (mut opted_in, mut number_count) = (0, 0);
        for path in pages {
            let name = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .display()
                .to_string();
            let page = self.read(&path)?;
            let Some(extra) = opted_in_page(&page).map_err(|error| format!("{name}: {error}"))?
            else {
                errors.extend(number::marker_lines(&page).into_iter().map(|line| {
                    format!(
                        "{name}:{line}: bound number marker `<!--=` on a page whose front matter \
                         does not start with `+++` and set `api_reference = true` under `[extra]`"
                    )
                }));
                continue;
            };
            opted_in += 1;
            let (rewrites, number_errors, bound) = self.numbers(root, &name, &page, &extra, check);
            number_count += bound;
            errors.extend(number_errors);
            if !check && !rewrites.is_empty() {
                let mut written = page;
                for (range, text) in rewrites.iter().rev() {
                    written.replace_range(range.clone(), text);
                }
                self.host
                    .write(&path, &written)
                    .map_err(|error| format!("Failed to write {name}: {error}"))?;
            }
        }
        if !errors.is_empty() {
            return Err(errors.join("\n"));
        }
        let verb = if check { "are current" } else { "written" };

        Ok(format!(
            "API reference numbers {verb} ({number_count} bound numbers on {opted_in} pages)."
        ))
    }

    /// Returns the rewrites of the numbers of `page` bound to constants of
    /// its `api_constants` files, in page order, with an error for each
    /// binding that fails or, under `check`, is stale, and how many numbers
    /// are bound.
    fn numbers(&self, root: &Path, name: &str, page: &str, extra: &Extra, check: bool) -> Numbers {
        let bindings = match number::bindings(page) {
            Ok(bindings) => bindings,
            Err(errors) => {
                return (
                    Vec::new(),
                    errors
                        .into_iter()
                        .map(|error| format!("{name}:{error}"))
                        .collect(),
                    0,
                );
            }
        };
        let mut errors = Vec::new();
        let mut constants = Constants::default();
        for file in &extra.api_constants {
            let relative = Path::new(file);
            if !relative_rust_file(relative) {
                errors.push(format!(
                    "{name}: `api_constants` names {file}, which is not a Rust file relative to \
                     the repository root"
                ));
                continue;
            }
            match self
                .read(&root.join(relative))
                .and_then(|text| parse_rust(&text, file))
            {
                Ok(parsed) => constants.add(file, parsed),
                Err(error) => errors.push(format!("{name}: {error}")),
            }
        }
        let mut rewrites = Vec::new();
        let bound = bindings.len();
        for binding in bindings {
            let written = &page[binding.number.clone()];
            let rewrite = constants.value(&binding.name).and_then(|value| {
                binding
                    .rewrite(written, value)
                    .map(|text| text.map(|text| (text, value)))
            });
            match rewrite {
                Ok(None) => {}
                Ok(Some((text, value))) => {
                    if check {
                        let unit = binding.unit.map_or_else(String::new, |(unit, _)| {
                            format!(" ({value} bytes, written in {unit})")
                        });
                        errors.push(format!(
                            "{name}:{}: {written} should be {text}, the value of `{}`{unit}; run \
                             `{REGENERATE}`",
                            binding.line, binding.name
                        ));
                    }
                    rewrites.push((binding.number, text));
                }
                Err(error) => errors.push(format!("{name}:{}: {error}", binding.line)),
            }
        }

        (rewrites, errors, bound)
    }

    fn read(&self, path: &Path) -> Result<String, String> {
        self.host
            .read(path)
            .map_err(|error| format!("Failed to read {}: {error}", path.display()))
    }
}

/// The rewrites of a page's bound numbers, its errors, and how many
/// numbers are bound.
type Numbers = (Vec<(Range<usize>, String)>, Vec<String>, usize);

/// Returns whether `path` names a Rust file, is relative, and stays inside
/// the repository.
fn relative_rust_file(path: &Path) -> bool {
    path.components()
        .all(|component| matches!(component, Component::Normal(_)))
        && path.extension().and_then(OsStr::to_str) == Some("rs")
}

/// What a page's TOML front matter says to this task.
#[derive(Deserialize)]
struct FrontMatter {
    #[serde(default)]
    extra: Extra,
}

/// The `[extra]` keys this task reads.
#[derive(Default, Deserialize)]
struct Extra {
    /// Rust files whose constants the page's numbers name, relative to the
    /// repository root.
    #[serde(default)]
    api_constants: Vec<String>,
    /// Whether the page holds bound numbers: only the boolean `true` opts
    /// in.
    #[serde(default)]
    api_reference: Option<toml::Value>,
}

/// Returns the `[extra]` keys of the TOML front matter of `page`, when it
/// sets `api_reference = true`.
fn opted_in_page(page: &str) -> Result<Option<Extra>, String> {
    let Some(front_matter) = page
        .strip_prefix("+++\n")
        .and_then(|rest| rest.split_once("\n+++"))
        .map(|(front_matter, _)| front_matter)
    else {
        return Ok(None);
    };
    let parsed: FrontMatter =
        toml::from_str(front_matter).map_err(|error| format!("invalid front matter: {error}"))?;

    Ok(Some(parsed.extra).filter(|extra| extra.api_reference == Some(toml::Value::Boolean(true))))
}

/// Host adapter; writing and check decisions remain in [`ApiDocs`].
struct RealHost;

impl Host for RealHost {
    fn pages(&self, directory: &Path) -> io::Result<Vec<PathBuf>> {
        let mut pages = Vec::new();
        let mut directories = vec![directory.to_path_buf()];
        while let Some(directory) = directories.pop() {
            for entry in std::fs::read_dir(directory)? {
                let path = entry?.path();
                if path.is_dir() {
                    directories.push(path);
                } else if path.extension().is_some_and(|extension| extension == "md") {
                    pages.push(path);
                }
            }
        }
        pages.sort();

        Ok(pages)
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
