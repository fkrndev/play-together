//! Dedicated relay node: allocates UDP forwarder ports by session token.
//!
//! A `pt-signaling-server` started with `--relay-node <addr>` sends
//! `RelayRequest { token }` here and announces the allocated address to
//! both peers. Each allocation spawns a ciphertext-only UDP forwarder
//! that learns the two peers from `PUNCH_MAGIC ‖ token` hello packets.

use std::collections::HashSet;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, bail};
use clap::Parser;
use pt_protocol::{RV_ALPN, RvMsg, TOKEN_LEN, rv_error};
use pt_security::{Identity, default_dir};
use pt_signaling::framed::{FramedRecv, FramedSend};
use pt_signaling::relay::relay;
use tokio::net::UdpSocket;

#[derive(Parser)]
#[command(about = "Play Together dedicated relay node")]
struct Args {
    /// UDP address to listen on for broker QUIC (pt-rv/1).
    #[arg(long, default_value = "0.0.0.0:9777")]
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

    /// Directory holding the server identity (default: config dir).
    #[arg(long)]
    identity_dir: Option<PathBuf>,

    /// Certificate fingerprint (hex, as logged by the signaling server at
    /// startup) allowed to request relays. Repeatable. Without any, every
    /// peer may allocate relays — only fine on a private network.
    #[arg(long = "broker-fp")]
    broker_fps: Vec<String>,
}

#[derive(Default)]
struct Pool {
    ports: HashSet<u16>,
    /// Tokens that already have a relay: a repeat request gets the same
    /// answer instead of another port.
    tokens: std::collections::HashMap<[u8; TOKEN_LEN], SocketAddr>,
}

async fn allocate(
    pool: &Arc<Mutex<Pool>>,
    ip: IpAddr,
    port_min: u16,
    port_max: u16,
    max_relays: usize,
    mbps: u32,
    token: [u8; TOKEN_LEN],
) -> Result<SocketAddr> {
    {
        let p = pool.lock().expect("lock");
        if let Some(addr) = p.tokens.get(&token) {
            return Ok(*addr);
        }
        if p.ports.len() >= max_relays {
            bail!("the relay is full");
        }
    }
    if port_max < port_min {
        bail!("the relay port range is empty");
    }
    let mut sock = None;
    for _ in 0..50 {
        let span = port_max as u32 - port_min as u32 + 1;
        let port = (port_min as u32 + rand::random::<u32>() % span) as u16;
        if pool.lock().expect("lock").ports.contains(&port) {
            continue;
        }
        if let Ok(s) = UdpSocket::bind(SocketAddr::new(ip, port)).await {
            sock = Some(s);
            break;
        }
    }
    let sock = sock.context("no free relay port")?;
    let public = SocketAddr::new(ip, sock.local_addr()?.port());
    {
        let mut p = pool.lock().expect("lock");
        p.ports.insert(public.port());
        p.tokens.insert(token, public);
    }
    let pool = pool.clone();
    tokio::spawn(async move {
        if let Err(e) = relay(sock, token, mbps).await {
            tracing::info!("relay ended: {e:#}");
        }
        let mut p = pool.lock().expect("lock");
        p.ports.remove(&public.port());
        p.tokens.remove(&token);
    });
    Ok(public)
}

async fn broker_session(
    conn: quinn::Connection,
    pool: Arc<Mutex<Pool>>,
    args: &Args,
) -> Result<()> {
    if !args.broker_fps.is_empty() {
        let fp = pt_transport::endpoint::peer_fingerprint(&conn)
            .map(|f| pt_security::hex(&f))
            .unwrap_or_default();
        if !args.broker_fps.iter().any(|a| a.eq_ignore_ascii_case(&fp)) {
            bail!("peer {fp} is not an allowed broker");
        }
    }
    let (s, r) = conn.accept_bi().await?;
    let mut tx = FramedSend(s);
    let mut rx = FramedRecv(r);
    let ip = args.public_ip.unwrap_or(args.listen.ip());
    while let Some(body) = rx.recv_raw().await? {
        if body.is_empty() {
            continue;
        }
        match RvMsg::decode(&body)? {
            RvMsg::RelayRequest { token } => {
                let reply = match allocate(
                    &pool,
                    ip,
                    args.relay_port_min,
                    args.relay_port_max,
                    args.max_relays,
                    args.relay_mbps,
                    token,
                )
                .await
                {
                    Ok(addr) => {
                        tracing::info!(%addr, "relay allocated");
                        RvMsg::RelayAllocated {
                            token,
                            relay_addr: addr.to_string(),
                        }
                    }
                    Err(e) => RvMsg::Error {
                        code: rv_error::NO_RELAY_CAPACITY,
                        text: format!("{e:#}"),
                    },
                };
                tx.send_raw(&reply.encode()).await?;
            }
            other => tracing::debug!(?other, "ignoring message"),
        }
    }
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt::init();
    let args = Args::parse();

    let dir = args
        .identity_dir
        .clone()
        .unwrap_or_else(|| default_dir("relay-server"));
    let id = Identity::load_or_create(&dir, "server")?;
    tracing::info!(host_id = %id.host_id(), "relay identity");
    anyhow::ensure!(
        args.relay_port_min <= args.relay_port_max,
        "--relay-port-min must not exceed --relay-port-max"
    );
    if args.broker_fps.is_empty() {
        tracing::warn!("no --broker-fp set: any peer can allocate relay ports");
    }

    let ep = pt_transport::endpoint::server(&id, args.listen, &[RV_ALPN])?;
    tracing::info!(addr = %ep.local_addr()?, "relay broker listening");

    let pool = Arc::new(Mutex::new(Pool::default()));
    let args = Arc::new(args);
    while let Some(incoming) = ep.accept().await {
        let pool = pool.clone();
        let args = args.clone();
        tokio::spawn(async move {
            let conn = match incoming.await {
                Ok(c) => c,
                Err(e) => {
                    tracing::debug!("incoming connection failed: {e}");
                    return;
                }
            };
            if let Err(e) = broker_session(conn, pool, &args).await {
                tracing::debug!("broker session ended: {e:#}");
            }
        });
    }
    Ok(())
}
