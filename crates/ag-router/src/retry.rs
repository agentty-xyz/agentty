//! Retry policy of one provider's requests: which transient failures are
//! retried, how often, and how long each retry waits, and the observer told
//! about each retry before its wait.

use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use reqwest::StatusCode;
use reqwest::header::HeaderMap;

use crate::rate_limit;

/// HTTP status of an overloaded provider, such as Anthropic's
/// `overloaded_error`.
const OVERLOADED: u16 = 529;

/// Ceiling of the doubling backoff between retries of a rate limit that
/// reports no reset, unless the policy's own backoff ceiling is higher:
/// long enough to cross a one-minute window in a few requests, short enough
/// to notice soon after it clears.
const RATE_LIMIT_MAX_BACKOFF: Duration = Duration::from_secs(30);

/// Most rate-limit retries of one call, which bounds a policy whose jitter
/// shrinks every wait to nothing; the total wait ends an ordinary call
/// first.
const RATE_LIMIT_MAX_RETRIES: u32 = 30;

/// Longest margin waited past a reported reset, spread by the policy's
/// jitter, so the retry does not arrive as the window turns over.
const RATE_LIMIT_RESET_MARGIN: Duration = Duration::from_secs(1);

/// Transient failure a [`RetryPolicy`] may retry.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
#[non_exhaustive]
pub enum RetryKind {
    /// HTTP `429` without a spent-quota marker; a `429` reporting a spent
    /// quota is never retried.
    RateLimited,
    /// HTTP `500`, `502`, `503`, or `504`.
    ServerError,
    /// HTTP `529`, an overloaded provider.
    Overloaded,
    /// The connection failed before any response, or a streamed response
    /// dropped or closed before any of its output arrived; a timed-out
    /// request is never retried, since a slow model would likely time out
    /// again.
    Connection,
}

impl RetryKind {
    /// Returns the kind of an unsuccessful `status`, or `None` when no
    /// policy retries it.
    pub(crate) fn of_status(status: StatusCode) -> Option<Self> {
        match status.as_u16() {
            429 => Some(Self::RateLimited),
            500 | 502 | 503 | 504 => Some(Self::ServerError),
            OVERLOADED => Some(Self::Overloaded),
            _ => None,
        }
    }

    /// Returns this kind's bit in [`RetryPolicy`]'s retried set.
    const fn bit(self) -> u8 {
        match self {
            Self::RateLimited => 1,
            Self::ServerError => 1 << 1,
            Self::Overloaded => 1 << 2,
            Self::Connection => 1 << 3,
        }
    }
}

/// Random spread applied to each computed backoff, so concurrent clients
/// limited together do not retry together. A provider-declared
/// `Retry-After` is never shortened by it.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[non_exhaustive]
pub enum Jitter {
    /// Wait exactly the computed backoff.
    #[default]
    None,
    /// Wait a uniformly random delay between zero and the backoff.
    Full,
    /// Wait half the backoff plus a uniformly random delay up to the other
    /// half.
    Equal,
}

impl Jitter {
    /// Spreads `backoff` by `sample`, a value in `[0, 1)`.
    pub(crate) fn apply(self, backoff: Duration, sample: f64) -> Duration {
        let sample = sample.clamp(0.0, 1.0);
        match self {
            Self::None => backoff,
            Self::Full => backoff.mul_f64(sample),
            Self::Equal => {
                let half = backoff / 2;

                half + backoff.saturating_sub(half).mul_f64(sample)
            }
        }
    }
}

