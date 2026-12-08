//! The live check of the forge text cleaners against GitLab: the GitLab twin
//! of the GitHub steps, with a third step for the one edit a person makes.

mod api;
mod classify;
mod collect;
mod merged;
mod notes;
mod rich;
mod state;

pub(super) use classify::{Job as ClassifyJob, classify};
pub(super) use collect::{Job as CollectJob, collect};
pub(super) use rich::{Job as RichJob, rich};
