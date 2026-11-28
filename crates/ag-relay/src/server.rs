//! Listener, routes, and the state every connection shares.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::ws::{WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, Path, State};
use axum::http::{HeaderMap, HeaderName, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::{Instant, timeout_at};

use crate::admission::{AdmissionPolicy, AdmitAll};
use crate::limit::{AddressLimiter, RelayLimits};
use crate::peer::Peer;
use crate::registry::Registry;
use crate::{control, stream};

/// Path of the instance control connection.
pub const REGISTER_PATH: &str = "/v1/register";
/// Path prefix a device completes with an instance identifier.
pub const CONNECT_PATH_PREFIX: &str = "/v1/connect/";
/// Path prefix an instance completes with a stream identifier.
pub const ACCEPT_PATH_PREFIX: &str = "/v1/accept/";
/// Text message that confirms a registration.
pub const REGISTERED_MESSAGE: &str = "registered";
/// Prefix of the text message that announces a stream identifier.
pub const STREAM_MESSAGE_PREFIX: &str = "stream ";

/// Largest control frame the relay writes, such as a pong, in bytes: a
/// two-byte header and at most 125 bytes of payload.
const CONTROL_FRAME_BYTES: usize = 127;
/// Largest message on a control connection, in bytes. Handshake messages
/// are far smaller.
const CONTROL_MESSAGE_BYTES: usize = 1024;
/// Stand-in for a shutdown deadline too far away for the clock, about
/// thirty years, as Tokio itself uses.
const FAR_FUTURE: Duration = Duration::from_hours(24 * 365 * 30);
/// Largest frame header the relay writes, in bytes: two bytes and an
/// eight-byte length, since frames a server sends carry no mask.
const FRAME_HEADER_BYTES: usize = 10;
/// Largest message on a stream, in bytes: one Noise message.
const STREAM_MESSAGE_BYTES: usize = 65_535;

/// Listener settings.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RelayConfig {
    /// Address to bind; port `0` selects a free port.
    pub bind_addr: SocketAddr,
    /// Header that holds the client address, such as `X-Real-IP`. Set it only
    /// behind a reverse proxy that overwrites the header on every request;
    /// otherwise clients choose the address their limits count against.
    /// Without it, or when the header is missing or not one address, the
    /// connection's peer address is used. Limits count an IPv6 client by its
    /// `/64` network, because one host usually holds a whole one.
    pub client_address_header: Option<String>,
    /// Resources clients may hold.
    pub limits: RelayLimits,
}

