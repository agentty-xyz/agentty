//! Release planning and packaging of the binaries in a Cargo workspace on
//! GitHub, configured through `[workspace.metadata.release]`.
//!
//! The README next to this package's manifest is the public contract for
//! configuration, commands, and artifacts.

mod action_pin;
mod archive;
mod artifact;
mod assemble;
mod build;
mod changelog;
mod checksum;
mod cli;
mod config;
mod file_system;
mod glibc;
mod homebrew_formula;
mod npm_package;
mod plan;
mod prepare;
mod process;
mod release_note;
mod repository;
mod shell_installer;
mod tag;
mod target;
mod workflow;
mod workflow_config;
mod workspace;

pub(crate) use cli::{Command, run};
