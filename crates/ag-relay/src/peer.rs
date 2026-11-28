//! One connected client with bounded sends and a bounded close.

use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::{CloseFrame, Message, WebSocket};
use tokio::time::timeout;

use crate::close::CloseReason;
use crate::limit::{AddressLimiter, RelayLimits};

/// A client's WebSocket whose sends give up when the client stops reading,
/// so a stalled client cannot hold its connection task forever.
pub(crate) struct Peer {
    address: IpAddr,
    close_timeout: Duration,
    closing: Arc<AddressLimiter>,
    socket: WebSocket,
    write_timeout: Duration,
}

impl Peer {
    /// Wraps the `socket` of a client at `address`. Each send waits at most
    /// the write timeout of `limits`, and a close takes a slot of `closing`
    /// for at most its close timeout.
    pub(crate) fn new(
        socket: WebSocket,
        address: IpAddr,
        limits: &RelayLimits,
        closing: Arc<AddressLimiter>,
    ) -> Self {
        Self {
            address,
            close_timeout: limits.close_timeout,
            closing,
            socket,
            write_timeout: limits.write_timeout,
        }
    }

    /// Waits for the next message. Cancel-safe.
    pub(crate) async fn receive(&mut self) -> Option<Result<Message, axum::Error>> {
        self.socket.recv().await
    }

    /// Sends one message and returns whether the client took it in time.
    pub(crate) async fn send(&mut self, message: Message) -> bool {
        let sent = timeout(self.write_timeout, self.socket.send(message)).await;

        matches!(sent, Ok(Ok(())))
    }

    /// Ends the connection with `reason`, then hangs up.
    ///
    /// While a closing slot is free, it runs the closing handshake: it sends
    /// the close frame, or the reply to the client's own, and reads and
    /// drops what the client still sends until it has answered, for at most
    /// the close timeout in all. Hanging up before that would leave the
    /// client's late messages, such as a pong or its close reply, unread;
    /// the operating system then resets the connection, which can discard
    /// the messages still queued for the client, such as the last ones
    /// forwarded before the close.
    ///
    /// When the relay or the client's address already holds as many closing
    /// connections as allowed, it hangs up at once: it offers the close frame
    /// to the socket once, which a socket with room takes, and never waits
    /// for one that is full.
    pub(crate) async fn close(mut self, reason: CloseReason) {
        let frame = Message::Close(Some(CloseFrame {
            code: reason.code(),
            reason: reason.text().into(),
        }));
        let Some(_closing) = self.closing.reserve(self.address) else {
            // A zero timeout polls the send once before it gives up.
            let _ = timeout(Duration::ZERO, self.socket.send(frame)).await;

            return;
        };
        let handshake = async {
            // A client that closed first gets its reply on the next read.
            let _ = self.socket.send(frame).await;
            while let Some(Ok(_)) = self.socket.recv().await {}
        };
        let _ = timeout(self.close_timeout, handshake).await;
    }
}
