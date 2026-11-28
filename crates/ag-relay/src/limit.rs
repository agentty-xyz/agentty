//! Resource limits, the handshake limiter, and the per-stream byte budget.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::time::Instant;

/// Length of the window a [`ByteBudget`] counts bytes over.
const BUDGET_WINDOW: Duration = Duration::from_mins(1);

/// Resources one relay lets clients hold.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RelayLimits {
    /// Time an instance has to answer a device's stream.
    pub accept_timeout: Duration,
    /// Time the [`crate::AdmissionPolicy`] has to decide on one registration;
    /// a policy that has not answered by then refuses the instance. Agentty
    /// gives up on a registration that the relay has not confirmed within
    /// ten seconds, so keep this well below that.
    pub admission_timeout: Duration,
    /// Time one closing handshake may take in all, from sending the close
    /// frame until the client has answered it; the relay then hangs up.
    pub close_timeout: Duration,
    /// Time an instance has to finish its registration handshake.
    pub handshake_timeout: Duration,
    /// Bytes one stream may carry per minute, both directions combined,
    /// counting the payload of the pings and pongs its clients send as
    /// well as the messages it forwards. A stream that goes over it is
    /// closed, so the default leaves room for several full-size
    /// remote-control messages, such as ones carrying images, in one minute.
    pub max_bytes_per_minute: usize,
    /// Connections that may wait in a closing handshake at once. Each holds
    /// a read buffer while it waits. Beyond it, and beyond
    /// [`Self::max_closing_per_address`], the relay offers its close frame
    /// once and hangs up without waiting, so the frames it sent last may be
    /// lost. `0` switches the closing handshake off: every close then hangs
    /// up at once.
    pub max_closing: usize,
    /// Connections of one client address that may wait in a closing
    /// handshake at once, so one client cannot take every closing slot. `0`
    /// switches the closing handshake off as [`Self::max_closing`] does.
    pub max_closing_per_address: usize,
    /// Registrations that may be in progress at once, from the first
    /// handshake message until the admission decision.
    pub max_handshakes: usize,
    /// Registrations one client address may have in progress at once, so
    /// one client cannot take every handshake.
    pub max_handshakes_per_address: usize,
    /// Instances that may be registered at once.
    pub max_instances: usize,
    /// Instances one client address may register at once.
    pub max_instances_per_address: usize,
    /// Streams one instance may have open or waiting at once. A stream that
    /// has ended no longer counts while its two connections close; they count
    /// against [`Self::max_closing`] instead.
    pub max_streams_per_instance: usize,
    /// Interval between keepalive pings on every connection.
    pub ping_interval: Duration,
    /// Longest time [`crate::RelayHandle::shutdown`] takes in all: requests
    /// that have not become connections by then are dropped, and
    /// connections still closing then end on their own.
    pub shutdown_timeout: Duration,
    /// Time a peer has to take one message before the relay treats it as
    /// gone. Bounds every send outside a closing handshake, whose sends
    /// [`Self::close_timeout`] bounds, so a peer that stops reading cannot
    /// hold a connection open.
    pub write_timeout: Duration,
}

impl Default for RelayLimits {
    fn default() -> Self {
        Self {
            accept_timeout: Duration::from_secs(10),
            admission_timeout: Duration::from_secs(5),
            close_timeout: Duration::from_secs(1),
            handshake_timeout: Duration::from_secs(10),
            max_bytes_per_minute: 64 * 1024 * 1024,
            max_closing: 64,
            max_closing_per_address: 8,
            max_handshakes: 64,
            max_handshakes_per_address: 4,
            max_instances: 10_000,
            max_instances_per_address: 8,
            max_streams_per_instance: 8,
            ping_interval: Duration::from_secs(30),
            shutdown_timeout: Duration::from_secs(5),
            write_timeout: Duration::from_secs(10),
        }
    }
}

/// Counts what clients hold of one resource, such as registration
/// handshakes or closing connections, in total and per client address.
pub(crate) struct AddressLimiter {
    in_progress: Mutex<HashMap<IpAddr, usize>>,
    max_per_address: usize,
    max_total: usize,
}

impl AddressLimiter {
    /// Creates a limiter that allows `max_total` in all and
    /// `max_per_address` for each client address.
    pub(crate) fn new(max_total: usize, max_per_address: usize) -> Self {
        Self {
            in_progress: Mutex::new(HashMap::new()),
            max_per_address,
            max_total,
        }
    }

    /// Creates the limiter of registration handshakes in `limits`.
    pub(crate) fn handshakes(limits: &RelayLimits) -> Self {
        Self::new(limits.max_handshakes, limits.max_handshakes_per_address)
    }

    /// Creates the limiter of closing connections in `limits`.
    pub(crate) fn closing(limits: &RelayLimits) -> Self {
        Self::new(limits.max_closing, limits.max_closing_per_address)
    }

    /// Reserves one for `address` until the guard drops; `None` when the
    /// address or the relay already holds as many as allowed.
    pub(crate) fn reserve(self: &Arc<Self>, address: IpAddr) -> Option<AddressGuard> {
        let mut in_progress = self.lock();
        let total: usize = in_progress.values().sum();
        let from_address = in_progress.get(&address).copied().unwrap_or(0);
        if total >= self.max_total || from_address >= self.max_per_address {
            return None;
        }
        in_progress.insert(address, from_address + 1);

        Some(AddressGuard {
            address,
            limiter: Arc::clone(self),
        })
    }

    /// Locks the counts; a poisoned lock still holds consistent counts.
    fn lock(&self) -> MutexGuard<'_, HashMap<IpAddr, usize>> {
        self.in_progress
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

/// One reserved unit of an [`AddressLimiter`].
pub(crate) struct AddressGuard {
    address: IpAddr,
    limiter: Arc<AddressLimiter>,
}

impl Drop for AddressGuard {
    fn drop(&mut self) {
        let mut in_progress = self.limiter.lock();
        let remaining = in_progress
            .get(&self.address)
            .copied()
            .unwrap_or(0)
            .saturating_sub(1);
        if remaining == 0 {
            in_progress.remove(&self.address);
        } else {
            in_progress.insert(self.address, remaining);
        }
    }
}

/// Counts the bytes one stream carries in the current one-minute window.
pub(crate) struct ByteBudget {
    limit: usize,
    spent: usize,
    window_start: Instant,
}

impl ByteBudget {
    /// Starts a window that allows `limit` bytes.
    pub(crate) fn new(limit: usize) -> Self {
        Self {
            limit,
            spent: 0,
            window_start: Instant::now(),
        }
    }

    /// Records `bytes` and returns whether the stream is still within its
    /// budget. A new window starts once the current one is a minute old.
    pub(crate) fn spend(&mut self, bytes: usize) -> bool {
        let now = Instant::now();
        if now.duration_since(self.window_start) >= BUDGET_WINDOW {
            self.window_start = now;
            self.spent = 0;
        }
        self.spent = self.spent.saturating_add(bytes);

        self.spent <= self.limit
    }
}

#[cfg(test)]
#[path = "limit_test.rs"]
mod tests;
