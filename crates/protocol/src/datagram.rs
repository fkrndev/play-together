//! QUIC datagram headers for the media plane.
//!
//! First byte of every datagram is the kind. Video uses FEC shards
//! (pattern: qr-fec packetize + tether FrameFragmenter); audio carries
//! Opus frames.

use crate::codec::{CodecError, Reader, Result, Writer};

pub const KIND_VIDEO_SHARD: u8 = 0x01;
pub const KIND_AUDIO: u8 = 0x02;
pub const KIND_PUNCH: u8 = 0x03;

/// One video datagram: a FEC shard of a fragmented encoded frame.
#[derive(Debug, Clone, PartialEq)]
pub struct VideoShard {
    /// Video stream id (reserved for multi-stream; 0 today).
    pub stream: u8,
    /// Monotonic frame sequence.
    pub frame_seq: u32,
    /// Timestamp in microseconds since session start.
    pub pts_us: u64,
    /// Shard index within the frame's shard set (data + parity).
    pub shard_idx: u16,
    /// Total shards for this frame (data + parity).
    pub shard_count: u16,
    /// Number of data shards (rest are parity).
    pub data_shards: u16,
    /// Bit 0: frame is a keyframe (IDR).
    pub flags: u8,
    /// Payload bytes.
    pub data: Vec<u8>,
}

impl VideoShard {
    pub const FLAG_KEYFRAME: u8 = 0x01;
    /// Reed-Solomon parity shard — index >= `data_shards`, payload is a
    /// `[u16 len][payload][zero-pad]` block, all equal length per frame.
    pub const FLAG_PARITY: u8 = 0x02;

    pub fn is_keyframe(&self) -> bool {
        self.flags & Self::FLAG_KEYFRAME != 0
    }

    pub fn is_parity(&self) -> bool {
        self.flags & Self::FLAG_PARITY != 0
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::new();
        w.u8(KIND_VIDEO_SHARD)
            .u8(self.stream)
            .u32(self.frame_seq)
            .u64(self.pts_us)
            .u16(self.shard_idx)
            .u16(self.shard_count)
            .u16(self.data_shards)
            .u8(self.flags)
            .bytes(&self.data);
        w.finish()
    }
}

/// One audio datagram: Opus frames with playout sequencing.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioPacket {
    /// Monotonic packet sequence for jitter-buffer ordering.
    pub seq: u32,
    /// Capture timestamp in microseconds.
    pub pts_us: u64,
    /// Opus payload.
    pub data: Vec<u8>,
}

impl AudioPacket {
    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::new();
        w.u8(KIND_AUDIO)
            .u32(self.seq)
            .u64(self.pts_us)
            .bytes(&self.data);
        w.finish()
    }
}

/// Parsed datagram.
#[derive(Debug, Clone, PartialEq)]
pub enum Datagram {
    Video(VideoShard),
    Audio(AudioPacket),
    /// NAT keepalive / hole punch token (network layer also uses raw
    /// PUNCH_MAGIC frames outside sessions).
    Punch([u8; 16]),
}

impl Datagram {
    pub fn decode(buf: &[u8]) -> Result<Self> {
        let mut r = Reader::new(buf);
        let d = match r.u8()? {
            KIND_VIDEO_SHARD => Self::Video(VideoShard {
                stream: r.u8()?,
                frame_seq: r.u32()?,
                pts_us: r.u64()?,
                shard_idx: r.u16()?,
                shard_count: r.u16()?,
                data_shards: r.u16()?,
                flags: r.u8()?,
                data: r.bytes()?.to_vec(),
            }),
            KIND_AUDIO => Self::Audio(AudioPacket {
                seq: r.u32()?,
                pts_us: r.u64()?,
                data: r.bytes()?.to_vec(),
            }),
            KIND_PUNCH => Self::Punch(r.fixed::<16>()?),
            tag => {
                return Err(CodecError::UnknownTag {
                    what: "datagram",
                    tag,
                });
            }
        };
        r.done()?;
        Ok(d)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn video_shard_roundtrip() {
        let v = VideoShard {
            stream: 0,
            frame_seq: 42,
            pts_us: 700_000,
            shard_idx: 3,
            shard_count: 12,
            data_shards: 10,
            flags: VideoShard::FLAG_KEYFRAME,
            data: vec![7; 500],
        };
        match Datagram::decode(&v.encode()).unwrap() {
            Datagram::Video(d) => {
                assert_eq!(d, v);
                assert!(d.is_keyframe());
            }
            _ => panic!("wrong kind"),
        }
    }

    #[test]
    fn audio_roundtrip() {
        let a = AudioPacket {
            seq: 9,
            pts_us: 100,
            data: vec![1, 2],
        };
        match Datagram::decode(&a.encode()).unwrap() {
            Datagram::Audio(d) => assert_eq!(d, a),
            _ => panic!("wrong kind"),
        }
    }

    #[test]
    fn rejects_unknown() {
        assert!(matches!(
            Datagram::decode(&[0xfe, 1]),
            Err(CodecError::UnknownTag {
                what: "datagram",
                tag: 0xfe
            })
        ));
    }
}
