//! In-memory loopback channels for tests (pattern: tether-transport
//! DuplexControlChannel). No sockets, no TLS — session logic runs
//! unmodified.

use std::sync::Arc;

use tokio::sync::{Mutex, mpsc};

use anyhow::Result;
use async_trait::async_trait;

use crate::channels::{ControlChannel, InputRecvChannel, InputSendChannel};

/// One end of a synchronous, already-framed channel pair. `send` on one
/// end arrives as `recv` on the other; dropping a sender yields `None`.
pub struct DuplexChannel {
    tx: mpsc::UnboundedSender<Vec<u8>>,
    rx: Mutex<mpsc::UnboundedReceiver<Vec<u8>>>,
}

impl DuplexChannel {
    /// Creates a connected pair: (a → b, b → a).
    pub fn pair() -> (Arc<Self>, Arc<Self>) {
        let (ab_tx, ab_rx) = mpsc::unbounded_channel();
        let (ba_tx, ba_rx) = mpsc::unbounded_channel();
        (
            Arc::new(Self {
                tx: ab_tx,
                rx: Mutex::new(ba_rx),
            }),
            Arc::new(Self {
                tx: ba_tx,
                rx: Mutex::new(ab_rx),
            }),
        )
    }
}

#[async_trait]
impl ControlChannel for DuplexChannel {
    async fn send(&self, payload: &[u8]) -> Result<()> {
        self.tx.send(payload.to_vec())?;
        Ok(())
    }

    async fn recv(&self) -> Result<Option<Vec<u8>>> {
        Ok(self.rx.lock().await.recv().await)
    }
}

#[async_trait]
impl InputSendChannel for DuplexChannel {
    async fn send(&self, payload: &[u8]) -> Result<()> {
        self.tx.send(payload.to_vec())?;
        Ok(())
    }
}

#[async_trait]
impl InputRecvChannel for DuplexChannel {
    async fn recv(&self) -> Result<Option<Vec<u8>>> {
        Ok(self.rx.lock().await.recv().await)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn duplex_roundtrip() {
        let (a, b) = DuplexChannel::pair();
        ControlChannel::send(a.as_ref(), b"hello").await.unwrap();
        assert_eq!(
            ControlChannel::recv(b.as_ref()).await.unwrap(),
            Some(b"hello".to_vec())
        );
        ControlChannel::send(b.as_ref(), b"world").await.unwrap();
        assert_eq!(
            ControlChannel::recv(a.as_ref()).await.unwrap(),
            Some(b"world".to_vec())
        );
        drop(a);
        assert_eq!(ControlChannel::recv(b.as_ref()).await.unwrap(), None);
    }
}
