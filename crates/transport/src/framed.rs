//! Length-prefixed framing over QUIC streams: `u32` little-endian length
//! followed by the payload (same convention as qr-net session frames).

use anyhow::{Context, Result, bail};
use pt_protocol::MAX_FRAME;
use quinn::{RecvStream, SendStream};

/// Writes one length-prefixed frame.
pub async fn send_frame(s: &mut SendStream, payload: &[u8]) -> Result<()> {
    if payload.len() as u64 > MAX_FRAME as u64 {
        bail!("frame too large: {} bytes", payload.len());
    }
    s.write_all(&(payload.len() as u32).to_le_bytes()).await?;
    s.write_all(payload).await?;
    Ok(())
}

/// Reads one length-prefixed frame. `Ok(None)` on a clean FIN before the
/// length prefix.
pub async fn recv_frame(r: &mut RecvStream) -> Result<Option<Vec<u8>>> {
    let mut len = [0u8; 4];
    match r.read_exact(&mut len).await {
        Ok(_) => {}
        Err(quinn::ReadExactError::FinishedEarly(0)) => return Ok(None),
        Err(e) => return Err(e).context("reading frame length"),
    }
    let n = u32::from_le_bytes(len) as usize;
    if n as u64 > MAX_FRAME as u64 {
        bail!("frame too large: {n} bytes");
    }
    let mut buf = vec![0u8; n];
    r.read_exact(&mut buf).await.context("reading frame body")?;
    Ok(Some(buf))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Stream-level roundtrips are exercised through the loopback
    // Connection in test_support; here we only check constants hold.
    #[test]
    fn frame_limit_is_17mib() {
        assert_eq!(MAX_FRAME, 17 * 1024 * 1024);
    }
}
