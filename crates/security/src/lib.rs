//! Device identity: self-signed ECDSA P-256 certificates, fingerprint computation, keystore persistence (pattern: qr-net identity/keystore/tls).

pub mod identity;
pub mod known_hosts;
pub mod tls;

pub use identity::{Fingerprint, Identity, default_dir, fingerprint, hex, host_id, verify};