/// How a provider's failed requests are retried.
///
/// The default retries every [`RetryKind`]: a server error (`500`,
/// `502`-`504`) or an overloaded `529` up to five times, two connection
/// failures, including a stream that drops before any output, and a `429`
/// without a spent-quota marker until its limit clears. Each retry of a
/// server error or overload waits an exponential backoff from one second,
/// doubled per retry, capped at five seconds, and spread by
/// [`Jitter::Equal`], or the provider's `Retry-After`, given as
/// delta-seconds or an HTTP date and capped at sixty seconds, whichever is
/// longer. A spent quota (`402`, or a `429` reporting one) and a timed-out
/// request are never retried, and a stream that drops once any of its
/// output arrived is never sent again. [`Self::with_retried`] turns kinds
/// off.
///
/// A rate limit is waited out, since waiting is what clears it. Each retry
/// of a `429` waits until the reset the response reports plus a jittered
/// margin of up to a second: its `Retry-After`, or else the reset of the
/// limit its headers report spent, among `x-ratelimit-reset-requests` and
/// `x-ratelimit-reset-tokens` (durations such as `6m0s`), the
/// `anthropic-ratelimit-*-reset` headers (RFC 3339), and
/// `x-ratelimit-reset` (seconds from now, or Unix seconds or
/// milliseconds), or the soonest of them when none reports itself spent.
/// They are read from the headers or from the headers a gateway echoes in
/// a JSON error body, and a reset given as a time against the response's
/// `Date`. Without a reported reset it waits the backoff, doubled up to
/// thirty seconds.
///
/// One call waits on rate limits for at most
/// [`Self::with_max_rate_limit_wait`] in total, fifteen minutes by default,
/// of which at most [`Self::with_max_rate_limit_backoff_wait`], five
/// minutes by default, on backoff with no reported reset, and retries them
/// at most thirty times. A reported reset past what is left of the total
/// fails the request at once with the reset in its error.
///
/// Server errors and overloads, rate limits, and connection failures have
/// separate budgets: a call sends at most [`Self::with_max_attempts`]
/// requests answered with a server error or overload, and retries at most
/// [`Self::with_max_connection_retries`] connection failures beside them.
///
/// A transient failure a provider reports inside a stream it answered with
/// `200`, such as an Anthropic `overloaded_error` event or a Chat
/// Completions `error` whose code is `504`, is retried as the status it
/// stands for and counts against that status's budget, even after output
/// arrived: the failed response is discarded, nothing of it reaches the
/// completion, and [`crate::CompletionMetadata::discarded_usage`] keeps the
/// usage it reported. The retry reported to the [`RetryObserver`] tells a
/// host to drop the deltas it was given for that response. A Chat
/// Completions response that finishes for `error` and reports no error is
/// retried the same way, as a `500`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct RetryPolicy {
    base_delay: Duration,
    jitter: Jitter,
    max_attempts: u32,
    max_backoff: Duration,
    max_connection_retries: u32,
    max_rate_limit_backoff_wait: Duration,
    max_rate_limit_wait: Duration,
    max_retry_after: Duration,
    /// The [`RetryKind::bit`]s of the retried kinds.
    retried: u8,
}

impl RetryPolicy {
    /// Returns a policy that retries nothing, with the default delays and
    /// budgets for any kind [`Self::with_retried`] turns back on.
    pub fn none() -> Self {
        Self {
            retried: 0,
            ..Self::default()
        }
    }

    /// Sets the backoff before the first status retry, doubled for each
    /// later one; a connection retry waits it undoubled.
    #[must_use]
    pub fn with_base_delay(mut self, base_delay: Duration) -> Self {
        self.base_delay = base_delay;

        self
    }

    /// Sets the random spread of each computed backoff.
    #[must_use]
    pub fn with_jitter(mut self, jitter: Jitter) -> Self {
        self.jitter = jitter;

        self
    }

    /// Sets the most requests one call sends while each is answered with a
    /// retried server error or overload, the first included, so at most
    /// `max_attempts - 1` such retries; `0` reads as `1`, retrying none.
    /// Rate-limit and connection retries do not count against it.
    #[must_use]
    pub fn with_max_attempts(mut self, max_attempts: u32) -> Self {
        self.max_attempts = max_attempts.max(1);

        self
    }

    /// Sets the ceiling of the exponential backoff.
    #[must_use]
    pub fn with_max_backoff(mut self, max_backoff: Duration) -> Self {
        self.max_backoff = max_backoff;

        self
    }

    /// Sets how many connection failures one call retries, beside its
    /// status attempts; they are retried only while
    /// [`RetryKind::Connection`] is, so `0` and turning that kind off both
    /// disable them.
    #[must_use]
    pub fn with_max_connection_retries(mut self, max_connection_retries: u32) -> Self {
        self.max_connection_retries = max_connection_retries;

        self
    }

