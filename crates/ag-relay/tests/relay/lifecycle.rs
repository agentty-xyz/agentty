//! Starting, probing, and stopping the relay.

use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use ag_relay::{REGISTER_PATH, RelayConfig, RelayError, RelayLimits};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::support::{
    TestResult, connect_device, joined_stream, keypair, next_close, next_stream_id, open,
    raw_upgrade, register, start,
};

#[tokio::test]
async fn shutdown_with_a_silent_client_waits_its_close_timeout_within_the_shutdown_timeout()
-> TestResult {
    // A close deadline that ends first sets the wait; a longer one is cut
    // off by the shutdown deadline, and one too long for the clock never
    // cuts anything off.
    let short_close = RelayLimits::default();
    let long_close = RelayLimits {
        close_timeout: Duration::from_mins(1),
        ..RelayLimits::default()
    };
    let endless_shutdown = RelayLimits {
        shutdown_timeout: Duration::MAX,
        ..RelayLimits::default()
    };
    for (limits, expected) in [
        (short_close, short_close.close_timeout),
        (long_close, long_close.shutdown_timeout),
        (endless_shutdown, endless_shutdown.close_timeout),
    ] {
        // Arrange: a client that upgrades and then never sends or answers.
        let relay = start(limits).await?;
        let _silent = raw_upgrade(&relay, REGISTER_PATH, None).await?;
        // Paused, the clock skips straight to whichever deadline ends the
        // wait.
        tokio::time::pause();
        let started = tokio::time::Instant::now();

        // Act
        relay.shutdown().await;
        let took = started.elapsed();
        tokio::time::resume();

        // Assert: it ends at that deadline, never at the write timeout.
        assert!(took >= expected, "{took:?} for {limits:?}");
        assert!(
            took.saturating_sub(expected) < Duration::from_millis(100),
            "{took:?} for {limits:?}"
        );
        assert!(took < limits.write_timeout, "{took:?} for {limits:?}");
    }

    Ok(())
}

#[tokio::test]
async fn shutdown_does_not_wait_for_an_unfinished_request() -> TestResult {
    // Arrange
    let limits = RelayLimits {
        shutdown_timeout: Duration::from_millis(50),
        ..RelayLimits::default()
    };
    let relay = start(limits).await?;
    let address = relay.local_addr();
    let mut unfinished = TcpStream::connect(address).await?;
    unfinished.write_all(b"GET /healthz HT").await?;
    unfinished.flush().await?;
    tokio::time::sleep(Duration::from_millis(50)).await;

    // Act
    let stopped = tokio::time::timeout(Duration::from_secs(10), relay.shutdown()).await;
    let rebound = TcpListener::bind(address).await;

    // Assert
    assert!(stopped.is_ok());
    assert!(rebound.is_ok());

    Ok(())
}

#[tokio::test]
async fn health_endpoint_answers_ok() -> TestResult {
    // Arrange
    let relay = start(RelayLimits::default()).await?;
    let mut connection = TcpStream::connect(relay.local_addr()).await?;

    // Act
    connection
        .write_all(b"GET /healthz HTTP/1.1\r\nHost: relay\r\nConnection: close\r\n\r\n")
        .await?;
    let mut response = String::new();
    connection.read_to_string(&mut response).await?;

    // Assert
    assert!(response.starts_with("HTTP/1.1 200"));
    assert!(response.ends_with("ok"));

    Ok(())
}

#[tokio::test]
async fn start_reports_unusable_configuration() -> TestResult {
    // Arrange
    let occupied = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let config = RelayConfig {
        bind_addr: occupied.local_addr()?,
        client_address_header: None,
        limits: RelayLimits::default(),
    };
    let bad_header = RelayConfig {
        bind_addr: SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
        client_address_header: Some("not a header".to_string()),
        limits: RelayLimits::default(),
    };

    // Act
    let bind_error = ag_relay::start(config).await.err();
    let header_error = ag_relay::start(bad_header).await.err();

    // Assert
    assert!(matches!(bind_error, Some(RelayError::Bind(_))));
    assert!(matches!(header_error, Some(RelayError::InvalidHeaderName)));
    assert_eq!(
        header_error.map(|error| error.to_string()),
        Some("Client address header is not a valid header name".to_string())
    );

    Ok(())
}

#[tokio::test]
async fn shutdown_closes_every_kind_of_connection_and_releases_the_port() -> TestResult {
    // Arrange
    let limits = RelayLimits {
        accept_timeout: Duration::from_mins(1),
        handshake_timeout: Duration::from_mins(1),
        ..RelayLimits::default()
    };
    let relay = start(limits).await?;
    let address = relay.local_addr();
    let (mut control, mut device, mut instance) = joined_stream(&relay).await?;
    let waiting_key = keypair()?;
    let mut waiting_control = register(&relay, &waiting_key).await?;
    let mut waiting_device = connect_device(&relay, &waiting_key).await?;
    next_stream_id(&mut waiting_control).await?;
    let mut handshaking = open(&relay, REGISTER_PATH).await?;

    // Act: shutting down waits for each client to answer its close.
    let answer_closes = async {
        TestResult::Ok([
            next_close(&mut control).await?,
            next_close(&mut device).await?,
            next_close(&mut instance).await?,
            next_close(&mut waiting_control).await?,
            next_close(&mut waiting_device).await?,
            next_close(&mut handshaking).await?,
        ])
    };
    let (closes, ()) = tokio::join!(answer_closes, relay.shutdown());
    let rebound = TcpListener::bind(address).await;

    // Assert
    for close in closes? {
        assert_eq!(close, (1001, "Relay stopped".to_string()));
    }
    assert!(rebound.is_ok());

    Ok(())
}

#[tokio::test]
async fn dropping_the_handle_stops_the_relay() -> TestResult {
    // Arrange
    let relay = start(RelayLimits::default()).await?;
    let mut control = register(&relay, &keypair()?).await?;

    // Act
    drop(relay);
    let close = next_close(&mut control).await?;

    // Assert
    assert_eq!(close, (1001, "Relay stopped".to_string()));

    Ok(())
}
