//! Rendezvous server: host registration by device id, client lookup,
//! candidate exchange for simultaneous UDP hole punching, and embedded
//! UDP relay allocation (pattern: qr-relay). With `--relay-node` relay
//! allocation is delegated to a dedicated `pt-relay-server`.

use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;

use anyhow::Result;
use clap::Parser;
use pt_protocol::RV_ALPN;
use pt_security::{Identity, default_dir};
use pt_signaling::{RelayConfig, Server};

#[derive(Parser)]
#[command(about = "Play Together rendezvous + embedded relay server")]
struct Args {
    /// UDP address to listen on for rendezvous QUIC (pt-rv/1).
    #[arg(long, default_value = "0.0.0.0:9776")]
    listen: SocketAddr,

    /// Public IP peers use for relay ports (default: the listen IP).
    #[arg(long)]
    public_ip: Option<IpAddr>,

    /// First UDP port for relayed sessions.
    #[arg(long, default_value_t = 40_000)]
    relay_port_min: u16,

    /// Last UDP port for relayed sessions.
    #[arg(long, default_value_t = 40_999)]
    relay_port_max: u16,

    /// Most simultaneous relayed sessions.
    #[arg(long, default_value_t = 200)]
    max_relays: usize,

    /// Per-session relay bandwidth cap in Mbit/s (0: none).
    #[arg(long, default_value_t = 0)]
    relay_mbps: u32,

    /// Simultaneous-punch lead time handed to both peers, in ms.
    #[arg(long, default_value_t = 300)]
    punch_in_ms: u16,

    /// Dedicated pt-relay-server to delegate allocations to.
    #[arg(long)]
    relay_node: Option<SocketAddr>,

    /// Directory holding the server identity (default: config dir).
    #[arg(long)]
    identity_dir: Option<PathBuf>,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt::init();
    let args = Args::parse();

    let dir = args
        .identity_dir
        .unwrap_or_else(|| default_dir("signaling-server"));
    let id = Identity::load_or_create(&dir, "server")?;
    tracing::info!(
        host_id = %id.host_id(),
        fingerprint = %pt_security::hex(&id.fingerprint),
        "server identity"
    );
    anyhow::ensure!(
        args.relay_port_min <= args.relay_port_max,
        "--relay-port-min must not exceed --relay-port-max"
    );

    let cfg = RelayConfig {
        public_ip: args.public_ip,
        listen_ip: args.listen.ip(),
        port_min: args.relay_port_min,
        port_max: args.relay_port_max,
        max_relays: args.max_relays,
        mbps: args.relay_mbps,
        punch_in_ms: args.punch_in_ms,
        relay_node: args.relay_node,
    };
    let server = Server::new(cfg, id.clone());
    server.spawn_reaper();

    let ep = pt_transport::endpoint::server(&id, args.listen, &[RV_ALPN])?;
    tracing::info!(addr = %ep.local_addr()?, "rendezvous listening");

    while let Some(incoming) = ep.accept().await {
        let server = server.clone();
        tokio::spawn(async move {
            let conn = match incoming.await {
                Ok(c) => c,
                Err(e) => {
                    tracing::debug!("incoming connection failed: {e}");
                    return;
                }
            };
            let remote = conn.remote_address();
            if let Err(e) = server.peer_session(conn).await {
                tracing::debug!(%remote, "peer session ended: {e:#}");
            }
        });
    }
    Ok(())
}
