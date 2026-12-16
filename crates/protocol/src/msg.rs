//! Control-channel messages (`Msg`), exchanged length-prefixed over the
//! first bidirectional stream of the session connection.

use crate::codec::{CodecError, Reader, Result, Writer};

pub const PROTOCOL_VERSION: u16 = 1;

/// An error code carried by [`Msg::Error`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorCode {
    VersionMismatch,
    PinWrong,
    SessionFull,
    Rejected,
}

impl ErrorCode {
    fn tag(self) -> u8 {
        match self {
            Self::VersionMismatch => 1,
            Self::PinWrong => 2,
            Self::SessionFull => 3,
            Self::Rejected => 4,
        }
    }

    fn from_tag(tag: u8) -> Result<Self> {
        Ok(match tag {
            1 => Self::VersionMismatch,
            2 => Self::PinWrong,
            3 => Self::SessionFull,
            4 => Self::Rejected,
            t => {
                return Err(CodecError::UnknownTag {
                    what: "error code",
                    tag: t,
                });
            }
        })
    }
}

/// A player slot assignment in the roster.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayerSlot {
    /// Player number the game sees (0-based virtual pad slot).
    pub slot: u8,
    /// Fingerprint-hex of the owning device; empty for the host itself.
    pub device_fp: String,
    pub name: String,
}

impl PlayerSlot {
    fn encode(&self, w: &mut Writer) {
        w.u8(self.slot);
        w.str(&self.device_fp);
        w.str(&self.name);
    }

    fn decode(r: &mut Reader<'_>) -> Result<Self> {
        Ok(Self {
            slot: r.u8()?,
            device_fp: r.str()?.to_owned(),
            name: r.str()?.to_owned(),
        })
    }
}

/// Control message. Tag byte first, then fields in order.
#[derive(Debug, Clone, PartialEq)]
pub enum Msg {
    /// client → host, first message on the control stream.
    Hello {
        version: u16,
        device_fp: String,
        name: String,
        want_audio: bool,
    },
    /// host → client. `need_pin` when the device is unknown.
    HelloAck { version: u16, need_pin: bool },
    /// SPAKE2 exchange for PIN pairing (both directions).
    PairSpake(Vec<u8>),
    /// HMAC confirmation (both directions).
    PairConfirm([u8; 32]),
    /// host → client: session parameters are fixed, streaming begins.
    SessionStart {
        video_stream_id: u8,
        width: u16,
        height: u16,
        refresh_milli_hz: u32,
        audio: bool,
        /// Shared-screen mode: this client watches the same frame source
        /// as the other players (Play Together core model).
        shared_screen: bool,
        /// Video codec: 0 = H.264, 1 = HEVC. Clients pick the decoder
        /// backend from this before feeding any AU.
        codec: u8,
    },
    /// host → client: current player roster (slot assignments).
    PlayerRoster(Vec<PlayerSlot>),
    /// host → client: assign this client's player slot (-1 = viewer).
    AssignPlayer { slot: i32 },
    /// client → host: periodic network stats for ABR.
    ClientStats {
        rtt_ms: f32,
        loss_permille: u16,
        decode_ms: f32,
        bitrate_kbps: u32,
        /// Measured capture→decode latency (host clock domain,
        /// offset-corrected); 0 when unknown.
        latency_ms: f32,
    },
    /// client → host: clock sync probe — host stamps and returns it.
    TimeProbe { client_us: u64 },
    /// host → client: answer to `TimeProbe`, stamped with the host
    /// wall clock (µs since UNIX_EPOCH).
    TimeReply { client_us: u64, host_us: u64 },
    /// either side: request a keyframe (join, decode error, recovery).
    RequestIdr,
    /// client → host: retransmit the listed shards of a frame
    /// (selective repeat — cheaper than an IDR for isolated loss).
    /// Indices into the frame's shard vector, data + parity alike.
    Nack { frame_seq: u32, shards: Vec<u16> },
    /// host → client: which input channels this client may use. `mouse`
    /// covers motion/buttons/wheel; `kbd` covers keys and text;
    /// `pad` covers the virtual gamepad. Sent after `AssignPlayer`;
    /// absent means everything is allowed (older hosts never send it).
    InputGrants { mouse: bool, kbd: bool, pad: bool },
    /// either side: shared clipboard text (UTF-8). Sent whenever the
    /// local clipboard changes; the receiver applies it and relays it
    /// to the other side's peers. Text only — no files or images.
    Clipboard { text: String },
    /// either side: orderly shutdown.
    Goodbye { reason: String },
    /// host → client: hard failure, then close.
    Error { code: ErrorCode, detail: String },
}