/// Failure starting the relay.
#[derive(Debug, thiserror::Error)]
pub enum RelayError {
    /// The listener address could not be bound.
    #[error("Cannot bind the relay listener: {0}")]
    Bind(#[source] std::io::Error),
    /// [`RelayConfig::client_address_header`] is not a valid header name.
    #[error("Client address header is not a valid header name")]
    InvalidHeaderName,
}

/// Starts the relay on `config.bind_addr`, admitting every instance, and
/// returns its control handle.
///
/// # Errors
///
/// Returns [`RelayError::InvalidHeaderName`] for an unusable client address
/// header and [`RelayError::Bind`] when the address cannot be bound.
pub async fn start(config: RelayConfig) -> Result<RelayHandle, RelayError> {
    start_with_admission(config, Arc::new(AdmitAll)).await
}

/// Starts the relay like [`start`], registering only the instances
/// `admission` admits.
///
/// A program that embeds the relay with its own policy:
///
/// ```no_run
/// use std::sync::Arc;
///
/// use ag_relay::{AdmissionError, AdmissionPolicy, RelayConfig, RelayLimits};
/// use async_trait::async_trait;
///
/// /// Admits the instances an operator listed.
/// struct Listed(Vec<String>);
///
/// #[async_trait]
/// impl AdmissionPolicy for Listed {
///     async fn admit(&self, instance_id: &str) -> Result<bool, AdmissionError> {
///         Ok(self.0.iter().any(|listed| listed == instance_id))
///     }
/// }
///
/// #[tokio::main]
/// async fn main() -> Result<(), Box<dyn std::error::Error>> {
///     let config = RelayConfig {
///         bind_addr: "127.0.0.1:8787".parse()?,
///         client_address_header: None,
///         limits: RelayLimits::default(),
///     };
///     let policy = Listed(vec!["<instance identifier>".to_string()]);
///     let relay = ag_relay::start_with_admission(config, Arc::new(policy)).await?;
///     // The program serves its own pages beside the relay, then stops it.
///     relay.shutdown().await;
///
///     Ok(())
/// }
/// ```
///
/// # Errors
///
/// Fails like [`start`].
pub async fn start_with_admission(
    config: RelayConfig,
    admission: Arc<dyn AdmissionPolicy>,
) -> Result<RelayHandle, RelayError> {
    let client_address_header = match config.client_address_header {
        Some(name) => Some(HeaderName::try_from(name).map_err(|_| RelayError::InvalidHeaderName)?),
        None => None,
    };
    let listener = TcpListener::bind(config.bind_addr)
        .await
        .map_err(RelayError::Bind)?;
    let local_addr = listener.local_addr().map_err(RelayError::Bind)?;
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let state = Arc::new(RelayState {
        admission,
        client_address_header,
        closing: Arc::new(AddressLimiter::closing(&config.limits)),
        handshakes: Arc::new(AddressLimiter::handshakes(&config.limits)),
        limits: config.limits,
        open_sockets_tx: watch::Sender::new(0),
        registry: Registry::new(),
        shutdown_rx,
    });
    let router = router(Arc::clone(&state));
    let stopping = state.stopping();
    let server = tokio::spawn(async move {
        let service = router.into_make_service_with_connect_info::<SocketAddr>();
        let _ = axum::serve(listener, service)
            .with_graceful_shutdown(stopping)
            .await;
    });

    Ok(RelayHandle {
        local_addr,
        server,
        state,
        stop_signal: StopSignal(shutdown_tx),
    })
}

/// Control handle for a running relay. Dropping it stops the relay without
/// waiting; [`Self::shutdown`] also waits for the connections to close,
/// within [`RelayLimits::shutdown_timeout`].
pub struct RelayHandle {
    local_addr: SocketAddr,
    server: JoinHandle<()>,
    state: Arc<RelayState>,
    stop_signal: StopSignal,
}

impl RelayHandle {
    /// Returns the bound listener address.
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Stops accepting connections, closes every open one, releases the
    /// listener port, and waits until every connection has closed, for at
    /// most [`RelayLimits::shutdown_timeout`] in all, whatever clients do.
    /// Requests that have not become connections by then are dropped, and
    /// connections still open then end on their own: each within
    /// [`RelayLimits::close_timeout`] of its close, and a stream caught in
    /// its keepalive sends to two clients that stopped reading only after
    /// up to twice [`RelayLimits::write_timeout`], when it sees the stop.
    pub async fn shutdown(mut self) {
        self.stop_signal.stop();
        // A timeout past what the clock can hold waits as long as needed.
        let deadline = Instant::now()
            .checked_add(self.state.limits.shutdown_timeout)
            .unwrap_or_else(|| Instant::now() + FAR_FUTURE);
        if timeout_at(deadline, &mut self.server).await.is_err() {
            self.server.abort();
            let _ = self.server.await;
        }
        let mut open_sockets = self.state.open_sockets_tx.subscribe();
        let _ = timeout_at(deadline, open_sockets.wait_for(|count| *count == 0)).await;
    }
}

/// Stop signal that fires when the owning handle drops.
struct StopSignal(watch::Sender<bool>);

impl StopSignal {
    /// Tells the listener and every connection to stop.
    fn stop(&self) {
        self.0.send_replace(true);
    }
}

impl Drop for StopSignal {
    fn drop(&mut self) {
        self.stop();
    }
}

/// State shared by every connection.
pub(crate) struct RelayState {
    /// Decides which instances may register.
    pub(crate) admission: Arc<dyn AdmissionPolicy>,
    /// Resources clients may hold.
    pub(crate) limits: RelayLimits,
    /// Registered instances and unanswered streams.
    pub(crate) registry: Registry<Peer>,
    /// Header a trusted proxy sets to the client address.
    client_address_header: Option<HeaderName>,
    /// Connections waiting in a closing handshake.
    closing: Arc<AddressLimiter>,
    /// Registration handshakes in progress.
    handshakes: Arc<AddressLimiter>,
    /// Count of open connections, for [`RelayHandle::shutdown`].
    open_sockets_tx: watch::Sender<usize>,
    /// Becomes true once the relay stops.
    shutdown_rx: watch::Receiver<bool>,
}

impl RelayState {
    /// Resolves once the relay starts stopping or its handle is gone.
    pub(crate) fn stopping(&self) -> impl Future<Output = ()> + Send + 'static {
        let mut shutdown_rx = self.shutdown_rx.clone();

        async move {
            let _ = shutdown_rx.wait_for(|is_stopping| *is_stopping).await;
        }
    }

    /// Wraps the upgraded `socket` of a client at `address` with the
    /// relay's send and closing limits.
    pub(crate) fn peer(&self, socket: WebSocket, address: IpAddr) -> Peer {
        Peer::new(socket, address, &self.limits, Arc::clone(&self.closing))
    }

