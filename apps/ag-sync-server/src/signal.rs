//! Process signals that stop the service: termination, which service
//! managers and container runtimes send, and interrupt.

use tokio::signal::unix::{Signal, SignalKind, signal};

/// Listeners for the signals that stop the service.
pub(crate) struct StopSignals {
    interrupt: Signal,
    terminate: Signal,
}

impl StopSignals {
    /// Starts listening for both signals. Listen before the service starts
    /// so that a signal sent right after startup still stops it cleanly.
    pub(crate) fn listen() -> std::io::Result<Self> {
        let interrupt = signal(SignalKind::interrupt())?;
        let terminate = signal(SignalKind::terminate())?;

        Ok(Self {
            interrupt,
            terminate,
        })
    }

    /// Resolves when either signal arrives, and logs which one did.
    pub(crate) async fn wait(mut self) {
        let name = tokio::select! {
            _ = self.interrupt.recv() => "SIGINT",
            _ = self.terminate.recv() => "SIGTERM",
        };
        tracing::info!(signal = name, "stop signal received");
    }
}
