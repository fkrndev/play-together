//! Peer side of the rendezvous protocol: host registration, client lookup, candidate exchange for UDP hole punching (pattern: qr-net/rendezvous.rs).
//!
//! - [`rendezvous`]: peer-side `RvConn`, `host_loop`, `client_connect`
//!   (introduce → simultaneous UDP punch → direct QUIC → relay fallback)
//! - [`server`]: the signaling-server side (register/lookup/introduce +
//!   relay allocation)
//! - [`relay`]: the ciphertext-only UDP forwarder used per relayed session

pub mod framed;
pub mod relay;
pub mod rendezvous;
pub mod server;

pub use rendezvous::{
    DIRECT_TIMEOUT, Path, RvConn, client_connect, host_loop, local_candidates, punch,
    usable_candidate, verify_host_id,
};
pub use server::{RelayConfig, Server};
