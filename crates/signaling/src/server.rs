//! Rendezvous server: host registration, client lookup, simultaneous-punch
//! introduction, and relay allocation (adapted from qr-relay, MIT OR
//! Apache-2.0).
//!
//! One QUIC connection per peer, one framed `RvMsg` stream each. Hosts
//! stay registered while connected; a client lookup hands both sides each
//! other's observed + local candidates plus a shared punch token and
//! start delay. On `RelayRequest` a UDP relay port is allocated and both
//! peers are told.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use pt_protocol::{REGISTER_CONTEXT, RV_ALPN, RvMsg, TOKEN_LEN, rv_error};
use pt_security::{Identity, fingerprint, host_id, verify};
use rand::RngCore;
use tokio::net::UdpSocket;
use tokio::sync::mpsc;

use crate::framed::{FramedRecv, FramedSend};
use crate::relay::relay;
use crate::rendezvous::{MAX_CANDIDATES, usable_candidate};

/// Hosts registered at once / introductions waiting for a relay request.
const MAX_HOSTS: usize = 20_000;
const MAX_INTROS: usize = 50_000;
/// Per-IP lookups allowed in one window (a legit join needs one).
const LOOKUPS_PER_WINDOW: u32 = 20;
const LOOKUP_WINDOW: Duration = Duration::from_secs(60);

/// Keeps only well-formed unicast candidates, at most [`MAX_CANDIDATES`]:
/// peers forward these strings to each other and punch them, so they must
/// not become a way to aim packets at arbitrary things.
fn sanitize_locals(locals: Vec<String>) -> Vec<String> {
    locals
        .into_iter()
        .filter(|l| l.parse::<SocketAddr>().is_ok_and(|a| usable_candidate(&a)))
        .take(MAX_CANDIDATES)
        .collect()
}

/// Random port in `[min, max]`; `None` for an empty range.
fn random_port(min: u16, max: u16) -> Option<u16> {
    (max >= min).then(|| min + (rand::random::<u32>() % (max as u32 - min as u32 + 1)) as u16)
}

/// Relay allocation limits (CLI-configured by the server binary).
#[derive(Clone)]
pub struct RelayConfig {
    /// Public address peers use for relay ports (default: the listen IP).
    pub public_ip: Option<IpAddr>,
    /// Fallback public address when `public_ip` is unset.
    pub listen_ip: IpAddr,
    /// First UDP port for relayed sessions.
    pub port_min: u16,
    /// Last UDP port for relayed sessions.
    pub port_max: u16,
    /// Most simultaneous relayed sessions.
    pub max_relays: usize,
    /// Per-session relay bandwidth cap in Mbit/s (0: none).
    pub mbps: u32,
    /// Simultaneous-punch lead time handed to both peers.
    pub punch_in_ms: u16,
    /// A dedicated relay node (a `pt-relay-server`) to delegate
    /// allocations to instead of opening local relay ports.
    pub relay_node: Option<SocketAddr>,
}

impl Default for RelayConfig {
    fn default() -> Self {
        Self {
            public_ip: None,
            listen_ip: IpAddr::from([0, 0, 0, 0]),
            port_min: 40_000,
            port_max: 40_999,
            max_relays: 200,
            mbps: 0,
            punch_in_ms: 300,
            relay_node: None,
        }
    }
}

/// A registered host: where to reach its rendezvous stream.
struct Host {
    tx: mpsc::UnboundedSender<RvMsg>,
    observed: SocketAddr,
    locals: Vec<String>,
    /// Fingerprint of the certificate that registered this id.
    fp: pt_security::Fingerprint,
}

/// A pending introduction, so either side can ask for a relay by token.
struct Intro {
    host_tx: mpsc::UnboundedSender<RvMsg>,
    client_tx: mpsc::UnboundedSender<RvMsg>,
    relay: Option<SocketAddr>,
    created: Instant,
}

