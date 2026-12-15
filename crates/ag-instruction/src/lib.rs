//! The instruction integrity check: the paths, local links, aliases, and hook
//! names that a workspace's instruction files name must exist.
//!
//! [`check`] reads the Markdown files a caller selects and reports every
//! problem in one error, one line each: `path: message` for a missing root
//! guide or alias, `path:line: message` for the rest:
//!
//! - an inline-code path that starts with a verified prefix or equals a
//!   verified root file name must exist, and may instead exist below a second
//!   root;
//! - a local Markdown link or image must resolve to a file or directory below
//!   the root, relative to its document;
//! - each `AGENTS.md` must have a `CLAUDE.md` in its directory that is a
//!   symlink to it, and may not use parent-directory-relative paths, which
//!   keeps a guide valid wherever it is read;
//! - a `prek run <hook>` mention must name a hook of the caller's catalog.
//!
//! Paths in fenced code blocks and in text with doubled backticks are
//! examples and are skipped, as are placeholders such as `NNN_` and any path
//! with glob or template characters.
//!
//! The caller supplies everything workspace-specific through [`Policy`] and
//! the inventory of files, relative to the root, such as the output of
//! `git ls-files`. A workspace depends on this crate as a git dependency of
//! the Agentty repository from its own tooling, such as a maintenance
//! binary. The lockfile pins the commit.
//!
//! ```toml
//! [dependencies]
//! ag-instruction = { git = "https://github.com/agentty-xyz/agentty" }
//! ```
//!
//! ```no_run
//! use std::path::{Path, PathBuf};
//!
//! let policy = ag_instruction::Policy {
//!     documents: vec![PathBuf::from("NOTES.md")],
//!     files: vec!["INDEX.md".to_owned()],
//!     hooks: ["lint".to_owned()].into(),
//!     markdown_directories: vec![PathBuf::from("handbook")],
//!     prefixes: vec!["guide/".to_owned(), "tools/".to_owned()],
//!     second_root: None,
//! };
//! let inventory = [PathBuf::from("AGENTS.md"), PathBuf::from("CLAUDE.md")];
//! match ag_instruction::check(Path::new("."), &inventory, &policy) {
//!     Ok(count) => println!("{count} instruction files passed"),
//!     Err(findings) => {
//!         eprintln!("{findings}");
//!         std::process::exit(1);
//!     }
//! }
//! ```

mod check;
mod host;
mod policy;

pub use check::check;
pub use policy::Policy;
