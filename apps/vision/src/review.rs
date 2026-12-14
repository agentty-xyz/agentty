//! One review of one pull request: read it, skip it when it gets none, run
//! the agent over the checked-out head under the run's limits, and post its
//! body as a comment or an approval, or print it on a dry run.
//!
//! A pull request gets no review when it is closed, a bot opened it, it is
//! a draft or comes from a fork, its head moved past the checked-out
//! commit, this reviewer already posted a review of its head commit, or its
//! diff is larger than the run reviews. The agent is built only once a pull
//! request gets a review. A GitHub request that fails for a reason that may
//! pass is tried again after a short wait, or after the wait a rate limit
//! asks for when it is short; a post that may have landed is looked for
//! before it is sent again.

use std::collections::BTreeMap;
use std::num::{NonZeroU32, NonZeroU64};
use std::path::Path;
use std::time::{Duration, SystemTime};

use ag_vision::BoxError;
use ag_vision::agent::{AgentRequest, Failure, ReviewAgent};
use ag_vision::github::{
    Diff, GithubError, PostedReview, PullRequestHost, PullRequestRef, ReviewEvent,
};
use ag_vision::prompt::{PullRequestText, review_prompt};
use ag_vision::render::{HeadSha, review_body, with_head_marker};
use ag_vision::report::{ContextScope, Notice, Skip};
use ag_vision::tool::ReviewTree;

/// The name the program reviews under, as its job and check show it.
pub(crate) const NAME: &str = "Agentty Vision";

/// Waits before the second and the third attempt of a GitHub request that
/// failed for a reason that may pass.
const RETRY_DELAYS: [Duration; 2] = [Duration::from_secs(1), Duration::from_secs(2)];
/// The longest wait a rate limit may ask for before a request is given up.
const MAX_RETRY_WAIT: Duration = Duration::from_mins(1);
/// What a review of the checked-out head can read.
const SCOPE: ContextScope = ContextScope::Repository;

/// What one review may use.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Limits {
    /// Tokens the model's context may hold.
    pub(crate) context_tokens: NonZeroU64,
    /// What the review may cost, in micro-USD.
    pub(crate) cost_micro_usd: u64,
    /// The largest diff reviewed, in bytes.
    pub(crate) max_diff_bytes: u64,
    /// Model requests the review may make.
    pub(crate) max_model_turns: NonZeroU32,
    /// How long the model may take.
    pub(crate) wall_time: Duration,
}

/// What the agent's run used, without anything it read or wrote.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Figures {
    /// The run's cost, when the model is priced.
    pub(crate) cost_micro_usd: Option<u64>,
    /// Model requests the run made.
    pub(crate) model_turns: u64,
    /// Tool calls by tool name.
    pub(crate) tool_calls: BTreeMap<String, u64>,
}

/// How a run ended.
#[derive(Debug)]
pub(crate) enum Ended {
    /// The review was posted.
    Submitted {
        /// What the run used.
        figures: Figures,
        /// The posted review.
        review: PostedReview,
    },
    /// The review was printed instead of posted.
    Printed {
        /// The body that would have been posted, with its marker.
        body: String,
        /// What the run used.
        figures: Figures,
    },
    /// This reviewer already posted a review of the head commit.
    AlreadyReviewed(PostedReview),
    /// The pull request's head moved past the checked-out commit.
    Moved,
    /// The pull request gets no review.
    Skipped(Skip),
    /// The event's action is not one the run reviews.
    Ignored {
        /// The action, as [`crate::event::printable`] shows it.
        action: String,
    },
    /// The review could not be finished.
    Failed {
        /// What stopped it, for the log only.
        detail: String,
        /// Why, as the report says it.
        failure: Failure,
        /// What the run used, when the agent ran.
        figures: Option<Figures>,
    },
}

impl Ended {
    /// Returns whether the run did what it should: anything but a failure.
    pub(crate) fn succeeded(&self) -> bool {
        !matches!(self, Self::Failed { .. })
    }
}

