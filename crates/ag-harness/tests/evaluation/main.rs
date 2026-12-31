//! Graded evaluation of the texts the Harness and the router write to a
//! model: scripted proofs that run with every test, and an ignored run on a
//! live model.
#![cfg(test)]

mod agent;
mod case;
mod context;
mod delegate;
mod feedback;
mod guide;
mod history;
mod inventory;
mod live;
mod output;
mod provider;
#[path = "../support/repository.rs"]
mod repository_fixture;
mod tool;
