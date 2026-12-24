//! The values, limits, and pure rules that Sync's stores and readers
//! compute alike: what a task, a milestone, an event, a roadmap, and a status
//! are as JSON, the limits their text and lists keep, the cleaning applied to
//! untrusted text, and the rules that decide a change of dependencies, links,
//! blocks, forecasts, repositories, ideas, workers, and usage reports.
//!
//! The crate holds data, names, and decisions only: no I/O, clock, storage,
//! or transport.

pub mod acceptance;
pub mod block;
pub mod calendar;
pub mod calibration;
pub mod checkpoint;
pub mod claim;
pub mod closing_check;
pub mod decision;
pub mod decision_change;
pub mod decision_record;
pub mod dependency;
pub mod edit;
pub mod error;
pub mod follow_up;
pub mod funnel;
pub mod health;
pub mod human_input;
pub mod idea;
pub mod limit;
pub mod link;
pub mod milestone;
pub mod model;
pub mod onboarding;
pub mod owner_queue;
pub mod person_input;
pub mod proposal;
pub mod repository;
pub mod review;
pub mod roadmap;
pub mod spike;
pub mod start;
pub mod text;
pub mod time_box;
pub mod timing;
pub mod usage;
pub mod worker;
