//! One run of `agentty-vision review`: validate the settings, name the pull
//! request, build the GitHub client and the agent, review, and report.
//!
//! The run exits with [`SUCCESS`] when the review was posted or printed or
//! the pull request gets none, [`REVIEW_FAILED`] when the review failed or
//! its report could not be written, and [`INVALID`] when the settings or the
//! event are invalid, before anything is sent. A missing model key is found
//! only once the pull request gets a review, after it was read.

use std::fs::OpenOptions;
use std::io::{self, Write};
use std::path::Path;
use std::time::SystemTime;

use ag_vision::BoxError;
use ag_vision::github::GithubClient;

use crate::config::{Review, Settings, Source};
use crate::review::{Ended, Reviewer};
use crate::{event, summary};

/// The exit status of a run that did what it should.
pub(crate) const SUCCESS: u8 = 0;
/// The exit status of a run whose review failed.
pub(crate) const REVIEW_FAILED: u8 = 1;
/// The exit status of a run whose settings or event are invalid.
pub(crate) const INVALID: u8 = 2;

/// Runs `review`, writing the printed review and workflow commands to `out`
/// and the log to `err`, and returns the exit status.
pub(crate) async fn review(review: Review, out: &mut impl Write, err: &mut impl Write) -> u8 {
    let settings = match review.settings() {
        Ok(settings) => settings,
        Err(error) => return refuse(err, &error.into()),
    };
    let ended = match reviewed(&settings).await {
        Ok(ended) => ended,
        Err(error) => return refuse(err, &error),
    };

    report(&settings, &ended, out, err)
}

/// Reviews the pull request `settings` names.
///
/// # Errors
///
/// Returns an error when the event or the GitHub API URL cannot start a
/// review, or, once the pull request gets one, the model cannot.
async fn reviewed(settings: &Settings) -> Result<Ended, BoxError> {
    let event_name = settings.event_name.as_deref();
    let (pull_request, event_head) = match &settings.source {
        Source::PullRequest(pull_request) => {
            if event_name.is_some() {
                event::require_pull_request(event_name)?;
            }
            (pull_request.clone(), None)
        }
        Source::Event(path) => {
            let event = event::read(path, event_name)?;
            if !settings.actions.contains(&event.action) {
                return Ok(Ended::Ignored {
                    action: event::printable(&event.action),
                });
            }
            (event.pull_request, Some(event.head))
        }
    };
    let github = GithubClient::new(&settings.api_url, settings.token.clone())?;
    let reviewer = Reviewer {
        approve: settings.approve,
        dry_run: settings.dry_run,
        github: &github,
        head: settings.head.as_ref().or(event_head.as_ref()),
        limits: settings.limits,
        login: &settings.reviewer,
        notice: settings.notice.as_ref(),
        now: SystemTime::now,
        tree: &settings.tree,
    };

    reviewer
        .review(&pull_request, || settings.model.agent())
        .await
}

/// Writes how the run ended and returns its exit status.
fn report(settings: &Settings, ended: &Ended, out: &mut impl Write, err: &mut impl Write) -> u8 {
    let notice = settings.notice.as_ref();
    if let Ended::Printed { body, .. } = ended {
        let _ = writeln!(out, "{body}");
    }
    let _ = writeln!(err, "{}", summary::line(ended, notice));
    if let Ended::Failed { detail, .. } = ended {
        let _ = writeln!(err, "{}: {detail}", crate::review::NAME);
    }
    if settings.annotate {
        let _ = writeln!(out, "{}", summary::annotation(ended, notice));
    }
    if let Some(path) = &settings.step_summary
        && let Err(error) = append(path, &summary::step_summary(ended, notice))
    {
        let _ = writeln!(err, "the step summary could not be written: {error}");

        return REVIEW_FAILED;
    }

    if ended.succeeded() {
        SUCCESS
    } else {
        REVIEW_FAILED
    }
}

/// Appends `section` to the file at `path`, creating it.
fn append(path: &Path, section: &str) -> io::Result<()> {
    OpenOptions::new()
        .append(true)
        .create(true)
        .open(path)?
        .write_all(section.as_bytes())
}

/// Writes why the run cannot start and returns [`INVALID`].
fn refuse(err: &mut impl Write, error: &BoxError) -> u8 {
    let _ = writeln!(err, "agentty-vision: {error}");

    INVALID
}

#[cfg(test)]
#[path = "run_test.rs"]
mod tests;