    /// Counts one open connection until the guard drops.
    pub(crate) fn track_socket(self: &Arc<Self>) -> OpenSocketGuard {
        self.open_sockets_tx.send_modify(|count| *count += 1);

        OpenSocketGuard {
            state: Arc::clone(self),
        }
    }

    /// Address that limits count a client against: the configured header
    /// when it holds one address and the peer address otherwise, reduced to
    /// its `/64` network for IPv6.
    fn client_address(&self, peer: SocketAddr, headers: &HeaderMap) -> IpAddr {
        let address = self
            .client_address_header
            .as_ref()
            .and_then(|name| headers.get(name))
            .and_then(|value| value.to_str().ok())
            .and_then(|text| text.trim().parse().ok())
            .unwrap_or(peer.ip());

        limit_address(address)
    }
}

/// Reduces `address` to what limits count: an IPv4-mapped address becomes
/// its IPv4 address, and any other IPv6 address becomes its `/64` network.
fn limit_address(address: IpAddr) -> IpAddr {
    match address.to_canonical() {
        IpAddr::V4(address) => IpAddr::V4(address),
        IpAddr::V6(address) => {
            let network = u128::from(address) & !u128::from(u64::MAX);

            IpAddr::V6(network.into())
        }
    }
}

/// Guard that counts one open connection.
pub(crate) struct OpenSocketGuard {
    state: Arc<RelayState>,
}

impl Drop for OpenSocketGuard {
    fn drop(&mut self) {
        self.state.open_sockets_tx.send_modify(|count| *count -= 1);
    }
}

/// Routes each endpoint to its handler, which share `state`.
fn router(state: Arc<RelayState>) -> Router {
    Router::new()
        .route("/healthz", get(health))
        .route(REGISTER_PATH, get(register))
        .route("/v1/connect/{instance_id}", get(connect))
        .route("/v1/accept/{stream_id}", get(accept))
        .with_state(state)
}

/// Liveness probe.
async fn health() -> &'static str {
    "ok"
}

/// Upgrades an instance's control connection, unless the relay or the
/// client's address already has as many registration handshakes in progress
/// as allowed.
async fn register(
    State(state): State<Arc<RelayState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Response {
    let address = state.client_address(peer, &headers);
    let Some(handshake) = state.handshakes.reserve(address) else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };

    bounded(upgrade, CONTROL_MESSAGE_BYTES)
        .on_upgrade(move |socket| control::serve(socket, state, address, handshake))
}

/// Limits an upgrade whose messages, in both directions, are at most
/// `message_bytes` long.
///
/// Besides the messages it reads, the WebSocket library bounds what it
/// holds for a client that does not read by [`write_buffer_bytes`]. A reply
/// the library queues on its own, such as a pong or the answer to a close,
/// waits beside that buffer in one slot, which a newer pong takes over, and
/// is dropped when it cannot get into the buffer before then. Frames are
/// written at once, so the buffer only fills while the socket takes
/// nothing.
fn bounded(upgrade: WebSocketUpgrade, message_bytes: usize) -> WebSocketUpgrade {
    upgrade
        .max_message_size(message_bytes)
        .max_frame_size(message_bytes)
        .write_buffer_size(0)
        .max_write_buffer_size(write_buffer_bytes(message_bytes))
}

/// Largest write buffer of a connection whose messages are at most
/// `message_bytes` long: one message frame, since the relay sends one
/// message at a time and flushes it, and one control frame.
const fn write_buffer_bytes(message_bytes: usize) -> usize {
    message_bytes + FRAME_HEADER_BYTES + CONTROL_FRAME_BYTES
}

/// Upgrades a device's stream toward a registered instance.
async fn connect(
    State(state): State<Arc<RelayState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(instance_id): Path<String>,
    upgrade: WebSocketUpgrade,
) -> Response {
    if !state.registry.has_instance(&instance_id) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let address = state.client_address(peer, &headers);

    bounded(upgrade, STREAM_MESSAGE_BYTES).on_upgrade(move |socket| {
        let device = state.peer(socket, address);

        stream::serve_device(device, state, instance_id)
    })
}

/// Upgrades an instance's answer to a waiting stream.
async fn accept(
    State(state): State<Arc<RelayState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(stream_id): Path<String>,
    upgrade: WebSocketUpgrade,
) -> Response {
    if !state.registry.has_pending(&stream_id) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let address = state.client_address(peer, &headers);

    bounded(upgrade, STREAM_MESSAGE_BYTES).on_upgrade(move |socket| async move {
        stream::answer(state.peer(socket, address), &state, &stream_id);
    })
}

#[cfg(test)]
#[path = "server_test.rs"]
mod tests;
