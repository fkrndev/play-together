//! QUIC transport (quinn) plus per-channel role traits so session logic is testable over loopback channels (pattern: tether-transport, qr-net endpoint/session).
//!
//! Layers:
//! - [`endpoint`]: TLS/QUIC endpoint construction (server, client, peer cert)
//! - [`connection`]: one session connection — control stream, input
//!   stream, datagrams
//! - [`channels`]: role traits (`ControlChannel`, `DatagramChannel`, …)
//!   so `pt-session` never names `quinn`
//! - [`test_support`]: in-memory channel pairs for tests

pub mod channels;
pub mod connection;
pub mod endpoint;
pub mod framed;
pub mod test_support;

pub use channels::{
    ConnectionInfo, ControlChannel, DatagramChannel, InputRecvChannel, InputSendChannel,
    SharedControl, SharedDatagram,
};
pub use connection::{Connection, Control, INPUT_STREAM_TAG, InputReceiver, InputSender};
