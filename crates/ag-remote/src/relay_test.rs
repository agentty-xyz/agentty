use std::io;
use std::net::{self, Ipv4Addr};
use std::time::Duration;

use ag_noise::PublicKey;
use rustls::AlertDescription;
use tokio::io::AsyncReadExt;
use tokio::net::TcpStream;
use tokio::time::{Instant, timeout};
use tokio_tungstenite::tungstenite::http::Uri;
use tokio_tungstenite::{WebSocketStream, accept_async};

use super::{
    CLOSE_TIMEOUT, Dialer, INITIAL_RETRY_DELAY, LEAVE_TIMEOUT, REGISTER_PATH, RelayEndpoint,
    RelayStream, WRITE_TIMEOUT, retry_delay_after, tls_config,
};
use crate::encrypted::MessageCarrier;
use crate::relay::pairing_link_on_page;
use crate::source_support::{
    LOOPBACK_GUARD, TLS_HANDSHAKE_RECORD, TlsFixture, loopback_listener, untrusting_tls_config,
};

#[test]
fn dialer_takes_the_host_the_explicit_or_default_port_and_the_scheme_security() {
    let cases = [
        (
            "ws://127.0.0.1:8787/v1/register",
            Some(("127.0.0.1", 8787, false)),
        ),
        (
            "ws://relay.example/v1/register",
            Some(("relay.example", 80, false)),
        ),
        (
            "wss://relay.example/v1/register",
            Some(("relay.example", 443, true)),
        ),
        (
            "wss://relay.example:8443/v1/register",
            Some(("relay.example", 8443, true)),
        ),
        ("ws://[::1]:8787/v1/register", Some(("::1", 8787, false))),
        (
            "wss://[2001:db8::1]/v1/register",
            Some(("2001:db8::1", 443, true)),
        ),
        ("http://relay.example:8080/v1/register", None),
        ("/v1/register", None),
    ];

    for (url, expected) in cases {
        // Arrange
        let uri: Uri = url.parse().expect("test URL should parse");

        // Act
        let dialed = Dialer::endpoint(&uri)
            .map(|endpoint: RelayEndpoint<'_>| (endpoint.host, endpoint.port, endpoint.is_secure));

        // Assert
        assert_eq!(dialed, expected, "{url}");
    }
}

#[test]
fn pairing_link_on_another_page_keeps_the_page_and_the_fragment_format() {
    // Arrange
    let key = PublicKey::from_bytes(&[0xAB; 32]).expect("key should load");

    // Act
    let link = pairing_link_on_page(
        "https://platform.example/sessions?pair",
        "wss://relay.platform.example/",
        &key,
        "ABCD-EFGH",
    );

    // Assert
    assert_eq!(
        link,
        format!(
            "https://platform.example/sessions?pair#relay=wss%3A%2F%2Frelay%2Eplatform%2Eexample&key={}&code=ABCD%2DEFGH",
            "ab".repeat(32)
        )
    );
}

#[test]
fn retry_delay_resets_after_a_registered_link_and_keeps_growing_otherwise() {
    // Arrange
    let grown = Duration::from_secs(8);

    // Act
    let after_registered = retry_delay_after(grown, true);
    let after_failure = retry_delay_after(grown, false);

    // Assert
    assert_eq!(after_registered, INITIAL_RETRY_DELAY);
    assert_eq!(after_failure, grown);
}

#[tokio::test]
async fn dial_starts_its_scheme_handshake_and_fails_when_the_relay_closes_during_it() {
    // `ws` sends the `WebSocket` upgrade request, `wss` the TLS `ClientHello`.
    for (scheme, expected_first_byte) in [("ws", b'G'), ("wss", TLS_HANDSHAKE_RECORD)] {
        // Arrange
        let (listener, address) = loopback_listener().await;
        let dialer = Dialer {
            base_url: format!("{scheme}://{address}"),
            tls: Some(untrusting_tls_config()),
        };
        let dial = tokio::spawn(async move { dialer.open(REGISTER_PATH).await.is_some() });
        let (mut accepted, _) = timeout(LOOPBACK_GUARD, listener.accept())
            .await
            .expect("dial should reach the relay")
            .expect("dial should connect");
        let mut first_byte = [0; 1];
        accepted
            .read_exact(&mut first_byte)
            .await
            .expect("dial should send a first message");

        // Act
        drop(accepted);
        let is_open = timeout(LOOPBACK_GUARD, dial)
            .await
            .expect("dial should finish")
            .expect("dial task should not panic");

        // Assert
        assert_eq!(first_byte, [expected_first_byte], "{scheme}");
        assert!(!is_open, "{scheme}");
    }
}

#[tokio::test]
async fn secure_dial_completes_tls_and_the_upgrade_through_a_trusted_relay() {
    // Arrange
    let fixture = TlsFixture::new();
    let (listener, address) = loopback_listener().await;
    let acceptor = fixture.acceptor.clone();
    let relay = tokio::spawn(async move {
        let (connection, _) = listener.accept().await.ok()?;
        let secured = acceptor.accept(connection).await.ok()?;

        accept_async(secured).await.ok()
    });
    let dialer = Dialer {
        base_url: format!("wss://{address}"),
        tls: Some(fixture.client),
    };

    // Act
    let stream = timeout(LOOPBACK_GUARD, dialer.open(REGISTER_PATH))
        .await
        .expect("dial should finish");
    let relay_socket = timeout(LOOPBACK_GUARD, relay)
        .await
        .expect("relay should finish")
        .expect("relay task should not panic");

    // Assert
    assert!(stream.is_some());
    assert!(relay_socket.is_some());
}

#[tokio::test]
async fn secure_dial_with_the_loaded_tls_settings_refuses_an_untrusted_relay() {
    // Arrange
    let fixture = TlsFixture::new();
    let (listener, address) = loopback_listener().await;
    let relay = tokio::spawn(async move {
        let (connection, _) = listener.accept().await.ok()?;

        fixture.acceptor.accept(connection).await.err()
    });
    let dialer = Dialer {
        base_url: format!("wss://{address}"),
        tls: Some(tls_config().expect("TLS settings should load")),
    };

    // Act
    let stream = timeout(LOOPBACK_GUARD, dialer.open(REGISTER_PATH))
        .await
        .expect("dial should finish");
    let refusal = timeout(LOOPBACK_GUARD, relay)
        .await
        .expect("relay should finish")
        .expect("relay task should not panic");

    // Assert
    assert!(stream.is_none());
    // The client's alert names the certificate, so the handshake got past the
    // protocol version and cipher suite.
    let alert = refusal
        .as_ref()
        .and_then(io::Error::get_ref)
        .and_then(|error| error.downcast_ref::<rustls::Error>());
    assert_eq!(
        alert,
        Some(&rustls::Error::AlertReceived(AlertDescription::UnknownCA))
    );
}

#[tokio::test]
async fn secure_dial_without_tls_settings_fails_without_connecting() {
    // Arrange
    let listener = net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("listener should bind");
    listener
        .set_nonblocking(true)
        .expect("listener should stop blocking");
    let address = listener
        .local_addr()
        .expect("listener should have an address");
    let dialer = Dialer {
        base_url: format!("wss://{address}"),
        tls: None,
    };

    // Act
    let stream = timeout(LOOPBACK_GUARD, dialer.open(REGISTER_PATH))
        .await
        .expect("dial should finish");

    // Assert
    assert!(stream.is_none());
    assert_eq!(
        listener.accept().map_err(|error| error.kind()).err(),
        Some(io::ErrorKind::WouldBlock)
    );
}

/// Dials a loopback relay that completes the upgrade and then never reads
/// or answers, and returns the stream with the relay's end of it.
async fn stream_to_a_silent_relay() -> (RelayStream, WebSocketStream<TcpStream>) {
    let (listener, address) = loopback_listener().await;
    let relay = tokio::spawn(async move {
        let (connection, _) = listener.accept().await.ok()?;

        accept_async(connection).await.ok()
    });
    let dialer = Dialer {
        base_url: format!("ws://{address}"),
        tls: None,
    };
    let stream = timeout(LOOPBACK_GUARD, dialer.open(REGISTER_PATH))
        .await
        .expect("dial should finish")
        .expect("dial should upgrade");
    let relay_end = timeout(LOOPBACK_GUARD, relay)
        .await
        .expect("relay should finish")
        .expect("relay task should not panic")
        .expect("relay should accept the upgrade");

    (stream, relay_end)
}

#[tokio::test]
async fn leaving_never_waits_for_the_relay_and_closing_waits_at_most_its_timeout() {
    // Arrange
    let (mut leaving, _leaving_relay) = stream_to_a_silent_relay().await;
    let (mut closing, _closing_relay) = stream_to_a_silent_relay().await;
    // Paused once both streams are open, the clock skips only the waits for
    // a relay that never answers.
    tokio::time::pause();

    // Act
    let started = Instant::now();
    leaving.leave().await;
    let leaving_took = started.elapsed();
    let started = Instant::now();
    closing.close().await;
    let closing_took = started.elapsed();

    // Assert
    assert!(leaving_took <= LEAVE_TIMEOUT, "{leaving_took:?}");
    assert!(closing_took >= CLOSE_TIMEOUT, "{closing_took:?}");
    assert!(closing_took < WRITE_TIMEOUT, "{closing_took:?}");
    assert!(leaving.is_broken && closing.is_broken);
}

#[tokio::test]
async fn a_relay_that_stops_reading_costs_one_write_timeout_and_then_the_leave_timeout() {
    // Arrange: messages until one cannot be sent in time, which fills the
    // socket, as a network that went away does.
    let (mut stream, _relay) = stream_to_a_silent_relay().await;
    tokio::time::pause();
    let mut sent = 0;
    while !stream.is_broken {
        stream.send(vec![0; 60_000]).await;
        sent += 1;
    }

    // Act
    let started = Instant::now();
    stream.send(vec![0; 60_000]).await;
    let next_send_took = started.elapsed();
    let started = Instant::now();
    stream.leave().await;
    let leaving_took = started.elapsed();

    // Assert
    assert!(sent > 1, "{sent}");
    assert_eq!(next_send_took, Duration::ZERO);
    // The close frame cannot reach the full socket, so leaving gives up.
    assert!(leaving_took >= LEAVE_TIMEOUT, "{leaving_took:?}");
    assert!(leaving_took < CLOSE_TIMEOUT, "{leaving_took:?}");
}
