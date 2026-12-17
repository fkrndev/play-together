//! System-output audio: WASAPI loopback capture → Opus → datagrams →
//! jitter buffer → cpal playback (pattern: tether-audio).

use std::collections::BTreeMap;

use pt_protocol::datagram::AudioPacket;

#[cfg(windows)]
pub mod capture;
pub mod codec;
pub mod playback;

pub use codec::{CodecError, FRAME_PCM, FRAME_SAMPLES, OpusDecoder, OpusEncoder};

/// Reorders `AudioPacket`s by `seq` into a decode-ready stream. Missing
/// slots yield `None` so the caller feeds Opus PLC; large jumps are
/// skipped outright (restart — PLC only conceals small gaps).
pub struct JitterBuffer {
    /// First seq we still accept as "next"; `None` until primed.
    next: Option<u32>,
    pending: BTreeMap<u32, AudioPacket>,
}

/// Packets of latency the buffer holds before emitting.
const TARGET_DEPTH: usize = 2;
/// Gaps larger than this are skipped (treated as a restart, not loss).
const MAX_GAP: u32 = 24;
/// Pending cap — beyond this the oldest seq is dropped.
const MAX_PENDING: usize = 64;

impl JitterBuffer {
    pub fn new() -> Self {
        Self {
            next: None,
            pending: BTreeMap::new(),
        }
    }

    /// Returns decode inputs in order — `Some(payload)` for arrived
    /// packets, `None` for concealed gaps.
    pub fn push(&mut self, packet: AudioPacket) -> Vec<Option<Vec<u8>>> {
        let seq = packet.seq;
        if let Some(next) = self.next
            && seq < next
        {
            return Vec::new(); // late duplicate
        }
        self.pending.insert(seq, packet);
        if self.pending.len() > MAX_PENDING
            && let Some((&old, _)) = self.pending.iter().next()
        {
            self.pending.remove(&old);
        }
        if self.next.is_none() {
            self.next = Some(seq); // prime on first packet
        }
        self.drain()
    }

    fn drain(&mut self) -> Vec<Option<Vec<u8>>> {
        let mut out = Vec::new();
        loop {
            let next = match self.next {
                Some(n) => n,
                None => return out,
            };
            if let Some(p) = self.pending.remove(&next) {
                out.push(Some(p.data));
                self.next = Some(next.wrapping_add(1));
                continue;
            }
            // Gap or still-filling. Emit concealment only once we hold
            // TARGET_DEPTH packets ahead (or the gap is hopeless).
            let ahead = self.pending.keys().next().copied();
            match ahead {
                Some(a) if a.wrapping_sub(next) > MAX_GAP => {
                    // Stream jumped (sender restart / burst loss): skip.
                    self.next = Some(a);
                    continue;
                }
                Some(a) if self.pending.len() >= TARGET_DEPTH && a > next => {
                    // Enough future packets buffered — conceal the hole.
                    out.push(None);
                    self.next = Some(next.wrapping_add(1));
                    continue;
                }
                _ => {}
            }
            return out;
        }
    }
}

impl Default for JitterBuffer {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pkt(seq: u32) -> AudioPacket {
        AudioPacket {
            seq,
            pts_us: 0,
            data: vec![(seq & 0xff) as u8],
        }
    }

    #[test]
    fn in_order_passthrough() {
        let mut jb = JitterBuffer::new();
        assert_eq!(jb.push(pkt(0)), vec![Some(vec![0])]);
        assert_eq!(jb.push(pkt(1)), vec![Some(vec![1])]);
    }

    #[test]
    fn reorder_delivers_after_gap() {
        let mut jb = JitterBuffer::new();
        assert_eq!(jb.push(pkt(0)), vec![Some(vec![0])]);
        assert!(jb.push(pkt(2)).is_empty());
        // 3 arrives → depth reached → hole for seq 1 emitted as PLC.
        let out = jb.push(pkt(3));
        assert_eq!(out, vec![None, Some(vec![2]), Some(vec![3])]);
    }

    #[test]
    fn huge_gap_skips() {
        let mut jb = JitterBuffer::new();
        jb.push(pkt(0));
        let out = jb.push(pkt(500));
        // The stale packet is skipped; the new one plays immediately.
        assert_eq!(out, vec![Some(vec![(500 & 0xff) as u8])]);
    }
}