impl Msg {
    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::new();
        match self {
            Self::Hello {
                version,
                device_fp,
                name,
                want_audio,
            } => {
                w.u8(0x01)
                    .u16(*version)
                    .str(device_fp)
                    .str(name)
                    .bool(*want_audio);
            }
            Self::HelloAck { version, need_pin } => {
                w.u8(0x02).u16(*version).bool(*need_pin);
            }
            Self::PairSpake(msg) => {
                w.u8(0x03).bytes(msg);
            }
            Self::PairConfirm(mac) => {
                w.u8(0x04).fixed(mac);
            }
            Self::SessionStart {
                video_stream_id,
                width,
                height,
                refresh_milli_hz,
                audio,
                shared_screen,
                codec,
            } => {
                w.u8(0x05)
                    .u8(*video_stream_id)
                    .u16(*width)
                    .u16(*height)
                    .u32(*refresh_milli_hz)
                    .bool(*audio)
                    .bool(*shared_screen)
                    .u8(*codec);
            }
            Self::PlayerRoster(players) => {
                w.u8(0x06).u16(players.len() as u16);
                for p in players {
                    p.encode(&mut w);
                }
            }
            Self::AssignPlayer { slot } => {
                w.u8(0x07).i32(*slot);
            }
            Self::ClientStats {
                rtt_ms,
                loss_permille,
                decode_ms,
                bitrate_kbps,
                latency_ms,
            } => {
                w.u8(0x08)
                    .f32(*rtt_ms)
                    .u16(*loss_permille)
                    .f32(*decode_ms)
                    .u32(*bitrate_kbps)
                    .f32(*latency_ms);
            }
            Self::TimeProbe { client_us } => {
                w.u8(0x0c).u64(*client_us);
            }
            Self::TimeReply { client_us, host_us } => {
                w.u8(0x0d).u64(*client_us).u64(*host_us);
            }
            Self::RequestIdr => {
                w.u8(0x09);
            }
            Self::Nack { frame_seq, shards } => {
                w.u8(0x0e).u32(*frame_seq).u16(shards.len() as u16);
                for s in shards {
                    w.u16(*s);
                }
            }
            Self::InputGrants { mouse, kbd, pad } => {
                w.u8(0x0f).bool(*mouse).bool(*kbd).bool(*pad);
            }
            Self::Clipboard { text } => {
                w.u8(0x10).str(text);
            }
            Self::Goodbye { reason } => {
                w.u8(0x0a).str(reason);
            }
            Self::Error { code, detail } => {
                w.u8(0x0b).u8(code.tag()).str(detail);
            }
        }
        w.finish()
    }

    pub fn decode(buf: &[u8]) -> Result<Self> {
        let mut r = Reader::new(buf);
        let msg = match r.u8()? {
            0x01 => Self::Hello {
                version: r.u16()?,
                device_fp: r.str()?.to_owned(),
                name: r.str()?.to_owned(),
                want_audio: r.bool()?,
            },
            0x02 => Self::HelloAck {
                version: r.u16()?,
                need_pin: r.bool()?,
            },
            0x03 => Self::PairSpake(r.bytes()?.to_vec()),
            0x04 => Self::PairConfirm(r.fixed::<32>()?),
            0x05 => Self::SessionStart {
                video_stream_id: r.u8()?,
                width: r.u16()?,
                height: r.u16()?,
                refresh_milli_hz: r.u32()?,
                audio: r.bool()?,
                shared_screen: r.bool()?,
                // Older hosts end the message here — no codec byte
                // means H.264.
                codec: r.u8().unwrap_or(0),
            },
            0x06 => {
                let n = r.u16()? as usize;
                let mut players = Vec::with_capacity(n.min(64));
                for _ in 0..n {
                    players.push(PlayerSlot::decode(&mut r)?);
                }
                Self::PlayerRoster(players)
            }
            0x07 => Self::AssignPlayer { slot: r.i32()? },
            0x08 => Self::ClientStats {
                rtt_ms: r.f32()?,
                loss_permille: r.u16()?,
                decode_ms: r.f32()?,
                bitrate_kbps: r.u32()?,
                latency_ms: r.f32()?,
            },
            0x0c => Self::TimeProbe {
                client_us: r.u64()?,
            },
            0x0d => Self::TimeReply {
                client_us: r.u64()?,
                host_us: r.u64()?,
            },
            0x09 => Self::RequestIdr,
            0x0e => {
                let frame_seq = r.u32()?;
                let n = r.u16()? as usize;
                let mut shards = Vec::with_capacity(n.min(4096));
                for _ in 0..n {
                    shards.push(r.u16()?);
                }
                Self::Nack { frame_seq, shards }
            }
            0x0f => {
                // Legacy form carried two flags - `kbd` covered the
                // whole desktop channel (mouse + keyboard + text).
                let a = r.bool()?;
                let b = r.bool()?;
                if r.remaining() > 0 {
                    Self::InputGrants {
                        mouse: a,
                        kbd: b,
                        pad: r.bool()?,
                    }
                } else {
                    Self::InputGrants {
                        mouse: a,
                        kbd: a,
                        pad: b,
                    }
                }
            }
            0x10 => Self::Clipboard {
                text: r.str()?.to_owned(),
            },
            0x0a => Self::Goodbye {
                reason: r.str()?.to_owned(),
            },
            0x0b => Self::Error {
                code: ErrorCode::from_tag(r.u8()?)?,
                detail: r.str()?.to_owned(),
            },
            tag => return Err(CodecError::UnknownTag { what: "msg", tag }),
        };
        r.done()?;
        Ok(msg)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip(m: Msg) {
        let enc = m.encode();
        assert_eq!(Msg::decode(&enc).unwrap(), m);
    }

    #[test]
    fn roundtrips() {
        roundtrip(Msg::Hello {
            version: PROTOCOL_VERSION,
            device_fp: "ab12".into(),
            name: "Budi".into(),
            want_audio: true,
        });
        roundtrip(Msg::HelloAck {
            version: 1,
            need_pin: true,
        });
        roundtrip(Msg::PairSpake(vec![1, 2, 3]));
        roundtrip(Msg::PairConfirm([0xaa; 32]));
        roundtrip(Msg::SessionStart {
            video_stream_id: 0,
            width: 1920,
            height: 1080,
            refresh_milli_hz: 60_000,
            audio: true,
            shared_screen: true,
            codec: 1,
        });
        roundtrip(Msg::PlayerRoster(vec![
            PlayerSlot {
                slot: 0,
                device_fp: "host".into(),
                name: "Host".into(),
            },
            PlayerSlot {
                slot: 1,
                device_fp: "cd34".into(),
                name: "Ani".into(),
            },
        ]));
        roundtrip(Msg::AssignPlayer { slot: 2 });
        roundtrip(Msg::AssignPlayer { slot: -1 });
        roundtrip(Msg::ClientStats {
            rtt_ms: 12.5,
            loss_permille: 3,
            decode_ms: 4.2,
            bitrate_kbps: 20_000,
            latency_ms: 33.3,
        });
        roundtrip(Msg::TimeProbe {
            client_us: 1_700_000_000_000_000,
        });
        roundtrip(Msg::TimeReply {
            client_us: 1_700_000_000_000_000,
            host_us: 1_700_000_000_000_250,
        });
        roundtrip(Msg::RequestIdr);
        roundtrip(Msg::InputGrants {
            mouse: true,
            kbd: true,
            pad: false,
        });
        roundtrip(Msg::Nack {
            frame_seq: 421,
            shards: vec![3, 7, 11],
        });
        roundtrip(Msg::Clipboard {
            text: "hello clipboard —  🎮".into(),
        });
        roundtrip(Msg::Goodbye {
            reason: "bye".into(),
        });
        roundtrip(Msg::Error {
            code: ErrorCode::SessionFull,
            detail: "4 players max".into(),
        });
    }

    #[test]
    fn rejects_unknown_tag() {
        assert!(matches!(
            Msg::decode(&[0xff]),
            Err(CodecError::UnknownTag {
                what: "msg",
                tag: 0xff
            })
        ));
    }
}
