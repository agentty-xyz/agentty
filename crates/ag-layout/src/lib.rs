//! The repository layout check: `apps/` holds the packages that build
//! binaries and `crates/` holds libraries.
//!
//! The check enforces the first two rules of the shared "Repository Layout"
//! standard:
//!
//! - every package under `apps/` builds at least one binary;
//! - no package under `crates/` is released as an app, depends on a package
//!   under `apps/`, builds no library, or builds a binary that its manifest
//!   does not declare under `[package.metadata.layout] helpers`.
//!
//! Packages outside both directories are not governed. Agentty's own
//! `xtask check-layout` and any workspace that imports Agentty's standards
//! run the same policy. A workspace calls [`check_workspace`] from its own
//! tooling, such as a maintenance binary, with this crate as a git dependency
//! of the Agentty repository. The lockfile pins the commit, so move it
//! together with the standards the workspace imports:
//!
//! ```toml
//! [dependencies]
//! ag-layout = { git = "https://github.com/agentty-xyz/agentty" }
//! ```
//!
//! ```no_run
//! if let Err(violations) = ag_layout::check_workspace() {
//!     eprintln!("{violations}");
//!     std::process::exit(1);
//! }
//! ```
//!
//! It runs `cargo metadata` in the current directory, which finds the
//! enclosing workspace. A caller that already holds the output of
//! `cargo metadata --no-deps --format-version 1` passes it to
//! [`check_metadata`] instead.

mod layout;
mod workspace;

pub use layout::check_metadata;
pub use workspace::check_workspace;
