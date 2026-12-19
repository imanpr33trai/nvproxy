//! Graceful shutdown support.

use tokio::sync::watch;

/// A shutdown signal that can be triggered by SIGTERM/SIGINT or programmatically.
///
/// The sender retains a receiver so that `send` always succeeds even when no
/// external waiter is currently subscribed (otherwise the signal would be lost).
#[derive(Clone)]
pub struct Shutdown {
    tx: watch::Sender<bool>,
    /// Keeps the channel alive so `send` never fails for lack of receivers.
    _keepalive_rx: watch::Receiver<bool>,
}

impl Shutdown {
    /// Create a new shutdown signal.
    pub fn new() -> Self {
        let (tx, rx) = watch::channel(false);
        Self {
            tx,
            _keepalive_rx: rx,
        }
    }

    /// Trigger shutdown.
    pub fn trigger(&self) {
        let _ = self.tx.send(true);
    }

    /// Wait until shutdown is triggered.
    ///
    /// Returns immediately if shutdown was already triggered before this call
    /// (otherwise `changed()` would block forever on an already-set value).
    pub async fn wait(&self) {
        if self.is_triggered() {
            return;
        }
        let mut rx = self.tx.subscribe();
        // Ignore send errors (channel closed means we're shutting down anyway).
        let _ = rx.changed().await;
    }

    /// Whether shutdown has been triggered.
    pub fn is_triggered(&self) -> bool {
        *self.tx.borrow()
    }
}

impl Default for Shutdown {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn shutdown_triggers() {
        let shutdown = Shutdown::new();
        assert!(!shutdown.is_triggered());
        shutdown.trigger();
        assert!(shutdown.is_triggered());
        // wait() should return immediately once triggered.
        shutdown.wait().await;
    }

    #[tokio::test]
    async fn wait_returns_on_trigger() {
        let shutdown = Shutdown::new();
        let s2 = shutdown.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            s2.trigger();
        });
        shutdown.wait().await;
        assert!(shutdown.is_triggered());
    }
}
