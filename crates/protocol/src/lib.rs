//! Wire types and framing shared by host and client. No I/O — this crate is the contract both sides speak (pattern: qr-proto, tether-protocol).
//!
//! Three planes:
//! - [`msg`]: control-channel messages (handshake, pairing, roster, stats)
//! - [`input`]: client → host input events
//! - [`datagram`]: video/audio QUIC datagram headers
//! - [`rendezvous`]: signaling-server protocol (registration, lookup,
//!   hole punching, relay allocation)

pub mod codec;
pub mod datagram;
pub mod input;
pub mod msg;
pub mod rendezvous;

pub use codec::{CodecError, MAX_FRAME, Reader, Writer};
pub use datagram::{AudioPacket, Datagram, VideoShard};
pub use input::{InputEvent, MousePos};
pub use msg::{ErrorCode, Msg, PROTOCOL_VERSION, PlayerSlot};
pub use rendezvous::{
    PUNCH_MAGIC, REGISTER_CONTEXT, RV_ALPN, RvMsg, SESSION_ALPN, TOKEN_LEN, rv_error,
};
