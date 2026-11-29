use std::time::Duration;

use ag_noise::StaticKeypair;
use futures_util::SinkExt;
use tokio::io::{AsyncWriteExt, DuplexStream, WriteHalf};
use tokio::time::{Instant, interval, sleep_until};
use tokio_tungstenite::tungstenite::Message;

use super::support::{
    Client, PROMPT, Relay, TICK, TestResult, answer_close, connect_path, hangs_up_within,
    next_stream_id, raw_close_frame,
};
use crate::RelayLimits;
use crate::server::ACCEPT_PATH_PREFIX;

/// Limits with a close deadline far beyond [`PROMPT`], so a waiting
/// connection stays open through every check, and one closing slot per
/// address.
fn limits() -> RelayLimits {
    RelayLimits {
        close_timeout: Duration::from_mins(1),
        max_closing_per_address: 1,
        ..RelayLimits::default()
    }
}

/// Returns whether the relay hangs up `connection` without waiting.
async fn is_hung_up_at_once(connection: &mut DuplexStream) -> bool {
    hangs_up_within(connection, PROMPT).await
}

/// Returns whether the relay keeps `connection` open for [`PROMPT`], as it
/// does while waiting in its closing handshake.
async fn is_still_open(connection: &mut DuplexStream) -> bool {
    !hangs_up_within(connection, PROMPT).await
}

/// Sends a masked binary message of one byte every `every`, for as long as
/// the relay takes them, as a client that keeps sending while its close is
/// unanswered does.
async fn keep_sending(mut writer: WriteHalf<DuplexStream>, every: Duration) {
    let mut ticks = interval(every);
    loop {
        ticks.tick().await;
        if writer
            .write_all(&[0x82, 0x81, 0, 0, 0, 0, b'x'])
            .await
            .is_err()
        {
            return;
        }
    }
}

#[tokio::test(start_paused = true)]
async fn unanswered_refusals_beyond_the_closing_limit_are_hung_up_at_once() -> TestResult {
    // Arrange: refusals from one address that never answer their close.
    let limits = RelayLimits {
        max_closing_per_address: 2,
        ..limits()
    };
    let relay = Relay::start(limits, false);
    let mut waiting = Vec::new();
    for _ in 0..limits.max_closing_per_address {
        waiting.push(relay.unanswered_refusal(None).await?);
    }
    let mut beyond = Vec::new();
    for _ in 0..3 {
        beyond.push(relay.unanswered_refusal(None).await?);
    }

    // Act
    let mut beyond_hung_up = Vec::new();
    for connection in &mut beyond {
        beyond_hung_up.push(is_hung_up_at_once(connection).await);
    }
    let mut waiting_open = Vec::new();
    for connection in &mut waiting {
        waiting_open.push(is_still_open(connection).await);
    }

    // Assert
    assert_eq!(beyond_hung_up, [true; 3]);
    assert_eq!(waiting_open, [true; 2]);

    Ok(())
}

