//! IPC between the Tauri launcher and the native engine (pt-client).
//! Windows named pipes carrying JSON Lines — see `proto` for the message
//! schema and `pipe` for transport.

pub mod proto;

#[cfg(windows)]
pub mod pipe;

pub use proto::*;
