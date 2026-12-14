//! One session connection: control stream, input stream, datagrams.
//!
//! Channel layout (pattern: qr-proto docs/protocol.md):
//! - first bidirectional stream: control messages, length-prefixed
//! - first unidirectional stream starting with byte `0x01`: input events
//! - QUIC datagrams: video shards, audio, punch packets

use std::net::SocketAddr;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use bytes::Bytes;
use quinn::{RecvStream, SendStream};
use tokio::sync::Mutex;

use crate::framed::{recv_frame, send_frame};

/// First byte marking a unidirectional stream as the input channel.
pub const INPUT_STREAM_TAG: u8 = 0x01;

/// A framed control channel (bidirectional stream).
pub struct Control {
    send: Mutex<SendStream>,
    recv: Mutex<RecvStream>,
}

impl Control {
    pub async fn send(&self, payload: &[u8]) -> Result<()> {
        let mut s = self.send.lock().await;
        send_frame(&mut s, payload).await
    }

    pub async fn recv(&self) -> Result<Option<Vec<u8>>> {
        let mut r = self.recv.lock().await;
        recv_frame(&mut r).await
    }

    /// Finish the write side; the peer sees a clean EOF.
    pub async fn finish(&self) {
        let _ = self.send.lock().await.finish();
    }
}

/// Sending half of the input channel (client → host uni stream).
pub struct InputSender {
    send: Mutex<SendStream>,
}

impl InputSender {
    pub async fn send(&self, payload: &[u8]) -> Result<()> {
        let mut s = self.send.lock().await;
        send_frame(&mut s, payload).await
    }

    pub async fn finish(&self) {
        let _ = self.send.lock().await.finish();
    }
}

/// Receiving half of the input channel on the host.
pub struct InputReceiver {
    recv: Mutex<RecvStream>,
}

impl InputReceiver {
    pub async fn recv(&self) -> Result<Option<Vec<u8>>> {
        let mut r = self.recv.lock().await;
        recv_frame(&mut r).await
    }
}

/// An established connection with channel helpers.
#[derive(Clone)]
pub struct Connection {
    conn: quinn::Connection,
}

impl Connection {
    pub fn new(conn: quinn::Connection) -> Self {
        Self { conn }
    }

    pub fn inner(&self) -> &quinn::Connection {
        &self.conn
    }

    /// Peer device fingerprint from the TLS handshake, if presented.
    pub fn peer_fingerprint(&self) -> Option<pt_security::Fingerprint> {
        crate::endpoint::peer_fingerprint(&self.conn)
    }

    /// TLS 1.3 exporter bound to this channel — used to bind the pairing
    /// transcript to the actual connection (RFC 5705).
    pub fn exporter(&self) -> Result<[u8; 32]> {
        let mut out = [0u8; 32];
        self.conn
            .export_keying_material(&mut out, b"play-together pairing", b"")
            .map_err(|_| anyhow::anyhow!("TLS export keying material failed"))?;
        Ok(out)
    }

    /// Client side: open the control stream (first bidirectional one).
    pub async fn open_control(&self) -> Result<Control> {
        let (send, recv) = self
            .conn
            .open_bi()
            .await
            .context("opening control stream")?;
        Ok(Control {
            send: Mutex::new(send),
            recv: Mutex::new(recv),
        })
    }

    /// Host side: accept the control stream.
    pub async fn accept_control(&self) -> Result<Control> {
        let (send, recv) = self
            .conn
            .accept_bi()
            .await
            .context("accepting control stream")?;
        Ok(Control {
            send: Mutex::new(send),
            recv: Mutex::new(recv),
        })
    }

    /// Client side: open the input stream (uni stream + `0x01` tag byte).
    pub async fn open_input(&self) -> Result<InputSender> {
        let mut send = self.conn.open_uni().await.context("opening input stream")?;
        send.write_all(&[INPUT_STREAM_TAG]).await?;
        Ok(InputSender {
            send: Mutex::new(send),
        })
    }

    /// Host side: accept the input stream, verifying the tag byte.
    pub async fn accept_input(&self) -> Result<InputReceiver> {
        let mut recv = self
            .conn
            .accept_uni()
            .await
            .context("accepting input stream")?;
        let mut tag = [0u8; 1];
        recv.read_exact(&mut tag).await?;
        if tag[0] != INPUT_STREAM_TAG {
            bail!("unexpected uni-stream tag: {:#x}", tag[0]);
        }
        Ok(InputReceiver {
            recv: Mutex::new(recv),
        })
    }

    /// Fire-and-forget QUIC datagram (video shards, audio, punch).
    pub fn send_datagram(&self, payload: Bytes) -> Result<()> {
        self.conn.send_datagram(payload).map_err(|e| e.into())
    }

    /// Next incoming datagram.
    pub async fn recv_datagram(&self) -> Result<Bytes> {
        Ok(self.conn.read_datagram().await?)
    }

    /// Largest datagram payload the peer accepts. `None` when datagram
    /// support was not negotiated. Media sharders should subtract the
    /// shard header and cap payload at this.
    pub fn max_datagram_size(&self) -> Option<usize> {
        self.conn.max_datagram_size()
    }

    /// Bytes left in the outgoing datagram buffer. A `send_datagram`
    /// bigger than this causes quinn to *evict queued datagrams
    /// oldest-first* — check before sending so the drop decision stays
    /// ours (drop the new shard, keep the committed ones).
    pub fn datagram_send_buffer_space(&self) -> usize {
        self.conn.datagram_send_buffer_space()
    }

    /// Identifier stable across migration — used to unregister sessions
    /// from broadcast lists.
    pub fn stable_id(&self) -> usize {
        self.conn.stable_id()
    }

    /// `true` once the connection is closed/drained.
    pub fn is_closed(&self) -> bool {
        self.conn.close_reason().is_some()
    }

    /// Smoothed RTT estimate for ABR/stats.
    pub fn rtt(&self) -> Duration {
        self.conn.rtt()
    }

    /// QUIC path counters for ABR: `(lost_packets, sent_packets,
    /// congestion_events)` — cumulative; callers take deltas.
    pub fn path_stats(&self) -> (u64, u64, u64) {
        let p = self.conn.stats().path;
        (p.lost_packets, p.sent_packets, p.congestion_events)
    }

    /// Full quinn connection counters (path cwnd, datagrams, frame stats)
    /// for diagnostics.
    pub fn stats(&self) -> quinn::ConnectionStats {
        self.conn.stats()
    }

    /// Remote socket address.
    pub fn remote_address(&self) -> SocketAddr {
        self.conn.remote_address()
    }

    /// Close with an application code + reason.
    pub fn close(&self, code: u32, reason: &[u8]) {
        self.conn.close(code.into(), reason);
    }
}
