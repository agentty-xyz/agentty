//! Closing handshakes: their deadline and the limits on connections that
//! wait in one.

use std::time::Duration;

use ag_relay::{ACCEPT_PATH_PREFIX, CONNECT_PATH_PREFIX, RelayHandle, RelayLimits};
use futures_util::SinkExt;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;
use tokio::time::{Instant, interval, timeout};
use tokio_tungstenite::tungstenite::Message;

use crate::support::{
    TestResult, answer_close, connect_device_from, hung_up, joined_stream, keypair, next_stream_id,
    raw_close_frame, raw_upgrade, register, start, start_behind_proxy, unanswered_refusal,
};

/// Longest wait for a hang-up the relay makes at once.
const AT_ONCE: Duration = Duration::from_secs(5);
/// Longest time, on the paused clock, that a close the relay makes
/// without waiting may take: far below every close deadline in these
/// tests, which waiting for one would reach.
const AT_ONCE_ON_A_PAUSED_CLOCK: Duration = Duration::from_millis(10);
/// Time a connection must stay open, on the paused clock, to count as
/// waiting in its closing handshake; far below [`limits`]' close timeout.
const STILL_OPEN: Duration = Duration::from_secs(1);

/// Limits with a close deadline long enough that a waiting connection
/// stays open through every check, and one closing slot per address.
fn limits() -> RelayLimits {
    RelayLimits {
        close_timeout: Duration::from_mins(1),
        max_closing_per_address: 1,
        ..RelayLimits::default()
    }
}

/// Returns whether the relay hangs up `connection` at once.
async fn is_hung_up_at_once(connection: &mut TcpStream) -> bool {
    timeout(AT_ONCE, hung_up(connection)).await.is_ok()
}

/// Returns whether the relay keeps `connection` open for [`STILL_OPEN`].
/// Call it on a paused clock, which skips the wait.
async fn is_still_open(connection: &mut TcpStream) -> bool {
    timeout(STILL_OPEN, hung_up(connection)).await.is_err()
}

#[tokio::test]
async fn unanswered_refusals_beyond_the_closing_limit_are_hung_up_at_once() -> TestResult {
    // Arrange: refusals from one address that never answer their close.
    let limits = RelayLimits {
        max_closing_per_address: 2,
        ..limits()
    };
    let relay = start(limits).await?;
    let mut waiting = Vec::new();
    for _ in 0..limits.max_closing_per_address {
        waiting.push(unanswered_refusal(&relay, None).await?);
    }
    let mut beyond = Vec::new();
    for _ in 0..3 {
        beyond.push(unanswered_refusal(&relay, None).await?);
    }

    // Act
    let mut beyond_hung_up = Vec::new();
    for connection in &mut beyond {
        beyond_hung_up.push(is_hung_up_at_once(connection).await);
    }
    tokio::time::pause();
    let mut waiting_open = Vec::new();
    for connection in &mut waiting {
        waiting_open.push(is_still_open(connection).await);
    }

    // Assert
    assert_eq!(beyond_hung_up, [true; 3]);
    assert_eq!(waiting_open, [true; 2]);

    Ok(())
}

#[tokio::test]
async fn the_relay_wide_closing_limit_holds_across_addresses() -> TestResult {
    // Arrange: one unanswered refusal from each of three addresses, against
    // a relay-wide limit of two and room for more per address.
    let limits = RelayLimits {
        max_closing: 2,
        max_closing_per_address: 8,
        ..limits()
    };
    let relay = start_behind_proxy(limits).await?;
    let mut first = unanswered_refusal(&relay, Some("198.51.100.1")).await?;
    let mut second = unanswered_refusal(&relay, Some("198.51.100.2")).await?;
    let mut third = unanswered_refusal(&relay, Some("198.51.100.3")).await?;

    // Act
    let third_hung_up = is_hung_up_at_once(&mut third).await;
    tokio::time::pause();
    let waiting_open = [
        is_still_open(&mut first).await,
        is_still_open(&mut second).await,
    ];

    // Assert
    assert!(third_hung_up);
    assert_eq!(waiting_open, [true; 2]);

    Ok(())
}

