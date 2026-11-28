//! Relay that joins remote-control devices to Agentty instances, as a
//! library that a program embeds.
//!
//! An instance keeps one outbound control connection to the relay and dials
//! one more connection for each device, so it never accepts inbound traffic.
//! Devices and instances encrypt end to end; the relay copies bytes it cannot
//! read and keeps no state beyond the open connections.
//!
//! [`start`] serves these WebSocket endpoints:
//!
//! - [`REGISTER_PATH`]: an instance proves its key with the relay handshake of
//!   `ag-noise`, sent as three binary messages (instance, relay, instance). The
//!   relay answers with the text message [`REGISTERED_MESSAGE`], then sends one
//!   text message of [`STREAM_MESSAGE_PREFIX`] followed by a stream identifier
//!   for each device that connects. The instance identifier is the fingerprint
//!   of the proven key. Registering again replaces the earlier control
//!   connection. When the [`AdmissionPolicy`] passed to
//!   [`start_with_admission`] refuses the identifier, the relay closes the
//!   connection instead of confirming it; [`start`] admits every instance.
//! - [`CONNECT_PATH_PREFIX`] followed by an instance identifier: a device opens
//!   a stream. The upgrade is refused with `404` when no such instance is
//!   registered.
//! - [`ACCEPT_PATH_PREFIX`] followed by a stream identifier: the instance
//!   answers a stream. The upgrade is refused with `404` for an unknown or
//!   already answered stream.
//!
//! Once a stream is answered the relay forwards binary messages in both
//! directions until either side leaves, and closes both sides with the same
//! reason. When the relay closes a connection, it waits for the client to
//! answer its close frame before hanging up, for at most
//! [`RelayLimits::close_timeout`], so a client that keeps reading gets the
//! messages sent before the close, such as a refusal's reason. A client that
//! answers too late may lose them, and beyond [`RelayLimits::max_closing`]
//! or [`RelayLimits::max_closing_per_address`] closing connections the
//! relay offers its close frame once and hangs up at once, whether or not
//! the socket had room for it. A control connection
//! the instance ends itself, or an answer to a stream that has already
//! ended, is dropped without a close frame. `GET /healthz` answers `ok` for
//! liveness probes.
//!
//! The relay serves no page. The program that embeds it serves the web
//! client devices run, on its own origin, and the relay accepts device
//! streams whatever page opened them: the streams are encrypted end to end,
//! and each instance approves each device itself.
//!
//! [`RelayLimits`] bounds what clients hold once a request reaches the
//! relay. Besides those limits, the bytes waiting to be written to a client
//! that does not read are bounded. Each connection's write buffer is
//! limited to one message as large as its endpoint allows, 65,535 bytes on
//! a stream and 1,024 on a control connection, and one control frame, with
//! their headers, and one more control frame of at most 127 bytes waits in
//! a slot beside it. The pongs and other replies that the WebSocket library
//! queues on its own for such a client do not grow beyond that: those that
//! do not fit are dropped, except the newest, which waits in that slot.
//!
//! The relay does not cap plain TCP connections or slow request headers,
//! and it speaks unencrypted HTTP: run it behind a reverse proxy that
//! terminates TLS and limits connections.

mod admission;
mod close;
mod control;
mod limit;
mod peer;
mod registry;
mod server;
mod stream;

pub use admission::{AdmissionError, AdmissionPolicy};
pub use limit::RelayLimits;
pub use server::{
    ACCEPT_PATH_PREFIX, CONNECT_PATH_PREFIX, REGISTER_PATH, REGISTERED_MESSAGE, RelayConfig,
    RelayError, RelayHandle, STREAM_MESSAGE_PREFIX, start, start_with_admission,
};