#[derive(Default)]
struct State {
    hosts: HashMap<String, Host>,
    intros: HashMap<[u8; TOKEN_LEN], Intro>,
    relays: usize,
    /// Recent lookups per client IP: (window start, count).
    lookups: HashMap<IpAddr, (Instant, u32)>,
}

/// Shared rendezvous-server state. Cheap to clone.
#[derive(Clone)]
pub struct Server {
    cfg: RelayConfig,
    id: Identity,
    state: Arc<Mutex<State>>,
}

impl Server {
    pub fn new(cfg: RelayConfig, id: Identity) -> Self {
        Self {
            cfg,
            id,
            state: Arc::new(Mutex::new(State::default())),
        }
    }

    /// Periodically forgets introductions nobody used.
    pub fn spawn_reaper(&self) {
        let state = self.state.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(30)).await;
                let mut st = state.lock().expect("lock");
                st.intros.retain(|_, i| {
                    i.created.elapsed() < Duration::from_secs(120) || i.relay.is_some()
                });
                st.lookups.retain(|_, (t, _)| t.elapsed() < LOOKUP_WINDOW);
            }
        });
    }

    /// Handles one peer's rendezvous connection (called per accepted conn).
    pub async fn peer_session(&self, conn: quinn::Connection) -> Result<()> {
        let (tx, rx) = conn.accept_bi().await?;
        let mut tx = FramedSend(tx);
        let mut rx = FramedRecv(rx);
        let observed = conn.remote_address();

        // Everything sent to this peer goes through one writer task.
        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<RvMsg>();
        let writer = tokio::spawn(async move {
            while let Some(m) = out_rx.recv().await {
                if tx.send_raw(&m.encode()).await.is_err() {
                    return;
                }
            }
        });

        let mut nonce = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut nonce);
        let _ = out_tx.send(RvMsg::Challenge { nonce });
        // One connection may register several ids; every one is dropped
        // when the connection goes.
        let mut registered: Vec<String> = Vec::new();

        let result: Result<()> = async {
            while let Some(body) = rx.recv_raw().await? {
                // Peers open the stream with an empty frame.
                if body.is_empty() {
                    continue;
                }
                match RvMsg::decode(&body)? {
                    RvMsg::Register {
                        host_id: hid,
                        cert_der,
                        signature,
                        locals,
                    } => {
                        let mut msg = REGISTER_CONTEXT.to_vec();
                        msg.extend_from_slice(&nonce);
                        let fp = fingerprint(&cert_der);
                        if host_id(&fp) != hid || !verify(&cert_der, &msg, &signature) {
                            let _ = out_tx.send(RvMsg::Error {
                                code: rv_error::BAD_SIGNATURE,
                                text: "the host ID doesn't match its key".into(),
                            });
                            bail!("bad registration for {hid}");
                        }
                        {
                            let mut st = self.state.lock().expect("lock");
                            // A live registration under this id by a
                            // different certificate is a collision or a
                            // takeover attempt: first holder wins.
                            if let Some(h) = st.hosts.get(&hid)
                                && h.fp != fp
                                && !h.tx.is_closed()
                            {
                                drop(st);
                                let _ = out_tx.send(RvMsg::Error {
                                    code: rv_error::BAD_SIGNATURE,
                                    text: "this host ID is already registered".into(),
                                });
                                bail!("host id {hid} already registered by another key");
                            }
                            if st.hosts.len() >= MAX_HOSTS && !st.hosts.contains_key(&hid) {
                                drop(st);
                                let _ = out_tx.send(RvMsg::Error {
                                    code: rv_error::NO_RELAY_CAPACITY,
                                    text: "the rendezvous server is full".into(),
                                });
                                bail!("host table full");
                            }
                            st.hosts.insert(
                                hid.clone(),
                                Host {
                                    tx: out_tx.clone(),
                                    observed,
                                    locals: sanitize_locals(locals),
                                    fp,
                                },
                            );
                        }
                        tracing::info!(host = %hid, %observed, "host registered");
                        if !registered.contains(&hid) {
                            registered.push(hid);
                        }
                        let _ = out_tx.send(RvMsg::Registered {
                            observed: observed.to_string(),
                        });
                    }
                    RvMsg::Lookup {
                        host_id: hid,
                        locals,
                    } => {
                        let mut st = self.state.lock().expect("lock");
                        // Throttle lookups per client IP: they ping the
                        // host and reveal its addresses.
                        let now = Instant::now();
                        let slot = st.lookups.entry(observed.ip()).or_insert((now, 0));
                        if slot.0.elapsed() >= LOOKUP_WINDOW {
                            *slot = (now, 0);
                        }
                        slot.1 += 1;
                        if slot.1 > LOOKUPS_PER_WINDOW {
                            let _ = out_tx.send(RvMsg::Error {
                                code: rv_error::UNKNOWN_HOST,
                                text: "too many lookups, slow down".into(),
                            });
                            continue;
                        }
                        if st.intros.len() >= MAX_INTROS {
                            let _ = out_tx.send(RvMsg::Error {
                                code: rv_error::NO_RELAY_CAPACITY,
                                text: "the rendezvous server is busy".into(),
                            });
                            continue;
                        }
                        let locals = sanitize_locals(locals);
                        let Some(h) = st.hosts.get(&hid).filter(|h| !h.tx.is_closed()) else {
                            let _ = out_tx.send(RvMsg::Error {
                                code: rv_error::UNKNOWN_HOST,
                                text: "the host isn't registered on this rendezvous server".into(),
                            });
                            continue;
                        };
                        let mut token = [0u8; TOKEN_LEN];
                        rand::thread_rng().fill_bytes(&mut token);
                        let punch_in_ms = self.cfg.punch_in_ms;
                        let _ = h.tx.send(RvMsg::Introduce {
                            token,
                            peer_observed: observed.to_string(),
                            peer_locals: locals,
                            punch_in_ms,
                            initiator: false,
                        });
                        let _ = out_tx.send(RvMsg::Introduce {
                            token,
                            peer_observed: h.observed.to_string(),
                            peer_locals: h.locals.clone(),
                            punch_in_ms,
                            initiator: true,
                        });
                        let host_tx = h.tx.clone();
                        st.intros.insert(
                            token,
                            Intro {
                                host_tx,
                                client_tx: out_tx.clone(),
                                relay: None,
                                created: Instant::now(),
                            },
                        );
                        tracing::info!(host = %hid, client = %observed, "introduced");
                    }
                    RvMsg::RelayRequest { token } => match self.allocate_relay(token).await {
                        Ok(addr) => tracing::info!(%addr, "relay allocated"),
                        Err(e) => {
                            let _ = out_tx.send(RvMsg::Error {
                                code: rv_error::NO_RELAY_CAPACITY,
                                text: format!("{e:#}"),
                            });
                        }
                    },
                    other => tracing::debug!(?other, "unexpected message"),
                }
            }
            Ok(())
        }
        .await;

        for hid in registered {
            let mut st = self.state.lock().expect("lock");
            // Only remove our own entry (the host may have re-registered).
            if st
                .hosts
                .get(&hid)
                .is_some_and(|h| h.tx.same_channel(&out_tx))
            {
                st.hosts.remove(&hid);
                tracing::info!(host = %hid, "host left");
            }
        }
        writer.abort();
        result
    }

    /// Opens a relay port for an introduced pair and tells both peers.
    /// With `relay_node` configured the allocation is delegated to the
    /// dedicated relay server and only its address is announced here.
    async fn allocate_relay(&self, token: [u8; TOKEN_LEN]) -> Result<SocketAddr> {
        // Already allocated (a repeat request, or a delegation that
        // finished first): repeat the answer instead of opening another.
        {
            let st = self.state.lock().expect("lock");
            let intro = st.intros.get(&token).context("unknown session token")?;
            if let Some(addr) = intro.relay {
                let m = RvMsg::RelayAllocated {
                    token,
                    relay_addr: addr.to_string(),
                };
                let _ = intro.host_tx.send(m.clone());
                let _ = intro.client_tx.send(m);
                return Ok(addr);
            }
        }
        if self.cfg.relay_node.is_some() {
            let public = self.delegate_relay(token).await?;
            let mut st = self.state.lock().expect("lock");
            let intro = st.intros.get_mut(&token).context("session expired")?;
            // A concurrent request may have won while we were away.
            let public = *intro.relay.get_or_insert(public);
            let m = RvMsg::RelayAllocated {
                token,
                relay_addr: public.to_string(),
            };
            let _ = intro.host_tx.send(m.clone());
            let _ = intro.client_tx.send(m);
            return Ok(public);
        }
        {
            let st = self.state.lock().expect("lock");
            if st.relays >= self.cfg.max_relays {
                bail!("the relay is full");
            }
        }
        let ip = self.cfg.public_ip.unwrap_or(self.cfg.listen_ip);
        let mut sock = None;
        for _ in 0..50 {
            let port = random_port(self.cfg.port_min, self.cfg.port_max)
                .context("the relay port range is empty")?;
            // Bound to the public address: on a multi-homed server, a socket
            // on 0.0.0.0 may answer from another address, which NATs drop.
            if let Ok(s) = UdpSocket::bind(SocketAddr::new(ip, port)).await {
                sock = Some(s);
                break;
            }
        }
        let sock = sock.context("no free relay port")?;
        let public = SocketAddr::new(ip, sock.local_addr()?.port());
        let m = RvMsg::RelayAllocated {
            token,
            relay_addr: public.to_string(),
        };
        {
            let mut st = self.state.lock().expect("lock");
            let intro = st.intros.get_mut(&token).context("session expired")?;
            if let Some(addr) = intro.relay {
                // Lost a race with a concurrent request: drop our socket
                // and reuse the winner's relay.
                let m = RvMsg::RelayAllocated {
                    token,
                    relay_addr: addr.to_string(),
                };
                let _ = intro.host_tx.send(m.clone());
                let _ = intro.client_tx.send(m);
                return Ok(addr);
            }
            intro.relay = Some(public);
            let _ = intro.host_tx.send(m.clone());
            let _ = intro.client_tx.send(m);
            st.relays += 1;
        }
        let cfg = self.cfg.clone();
        let state = self.state.clone();
        tokio::spawn(async move {
            if let Err(e) = relay(sock, token, cfg.mbps).await {
                tracing::info!("relay ended: {e:#}");
            }
            let mut st = state.lock().expect("lock");
            st.relays -= 1;
            st.intros.remove(&token);
        });
        Ok(public)
    }

    /// Asks the configured relay node to allocate a port for `token`.
    async fn delegate_relay(&self, token: [u8; TOKEN_LEN]) -> Result<SocketAddr> {
        let node = self.cfg.relay_node.expect("checked by caller");
        let ep = pt_transport::endpoint::client(&self.id, &[RV_ALPN])?;
        let conn = ep
            .connect(node, "play-together-relay")?
            .await
            .with_context(|| format!("connecting to the relay node {node}"))?;
        let (s, r) = conn.open_bi().await?;
        let mut s = FramedSend(s);
        let mut r = FramedRecv(r);
        s.send_raw(&[]).await?;
        s.send_raw(&RvMsg::RelayRequest { token }.encode()).await?;
        let result = async {
            while let Some(body) = r.recv_raw().await? {
                if body.is_empty() {
                    continue;
                }
                match RvMsg::decode(&body)? {
                    RvMsg::RelayAllocated { relay_addr, .. } => {
                        return relay_addr.parse().context("bad relay address");
                    }
                    RvMsg::Error { text, .. } => bail!(text),
                    _ => {}
                }
            }
            bail!("relay node closed the stream")
        }
        .await;
        conn.close(0u32.into(), b"done");
        result
    }
}
