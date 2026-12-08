//! The live check of the forge text cleaners: `collect` sends every hostile
//! input of the corpus through a private throwaway GitHub repository, cleaned
//! and raw as the control, and saves what GitHub rendered and did; `classify`
//! turns those snapshots into the observations the fixture test reads.
//!
//! Every file the commands touch lives in one directory the caller names, and
//! every other argument is validated before it reaches a path, a branch, an
//! API path, or a process. Processes receive their arguments one by one, never
//! through a shell.

mod checkout;
mod classify;
mod collect;
mod confine;
mod corpus;
mod github;
mod gitlab;
mod host;
mod html;
mod observation;
mod state;
mod task;
mod timeline;

pub(crate) use task::{Options, run};

#[cfg(test)]
mod scripted_test;
