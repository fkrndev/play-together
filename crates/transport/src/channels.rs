//! Role-shaped traits over a connection (pattern: tether-transport
//! ControlChannel/InputChannel/VideoChannel/ConnectionInfo). Session code
//! depends on these, not on `quinn`, so it can run over loopback channels
//! in tests (`test_support`).

use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use async_trait::async_trait;
use bytes::Bytes;

use crate::connection::{Connection, Control, InputReceiver, InputSender};

/// Framed, ordered, reliable message channel — the control stream.
#[async_trait]
pub trait ControlChannel: Send + Sync {
    async fn send(&self, payload: &[u8]) -> Result<()>;
    /// `Ok(None)` on clean peer EOF.
    async fn recv(&self) -> Result<Option<Vec<u8>>>;
}

/// Framed input channel halves (client → host events).
#[async_trait]
pub trait InputSendChannel: Send + Sync {
    async fn send(&self, payload: &[u8]) -> Result<()>;
}

#[async_trait]
pub trait InputRecvChannel: Send + Sync {
    async fn recv(&self) -> Result<Option<Vec<u8>>>;
}

/// Unreliable datagram channel for media shards.
pub trait DatagramChannel: Send + Sync {
    /// Fire-and-forget; must not block the caller.
    fn send(&self, payload: Bytes) -> Result<()>;
    /// Async receive of the next datagram.
    fn recv(&self) -> impl std::future::Future<Output = Result<Bytes>> + Send;
}

/// Connection metadata used by ABR and diagnostics.
pub trait ConnectionInfo: Send + Sync {
    fn rtt(&self) -> Duration;
}

#[async_trait]
impl ControlChannel for Control {
    async fn send(&self, payload: &[u8]) -> Result<()> {
        Control::send(self, payload).await
    }

    async fn recv(&self) -> Result<Option<Vec<u8>>> {
        Control::recv(self).await
    }
}

#[async_trait]
impl InputSendChannel for InputSender {
    async fn send(&self, payload: &[u8]) -> Result<()> {
        InputSender::send(self, payload).await
    }
}

#[async_trait]
impl InputRecvChannel for InputReceiver {
    async fn recv(&self) -> Result<Option<Vec<u8>>> {
        InputReceiver::recv(self).await
    }
}

impl DatagramChannel for Connection {
    fn send(&self, payload: Bytes) -> Result<()> {
        self.send_datagram(payload)
    }

    async fn recv(&self) -> Result<Bytes> {
        self.recv_datagram().await
    }
}

impl ConnectionInfo for Connection {
    fn rtt(&self) -> Duration {
        self.rtt()
    }
}

/// Convenience aliases for session signatures.
pub type SharedControl = Arc<dyn ControlChannel>;
pub type SharedDatagram = Arc<dyn DatagramChannel>;
