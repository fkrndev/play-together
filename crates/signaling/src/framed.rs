//! Thin framed-stream wrappers over quinn streams for RvMsg transport
//! (pattern: qr-net session.rs FramedSend/FramedRecv).

use anyhow::Result;
use quinn::{RecvStream, SendStream};

/// Length-prefixed writer.
pub struct FramedSend(pub SendStream);

impl FramedSend {
    /// Sends one raw frame (caller encodes the `RvMsg` first).
    pub async fn send_raw(&mut self, payload: &[u8]) -> Result<()> {
        pt_transport::framed::send_frame(&mut self.0, payload).await
    }
}

/// Length-prefixed reader.
pub struct FramedRecv(pub RecvStream);

impl FramedRecv {
    /// `Ok(None)` on clean peer EOF.
    pub async fn recv_raw(&mut self) -> Result<Option<Vec<u8>>> {
        pt_transport::framed::recv_frame(&mut self.0).await
    }
}