    /// Sets how much of [`Self::with_max_rate_limit_wait`] one call may
    /// spend on backoff between `429` retries whose responses report no
    /// reset; once it is spent, such a `429` fails the call. Zero retries
    /// only rate limits that report their reset.
    #[must_use]
    pub fn with_max_rate_limit_backoff_wait(
        mut self,
        max_rate_limit_backoff_wait: Duration,
    ) -> Self {
        self.max_rate_limit_backoff_wait = max_rate_limit_backoff_wait;

        self
    }

    /// Sets how long one call waits on rate limits in total, across all its
    /// `429` retries; a `429` whose reported reset lies past what is left
    /// of it fails the call, as does one arriving once it is spent. Zero
    /// retries no rate limit.
    #[must_use]
    pub fn with_max_rate_limit_wait(mut self, max_rate_limit_wait: Duration) -> Self {
        self.max_rate_limit_wait = max_rate_limit_wait;

        self
    }

    /// Sets the ceiling of the `Retry-After` a server error or overload
    /// declares, so an unbounded instruction is not honored. A rate limit's
    /// reset is bounded by [`Self::with_max_rate_limit_wait`] instead.
    #[must_use]
    pub fn with_max_retry_after(mut self, max_retry_after: Duration) -> Self {
        self.max_retry_after = max_retry_after;

        self
    }

    /// Sets whether failures of `kind` are retried.
    #[must_use]
    pub fn with_retried(mut self, kind: RetryKind, retried: bool) -> Self {
        if retried {
            self.retried |= kind.bit();
        } else {
            self.retried &= !kind.bit();
        }

        self
    }

    /// Returns whether a call that already retried `status_retries` server
    /// errors and overloads and `connection_retries` connection failures
    /// may retry a failure of `kind`. A rate limit is allowed whenever its
    /// kind is retried; [`Self::rate_limit_delay`] bounds it.
    pub(crate) fn allows(
        &self,
        kind: RetryKind,
        status_retries: u32,
        connection_retries: u32,
    ) -> bool {
        let within_budget = match kind {
            RetryKind::Connection => connection_retries < self.max_connection_retries,
            RetryKind::ServerError | RetryKind::Overloaded => {
                status_retries.saturating_add(1) < self.max_attempts
            }
            RetryKind::RateLimited => true,
        };

        self.retried & kind.bit() != 0 && within_budget
    }

    /// Returns the provider's `Retry-After` in `headers`, read as
    /// delta-seconds or an HTTP date relative to `now`, capped at the
    /// policy's ceiling; a date already past reads as zero, and any other
    /// value as absent.
    pub(crate) fn retry_after(&self, headers: &HeaderMap, now: SystemTime) -> Option<Duration> {
        rate_limit::retry_after(headers, now).map(|delay| delay.min(self.max_retry_after))
    }

    /// Returns the wait before retry `retry`, counted from zero, of a
    /// server error or overload: the capped exponential backoff, spread by
    /// `sample`, or `retry_after` when longer.
    pub(crate) fn status_delay(
        &self,
        retry: u32,
        retry_after: Option<Duration>,
        sample: f64,
    ) -> Duration {
        retry_after.unwrap_or_default().max(
            self.jitter
                .apply(self.backoff(retry, self.max_backoff), sample),
        )
    }

    /// Returns the wait before rate-limit retry `retry`, counted from zero,
    /// of a call that already waited `waited` on rate limits, `backoff_waited`
    /// of it on backoff, or `None` when the call must fail instead: it
    /// spent its retries or its total wait, the reported `reset` lies past
    /// what is left of the total, or the backoff sets the wait and its
    /// share of the total is spent.
    ///
    /// The wait runs until `reset` plus a margin spread by `sample`, and at
    /// least the backoff, doubled up to [`RATE_LIMIT_MAX_BACKOFF`] and
    /// spread by `sample`, so a provider reporting a reset already past is
    /// still asked ever more slowly. It never passes what is left of the
    /// total or, when the backoff sets it as
    /// [`Self::is_rate_limit_backoff`] tells, of the backoff's share.
    pub(crate) fn rate_limit_delay(
        &self,
        retry: u32,
        waited: Duration,
        backoff_waited: Duration,
        reset: Option<Duration>,
        sample: f64,
    ) -> Option<Duration> {
        let total_left = self.max_rate_limit_wait.saturating_sub(waited);
        let remaining = if self.is_rate_limit_backoff(retry, reset, sample) {
            total_left.min(
                self.max_rate_limit_backoff_wait
                    .saturating_sub(backoff_waited),
            )
        } else {
            total_left
        };
        if retry >= RATE_LIMIT_MAX_RETRIES
            || remaining.is_zero()
            || reset.is_some_and(|reset| reset > total_left)
        {
            return None;
        }
        let (after_reset, backoff) = self.rate_limit_waits(retry, reset, sample);

        Some(after_reset.unwrap_or_default().max(backoff).min(remaining))
    }