#[tokio::test(start_paused = true)]
async fn the_relay_wide_closing_limit_holds_across_addresses() -> TestResult {
    // Arrange: one unanswered refusal from each of three addresses, against
    // a relay-wide limit of two and room for more per address.
    let limits = RelayLimits {
        max_closing: 2,
        max_closing_per_address: 8,
        ..limits()
    };
    let relay = Relay::start(limits, true);
    let mut first = relay.unanswered_refusal(Some("198.51.100.1")).await?;
    let mut second = relay.unanswered_refusal(Some("198.51.100.2")).await?;
    let mut third = relay.unanswered_refusal(Some("198.51.100.3")).await?;

    // Act
    let third_hung_up = is_hung_up_at_once(&mut third).await;
    let waiting_open = [
        is_still_open(&mut first).await,
        is_still_open(&mut second).await,
    ];

    // Assert
    assert!(third_hung_up);
    assert_eq!(waiting_open, [true; 2]);

    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_refused_device_closes_under_the_address_the_proxy_names() -> TestResult {
    // Arrange: every device stream is refused, as with an instance that has
    // all its streams, and each address may hold one closing connection.
    let limits = RelayLimits {
        max_streams_per_instance: 0,
        ..limits()
    };
    let relay = Relay::start(limits, true);
    let instance_key = StaticKeypair::generate()?;
    let _control = relay.register(&instance_key).await?;
    let path = connect_path(&instance_key);
    let mut first = refused_device(&relay, &path, "198.51.100.1").await?;
    let mut same_address = refused_device(&relay, &path, "198.51.100.1").await?;
    let mut other_address = refused_device(&relay, &path, "198.51.100.2").await?;

    // Act
    let same_address_hung_up = is_hung_up_at_once(&mut same_address).await;
    // The other address goes first: counted under the connection's own
    // address, it would have been hung up at once.
    let waiting_open = [
        is_still_open(&mut other_address).await,
        is_still_open(&mut first).await,
    ];

    // Assert
    assert!(same_address_hung_up);
    assert_eq!(waiting_open, [true; 2]);

    Ok(())
}

/// Opens a device stream to `path` from `client` and returns its raw
/// connection once the relay's refusal has arrived, unanswered.
async fn refused_device(relay: &Relay, path: &str, client: &str) -> TestResult<DuplexStream> {
    let mut connection = relay.raw_upgrade(path, Some(client)).await?;
    raw_close_frame(&mut connection).await?;

    Ok(connection)
}

#[tokio::test(start_paused = true)]
async fn an_instance_answer_closes_under_the_address_the_proxy_names() -> TestResult {
    // Arrange: a stream whose instance answers from one address, ended by a
    // text message, once while that address holds its one closing
    // connection and once while it holds none.
    let relay = Relay::start(limits(), true);
    let (mut while_taken, _taking) =
        ended_stream_answered_from(&relay, "198.51.100.1", true).await?;
    let (mut while_free, _) = ended_stream_answered_from(&relay, "198.51.100.2", false).await?;

    // Act
    let taken_hung_up = is_hung_up_at_once(&mut while_taken).await;
    let free_open = is_still_open(&mut while_free).await;

    // Assert
    assert!(taken_hung_up);
    assert!(free_open);

    Ok(())
}

/// Opens a stream whose instance answers with a raw connection from
/// `client`, after an unanswered refusal from `client` when `is_taken`,
/// ends the stream with a text message from the device, and returns the
/// instance's connection once its close frame has arrived, with the
/// refusal's and the device.
async fn ended_stream_answered_from(
    relay: &Relay,
    client: &str,
    is_taken: bool,
) -> TestResult<(DuplexStream, (Option<DuplexStream>, Client))> {
    let instance_key = StaticKeypair::generate()?;
    let mut control = relay.register(&instance_key).await?;
    let mut device = relay
        .open(&connect_path(&instance_key), Some("203.0.113.1"))
        .await?;
    let stream_id = next_stream_id(&mut control).await?;
    let taking = if is_taken {
        Some(relay.unanswered_refusal(Some(client)).await?)
    } else {
        None
    };
    let path = format!("{ACCEPT_PATH_PREFIX}{stream_id}");
    let mut instance = relay.raw_upgrade(&path, Some(client)).await?;
    device.send(Message::Text("plain".into())).await?;
    raw_close_frame(&mut instance).await?;

    Ok((instance, (taking, device)))
}

#[tokio::test(start_paused = true)]
async fn a_closing_slot_frees_once_its_client_answers() -> TestResult {
    // Arrange: the address's one closing slot is taken.
    let relay = Relay::start(limits(), false);
    let mut answering = relay.unanswered_refusal(None).await?;
    let mut while_taken = relay.unanswered_refusal(None).await?;
    let taken_hung_up = is_hung_up_at_once(&mut while_taken).await;

    // Act
    answer_close(&mut answering).await?;
    let answered_hung_up = is_hung_up_at_once(&mut answering).await;
    let mut after = relay.unanswered_refusal(None).await?;
    let after_open = is_still_open(&mut after).await;

    // Assert
    assert!(taken_hung_up);
    assert!(answered_hung_up);
    assert!(after_open);

    Ok(())
}

#[tokio::test(start_paused = true)]
async fn without_closing_slots_a_stream_to_a_stalled_device_leaves_nothing_behind() -> TestResult {
    // Arrange: no closing handshakes, a close deadline that waiting on any
    // close would reach, and a device that never reads.
    let limits = RelayLimits {
        close_timeout: Duration::from_mins(1),
        max_bytes_per_minute: usize::MAX,
        max_closing: 0,
        ..RelayLimits::default()
    };
    let relay = Relay::start(limits, false);
    let instance_key = StaticKeypair::generate()?;
    let mut control = relay.register(&instance_key).await?;
    let _stalled_device = relay.open(&connect_path(&instance_key), None).await?;
    let accept_path = format!(
        "{ACCEPT_PATH_PREFIX}{}",
        next_stream_id(&mut control).await?
    );
    let mut instance = relay.open(&accept_path, None).await?;
    // The clock moves only once the relay's send to the full device waits
    // alone, to its write timeout, after which the relay ends the stream
    // and the flood fails.
    let chunk = vec![0; 60_000];
    while instance
        .send(Message::Binary(chunk.clone().into()))
        .await
        .is_ok()
    {}

    // Act: shutting down waits until every connection's task has ended.
    let started = Instant::now();
    relay.shutdown().await;
    let took = started.elapsed();

    // Assert: the device's full connection, which could not take the close
    // frame, was dropped at once instead of waiting a write timeout or a
    // close deadline, so the clock never had to move.
    assert_eq!(took, Duration::ZERO);

    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_closing_slot_frees_at_the_close_deadline() -> TestResult {
    // Arrange: a client that keeps sending but never answers its close takes
    // the address's one slot. The relay set the close deadline before its
    // close frame went out, and the clock cannot move in between.
    let limits = limits();
    let relay = Relay::start(limits, false);
    let holding = relay.unanswered_refusal(None).await?;
    let deadline = Instant::now() + limits.close_timeout;
    let (mut holding_reader, holding_writer) = tokio::io::split(holding);
    tokio::spawn(keep_sending(holding_writer, limits.close_timeout / 10));

    // Act: a refusal just before the deadline, a wait for the holder's
    // hang-up, and a refusal once it has come.
    sleep_until(deadline - PROMPT - TICK).await;
    let mut before = relay.unanswered_refusal(None).await?;
    let before_hung_up = is_hung_up_at_once(&mut before).await;
    let holder_hung_up = hangs_up_within(&mut holding_reader, limits.close_timeout).await;
    let held_until = Instant::now();
    let mut after = relay.unanswered_refusal(None).await?;
    let after_open = is_still_open(&mut after).await;

    // Assert: the slot was held until the deadline, whatever the holder
    // sent, and free right after it.
    assert!(before_hung_up);
    assert!(holder_hung_up);
    assert!(
        (deadline..deadline + TICK).contains(&held_until),
        "held {:?} past the deadline",
        held_until.saturating_duration_since(deadline)
    );
    assert!(after_open);

    Ok(())
}

#[tokio::test(start_paused = true)]
async fn closing_limits_count_an_ipv6_client_by_its_network() -> TestResult {
    // Arrange: one unanswered refusal takes the one closing slot of its
    // `/64` network.
    let relay = Relay::start(limits(), true);
    let mut first = relay.unanswered_refusal(Some("2001:db8:1:2::1")).await?;

    // Act
    let mut same_network = relay
        .unanswered_refusal(Some("2001:db8:1:2:ffff::2"))
        .await?;
    let same_network_hung_up = is_hung_up_at_once(&mut same_network).await;
    let mut other_network = relay.unanswered_refusal(Some("2001:db8:1:3::1")).await?;
    let waiting_open = [
        is_still_open(&mut other_network).await,
        is_still_open(&mut first).await,
    ];

    // Assert
    assert!(same_network_hung_up);
    assert_eq!(waiting_open, [true; 2]);

    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_client_that_keeps_sending_while_closing_is_hung_up_at_the_close_deadline() -> TestResult
{
    // Arrange: a client that reads its close frame but never answers it,
    // and sends a message every tenth of the deadline instead.
    let limits = RelayLimits::default();
    let relay = Relay::start(limits, false);
    let connection = relay.unanswered_refusal(None).await?;
    let closing_since = Instant::now();
    let (mut reader, writer) = tokio::io::split(connection);
    tokio::spawn(keep_sending(writer, limits.close_timeout / 10));

    // Act: the guard far beyond the deadline only stops a relay that would
    // wait for as long as the client sends.
    let hung_up = hangs_up_within(&mut reader, limits.close_timeout * 10).await;
    let took = closing_since.elapsed();

    // Assert: the deadline bounds the whole close, not the wait for each
    // message.
    assert!(hung_up, "{took:?}");
    assert!(
        (limits.close_timeout..limits.close_timeout + TICK).contains(&took),
        "{took:?}"
    );

    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_client_that_reads_its_close_but_never_answers_is_hung_up_after_the_close_timeout()
-> TestResult {
    // Arrange
    let limits = RelayLimits::default();
    let relay = Relay::start(limits, false);
    let mut connection = relay.unanswered_refusal(None).await?;
    let closing_since = Instant::now();

    // Act
    let hung_up = hangs_up_within(&mut connection, limits.write_timeout).await;
    let took = closing_since.elapsed();

    // Assert: at the close deadline, long before the write timeout.
    assert!(hung_up, "{took:?}");
    assert!(
        (limits.close_timeout..limits.close_timeout + TICK).contains(&took),
        "{took:?}"
    );

    Ok(())
}
