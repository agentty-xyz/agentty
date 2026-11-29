//! The relay's routes served over in-memory connections, with clients that
//! can stop reading or never answer a close.
//!
//! Each connection holds [`PIPE_BYTES`] in each direction, and every
//! wake-up between a client and the relay is direct, so on a paused clock
//! the clock moves only once every task waits: a deadline then passes only
//! when nothing can happen before it, never because bytes are still on
//! their way, as they can be over a real socket.

use std::error::Error;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use ag_noise::{Handshake, StaticKeypair};
use axum::http::HeaderName;
use axum::serve::{Listener, ListenerExt};
use futures_util::{SinkExt, StreamExt};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt, DuplexStream, duplex};
use tokio::sync::{mpsc, watch};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::{WebSocketStream, client_async};

use crate::RelayLimits;
use crate::admission::AdmitAll;
use crate::limit::AddressLimiter;
use crate::registry::Registry;
use crate::server::{
    CONNECT_PATH_PREFIX, CONTROL_FRAME_BYTES, REGISTER_PATH, REGISTERED_MESSAGE, RelayHandle,
    RelayState, STREAM_MESSAGE_PREFIX, StopSignal, router,
};

/// Client side of a WebSocket over an in-memory connection.
pub(super) type Client = WebSocketStream<DuplexStream>;
/// Result type of the tests that use `?`.
pub(super) type TestResult<Value = ()> = Result<Value, Box<dyn Error>>;

/// Header a relay started with a client address header reads.
pub(super) const CLIENT_ADDRESS_HEADER: &str = "x-real-ip";
/// Pings [`send_pings`] sends. Their pongs take far more bytes than a
/// connection and a stream's write buffer hold together.
pub(super) const FLOOD_PINGS: u32 = 2048;
/// Peer address of every in-memory connection.
pub(super) const PEER: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1)), 4000);
/// Bytes an in-memory connection holds in each direction, the stand-in for
/// what the sockets of a TCP connection hold.
pub(super) const PIPE_BYTES: usize = 1024;
/// Longest wait, on the paused clock, for a hang-up the relay has already
/// made or makes without waiting: far below the deadlines the tests leave
/// running, which a relay still waiting would reach first.
pub(super) const PROMPT: Duration = Duration::from_secs(1);
/// One step of the timer, so a sleep ends after a deadline set in the same
/// instant.
pub(super) const TICK: Duration = Duration::from_millis(1);

/// State that reads the client address from `header`, when given, with
/// `limits`, until `shutdown_rx` says the relay stops.
pub(super) fn running_state(
    header: Option<&'static str>,
    limits: RelayLimits,
    shutdown_rx: watch::Receiver<bool>,
) -> RelayState {
    RelayState {
        admission: Arc::new(AdmitAll),
        client_address_header: header.map(HeaderName::from_static),
        closing: Arc::new(AddressLimiter::closing(&limits)),
        handshakes: Arc::new(AddressLimiter::handshakes(&limits)),
        limits,
        open_sockets_tx: watch::Sender::new(0),
        registry: Registry::new(),
        shutdown_rx,
    }
}

/// The relay's routes, served over in-memory connections behind the handle
/// [`crate::start`] returns, until stopped or dropped.
pub(super) struct Relay {
    handle: RelayHandle,
    pipes_tx: mpsc::UnboundedSender<DuplexStream>,
}

