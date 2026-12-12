//! Server-sent event reading tests; the Responses event stream tests cover
//! the decoder's size bounds.

use super::SseDecoder;

#[test]
fn returns_the_data_of_each_event_split_across_chunks() {
    // Arrange
    let mut events = SseDecoder::default();

    // Act
    let first = events
        .push(b": keep-alive\r\nevent: delta\r\ndata: a\r\n\r\ndata: b\ndata:")
        .expect("the first chunk should read");
    let second = events
        .push(b"c\n\n\ndata: tail")
        .expect("the second chunk should read");
    let last = events.finish().expect("the trailing event should read");

    // Assert
    assert_eq!(first, ["a"]);
    assert_eq!(second, ["b\nc"]);
    assert_eq!(last.as_deref(), Some("tail"));
}

#[test]
fn reads_each_replay_fixture_the_same_cut_at_any_byte() {
    // Arrange
    let bodies: [&[u8]; 3] = [
        include_bytes!(
            "../tests/fixtures/replay/chat_completions/stream-with-reasoning-and-usage/\
             0001-response.sse"
        ),
        include_bytes!(
            "../tests/fixtures/replay/responses/stream-with-text-and-usage/0001-response.sse"
        ),
        include_bytes!(
            "../tests/fixtures/replay/anthropic_messages/stream-with-thinking-and-text/\
             0001-response.sse"
        ),
    ];

    for body in bodies {
        let whole = decode(&[body]);

        // Act
        let mismatches: Vec<usize> = (1..body.len())
            .filter(|&cut| decode(&[&body[..cut], &body[cut..]]) != whole)
            .collect();

        // Assert
        assert!(whole.len() > 4, "{whole:?}");
        assert!(mismatches.is_empty(), "differs when cut at {mismatches:?}");
    }
}

#[test]
fn finishes_without_a_pending_event() {
    // Arrange
    let mut events = SseDecoder::default();
    events.push(b"data: a\n\n").expect("the event should read");

    // Act
    let last = events.finish().expect("an empty tail should read");

    // Assert
    assert_eq!(last, None);
}

/// Returns the data of every event `chunks` carry, read in order.
fn decode(chunks: &[&[u8]]) -> Vec<String> {
    let mut decoder = SseDecoder::default();
    let mut events = Vec::new();
    for chunk in chunks {
        events.extend(decoder.push(chunk).expect("the chunk should read"));
    }
    events.extend(decoder.finish().expect("the stream should finish"));

    events
}
