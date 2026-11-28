//! Running-relay fixture with WebSocket clients for instances and devices.

use std::error::Error;
use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use ag_noise::{Handshake, StaticKeypair};
use ag_relay::{
    ACCEPT_PATH_PREFIX, CONNECT_PATH_PREFIX, REGISTER_PATH, REGISTERED_MESSAGE, RelayConfig,
    RelayHandle, RelayLimits, STREAM_MESSAGE_PREFIX,
};
use futures_util::{SinkExt, StreamExt};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

/// Client side of one relay WebSocket.
pub(crate) type Client = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// Result type for tests and the helpers they share.
pub(crate) type TestResult<Value = ()> = Result<Value, Box<dyn Error>>;

/// Longest wait for an expected message before a test fails.
const MESSAGE_TIMEOUT: Duration = Duration::from_secs(5);
/// Header a relay started with [`start_behind_proxy`] reads client
/// addresses from.
pub(crate) const CLIENT_ADDRESS_HEADER: &str = "x-real-ip";

/// Starts a relay on a free loopback port.
pub(crate) async fn start(limits: RelayLimits) -> TestResult<RelayHandle> {
    start_with_header(limits, None).await
}

/// Starts a relay that reads client addresses from
/// [`CLIENT_ADDRESS_HEADER`], as one behind a proxy does.
pub(crate) async fn start_behind_proxy(limits: RelayLimits) -> TestResult<RelayHandle> {
    start_with_header(limits, Some(CLIENT_ADDRESS_HEADER)).await
}

/// Starts a relay that reads client addresses from `header`.
pub(crate) async fn start_with_header(
    limits: RelayLimits,
    header: Option<&str>,
) -> TestResult<RelayHandle> {
    let relay = ag_relay::start(RelayConfig {
        bind_addr: SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
        client_address_header: header.map(str::to_string),
        limits,
    })
    .await?;

    Ok(relay)
}

/// Generates an instance key pair.
pub(crate) fn keypair() -> TestResult<StaticKeypair> {
    Ok(StaticKeypair::generate()?)
}

/// Opens a WebSocket to `path` on the relay.
pub(crate) async fn open(relay: &RelayHandle, path: &str) -> TestResult<Client> {
    open_at(relay.local_addr(), path).await
}

/// Opens a WebSocket to `path` on the relay listening at `address`.
pub(crate) async fn open_at(address: SocketAddr, path: &str) -> TestResult<Client> {
    let (client, _) = connect_async(format!("ws://{address}{path}")).await?;

    Ok(client)
}

/// Opens a control connection that claims to come from `address`.
pub(crate) async fn open_control_from(
    relay: &RelayHandle,
    address: &'static str,
) -> TestResult<Client> {
    let mut request =
        format!("ws://{}{REGISTER_PATH}", relay.local_addr()).into_client_request()?;
    request
        .headers_mut()
        .insert("x-real-ip", HeaderValue::from_static(address));
    let (client, _) = connect_async(request).await?;

    Ok(client)
}

/// Runs the instance side of the registration handshake on `control`.
pub(crate) async fn prove_key(control: &mut Client, instance: &StaticKeypair) -> TestResult {
    let mut handshake = Handshake::relay_initiator(instance)?;
    send_binary(control, handshake.write_message()?).await?;
    let second = next_binary(control).await?;
    handshake.read_message(&second)?;
    send_binary(control, handshake.write_message()?).await?;

    Ok(())
}

/// Registers `instance` and returns its confirmed control connection.
pub(crate) async fn register(relay: &RelayHandle, instance: &StaticKeypair) -> TestResult<Client> {
    register_at(relay.local_addr(), instance).await
}

/// Registers `instance` with the relay listening at `address`.
pub(crate) async fn register_at(
    address: SocketAddr,
    instance: &StaticKeypair,
) -> TestResult<Client> {
    let mut control = open_at(address, REGISTER_PATH).await?;
    prove_key(&mut control, instance).await?;
    let confirmation = next_text(&mut control).await?;
    if confirmation != REGISTERED_MESSAGE {
        return Err(format!("unexpected confirmation: {confirmation}").into());
    }

    Ok(control)
}

/// Proves `instance` to the relay listening at `address` and returns the
/// code and reason of the close frame that refuses its registration.
pub(crate) async fn refused_registration(
    address: SocketAddr,
    instance: &StaticKeypair,
) -> TestResult<(u16, String)> {
    let mut control = open_at(address, REGISTER_PATH).await?;
    prove_key(&mut control, instance).await?;

    next_close(&mut control).await
}

/// Opens a device stream toward `instance`.
pub(crate) async fn connect_device(
    relay: &RelayHandle,
    instance: &StaticKeypair,
) -> TestResult<Client> {
    let path = format!("{CONNECT_PATH_PREFIX}{}", instance.public().fingerprint());

    open(relay, &path).await
}

/// Opens a device stream toward `instance` from `client`, the address a
/// relay started with [`start_behind_proxy`] counts it under.
pub(crate) async fn connect_device_from(
    relay: &RelayHandle,
    instance: &StaticKeypair,
    client: &str,
) -> TestResult<Client> {
    let url = format!(
        "ws://{}{CONNECT_PATH_PREFIX}{}",
        relay.local_addr(),
        instance.public().fingerprint()
    );
    let mut request = url.into_client_request()?;
    request
        .headers_mut()
        .insert(CLIENT_ADDRESS_HEADER, HeaderValue::from_str(client)?);
    let (device, _) = connect_async(request).await?;

    Ok(device)
}

/// Reads the next stream notice on `control` and answers the stream.
pub(crate) async fn accept_next_stream(
    relay: &RelayHandle,
    control: &mut Client,
) -> TestResult<Client> {
    let stream_id = next_stream_id(control).await?;

    open(relay, &format!("{ACCEPT_PATH_PREFIX}{stream_id}")).await
}

