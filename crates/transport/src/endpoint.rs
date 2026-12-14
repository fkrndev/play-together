//! QUIC endpoint construction (pattern: qr-net endpoint.rs).
//!
//! Endpoints are built on a socket we bind ourselves so callers can also
//! hold the raw `UdpSocket`: NAT hole-punch packets must leave from the
//! same port QUIC uses.

use std::net::{SocketAddr, UdpSocket};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use pt_security::Identity;
use pt_security::tls;

/// Socket and QUIC buffer sizes. 8 MiB holds ~70 ms of a 1 Gbit/s stream.
pub const BUFFER: usize = 8 * 1024 * 1024;

fn ensure_provider() {
    #[allow(deprecated)] // ring provider: matches qr-net; PQ not needed
    let _ = rustls::crypto::ring::default_provider().install_default();
}

/// QUIC transport tuning for low-latency media (pattern: qr-net).
pub fn transport_config() -> quinn::TransportConfig {
    let mut t = quinn::TransportConfig::default();
    t.max_idle_timeout(Some(Duration::from_secs(15).try_into().expect("in range")));
    t.keep_alive_interval(Some(Duration::from_secs(1)));
    t.datagram_receive_buffer_size(Some(BUFFER));
    t.datagram_send_buffer_size(BUFFER);
    t.stream_receive_window((16u32 * 1024 * 1024).into());
    t.receive_window((64u32 * 1024 * 1024).into());
    t.send_window(4 * 1024 * 1024);
    t.max_concurrent_uni_streams(64u32.into());
    t.max_concurrent_bidi_streams(8u32.into());
    t.initial_rtt(Duration::from_millis(10));
    // Fixed 1200-byte packets: path-MTU black-hole detection can lower the
    // MTU and silently drop queued video datagrams sized for the larger one.
    t.mtu_discovery_config(None);
    t
}

/// Binds a UDP socket with large kernel buffers (dual-stack on IPv6).
pub fn bind_socket(addr: SocketAddr) -> Result<UdpSocket> {
    use socket2::{Domain, Protocol, Socket, Type};
    let s = Socket::new(Domain::for_address(addr), Type::DGRAM, Some(Protocol::UDP))?;
    if addr.is_ipv6() {
        let _ = s.set_only_v6(false);
    }
    if s.recv_buffer_size().unwrap_or(0) < BUFFER {
        let _ = s.set_recv_buffer_size(BUFFER);
    }
    if s.send_buffer_size().unwrap_or(0) < BUFFER {
        let _ = s.set_send_buffer_size(BUFFER);
    }
    s.bind(&addr.into())
        .with_context(|| format!("binding UDP {addr}"))?;
    s.set_nonblocking(true)?;
    Ok(s.into())
}

fn server_crypto(rustls_cfg: rustls::ServerConfig) -> Result<quinn::ServerConfig> {
    ensure_provider();
    let qsc = quinn::crypto::rustls::QuicServerConfig::try_from(rustls_cfg)?;
    let mut cfg = quinn::ServerConfig::with_crypto(Arc::new(qsc));
    cfg.transport_config(Arc::new(transport_config()));
    // Clients behind NAT rebinding keep their session.
    cfg.migration(true);
    Ok(cfg)
}

fn client_crypto(rustls_cfg: rustls::ClientConfig) -> Result<quinn::ClientConfig> {
    ensure_provider();
    let qcc = quinn::crypto::rustls::QuicClientConfig::try_from(rustls_cfg)?;
    let mut cfg = quinn::ClientConfig::new(Arc::new(qcc));
    cfg.transport_config(Arc::new(transport_config()));
    Ok(cfg)
}

/// Builds a client TLS config for `alpn`, optionally presenting a device
/// identity.
pub fn client_config(id: Option<&Identity>, alpn: &[&[u8]]) -> Result<quinn::ClientConfig> {
    client_crypto(tls::client_config(id, alpn)?)
}

/// Builds a server TLS config for `alpn`.
pub fn server_config(id: &Identity, alpn: &[&[u8]]) -> Result<quinn::ServerConfig> {
    server_crypto(tls::server_config(id, alpn)?)
}

/// An endpoint that accepts (when `server` is set) and connects, with the
/// device identity as its certificate both ways.
pub fn endpoint(
    addr: SocketAddr,
    id: &Identity,
    server: bool,
    alpn: &[&[u8]],
) -> Result<quinn::Endpoint> {
    Ok(endpoint_with_raw(addr, id, server, alpn)?.0)
}

/// Like [`endpoint`], also returning a handle to the same UDP socket for
/// raw packets (NAT hole punching and relay hellos), so they leave from
/// the endpoint's own port and open the NAT mapping QUIC will use.
///
/// Endpoints that must accept inbound connections have to keep
/// `Endpoint::accept` polled and await every `Incoming` it yields: the
/// quinn connection driver for an inbound handshake is only spawned when
/// the `Incoming` is consumed, so handshakes stall while nothing is
/// awaiting `accept()`.
pub fn endpoint_with_raw(
    addr: SocketAddr,
    id: &Identity,
    server: bool,
    alpn: &[&[u8]],
) -> Result<(quinn::Endpoint, Arc<UdpSocket>)> {
    let socket = bind_socket(addr)?;
    let raw = Arc::new(socket.try_clone()?);
    let server_cfg = if server {
        Some(server_config(id, alpn)?)
    } else {
        None
    };
    let mut ep = quinn::Endpoint::new(
        quinn::EndpointConfig::default(),
        server_cfg,
        socket,
        Arc::new(quinn::TokioRuntime),
    )?;
    ep.set_default_client_config(client_config(Some(id), alpn)?);
    Ok((ep, raw))
}

/// A server endpoint bound at `addr` (typically `0.0.0.0:9777`).
pub fn server(id: &Identity, addr: SocketAddr, alpn: &[&[u8]]) -> Result<quinn::Endpoint> {
    endpoint(addr, id, true, alpn)
}

/// A client endpoint on an ephemeral UDP port. One endpoint can drive
/// many connections, including the rendezvous + punch flows.
///
/// IPv4-only: a dual-stack `[::]` socket can't reliably send to IPv4
/// destinations through quinn-udp on Windows (matches qr-ffi's bind).
pub fn client(id: &Identity, alpn: &[&[u8]]) -> Result<quinn::Endpoint> {
    endpoint("0.0.0.0:0".parse().unwrap(), id, false, alpn)
}

/// The peer's end-entity certificate of an established connection.
pub fn peer_cert(conn: &quinn::Connection) -> Option<rustls::pki_types::CertificateDer<'static>> {
    let any = conn.peer_identity()?;
    let certs = any
        .downcast::<Vec<rustls::pki_types::CertificateDer<'static>>>()
        .ok()?;
    certs.first().cloned()
}

/// The peer's device fingerprint (SHA-256 of its certificate), if it
/// presented one.
pub fn peer_fingerprint(conn: &quinn::Connection) -> Option<pt_security::Fingerprint> {
    peer_cert(conn).map(|c| pt_security::fingerprint(&c))
}
