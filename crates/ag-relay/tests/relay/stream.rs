//! Streams between a device and the connection its instance dials.

use std::time::Duration;

use ag_relay::{ACCEPT_PATH_PREFIX, CONNECT_PATH_PREFIX, RelayLimits};
use futures_util::{SinkExt, StreamExt};
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;

use crate::support::{
    Client, TestResult, accept_next_stream, connect_device, joined_stream, keypair, next_binary,
    next_close, next_ping, next_stream_id, open, refused_status, register, send_binary, start,
};

/// Time a reset that answers a message sent to a connection the relay has
/// dropped needs to arrive on loopback.
const LATE_MESSAGE_SETTLES: Duration = Duration::from_millis(50);

#[tokio::test]
async fn device_streams_opened_by_a_page_on_another_origin_are_joined() -> TestResult {
    // Arrange: a web application on its own origin serves the page, which
    // reaches its instances through this relay.
    let relay = start(RelayLimits::default()).await?;
    let instance_key = keypair()?;
    let mut control = register(&relay, &instance_key).await?;
    let path = format!(
        "{CONNECT_PATH_PREFIX}{}",
        instance_key.public().fingerprint()
    );
    let mut request = format!("ws://{}{path}", relay.local_addr()).into_client_request()?;
    request
        .headers_mut()
        .insert("origin", HeaderValue::from_static("https://app.example"));

    // Act
    let (mut device, _) = connect_async(request).await?;
    send_binary(&mut device, b"from another origin".to_vec()).await?;
    let mut instance = accept_next_stream(&relay, &mut control).await?;
    let received = next_binary(&mut instance).await?;

    // Assert
    assert_eq!(received, b"from another origin");

    Ok(())
}

#[tokio::test]
async fn peer_that_stops_reading_ends_the_stream() -> TestResult {
    // Arrange: the instance never reads, so its buffers fill and the relay
    // can no longer hand it messages.
    let limits = RelayLimits {
        close_timeout: Duration::from_millis(50),
        max_bytes_per_minute: usize::MAX,
        write_timeout: Duration::from_millis(100),
        ..RelayLimits::default()
    };
    let relay = start(limits).await?;
    let (_control, mut device, _stalled_instance) = joined_stream(&relay).await?;
    let chunk = vec![0; 60_000];

    // Act
    let flood = async {
        let mut sent_messages = 0_u32;
        while device
            .send(Message::Binary(chunk.clone().into()))
            .await
            .is_ok()
        {
            sent_messages += 1;
        }

        sent_messages
    };
    let sent_messages = tokio::time::timeout(Duration::from_secs(30), flood).await?;

    // Assert
    assert!(sent_messages > 0);

    Ok(())
}

#[tokio::test]
async fn joined_stream_forwards_binary_messages_both_ways() -> TestResult {
    // Arrange
    let relay = start(RelayLimits::default()).await?;
    let instance_key = keypair()?;
    let mut control = register(&relay, &instance_key).await?;
    let mut device = connect_device(&relay, &instance_key).await?;

    // Act: the device may send before its instance answers.
    send_binary(&mut device, b"early".to_vec()).await?;
    let mut instance = accept_next_stream(&relay, &mut control).await?;
    let early = next_binary(&mut instance).await?;
    send_binary(&mut instance, b"from instance".to_vec()).await?;
    device.send(Message::Ping(Vec::new().into())).await?;
    send_binary(&mut device, b"from device".to_vec()).await?;
    let to_device = next_binary(&mut device).await?;
    let to_instance = next_binary(&mut instance).await?;

    // Assert
    assert_eq!(early, b"early");
    assert_eq!(to_device, b"from instance");
    assert_eq!(to_instance, b"from device");

    Ok(())
}

#[tokio::test]
async fn unknown_instances_and_streams_are_refused() -> TestResult {
    // Arrange
    let relay = start(RelayLimits::default()).await?;
    let instance_key = keypair()?;
    let mut control = register(&relay, &instance_key).await?;
    let _device = connect_device(&relay, &instance_key).await?;
    let stream_id = next_stream_id(&mut control).await?;
    let accept_path = format!("{ACCEPT_PATH_PREFIX}{stream_id}");

    // Act
    let unknown_instance = refused_status(&relay, &format!("{CONNECT_PATH_PREFIX}missing")).await?;
    let unknown_stream = refused_status(&relay, &format!("{ACCEPT_PATH_PREFIX}missing")).await?;
    let _instance = open(&relay, &accept_path).await?;
    let answered_twice = refused_status(&relay, &accept_path).await?;

    // Assert
    assert_eq!(unknown_instance, 404);
    assert_eq!(unknown_stream, 404);
    assert_eq!(answered_twice, 404);

    Ok(())
}