#[tokio::test]
async fn a_refused_device_closes_under_the_address_the_proxy_names() -> TestResult {
    // Arrange: every device stream is refused, as with an instance that has
    // all its streams, and each address may hold one closing connection.
    let limits = RelayLimits {
        max_streams_per_instance: 0,
        ..limits()
    };
    let relay = start_behind_proxy(limits).await?;
    let instance_key = keypair()?;
    let _control = register(&relay, &instance_key).await?;
    let path = format!(
        "{CONNECT_PATH_PREFIX}{}",
        instance_key.public().fingerprint()
    );
    let mut first = refused_device(&relay, &path, "198.51.100.1").await?;
    let mut same_address = refused_device(&relay, &path, "198.51.100.1").await?;
    let mut other_address = refused_device(&relay, &path, "198.51.100.2").await?;

    // Act
    let same_address_hung_up = is_hung_up_at_once(&mut same_address).await;
    tokio::time::pause();
    // The other address goes first: counted under the socket's own address,
    // it would have been hung up at once.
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
async fn refused_device(relay: &RelayHandle, path: &str, client: &str) -> TestResult<TcpStream> {
    let mut connection = raw_upgrade(relay, path, Some(client)).await?;
    raw_close_frame(&mut connection).await?;

    Ok(connection)
}

#[tokio::test]
async fn an_instance_answer_closes_under_the_address_the_proxy_names() -> TestResult {
    // Arrange: a stream whose instance answers from one address, ended by a
    // text message, once while that address holds its one closing
    // connection and once while it holds none.
    let relay = start_behind_proxy(limits()).await?;
    let (mut while_taken, _taking) =
        ended_stream_answered_from(&relay, "198.51.100.1", true).await?;
    let (mut while_free, _) = ended_stream_answered_from(&relay, "198.51.100.2", false).await?;

    // Act
    let taken_hung_up = is_hung_up_at_once(&mut while_taken).await;
    tokio::time::pause();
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
/// refusal's.
async fn ended_stream_answered_from(
    relay: &RelayHandle,
    client: &str,
    is_taken: bool,
) -> TestResult<(TcpStream, Option<TcpStream>)> {
    let instance_key = keypair()?;
    let mut control = register(relay, &instance_key).await?;
    let mut device = connect_device_from(relay, &instance_key, "203.0.113.1").await?;
    let stream_id = next_stream_id(&mut control).await?;
    let taking = if is_taken {
        Some(unanswered_refusal(relay, Some(client)).await?)
    } else {
        None
    };
    let path = format!("{ACCEPT_PATH_PREFIX}{stream_id}");
    let mut instance = raw_upgrade(relay, &path, Some(client)).await?;
    device.send(Message::Text("plain".into())).await?;
    raw_close_frame(&mut instance).await?;

    Ok((instance, taking))
}

#[tokio::test]
async fn a_closing_slot_frees_once_its_client_answers() -> TestResult {
    // Arrange: the address's one closing slot is taken.
    let relay = start(limits()).await?;
    let mut answering = unanswered_refusal(&relay, None).await?;
    let mut while_taken = unanswered_refusal(&relay, None).await?;
    let taken_hung_up = is_hung_up_at_once(&mut while_taken).await;

    // Act
    answer_close(&mut answering).await?;
    let answered_hung_up = is_hung_up_at_once(&mut answering).await;
    let mut after = unanswered_refusal(&relay, None).await?;
    tokio::time::pause();
    let after_open = is_still_open(&mut after).await;

    // Assert
    assert!(taken_hung_up);
    assert!(answered_hung_up);
    assert!(after_open);

    Ok(())
}

#[tokio::test]
async fn without_closing_slots_a_stream_to_a_stalled_device_leaves_nothing_behind() -> TestResult {
    // Arrange: no closing handshakes, a close deadline that waiting on any
    // close would reach, and a device that never reads.
    let limits = RelayLimits {
        close_timeout: Duration::from_mins(1),
        max_bytes_per_minute: usize::MAX,
        max_closing: 0,
        ..RelayLimits::default()
    };
    let relay = start(limits).await?;
    let (_control, _stalled_device, mut instance) = joined_stream(&relay).await?;
    // Paused, the clock skips the relay's wait on the full device socket,
    // after which the relay ends the stream and the flood fails.
    tokio::time::pause();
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

    // Assert: the device's full socket, which could not take the close
    // frame, was dropped at once instead of waiting a write timeout or a
    // close deadline.
    assert!(took < AT_ONCE_ON_A_PAUSED_CLOCK, "{took:?}");

    Ok(())
}

#[tokio::test]
async fn a_closing_slot_frees_at_the_close_deadline() -> TestResult {
    // Arrange: a client that never answers takes the address's one slot.
    let relay = start(limits()).await?;
    let mut silent = unanswered_refusal(&relay, None).await?;
    tokio::time::pause();

    // Act: paused, the clock skips to the deadline, where it is hung up.
    hung_up(&mut silent).await;
    let mut after = unanswered_refusal(&relay, None).await?;
    let after_open = is_still_open(&mut after).await;

    // Assert
    assert!(after_open);

    Ok(())
}

#[tokio::test]
async fn closing_limits_count_an_ipv6_client_by_its_network() -> TestResult {
    // Arrange: one unanswered refusal takes the one closing slot of its
    // `/64` network.
    let relay = start_behind_proxy(limits()).await?;
    let mut first = unanswered_refusal(&relay, Some("2001:db8:1:2::1")).await?;

    // Act
    let mut same_network = unanswered_refusal(&relay, Some("2001:db8:1:2:ffff::2")).await?;
    let same_network_hung_up = is_hung_up_at_once(&mut same_network).await;
    let mut other_network = unanswered_refusal(&relay, Some("2001:db8:1:3::1")).await?;
    tokio::time::pause();
    let waiting_open = [
        is_still_open(&mut other_network).await,
        is_still_open(&mut first).await,
    ];

    // Assert
    assert!(same_network_hung_up);
    assert_eq!(waiting_open, [true; 2]);

    Ok(())
}

#[tokio::test]
async fn a_client_that_keeps_sending_while_closing_is_hung_up_at_the_close_deadline() -> TestResult
{
    // Arrange: a client that reads its close frame but never answers it.
    let limits = RelayLimits::default();
    let relay = start(limits).await?;
    let started = Instant::now();
    let mut connection = unanswered_refusal(&relay, None).await?;
    tokio::time::pause();
    // The relay's deadline was set before this, so the time from here
    // leaves out the real time the refusal took.
    let paused = Instant::now();
    let (mut reader, mut writer) = connection.split();
    // A masked binary message of one byte, every tenth of the deadline,
    // for as long as the relay takes it.
    let keep_sending = async {
        let mut every = interval(limits.close_timeout / 10);
        loop {
            every.tick().await;
            if writer
                .write_all(&[0x82, 0x81, 0, 0, 0, 0, b'x'])
                .await
                .is_err()
            {
                std::future::pending::<()>().await;
            }
        }
    };

    // Act: the guard far beyond the deadline only stops a relay that
    // would wait for as long as the client sends.
    let ended = timeout(limits.close_timeout * 10, async {
        tokio::select! {
            () = hung_up(&mut reader) => {}
            () = keep_sending => {}
        }
    })
    .await;
    let took = started.elapsed();
    let since_paused = paused.elapsed();

    // Assert: the deadline bounds the whole close, not the wait for each
    // message.
    assert!(ended.is_ok(), "{since_paused:?}");
    assert!(took >= limits.close_timeout, "{took:?}");
    assert!(since_paused < limits.close_timeout * 2, "{since_paused:?}");

    Ok(())
}

#[tokio::test]
async fn a_client_that_reads_its_close_but_never_answers_is_hung_up_after_the_close_timeout()
-> TestResult {
    // Arrange
    let limits = RelayLimits::default();
    let relay = start(limits).await?;
    let started = Instant::now();
    let mut connection = unanswered_refusal(&relay, None).await?;
    tokio::time::pause();

    // Act
    hung_up(&mut connection).await;
    let took = started.elapsed();

    // Assert
    assert!(took >= limits.close_timeout, "{took:?}");
    assert!(took < limits.write_timeout, "{took:?}");

    Ok(())
}
