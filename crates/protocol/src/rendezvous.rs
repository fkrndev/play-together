//! Rendezvous messages (`RvMsg`) between peers and the signaling server.
//!
//! Adapted from qr-proto/rendezvous.rs (MIT OR Apache-2.0):
//!
//! Host:   ← Challenge, → Register, ← Registered, then ← Introduce /
//!         ← RelayAllocated.
//! Client: → Lookup, ← Introduce, (→ RelayRequest, ← RelayAllocated).

use crate::codec::{CodecError, Reader, Result, Writer};

/// ALPN for rendezvous connections to the signaling server.
pub const RV_ALPN: &[u8] = b"pt-rv/1";

/// ALPN for host/client session connections.
pub const SESSION_ALPN: &[u8] = b"pt/1";

/// Context string the host signs with its identity key to prove the host id.
pub const REGISTER_CONTEXT: &[u8] = b"play-together rendezvous register v1";

/// Magic prefix for UDP hole-punch packets (not a framed message).
pub const PUNCH_MAGIC: &[u8; 4] = b"PTP!";

/// Length of the session token the relay strips from relayed packets.
pub const TOKEN_LEN: usize = 16;

pub mod rv_error {
    pub const BAD_SIGNATURE: u8 = 1;
    pub const UNKNOWN_HOST: u8 = 2;
    pub const NO_RELAY_CAPACITY: u8 = 3;
}

/// Rendezvous message. Tag byte first, then fields in order.
#[derive(Debug, Clone, PartialEq)]
pub enum RvMsg {
    /// server → peer: sign `REGISTER_CONTEXT ‖ nonce` to register.
    Challenge { nonce: [u8; 32] },
    /// host → server: register my host id + certificate + signature +
    /// local candidates.
    Register {
        host_id: String,
        cert_der: Vec<u8>,
        signature: Vec<u8>,
        locals: Vec<String>,
    },
    /// server → host: registration ok; this is your observed address.
    Registered { observed: String },
    /// client → server: where is this host? (`locals` = my local addrs)
    Lookup {
        host_id: String,
        locals: Vec<String>,
    },
    /// server → both peers: each other's candidates + when to punch.
    /// `punch_in_ms` is when to start so both NATs open at once;
    /// `initiator` marks the side that should dial first.
    Introduce {
        token: [u8; TOKEN_LEN],
        peer_observed: String,
        peer_locals: Vec<String>,
        punch_in_ms: u16,
        initiator: bool,
    },
    /// either → server: punching failed; allocate a relay for `token`.
    RelayRequest { token: [u8; TOKEN_LEN] },
    /// server → both peers: relay allocated; hello it with
    /// `PUNCH_MAGIC ‖ token`, then it forwards every other packet.
    RelayAllocated {
        token: [u8; TOKEN_LEN],
        relay_addr: String,
    },
    /// server → peer: request failed.
    Error { code: u8, text: String },
}