#[tokio::test]
async fn unanswered_stream_is_closed_and_frees_its_slot() -> TestResult {
    // Arrange
    let limits = RelayLimits {
        accept_timeout: Duration::from_millis(50),
        max_streams_per_instance: 1,
        ..RelayLimits::default()
    };
    let relay = start(limits).await?;
    let instance_key = keypair()?;
    let mut control = register(&relay, &instance_key).await?;

    // Act
    let mut unanswered = connect_device(&relay, &instance_key).await?;
    let mut over_limit = connect_device(&relay, &instance_key).await?;
    let over_limit_close = next_close(&mut over_limit).await?;
    let unanswered_close = next_close(&mut unanswered).await?;
    let stale_stream = next_stream_id(&mut control).await?;
    let stale_status =
        refused_status(&relay, &format!("{ACCEPT_PATH_PREFIX}{stale_stream}")).await?;
    let mut device = connect_device(&relay, &instance_key).await?;
    let mut instance = accept_next_stream(&relay, &mut control).await?;
    send_binary(&mut device, b"after".to_vec()).await?;
    let forwarded = next_binary(&mut instance).await?;

    // Assert
    assert_eq!(
        over_limit_close,
        (1008, "Too many streams for this instance".to_string())
    );
    assert_eq!(
        unanswered_close,
        (1001, "Instance did not answer".to_string())
    );
    assert_eq!(stale_status, 404);
    assert_eq!(forwarded, b"after");

    Ok(())
}

#[tokio::test]
async fn leaving_side_closes_the_other_side() -> TestResult {
    // Arrange
    let relay = start(RelayLimits::default()).await?;
    let (_control, mut device, mut instance) = joined_stream(&relay).await?;
    let (_other_control, mut other_device, mut other_instance) = joined_stream(&relay).await?;

    // Act
    device.close(None).await?;
    let instance_close = next_close(&mut instance).await?;
    drop(other_instance.close(None).await);
    let device_close = next_close(&mut other_device).await?;

    // Assert
    assert_eq!(instance_close, (1000, "Peer left".to_string()));
    assert_eq!(device_close, (1000, "Peer left".to_string()));

    Ok(())
}

#[tokio::test]
async fn a_closed_peer_that_still_sends_reads_everything_sent_before_the_close() -> TestResult {
    // Arrange: the instance's last message, then a text message that makes
    // the relay end the stream for both sides. The close deadline outlasts
    // the test, so the device's answer always comes in time.
    let limits = RelayLimits {
        close_timeout: Duration::from_mins(1),
        ..RelayLimits::default()
    };
    let relay = start(limits).await?;
    let (_control, mut device, mut instance) = joined_stream(&relay).await?;
    send_binary(&mut instance, b"last".to_vec()).await?;
    instance.send(Message::Text("plain".into())).await?;
    // Once the relay has hung up the instance's side, it has closed the
    // device's side as well, and a relay that hangs up without waiting for
    // the device's answer has dropped that connection too.
    let instance_read = read_to_the_end(&mut instance).await;

    // Act: the device sends again before it reads what waits for it, as a
    // pong or a request crossing the close would, and the send may fail.
    drop(send_binary(&mut device, b"late".to_vec()).await);
    // The pause gives a reset that answers the late message time to arrive
    // before the device reads. A relay that waits for the answer sends no
    // reset and keeps the connection open far longer, so the pause cannot
    // change what such a relay delivers.
    tokio::time::sleep(LATE_MESSAGE_SETTLES).await;
    let device_read = read_to_the_end(&mut device).await;

    // Assert
    assert_eq!(
        instance_read.first().map(String::as_str),
        Some("close 1008 Text messages are not supported")
    );
    assert_eq!(
        device_read,
        [
            "binary last",
            "close 1008 Text messages are not supported",
            "end"
        ]
    );

    Ok(())
}