impl Relay {
    /// Serves the relay's routes with `limits`, reading client addresses
    /// from [`CLIENT_ADDRESS_HEADER`] when `behind_proxy`.
    pub(super) fn start(limits: RelayLimits, behind_proxy: bool) -> Self {
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let header = behind_proxy.then_some(CLIENT_ADDRESS_HEADER);
        let state = Arc::new(running_state(header, limits, shutdown_rx));
        let (pipes_tx, pipes) = mpsc::unbounded_channel();
        // Tapping the listener gives handlers the peer address.
        let listener = Pipes(pipes).tap_io(|_: &mut DuplexStream| {});
        let service =
            router(Arc::clone(&state)).into_make_service_with_connect_info::<SocketAddr>();
        let stopping = state.stopping();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, service)
                .with_graceful_shutdown(stopping)
                .await;
        });

        Self {
            handle: RelayHandle {
                local_addr: PEER,
                server,
                state,
                stop_signal: StopSignal(shutdown_tx),
            },
            pipes_tx,
        }
    }

    /// Stops the relay as [`RelayHandle::shutdown`] does.
    pub(super) async fn shutdown(self) {
        self.handle.shutdown().await;
    }

    /// Opens a WebSocket to `path`, claiming to come from `client` when
    /// given.
    pub(super) async fn open(&self, path: &str, client: Option<&str>) -> TestResult<Client> {
        let mut request = format!("ws://relay{path}").into_client_request()?;
        if let Some(client) = client {
            request
                .headers_mut()
                .insert(CLIENT_ADDRESS_HEADER, HeaderValue::from_str(client)?);
        }
        let (opened, _) = client_async(request, self.connect()?).await?;

        Ok(opened)
    }

    /// Registers `instance_key` and returns its control connection once the
    /// relay has confirmed it.
    pub(super) async fn register(&self, instance_key: &StaticKeypair) -> TestResult<Client> {
        let mut control = self.open(REGISTER_PATH, None).await?;
        let mut handshake = Handshake::relay_initiator(instance_key)?;
        let first = handshake.write_message()?;
        control.send(Message::Binary(first.into())).await?;
        let Message::Binary(second) = next_data(&mut control).await? else {
            return Err("expected the relay's handshake message".into());
        };
        handshake.read_message(&second)?;
        let third = handshake.write_message()?;
        control.send(Message::Binary(third.into())).await?;
        if next_text(&mut control).await? != REGISTERED_MESSAGE {
            return Err("expected the registration to be confirmed".into());
        }

        Ok(control)
    }

    /// Upgrades an in-memory connection to `path`, claiming to come from
    /// `client` when given. The test then writes and reads raw bytes, so
    /// nothing answers a close frame unless the test sends the answer.
    pub(super) async fn raw_upgrade(
        &self,
        path: &str,
        client: Option<&str>,
    ) -> TestResult<DuplexStream> {
        let mut connection = self.connect()?;
        let client_header =
            client.map_or_default(|address| format!("{CLIENT_ADDRESS_HEADER}: {address}\r\n"));
        let request = format!(
            "GET {path} HTTP/1.1\r\nHost: relay\r\nConnection: Upgrade\r\nUpgrade: \
             websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: \
             dGhlIHNhbXBsZSBub25jZQ==\r\n{client_header}\r\n"
        );
        connection.write_all(request.as_bytes()).await?;
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            head.push(connection.read_u8().await?);
        }
        if !head.starts_with(b"HTTP/1.1 101") {
            return Err(format!("upgrade refused: {}", String::from_utf8_lossy(&head)).into());
        }

        Ok(connection)
    }

    /// Starts a registration from `client`, when given, that fails its
    /// handshake at once, as a text message does, and returns the raw
    /// connection once the relay's close frame has arrived. Nothing answers
    /// that frame.
    pub(super) async fn unanswered_refusal(
        &self,
        client: Option<&str>,
    ) -> TestResult<DuplexStream> {
        let mut connection = self.raw_upgrade(REGISTER_PATH, client).await?;
        // A masked text frame holding one byte.
        connection
            .write_all(&[0x81, 0x81, 0, 0, 0, 0, b'x'])
            .await?;
        raw_close_frame(&mut connection).await?;

        Ok(connection)
    }

    /// Hands the relay the far end of a new in-memory connection.
    fn connect(&self) -> TestResult<DuplexStream> {
        let (client_end, relay_end) = duplex(PIPE_BYTES);
        self.pipes_tx.send(relay_end)?;

        Ok(client_end)
    }
}

/// Listener that accepts the in-memory connections a [`Relay`] opens.
struct Pipes(mpsc::UnboundedReceiver<DuplexStream>);

impl Listener for Pipes {
    type Addr = SocketAddr;
    type Io = DuplexStream;

    async fn accept(&mut self) -> (DuplexStream, SocketAddr) {
        match self.0.recv().await {
            Some(pipe) => (pipe, PEER),
            None => std::future::pending().await,
        }
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        Ok(PEER)
    }
}

/// Returns once every task waits, by letting a paused clock move.
pub(super) async fn settle() {
    tokio::time::sleep(Duration::from_millis(1)).await;
}

