use std::time::Duration;

use ag_noise::StaticKeypair;
use futures_util::{SinkExt, StreamExt};
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;

use super::support::{
    Client, FLOOD_PINGS, PIPE_BYTES, Relay, TestResult, hangs_up_within, next_data, next_stream_id,
    ping_payload, read_to_the_end, send_pings, settle,
};
use crate::RelayLimits;
use crate::server::{
    ACCEPT_PATH_PREFIX, CONNECT_PATH_PREFIX, CONTROL_FRAME_BYTES, CONTROL_MESSAGE_BYTES,
    STREAM_MESSAGE_BYTES, write_buffer_bytes,
};

/// Address a proxy names for the device in tests that count it apart.
const DEVICE: &str = "198.51.100.1";
/// Longest wait, on the paused clock, for a hang-up the relay has already
/// made or makes without waiting: far below the deadlines these tests
/// leave running, which a relay still waiting would reach first.
const PROMPT: Duration = Duration::from_secs(1);
/// One step of the timer, so a sleep ends after a deadline set in the same
/// instant.
const TICK: Duration = Duration::from_millis(1);

#[tokio::test]
async fn what_waits_for_a_client_that_does_not_read_stays_within_its_write_buffer() -> TestResult {
    // Arrange: a control connection and both sides of a stream, and a byte
    // budget that lets every ping through.
    let limits = RelayLimits {
        max_bytes_per_minute: usize::MAX,
        ..RelayLimits::default()
    };
    let relay = Relay::start(limits, false);
    let instance_key = StaticKeypair::generate()?;
    let mut control = relay.register(&instance_key).await?;
    let mut device = relay.open(&connect_path(&instance_key), None).await?;
    let accept_path = format!(
        "{ACCEPT_PATH_PREFIX}{}",
        next_stream_id(&mut control).await?
    );
    let mut instance = relay.open(&accept_path, None).await?;

    // Act: each client sends its pings without reading, waits until the
    // relay has read them all, then reads until the pong to its last ping,
    // which the relay keeps for last.
    tokio::time::pause();
    let mut held = Vec::new();
    for (client, message_bytes) in [
        (&mut control, CONTROL_MESSAGE_BYTES),
        (&mut device, STREAM_MESSAGE_BYTES),
        (&mut instance, STREAM_MESSAGE_BYTES),
    ] {
        send_pings(client).await?;
        settle().await;
        let pongs = pongs_before_the_last(client).await?;
        held.push((pongs * CONTROL_FRAME_BYTES, message_bytes));
    }

    // Assert: whatever the client sent, the pongs that waited for it fit in
    // its connection and the write buffer of its endpoint.
    for (held_bytes, message_bytes) in held {
        let bound = PIPE_BYTES + write_buffer_bytes(message_bytes);
        assert!(
            held_bytes <= bound,
            "{held_bytes} bytes held, {bound} allowed"
        );
    }

    Ok(())
}

#[tokio::test]
async fn a_replaced_control_connection_is_hung_up_by_its_close_deadline_although_its_send_is_blocked()
-> TestResult {
    // Arrange: the earlier control connection fills its connection without
    // reading, so neither the keepalive ping nor the stream notice due to
    // it can go out. A write timeout far beyond the close deadline tells
    // waiting out a send apart from closing at once.
    let limits = RelayLimits {
        write_timeout: Duration::from_mins(1),
        ..RelayLimits::default()
    };
    let relay = Relay::start(limits, false);
    let instance_key = StaticKeypair::generate()?;
    let mut earlier = relay.register(&instance_key).await?;
    tokio::time::pause();
    send_pings(&mut earlier).await?;
    let _device = relay.open(&connect_path(&instance_key), None).await?;
    settle().await;

    // Act: the newer registration replaces the earlier one inside its send.
    // Reading the earlier connection only once its close deadline has
    // passed leaves the relay no room for that send until then.
    let _newer = relay.register(&instance_key).await?;
    tokio::time::sleep(limits.close_timeout + TICK).await;
    let earlier_read = timeout(limits.close_timeout / 2, read_to_the_end(&mut earlier)).await?;

    // Assert: hung up without the notice, which waited behind the blocked
    // send, and without its close frame, for which there was no room.
    assert_eq!(earlier_read, ["hung up"]);

    Ok(())
}