/// Reviews a pull request through one GitHub client.
pub(crate) struct Reviewer<'run> {
    /// Whether to approve instead of comment.
    pub(crate) approve: bool,
    /// Whether to print the review instead of posting it.
    pub(crate) dry_run: bool,
    /// GitHub.
    pub(crate) github: &'run dyn PullRequestHost,
    /// The commit the tree holds, when it is known.
    pub(crate) head: Option<&'run HeadSha>,
    /// What one review may use.
    pub(crate) limits: Limits,
    /// The login the token posts as.
    pub(crate) login: &'run str,
    /// The sentence every review leads with, if any.
    pub(crate) notice: Option<&'run Notice>,
    /// The clock a rate limit's reset is measured by.
    pub(crate) now: fn() -> SystemTime,
    /// The checked-out head commit.
    pub(crate) tree: &'run Path,
}

impl Reviewer<'_> {
    /// Reviews `pull_request` with the agent `agent` builds once it gets a
    /// review, and says how the run ended.
    ///
    /// # Errors
    ///
    /// Returns `agent`'s error when the pull request gets a review and no
    /// agent can be built for it.
    pub(crate) async fn review(
        &self,
        pull_request: &PullRequestRef,
        agent: impl FnOnce() -> Result<ReviewAgent, BoxError>,
    ) -> Result<Ended, BoxError> {
        Ok(match self.prepare(pull_request).await {
            Ok(Prepared::Review(review)) => self.run(pull_request, &review, &agent()?).await,
            Ok(Prepared::Ended(ended)) => ended,
            Err(error) => Ended::Failed {
                detail: error.to_string(),
                failure: Failure::Github,
                figures: None,
            },
        })
    }

    /// Reads `pull_request` and its diff, or says why it gets no review.
    async fn prepare(&self, pull_request: &PullRequestRef) -> Result<Prepared, GithubError> {
        let details = self
            .with_retries(|| self.github.pull_request(pull_request))
            .await?;
        let skip = if !details.open {
            Some(Skip::Closed)
        } else if details.author.as_ref().is_some_and(|author| author.bot) {
            Some(Skip::BotAuthor)
        } else if details.draft {
            Some(Skip::Draft)
        } else if details.from_fork {
            Some(Skip::Fork)
        } else {
            None
        };
        if let Some(skip) = skip {
            return Ok(Prepared::Ended(Ended::Skipped(skip)));
        }
        let head = details.head_sha;
        if self.head.is_some_and(|checked_out| *checked_out != head) {
            return Ok(Prepared::Ended(Ended::Moved));
        }
        let earlier = self
            .with_retries(|| self.github.marked_review(pull_request, &head, self.login))
            .await?;
        if let Some(review) = earlier {
            return Ok(Prepared::Ended(Ended::AlreadyReviewed(review)));
        }
        let diff = match self.with_retries(|| self.github.diff(pull_request)).await? {
            Diff::Text(diff) => diff,
            Diff::TooLarge => return Ok(Prepared::Ended(Ended::Skipped(Skip::DiffNotRendered))),
        };
        let bytes = u64::try_from(diff.len()).unwrap_or(u64::MAX);
        if bytes > self.limits.max_diff_bytes {
            return Ok(Prepared::Ended(Ended::Skipped(Skip::DiffTooLarge {
                bytes,
                limit: self.limits.max_diff_bytes,
            })));
        }

        Ok(Prepared::Review(PreparedReview {
            description: details.description,
            diff,
            head,
            title: details.title,
        }))
    }

    /// Runs `agent` on `review` and posts or prints its body.
    async fn run(
        &self,
        pull_request: &PullRequestRef,
        review: &PreparedReview,
        agent: &ReviewAgent,
    ) -> Ended {
        let tree = match ReviewTree::new(self.tree) {
            Ok(tree) => tree,
            Err(error) => {
                return Ended::Failed {
                    detail: error.to_string(),
                    failure: Failure::Storage,
                    figures: None,
                };
            }
        };
        let input = review_prompt(
            &PullRequestText {
                description: &review.description,
                diff: &review.diff,
                title: &review.title,
            },
            self.tree,
            SCOPE,
            self.limits.max_model_turns.get(),
        );
        let run = agent
            .review(AgentRequest {
                context_tokens: self.limits.context_tokens,
                cost_limit_micro_usd: self.limits.cost_micro_usd,
                input,
                max_model_turns: self.limits.max_model_turns,
                max_wall_time: self.limits.wall_time,
                tree,
            })
            .await;
        let figures = Figures {
            cost_micro_usd: run.cost_micro_usd,
            model_turns: run.model_turns,
            tool_calls: run.tool_calls,
        };
        let output = match run.result {
            Ok(output) => output,
            Err(failure) => {
                return Ended::Failed {
                    detail: failure.error.to_string(),
                    failure: failure.reason,
                    figures: Some(figures),
                };
            }
        };
        let body = review_body(&output, SCOPE, NAME, self.notice);
        if self.dry_run {
            return Ended::Printed {
                body: with_head_marker(&body, &review.head),
                figures,
            };
        }

        match self.post(pull_request, &review.head, &body).await {
            Ok(review) => Ended::Submitted { figures, review },
            Err(error) => Ended::Failed {
                detail: error.to_string(),
                failure: Failure::Github,
                figures: Some(figures),
            },
        }
    }

    /// Posts `body` on `head`, and, when a post fails for a reason that may
    /// pass, looks for it before sending it again.
    async fn post(
        &self,
        pull_request: &PullRequestRef,
        head: &HeadSha,
        body: &str,
    ) -> Result<PostedReview, GithubError> {
        let event = if self.approve {
            ReviewEvent::Approve
        } else {
            ReviewEvent::Comment
        };
        let mut delays = RETRY_DELAYS.into_iter();
        loop {
            let error = match self
                .github
                .post_review(pull_request, head, body, event)
                .await
            {
                Ok(review) => return Ok(review),
                Err(error) => error,
            };
            let Some(wait) = delays
                .next()
                .and_then(|delay| self.retry_wait(&error, delay))
            else {
                return Err(error);
            };
            tokio::time::sleep(wait).await;
            let landed = self
                .with_retries(|| self.github.marked_review(pull_request, head, self.login))
                .await?;
            if let Some(review) = landed {
                return Ok(review);
            }
        }
    }

    /// Calls `call`, and again after each of [`RETRY_DELAYS`] while it fails
    /// for a reason that may pass.
    async fn with_retries<Value, Call>(
        &self,
        mut call: impl FnMut() -> Call,
    ) -> Result<Value, GithubError>
    where
        Call: Future<Output = Result<Value, GithubError>>,
    {
        for delay in RETRY_DELAYS {
            let error = match call().await {
                Ok(value) => return Ok(value),
                Err(error) => error,
            };
            let Some(wait) = self.retry_wait(&error, delay) else {
                return Err(error);
            };
            tokio::time::sleep(wait).await;
        }

        call().await
    }

    /// Returns how long to wait before trying a request that failed with
    /// `error` again: the wait a rate limit asks for, else `delay`; or
    /// `None` when it should not be tried again.
    fn retry_wait(&self, error: &GithubError, delay: Duration) -> Option<Duration> {
        if !error.is_transient() {
            return None;
        }
        let wait = error.rate_limit_wait((self.now)()).unwrap_or(delay);

        (wait <= MAX_RETRY_WAIT).then_some(wait)
    }
}

/// What a review needs once the pull request gets one.
enum Prepared {
    /// Review it.
    Review(PreparedReview),
    /// It gets none.
    Ended(Ended),
}

/// The pull request's text and head commit.
struct PreparedReview {
    description: String,
    diff: String,
    head: HeadSha,
    title: String,
}

#[cfg(test)]
#[path = "review_test.rs"]
mod tests;