/// Returns the next message that is not keepalive traffic.
pub(super) async fn next_data(client: &mut Client) -> TestResult<Message> {
    loop {
        let message = client.next().await.ok_or("connection ended")??;
        if !matches!(message, Message::Ping(_) | Message::Pong(_)) {
            return Ok(message);
        }
    }
}

/// Returns the next data message, which must be text.
pub(super) async fn next_text(client: &mut Client) -> TestResult<String> {
    match next_data(client).await? {
        Message::Text(text) => Ok(text.to_string()),
        other => Err(format!("expected a text message, got {other:?}").into()),
    }
}

/// Path a device opens a stream toward `instance_key` on.
pub(super) fn connect_path(instance_key: &StaticKeypair) -> String {
    format!(
        "{CONNECT_PATH_PREFIX}{}",
        instance_key.public().fingerprint()
    )
}

/// Reads the next stream notice on `control` and returns its identifier.
pub(super) async fn next_stream_id(control: &mut Client) -> TestResult<String> {
    let notice = next_text(control).await?;
    let stream_id = notice
        .strip_prefix(STREAM_MESSAGE_PREFIX)
        .ok_or("expected a stream notice")?;

    Ok(stream_id.to_string())
}

/// Sends [`FLOOD_PINGS`] pings with the largest payload, each carrying its
/// number, as raw frames, so the client reads nothing meanwhile.
pub(super) async fn send_pings(client: &mut Client) -> TestResult {
    let mut frames = Vec::new();
    for number in 0..FLOOD_PINGS {
        // A masked ping with a zero mask key, so the payload goes as is.
        frames.extend_from_slice(&[0x89, 0xfd, 0, 0, 0, 0]);
        frames.extend_from_slice(&ping_payload(number));
    }
    client.get_mut().write_all(&frames).await?;

    Ok(())
}

/// Payload of the ping numbered `number`: the largest a control frame
/// carries, so each pong takes [`CONTROL_FRAME_BYTES`].
pub(super) fn ping_payload(number: u32) -> [u8; CONTROL_FRAME_BYTES - 2] {
    let mut payload = [0; CONTROL_FRAME_BYTES - 2];
    payload[..4].copy_from_slice(&number.to_be_bytes());

    payload
}

/// Reads `client` to its end and describes every message but keepalive
/// traffic, then `hung up` for the end, whether clean or not.
pub(super) async fn read_to_the_end(client: &mut Client) -> Vec<String> {
    let mut read = Vec::new();
    loop {
        let entry = match client.next().await {
            Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
            Some(Ok(Message::Close(frame))) => format!("close {frame:?}"),
            Some(Ok(other)) => format!("{other:?}"),
            Some(Err(_)) | None => {
                read.push("hung up".to_string());

                return read;
            }
        };
        read.push(entry);
    }
}

/// Reads raw frames from the relay until its close frame, skipping the
/// others, and returns the close frame's payload unanswered.
pub(super) async fn raw_close_frame(connection: &mut DuplexStream) -> TestResult<Vec<u8>> {
    loop {
        let mut header = [0; 2];
        connection.read_exact(&mut header).await?;
        let length = match header[1] & 0x7f {
            126 => usize::from(connection.read_u16().await?),
            127 => usize::try_from(connection.read_u64().await?)?,
            length => usize::from(length),
        };
        let mut payload = vec![0; length];
        connection.read_exact(&mut payload).await?;
        if header[0] == 0x88 {
            return Ok(payload);
        }
    }
}

/// Sends the client's answer to a close frame on a raw connection.
pub(super) async fn answer_close(connection: &mut DuplexStream) -> TestResult {
    // A masked close frame without a payload.
    connection.write_all(&[0x88, 0x80, 0, 0, 0, 0]).await?;

    Ok(())
}

/// Returns whether the relay hangs up `connection` within `bound`, reading
/// and dropping what arrives before.
pub(super) async fn hangs_up_within(
    connection: &mut (impl AsyncRead + Unpin),
    bound: Duration,
) -> bool {
    let mut buffer = [0; 512];
    let reading = async { while let Ok(1..) = connection.read(&mut buffer).await {} };

    tokio::time::timeout(bound, reading).await.is_ok()
}