/// Reads `client` until the connection ends and describes each message,
/// then the clean end or the error or timeout that ended the reading.
async fn read_to_the_end(client: &mut Client) -> Vec<String> {
    let mut read = Vec::new();
    loop {
        let entry = match tokio::time::timeout(Duration::from_secs(5), client.next()).await {
            Ok(Some(Ok(Message::Ping(_) | Message::Pong(_)))) => continue,
            Ok(Some(Ok(Message::Binary(bytes)))) => {
                format!("binary {}", String::from_utf8_lossy(&bytes))
            }
            Ok(Some(Ok(Message::Close(Some(frame))))) => {
                format!("close {} {}", u16::from(frame.code), frame.reason)
            }
            Ok(Some(Ok(other))) => format!("{other:?}"),
            Ok(Some(Err(error))) => format!("error {error}"),
            Ok(None) => "end".to_string(),
            Err(_) => "timeout".to_string(),
        };
        let is_last = entry == "end" || entry.starts_with("error") || entry == "timeout";
        read.push(entry);
        if is_last {
            return read;
        }
    }
}

#[tokio::test]
async fn text_messages_end_the_stream_for_both_sides() -> TestResult {
    // Arrange
    let relay = start(RelayLimits::default()).await?;
    let (_control, mut device, mut instance) = joined_stream(&relay).await?;

    // Act
    device.send(Message::Text("plain".into())).await?;
    let device_close = next_close(&mut device).await?;
    let instance_close = next_close(&mut instance).await?;

    // Assert
    let expected = (1008, "Text messages are not supported".to_string());
    assert_eq!(device_close, expected);
    assert_eq!(instance_close, expected);

    Ok(())
}

#[tokio::test]
async fn streams_above_their_byte_budget_are_closed() -> TestResult {
    // Arrange
    let limits = RelayLimits {
        max_bytes_per_minute: 8,
        ..RelayLimits::default()
    };
    let relay = start(limits).await?;
    let (_control, mut device, mut instance) = joined_stream(&relay).await?;

    // Act
    send_binary(&mut device, vec![0; 5]).await?;
    let within_budget = next_binary(&mut instance).await?;
    send_binary(&mut instance, vec![0; 4]).await?;
    let device_close = next_close(&mut device).await?;
    let instance_close = next_close(&mut instance).await?;

    // Assert
    assert_eq!(within_budget.len(), 5);
    assert_eq!(device_close, (1008, "Rate limit exceeded".to_string()));
    assert_eq!(instance_close, (1008, "Rate limit exceeded".to_string()));

    Ok(())
}

#[tokio::test]
async fn pings_and_pongs_count_their_payload_against_the_byte_budget() -> TestResult {
    // Arrange: a budget that one ping and one pong fill, and that the
    // empty pongs answering the relay's keepalive pings leave alone.
    let limits = RelayLimits {
        max_bytes_per_minute: 8,
        ..RelayLimits::default()
    };
    let relay = start(limits).await?;
    let (_control, mut device, mut instance) = joined_stream(&relay).await?;

    // Act: all from one side, so the relay reads them in this order.
    device.send(Message::Ping(vec![0; 4].into())).await?;
    device.send(Message::Pong(vec![0; 4].into())).await?;
    send_binary(&mut device, vec![0; 1]).await?;
    let device_close = next_close(&mut device).await?;
    let instance_close = next_close(&mut instance).await?;

    // Assert
    assert_eq!(device_close, (1008, "Rate limit exceeded".to_string()));
    assert_eq!(instance_close, (1008, "Rate limit exceeded".to_string()));

    Ok(())
}

#[tokio::test]
async fn joined_streams_get_keepalive_pings() -> TestResult {
    // Arrange
    let limits = RelayLimits {
        ping_interval: Duration::from_millis(20),
        ..RelayLimits::default()
    };
    let relay = start(limits).await?;
    let (_control, mut device, mut instance) = joined_stream(&relay).await?;

    // Act
    next_ping(&mut device).await?;
    next_ping(&mut instance).await?;
    send_binary(&mut device, b"still open".to_vec()).await?;
    let forwarded = next_binary(&mut instance).await?;

    // Assert
    assert_eq!(forwarded, b"still open");

    Ok(())
}