impl RvMsg {
    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::new();
        match self {
            Self::Challenge { nonce } => {
                w.u8(0x01).fixed(nonce);
            }
            Self::Register {
                host_id,
                cert_der,
                signature,
                locals,
            } => {
                w.u8(0x02).str(host_id).bytes(cert_der).bytes(signature);
                w.u16(locals.len() as u16);
                for a in locals {
                    w.str(a);
                }
            }
            Self::Registered { observed } => {
                w.u8(0x03).str(observed);
            }
            Self::Lookup { host_id, locals } => {
                w.u8(0x04).str(host_id);
                w.u16(locals.len() as u16);
                for a in locals {
                    w.str(a);
                }
            }
            Self::Introduce {
                token,
                peer_observed,
                peer_locals,
                punch_in_ms,
                initiator,
            } => {
                w.u8(0x05)
                    .fixed(token)
                    .str(peer_observed)
                    .u16(peer_locals.len() as u16);
                for a in peer_locals {
                    w.str(a);
                }
                w.u16(*punch_in_ms).bool(*initiator);
            }
            Self::RelayRequest { token } => {
                w.u8(0x06).fixed(token);
            }
            Self::RelayAllocated { token, relay_addr } => {
                w.u8(0x07).fixed(token).str(relay_addr);
            }
            Self::Error { code, text } => {
                w.u8(0x08).u8(*code).str(text);
            }
        }
        w.finish()
    }

    pub fn decode(buf: &[u8]) -> Result<Self> {
        let mut r = Reader::new(buf);
        let m = match r.u8()? {
            0x01 => Self::Challenge {
                nonce: r.fixed::<32>()?,
            },
            0x02 => {
                let host_id = r.str()?.to_owned();
                let cert_der = r.bytes()?.to_vec();
                let signature = r.bytes()?.to_vec();
                let n = r.u16()? as usize;
                let mut locals = Vec::with_capacity(n.min(32));
                for _ in 0..n {
                    locals.push(r.str()?.to_owned());
                }
                Self::Register {
                    host_id,
                    cert_der,
                    signature,
                    locals,
                }
            }
            0x03 => Self::Registered {
                observed: r.str()?.to_owned(),
            },
            0x04 => {
                let host_id = r.str()?.to_owned();
                let n = r.u16()? as usize;
                let mut locals = Vec::with_capacity(n.min(32));
                for _ in 0..n {
                    locals.push(r.str()?.to_owned());
                }
                Self::Lookup { host_id, locals }
            }
            0x05 => {
                let token = r.fixed::<TOKEN_LEN>()?;
                let peer_observed = r.str()?.to_owned();
                let n = r.u16()? as usize;
                let mut peer_locals = Vec::with_capacity(n.min(32));
                for _ in 0..n {
                    peer_locals.push(r.str()?.to_owned());
                }
                Self::Introduce {
                    token,
                    peer_observed,
                    peer_locals,
                    punch_in_ms: r.u16()?,
                    initiator: r.bool()?,
                }
            }
            0x06 => Self::RelayRequest {
                token: r.fixed::<TOKEN_LEN>()?,
            },
            0x07 => Self::RelayAllocated {
                token: r.fixed::<TOKEN_LEN>()?,
                relay_addr: r.str()?.to_owned(),
            },
            0x08 => Self::Error {
                code: r.u8()?,
                text: r.str()?.to_owned(),
            },
            tag => return Err(CodecError::UnknownTag { what: "rvmsg", tag }),
        };
        r.done()?;
        Ok(m)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip(m: RvMsg) {
        assert_eq!(RvMsg::decode(&m.encode()).unwrap(), m);
    }

    #[test]
    fn roundtrips() {
        roundtrip(RvMsg::Challenge { nonce: [1; 32] });
        roundtrip(RvMsg::Register {
            host_id: "pt-abcd-efgh-ijklm".into(),
            cert_der: vec![0xde; 300],
            signature: vec![0xad; 72],
            locals: vec!["192.168.1.10:9777".into()],
        });
        roundtrip(RvMsg::Registered {
            observed: "203.0.113.5:44001".into(),
        });
        roundtrip(RvMsg::Lookup {
            host_id: "pt-abcd-efgh-ijklm".into(),
            locals: vec!["10.0.0.2:9777".into()],
        });
        roundtrip(RvMsg::Introduce {
            token: [9; TOKEN_LEN],
            peer_observed: "203.0.113.9:51234".into(),
            peer_locals: vec!["192.168.1.20:9777".into()],
            punch_in_ms: 300,
            initiator: true,
        });
        roundtrip(RvMsg::RelayRequest {
            token: [9; TOKEN_LEN],
        });
        roundtrip(RvMsg::RelayAllocated {
            token: [9; TOKEN_LEN],
            relay_addr: "198.51.100.20:40000".into(),
        });
        roundtrip(RvMsg::Error {
            code: rv_error::UNKNOWN_HOST,
            text: "host offline".into(),
        });
    }
}