#[tokio::test]
async fn a_close_whose_frame_does_not_fit_holds_its_closing_slot_until_the_deadline() -> TestResult
{
    // Arrange: the relay closes a device whose connection is full, so the
    // close frame cannot go out while the device does not read.
    let limits = full_device_limits();
    let relay = Relay::start(limits, true);
    tokio::time::pause();
    let mut device = full_device_whose_stream_ended(&relay).await?;

    // Act
    let mut while_closing = relay.unanswered_refusal(DEVICE).await?;
    let while_closing_hung_up = hangs_up_within(&mut while_closing, PROMPT).await;
    tokio::time::sleep(limits.close_timeout + TICK).await;
    let device_read = timeout(PROMPT, read_to_the_end(&mut device)).await?;

    // Assert: the device's close counted against its address although its
    // frame could not be sent, and ended at its deadline without it.
    assert!(while_closing_hung_up);
    assert_eq!(device_read, ["hung up"]);

    Ok(())
}

#[tokio::test]
async fn a_full_client_that_reads_again_gets_its_close_frame() -> TestResult {
    // Arrange: the relay closes a device whose connection is full of pongs.
    let relay = Relay::start(full_device_limits(), true);
    tokio::time::pause();
    let mut device = full_device_whose_stream_ended(&relay).await?;

    // Act: the device reads again before the close deadline.
    let device_read = timeout(PROMPT, read_to_the_end(&mut device)).await?;

    // Assert: the pongs made way for the close frame and its reason.
    assert_eq!(
        device_read.first().map(String::as_str),
        Some(
            "close Some(CloseFrame { code: Policy, reason: Utf8Bytes(b\"Text messages are not \
             supported\") })"
        )
    );
    assert_eq!(device_read.len(), 2);

    Ok(())
}

/// Limits for [`full_device_whose_stream_ended`]: a close deadline far
/// beyond [`PROMPT`], one closing slot per address, a budget every ping
/// fits, and a write timeout well before the deadline, after which the
/// stream's keepalive ping to the full device gives up.
fn full_device_limits() -> RelayLimits {
    RelayLimits {
        close_timeout: Duration::from_mins(1),
        max_bytes_per_minute: usize::MAX,
        max_closing_per_address: 1,
        write_timeout: Duration::from_secs(1),
        ..RelayLimits::default()
    }
}

/// Joins a stream from a device at [`DEVICE`] that fills its connection
/// without reading, ends it with a text message from the instance, and
/// returns the device once the relay has begun to close it. Call it on a
/// paused clock.
async fn full_device_whose_stream_ended(relay: &Relay) -> TestResult<Client> {
    let instance_key = StaticKeypair::generate()?;
    let mut control = relay.register(&instance_key).await?;
    let mut device = relay
        .open(&connect_path(&instance_key), Some(DEVICE))
        .await?;
    let accept_path = format!(
        "{ACCEPT_PATH_PREFIX}{}",
        next_stream_id(&mut control).await?
    );
    let mut instance = relay.open(&accept_path, None).await?;
    send_pings(&mut device).await?;
    settle().await;
    instance.send(Message::Text("plain".into())).await?;
    // The relay closes the device first, so its close has begun by the
    // time the instance gets its own close frame.
    let Message::Close(Some(_)) = next_data(&mut instance).await? else {
        return Err("expected the instance's close frame".into());
    };

    Ok(device)
}

/// Path a device opens a stream toward `instance_key` on.
fn connect_path(instance_key: &StaticKeypair) -> String {
    format!(
        "{CONNECT_PATH_PREFIX}{}",
        instance_key.public().fingerprint()
    )
}

/// Reads `client` until the pong to the last ping [`send_pings`] sent and
/// returns how many pongs came before it.
async fn pongs_before_the_last(client: &mut Client) -> TestResult<usize> {
    let last = ping_payload(FLOOD_PINGS - 1);
    let mut pongs = 0;
    loop {
        match client.next().await.ok_or("connection ended")?? {
            Message::Pong(payload) if *payload == last => return Ok(pongs),
            Message::Pong(_) => pongs += 1,
            Message::Ping(_) => {}
            other => return Err(format!("expected a pong, got {other:?}").into()),
        }
    }
}
