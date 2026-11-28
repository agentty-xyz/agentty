//! The relay's routes served over in-memory connections, with clients that
//! can stop reading.
//!
//! Each connection holds [`PIPE_BYTES`] in each direction, and every
//! wake-up between a client and the relay is direct, so on a paused clock
//! the clock moves only once every task waits.

use std::error::Error;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use ag_noise::{Handshake, StaticKeypair};
use axum::http::HeaderName;
use axum::serve::{Listener, ListenerExt};
use futures_util::{SinkExt, StreamExt};
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream, duplex};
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
    CONTROL_FRAME_BYTES, REGISTER_PATH, REGISTERED_MESSAGE, RelayState, STREAM_MESSAGE_PREFIX,
    router,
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

/// The relay's routes, served over in-memory connections until dropped.
pub(super) struct Relay {
    _shutdown_tx: watch::Sender<bool>,
    pipes_tx: mpsc::UnboundedSender<DuplexStream>,
}

impl Relay {
    /// Serves the relay's routes with `limits`, reading client addresses
    /// from [`CLIENT_ADDRESS_HEADER`] when `behind_proxy`.
    pub(super) fn start(limits: RelayLimits, behind_proxy: bool) -> Self {
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let header = behind_proxy.then_some(CLIENT_ADDRESS_HEADER);
        let state = running_state(header, limits, shutdown_rx);
        let (pipes_tx, pipes) = mpsc::unbounded_channel();
        // Tapping the listener gives handlers the peer address.
        let listener = Pipes(pipes).tap_io(|_: &mut DuplexStream| {});
        let service = router(Arc::new(state)).into_make_service_with_connect_info::<SocketAddr>();
        tokio::spawn(async move {
            let _ = axum::serve(listener, service).await;
        });

        Self {
            _shutdown_tx: shutdown_tx,
            pipes_tx,
        }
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

    /// Starts a registration from `client` that fails its handshake at
    /// once, as a text message does, and returns the raw connection once
    /// the relay's close frame has arrived. Nothing answers that frame.
    pub(super) async fn unanswered_refusal(&self, client: &str) -> TestResult<DuplexStream> {
        let mut connection = self.connect()?;
        let request = format!(
            "GET {REGISTER_PATH} HTTP/1.1\r\nHost: relay\r\nConnection: Upgrade\r\nUpgrade: \
             websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: \
             dGhlIHNhbXBsZSBub25jZQ==\r\n{CLIENT_ADDRESS_HEADER}: {client}\r\n\r\n"
        );
        connection.write_all(request.as_bytes()).await?;
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            head.push(connection.read_u8().await?);
        }
        if !head.starts_with(b"HTTP/1.1 101") {
            return Err("expected the upgrade".into());
        }
        // A masked text frame holding one byte.
        connection
            .write_all(&[0x81, 0x81, 0, 0, 0, 0, b'x'])
            .await?;
        // The close frame: its opcode, its length, then that payload.
        let mut header = [0; 2];
        connection.read_exact(&mut header).await?;
        if header[0] != 0x88 {
            return Err("expected the relay's close frame".into());
        }
        let mut payload = vec![0; usize::from(header[1])];
        connection.read_exact(&mut payload).await?;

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

/// Returns whether the relay hangs up `connection` within `bound`, reading
/// and dropping what arrives before.
pub(super) async fn hangs_up_within(connection: &mut DuplexStream, bound: Duration) -> bool {
    let mut buffer = [0; 512];
    let reading = async { while let Ok(1..) = connection.read(&mut buffer).await {} };

    tokio::time::timeout(bound, reading).await.is_ok()
}