    /// Returns whether the backoff, not the reported `reset`, sets the wait
    /// before rate-limit retry `retry`: no reset is reported, or it lies
    /// closer than the backoff, as one already past does. Such a wait
    /// spends the backoff's share of the total, so a provider whose resets
    /// say nothing is not retried for longer than one that reports none.
    pub(crate) fn is_rate_limit_backoff(
        &self,
        retry: u32,
        reset: Option<Duration>,
        sample: f64,
    ) -> bool {
        let (after_reset, backoff) = self.rate_limit_waits(retry, reset, sample);

        after_reset.is_none_or(|after_reset| backoff > after_reset)
    }

    /// Returns the wait before a connection retry: the base delay, spread
    /// by `sample`.
    pub(crate) fn connection_delay(&self, sample: f64) -> Duration {
        self.jitter
            .apply(self.base_delay.min(self.max_backoff), sample)
    }

    /// Returns the two waits rate-limit retry `retry` chooses the longer
    /// of, each spread by `sample`: until the reported `reset` plus its
    /// margin, when one is reported, and the backoff.
    fn rate_limit_waits(
        &self,
        retry: u32,
        reset: Option<Duration>,
        sample: f64,
    ) -> (Option<Duration>, Duration) {
        let after_reset = reset
            .map(|reset| reset.saturating_add(self.jitter.apply(RATE_LIMIT_RESET_MARGIN, sample)));
        let backoff = self.backoff(retry, self.max_backoff.max(RATE_LIMIT_MAX_BACKOFF));

        (after_reset, self.jitter.apply(backoff, sample))
    }

    /// Returns the base delay doubled `retry` times, capped at `ceiling`.
    fn backoff(&self, retry: u32, ceiling: Duration) -> Duration {
        self.base_delay
            .saturating_mul(1_u32 << retry.min(31))
            .min(ceiling)
    }
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            base_delay: Duration::from_secs(1),
            jitter: Jitter::Equal,
            max_attempts: 6,
            max_backoff: Duration::from_secs(5),
            max_connection_retries: 2,
            max_rate_limit_backoff_wait: Duration::from_mins(5),
            max_rate_limit_wait: Duration::from_mins(15),
            max_retry_after: Duration::from_mins(1),
            retried: RetryKind::RateLimited.bit()
                | RetryKind::ServerError.bit()
                | RetryKind::Overloaded.bit()
                | RetryKind::Connection.bit(),
        }
    }
}

/// One retry a transport is about to wait for, reported to a
/// [`RetryObserver`]. The response the failed request was streaming, if
/// any, is discarded: the deltas reported for it are no part of the
/// completion, and the retried response reports its own from the start.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct RetryNotice {
    /// How long the transport waits before sending the retry.
    pub after: Duration,
    /// One-based number of this retry within its call, counting status and
    /// connection retries together.
    pub attempt: u32,
    /// The failure being retried.
    pub kind: RetryKind,
    /// HTTP status of the failed response, or `None` for a connection
    /// failure.
    pub status: Option<u16>,
}

/// Observer told about each retry before its wait, such as a host that
/// shows a run waiting out a rate limit.
#[async_trait]
pub trait RetryObserver: Send + Sync {
    /// Reports `notice`; the transport waits for this call before its
    /// delay, and cancelling the request while either runs stops the call.
    async fn retrying(&self, notice: RetryNotice);
}

#[cfg(test)]
#[path = "retry_test.rs"]
mod tests;
