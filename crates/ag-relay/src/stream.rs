//! One stream: a device's connection joined to the one its instance dials.

use std::sync::Arc;

use axum::extract::ws::Message;
use tokio::sync::oneshot;
use tokio::time::{interval, timeout};

use crate::close::CloseReason;
use crate::limit::ByteBudget;
use crate::peer::Peer;
use crate::server::RelayState;

/// Random bytes in a stream identifier.
const STREAM_ID_BYTES: usize = 16;

/// Opens a stream for `device` toward `instance_id`, waits for the instance
/// to answer, and forwards messages until either side leaves.
///
/// Messages the device sends before the answer stay in its socket and are
/// forwarded once the stream is joined.
pub(crate) async fn serve_device(mut device: Peer, state: Arc<RelayState>, instance_id: String) {
    let _open_socket = state.track_socket();
    let (open_stream, answer) = match OpenStream::open(&state, instance_id) {
        Ok(opened) => opened,
        Err(reason) => {
            device.close(reason).await;

            return;
        }
    };
    let answered = tokio::select! {
        biased;
        () = state.stopping() => Err(CloseReason::RelayStopped),
        answered = timeout(state.limits.accept_timeout, answer) => {
            answered.ok().and_then(Result::ok).ok_or(CloseReason::NoAnswer)
        }
    };

    // Each branch frees the stream's slot before its closing handshakes,
    // which count against the relay's closing limits instead.
    match answered {
        Ok(mut instance) => {
            let reason = splice(&mut device, &mut instance, &state).await;
            drop(open_stream);
            tokio::join!(device.close(reason), instance.close(reason));
        }
        Err(reason) => {
            drop(open_stream);
            device.close(reason).await;
        }
    }
}

/// Hands `instance` to the device waiting on `stream_id` and returns whether
/// the device took it. The socket is dropped when the stream was answered or
/// closed in the meantime.
pub(crate) fn answer(instance: Peer, state: &RelayState, stream_id: &str) -> bool {
    state
        .registry
        .accept_stream(stream_id)
        .is_some_and(|answer_tx| answer_tx.send(instance).is_ok())
}

/// A stream counted against its instance until dropped.
struct OpenStream {
    instance_id: String,
    state: Arc<RelayState>,
    stream_id: String,
}

impl OpenStream {
    /// Names a new stream, announces it to the instance, and returns the
    /// receiver of the instance's answering socket.
    fn open(
        state: &Arc<RelayState>,
        instance_id: String,
    ) -> Result<(Self, oneshot::Receiver<Peer>), CloseReason> {
        let mut bytes = [0; STREAM_ID_BYTES];
        getrandom::fill(&mut bytes)?;
        let stream_id = hex::encode(bytes);
        let answer = state
            .registry
            .open_stream(&instance_id, &stream_id, &state.limits)?;
        let open_stream = Self {
            instance_id,
            state: Arc::clone(state),
            stream_id,
        };

        Ok((open_stream, answer))
    }
}

impl Drop for OpenStream {
    fn drop(&mut self) {
        self.state
            .registry
            .close_stream(&self.instance_id, &self.stream_id);
    }
}

/// Forwards binary messages between the two peers until one side leaves,
/// stops reading, breaks a rule, or the relay stops. Returns the reason to
/// close both sides with.
async fn splice(device: &mut Peer, instance: &mut Peer, state: &RelayState) -> CloseReason {
    let mut budget = ByteBudget::new(state.limits.max_bytes_per_minute);
    let mut ping = interval(state.limits.ping_interval);

    loop {
        let ended = tokio::select! {
            () = state.stopping() => Some(CloseReason::RelayStopped),
            _ = ping.tick() => {
                device.send(Message::Ping(Vec::new().into())).await;
                instance.send(Message::Ping(Vec::new().into())).await;

                None
            }
            message = device.receive() => forward(message, instance, &mut budget).await,
            message = instance.receive() => forward(message, device, &mut budget).await,
        };
        if let Some(reason) = ended {
            return reason;
        }
    }
}

/// Forwards one received message to the other side. Returns the reason to
/// end the stream, if any. A peer that does not take the message in time
/// counts as gone.
///
/// Pings and pongs are not forwarded, but their payload counts against the
/// budget as forwarded bytes do: the relay answers each ping with a pong of
/// the same payload, and needs none of them, so sending them is no cheaper
/// than sending data. Empty ones, such as the answers to the relay's own
/// keepalive pings, cost nothing.
async fn forward(
    message: Option<Result<Message, axum::Error>>,
    to: &mut Peer,
    budget: &mut ByteBudget,
) -> Option<CloseReason> {
    match message {
        Some(Ok(Message::Binary(bytes))) => {
            if !budget.spend(bytes.len()) {
                return Some(CloseReason::RateLimited);
            }
            if !to.send(Message::Binary(bytes)).await {
                return Some(CloseReason::PeerLeft);
            }

            None
        }
        Some(Ok(Message::Ping(payload) | Message::Pong(payload))) => {
            (!budget.spend(payload.len())).then_some(CloseReason::RateLimited)
        }
        Some(Ok(Message::Text(_))) => Some(CloseReason::TextMessage),
        Some(Ok(Message::Close(_)) | Err(_)) | None => Some(CloseReason::PeerLeft),
    }
}