/// Reads the next stream notice on `control`.
pub(crate) async fn next_stream_id(control: &mut Client) -> TestResult<String> {
    let notice = next_text(control).await?;
    let stream_id = notice
        .strip_prefix(STREAM_MESSAGE_PREFIX)
        .ok_or("expected a stream notice")?;

    Ok(stream_id.to_string())
}

/// Returns a registered instance's control connection with one device
/// stream joined: `(control, device, instance)`.
pub(crate) async fn joined_stream(relay: &RelayHandle) -> TestResult<(Client, Client, Client)> {
    let instance_key = keypair()?;
    let mut control = register(relay, &instance_key).await?;
    let device = connect_device(relay, &instance_key).await?;
    let instance = accept_next_stream(relay, &mut control).await?;

    Ok((control, device, instance))
}

/// Sends one binary message.
pub(crate) async fn send_binary(client: &mut Client, bytes: Vec<u8>) -> TestResult {
    client.send(Message::Binary(bytes.into())).await?;

    Ok(())
}

/// Returns the next message that is not keepalive traffic.
pub(crate) async fn next_message(client: &mut Client) -> TestResult<Message> {
    loop {
        let message = tokio::time::timeout(MESSAGE_TIMEOUT, client.next())
            .await?
            .ok_or("connection ended")??;
        if !matches!(message, Message::Ping(_) | Message::Pong(_)) {
            return Ok(message);
        }
    }
}

/// Returns the next data message, which must be binary.
pub(crate) async fn next_binary(client: &mut Client) -> TestResult<Vec<u8>> {
    match next_message(client).await? {
        Message::Binary(bytes) => Ok(bytes.to_vec()),
        other => Err(format!("expected a binary message, got {other:?}").into()),
    }
}

/// Returns the next data message, which must be text.
pub(crate) async fn next_text(client: &mut Client) -> TestResult<String> {
    match next_message(client).await? {
        Message::Text(text) => Ok(text.to_string()),
        other => Err(format!("expected a text message, got {other:?}").into()),
    }
}

/// Returns the code and reason of the close frame that arrives next, once
/// the client has answered it and the relay has hung up without an error,
/// as a finished closing handshake ends.
pub(crate) async fn next_close(client: &mut Client) -> TestResult<(u16, String)> {
    let close = match next_message(client).await? {
        Message::Close(Some(frame)) => (frame.code.into(), frame.reason.to_string()),
        other => return Err(format!("expected a close frame, got {other:?}").into()),
    };
    // Reading on sends the answer, then sees the end of the connection.
    match tokio::time::timeout(MESSAGE_TIMEOUT, client.next()).await? {
        None => Ok(close),
        Some(other) => Err(format!("expected the relay to hang up, got {other:?}").into()),
    }
}

/// Waits for the first keepalive ping.
pub(crate) async fn next_ping(client: &mut Client) -> TestResult {
    loop {
        let message = tokio::time::timeout(MESSAGE_TIMEOUT, client.next())
            .await?
            .ok_or("connection ended")??;
        if matches!(message, Message::Ping(_)) {
            return Ok(());
        }
    }
}

/// Status code of a refused WebSocket upgrade to `path`.
pub(crate) async fn refused_status(relay: &RelayHandle, path: &str) -> TestResult<u16> {
    match open(relay, path).await {
        Ok(_) => Err("upgrade should be refused".into()),
        Err(error) => match error.downcast_ref() {
            Some(tokio_tungstenite::tungstenite::Error::Http(response)) => {
                Ok(response.status().as_u16())
            }
            _ => Err(error),
        },
    }
}

/// Upgrades a plain TCP connection to `path` on the relay, from `client`
/// when given, the address a relay started with
/// [`CLIENT_ADDRESS_HEADER`] counts it under. The test then writes and
/// reads raw bytes, so nothing answers a close frame unless the test sends
/// the answer itself.
pub(crate) async fn raw_upgrade(
    relay: &RelayHandle,
    path: &str,
    client: Option<&str>,
) -> TestResult<TcpStream> {
    let mut connection = TcpStream::connect(relay.local_addr()).await?;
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

/// Starts a registration from `client` that fails its handshake at once,
/// as a text message does, and returns the raw connection once the relay's
/// close frame has arrived, unanswered.
pub(crate) async fn unanswered_refusal(
    relay: &RelayHandle,
    client: Option<&str>,
) -> TestResult<TcpStream> {
    let mut connection = raw_upgrade(relay, REGISTER_PATH, client).await?;
    // A masked text frame holding one byte.
    connection
        .write_all(&[0x81, 0x81, 0, 0, 0, 0, b'x'])
        .await?;
    raw_close_frame(&mut connection).await?;

    Ok(connection)
}

/// Reads raw frames from the relay until its close frame, skipping the
/// others, and returns the close frame's payload unanswered.
pub(crate) async fn raw_close_frame(connection: &mut TcpStream) -> TestResult<Vec<u8>> {
    loop {
        let mut header = [0; 2];
        tokio::time::timeout(MESSAGE_TIMEOUT, connection.read_exact(&mut header)).await??;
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
pub(crate) async fn answer_close(connection: &mut TcpStream) -> TestResult {
    // A masked close frame without a payload.
    connection.write_all(&[0x88, 0x80, 0, 0, 0, 0]).await?;

    Ok(())
}

/// Waits until the relay hangs up `connection`, reading and dropping what
/// arrives before; a reset counts as hanging up.
pub(crate) async fn hung_up(connection: &mut (impl AsyncRead + Unpin)) {
    let mut buffer = [0; 512];
    while let Ok(1..) = connection.read(&mut buffer).await {}
}
