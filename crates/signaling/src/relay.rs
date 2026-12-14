//! UDP relay forwarder (pattern: qr-relay `relay()`).
//!
//! A relayed session gets its own UDP port. Each peer sends
//! `PUNCH_MAGIC ‖ token` to it — opening its NAT toward the port — and
//! the relay then forwards every other packet between the two addresses
//! it learned. The session stays end-to-end QUIC: the relay only ever
//! sees ciphertext.

use std::net::SocketAddr;
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use pt_protocol::{PUNCH_MAGIC, TOKEN_LEN};
use tokio::net::UdpSocket;

/// Forwards packets between the two peers that said hello with `token`.
/// Ends after 30 s without traffic. `mbps` > 0 caps bandwidth per session.
pub async fn relay(sock: UdpSocket, token: [u8; TOKEN_LEN], mbps: u32) -> Result<()> {
    let mut peers: Vec<SocketAddr> = Vec::with_capacity(2);
    let mut buf = vec![0u8; 65536];
    let mut hello = PUNCH_MAGIC.to_vec();
    hello.extend_from_slice(&token);
    let mut budget = 0f64;
    let mut last = Instant::now();
    loop {
        let (n, from) =
            match tokio::time::timeout(Duration::from_secs(30), sock.recv_from(&mut buf)).await {
                Ok(r) => r?,
                Err(_) => bail!("idle"),
            };
        let pkt = &buf[..n];
        if pkt.starts_with(&hello) {
            if !peers.contains(&from) {
                if peers.len() == 2 {
                    // A peer behind a rebinding NAT: replace its old address.
                    peers.remove(0);
                }
                peers.push(from);
                tracing::debug!(%from, "relay peer joined");
            }
            continue;
        }
        let Some(to) = (match peers.as_slice() {
            [a, b] if from == *a => Some(*b),
            [a, b] if from == *b => Some(*a),
            _ => None,
        }) else {
            continue;
        };
        if mbps > 0 {
            let now = Instant::now();
            budget = (budget + now.duration_since(last).as_secs_f64() * mbps as f64 * 1e6)
                .min(mbps as f64 * 1e5);
            last = now;
            if budget < (n * 8) as f64 {
                continue;
            }
            budget -= (n * 8) as f64;
        }
        let _ = sock.send_to(pkt, to).await;
    }
}
