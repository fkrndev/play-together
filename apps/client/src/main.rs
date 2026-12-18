//! Native client: QUIC connect, hardware decode, render, input capture, player gamepad.
//!
//! Minimal skeleton for now: connect (direct or via the rendezvous
//! server), run the session handshake, and verify the control channel
//! round-trips. Decode/render/input land next.

use std::net::{SocketAddr, ToSocketAddrs};
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use clap::Parser;
use pt_discovery::{Browser, Discovery};
use pt_ipc::proto::{FromEngine, SessionConfig, SessionState, ToEngine};
use pt_ipc::pipe::{EnginePipe, Outlet};
use pt_protocol::input::InputEvent;
use pt_protocol::{Msg, SESSION_ALPN};
use pt_security::Identity;
use pt_session::ClientSession;
use pt_signaling::client_connect;
use pt_transport::Connection;

#[derive(Parser)]
#[command(about = "Play Together native client")]
struct Args {
    /// Connect straight to a host address (`ip:port` or `name:port`),
    /// no rendezvous.
    #[arg(long, conflicts_with_all = ["host", "signaling"])]
    direct: Option<String>,

    /// Rendezvous server address for WAN connect by host id
    /// (`ip:port` or `name:port`).
    #[arg(long, requires = "host")]
    signaling: Option<String>,

    /// Host id to connect to (the 8-char share code). With
    /// `--signaling` the lookup goes through the rendezvous server;
    /// without it the host is found on the LAN via mDNS.
    #[arg(long, conflicts_with = "direct")]
    host: Option<String>,

    /// Skip the direct dial after punching and go straight through the
    /// allocated relay — exercises the WAN relay path.
    #[arg(long, requires = "signaling")]
    force_relay: bool,

    /// List LAN hosts found via mDNS and exit.
    #[arg(long)]
    discover: bool,

    /// Identity storage directory.
    #[arg(long)]
    identity_dir: Option<PathBuf>,

    /// Player name shown to the host.
    #[arg(long, default_value = "player")]
    name: String,

    /// Decode and report the incoming video stream after the handshake.
    #[arg(long)]
    watch: bool,

    /// Open a window and render the stream (implies --watch).
    #[arg(long)]
    show: bool,

    /// Forward gamepad state to the host, following whichever pad was most
    /// recently active.
    #[arg(long, requires = "watch")]
    pad: bool,

    /// Pin gamepad forwarding to the pad at enumeration index `N` instead of
    /// following the most recently active one.
    #[arg(long, value_name = "N", requires = "watch")]
    pad_index: Option<u32>,

    /// PIN shown on the host, needed on first connect to an untrusted
    /// device.
    #[arg(long)]
    pin: Option<String>,

    /// Opt out of the shared text clipboard — never watch the local
    /// clipboard and never apply remote clips.
    #[arg(long)]
    no_clipboard: bool,

    /// Serve a launcher over the named pipe `\\.\pipe\<name>` instead of
    /// running a session from CLI args. Session config (incl. the PIN)
    /// arrives as JSON Lines — secrets never hit the command line.
    #[arg(long, value_name = "NAME", conflicts_with_all = ["direct", "signaling", "host", "discover"])]
    ipc: Option<String>,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,pt_client=debug,pt_signaling=debug".into()),
        )
        .init();
    let args = Args::parse();

    if args.discover {
        return discover().await;
    }
    if let Some(name) = args.ipc.as_deref() {
        return ipc_main(name).await;
    }

    let cfg = SessionConfig {
        direct: args.direct,
        signaling: args.signaling,
        host: args.host,
        force_relay: args.force_relay,
        name: args.name,
        watch: args.watch,
        show: args.show,
        pad: args.pad,
        pad_index: args.pad_index,
        pin: args.pin,
        identity_dir: args
            .identity_dir
            .map(|p| p.to_string_lossy().into_owned()),
        no_clipboard: args.no_clipboard,
    };
    run_session(&cfg, None).await
}

/// One streaming session from connect to teardown. `out` reports state to
/// a launcher over the IPC pipe; `None` for standalone CLI use.
async fn run_session(cfg: &SessionConfig, out: Option<Outlet>) -> Result<()> {
    let emit = |m: &FromEngine| {
        if let Some(o) = &out {
            o.emit(m);
        }
    };

    let dir = cfg
        .identity_dir
        .as_ref()
        .map(PathBuf::from)
        .unwrap_or_else(|| pt_security::default_dir("client"));
    let id = Identity::load_or_create(&dir, "client")?;

    let (ep, raw) = pt_transport::endpoint::endpoint_with_raw(
        "0.0.0.0:0".parse()?,
        &id,
        false,
        &[SESSION_ALPN],
    )?;

    let resolve = |s: &str| -> Result<SocketAddr> {
        s.to_socket_addrs()
            .with_context(|| format!("bad addr {s}"))?
            .next()
            .with_context(|| format!("no addresses for {s}"))
    };
    let direct = cfg.direct.as_deref().map(resolve).transpose()?;
    let signaling = cfg.signaling.as_deref().map(resolve).transpose()?;

    let conn = match (direct, signaling, cfg.host.as_deref()) {
        (Some(addr), _, _) => ep
            .connect(addr, "play-together")
            .context("dial")?
            .await
            .context("handshake")?,
        (_, Some(srv), Some(host)) => {
            let (conn, path) = client_connect(&ep, &raw, srv, &id, host, cfg.force_relay).await?;
            tracing::info!(?path, "reached host");
            conn
        }
        (_, None, Some(host)) => {
            let h = find_on_lan(host).await?;
            tracing::info!(addrs = ?h.addrs, "found host on LAN");
            // Addresses resolve incrementally and some interfaces may be
            // dead ends — dial each until one completes.
            let mut last_err = None;
            let mut conn = None;
            for addr in h.addrs {
                match tokio::time::timeout(
                    std::time::Duration::from_secs(3),
                    ep.connect(addr, "play-together")?,
                )
                .await
                {
                    Ok(Ok(c)) => {
                        conn = Some(c);
                        break;
                    }
                    Ok(Err(e)) => last_err = Some(anyhow::anyhow!(e)),
                    Err(_) => last_err = Some(anyhow::anyhow!("handshake timed out")),
                }
            }
            conn.ok_or_else(|| last_err.unwrap_or_else(|| anyhow::anyhow!("no usable address")))?
        }
        _ => bail!("config needs direct addr or host id"),
    };
    let conn = Connection::new(conn);
    // Who answered? A host code is only 40 bits of the certificate hash and
    // the rendezvous/LAN path is untrusted, so the certificate must hash to
    // the code we asked for, and stay the same one on later visits (TOFU).
    let host_fp = conn
        .peer_fingerprint()
        .context("host presented no certificate")?;
    let pin_key = match (direct, cfg.host.as_deref()) {
        (Some(addr), _) => format!("direct@{addr}"),
        (None, Some(host)) => {
            let code = host.to_ascii_lowercase();
            anyhow::ensure!(
                pt_security::host_id(&host_fp) == code,
                "the host's certificate does not match code {host} — refusing to connect"
            );
            code
        }
        _ => unreachable!("validated above"),
    };
    pt_security::known_hosts::check_or_pin(&dir, &pin_key, &host_fp)?;
    tracing::info!(remote = %conn.remote_address(), rtt_ms = conn.rtt().as_millis() as u64, "connected");
    emit(&FromEngine::state(SessionState::Connected));

    let session = ClientSession::new(Arc::new(conn.open_control().await?));
    let ack = session
        .hello(&pt_security::hex(&id.fingerprint), &cfg.name, true)
        .await?;
    tracing::info!(
        version = ack.version,
        need_pin = ack.need_pin,
        "handshake done"
    );

    if ack.need_pin {
        let pin = cfg
            .pin
            .as_deref()
            .context("host requires pairing — send config with pin")?;
        let transcript = pt_pairing::Transcript {
            client_fp: id.fingerprint,
            host_fp: conn
                .peer_fingerprint()
                .context("host presented no certificate")?,
            exporter: conn.exporter()?,
        };
        session.pair(pin, &transcript).await?;
        tracing::info!("paired with host — device is now trusted");
    }

    // Stream codec/dims announced by SessionStart. Shared across every
    // control consumer — the announce can land during the clock sync,
    // before watch() starts reading.
    let stream = StreamInfo::default();

    // Ask for a keyframe right away; the clock sync below doubles as the
    // control-channel check (the host answers every TimeProbe).
    session.control().send(&Msg::RequestIdr.encode()).await?;

    // Clock sync: host clock in client-clock units, for e2e latency
    // against the wall-clock capture stamps riding in shard pts_us.
    let clock_offset = time_sync(&session.control(), &stream).await.unwrap_or(0);

    if cfg.watch || cfg.show {
        let pad_pick = cfg.pad_index.map(|i| i as usize);
        watch(
            &conn,
            cfg.show,
            session.control().clone(),
            cfg.pad || pad_pick.is_some(),
            pad_pick,
            clock_offset,
            stream,
            cfg.no_clipboard,
        )
        .await?;
        emit(&FromEngine::state(SessionState::Disconnected));
        return Ok(());
    }

    session
        .control()
        .send(
            &Msg::Goodbye {
                reason: "done".into(),
            }
            .encode(),
        )
        .await?;
    conn.close(0, b"done");
    emit(&FromEngine::state(SessionState::Disconnected));
    Ok(())
}

/// Engine mode driven by the launcher over a named pipe: serve commands
/// until the pipe dies, then shut down (launcher owns our lifecycle).
async fn ipc_main(name: &str) -> Result<()> {
    let conn = EnginePipe::bind(name)?.accept().await?;
    let (mut rx, outlet) = conn.into_outlet();
    tracing::info!(pipe = name, "launcher attached");
    outlet.emit(&FromEngine::EngineReady {
        version: env!("CARGO_PKG_VERSION").into(),
    });

    let mut state = SessionState::Idle;
    let mut session: Option<tokio::task::JoinHandle<Result<()>>> = None;

    loop {
        tokio::select! {
            msg = rx.recv::<ToEngine>() => match msg {
                Ok(Some(ToEngine::StartSession { config })) => {
                    if session.is_some() {
                        outlet.emit(&FromEngine::err("session already running"));
                        continue;
                    }
                    if let Err(e) = config.validate() {
                        outlet.emit(&FromEngine::err(e));
                        continue;
                    }
                    state = SessionState::Connecting;
                    outlet.emit(&FromEngine::state(state));
                    let o = outlet.clone();
                    session = Some(tokio::spawn(async move {
                        run_session(&config, Some(o)).await
                    }));
                }
                Ok(Some(ToEngine::StopSession)) => {
                    if let Some(h) = session.take() {
                        h.abort();
                    }
                    state = SessionState::Idle;
                    outlet.emit(&FromEngine::state(state));
                }
                Ok(Some(ToEngine::GetStatus)) => {
                    outlet.emit(&FromEngine::State { state, detail: None });
                }
                Ok(Some(ToEngine::Discover)) => {
                    let o = outlet.clone();
                    tokio::spawn(async move {
                        match lan_hosts().await {
                            Ok(hosts) => o.emit(&FromEngine::Hosts { hosts }),
                            Err(e) => o.emit(&FromEngine::err(e)),
                        }
                    });
                }
                Ok(None) => break, // launcher gone → exit
                Err(e) => {
                    tracing::warn!(%e, "malformed IPC line ignored");
                }
            },
            res = async { session.as_mut().unwrap().await }, if session.is_some() => {
                match res {
                    Ok(Ok(())) => state = SessionState::Disconnected,
                    Ok(Err(e)) => {
                        state = SessionState::Error;
                        outlet.emit(&FromEngine::state(state));
                        outlet.emit(&FromEngine::err(e));
                    }
                    Err(e) => {
                        if e.is_cancelled() {
                            state = SessionState::Idle;
                            continue;
                        }
                        state = SessionState::Error;
                        outlet.emit(&FromEngine::state(state));
                        outlet.emit(&FromEngine::err(e));
                    }
                }
                session = None;
            }
        }
    }

    if let Some(h) = session {
        h.abort();
    }
    Ok(())
}

/// mDNS browse → proto HostInfo list (launcher "find on LAN" button).
async fn lan_hosts() -> Result<Vec<pt_ipc::proto::HostInfo>> {
    let (_browser, mut rx) = Browser::start()?;
    let mut found = pt_discovery::HostList::default();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            break;
        }
        match tokio::time::timeout(left, rx.recv()).await {
            Ok(Some(d)) => found.apply(d),
            _ => break,
        }
    }
    let hosts = found
        .0
        .into_values()
        .map(|h| pt_ipc::proto::HostInfo {
            host_id: h.host_id,
            addrs: h.addrs.into_iter().map(|a| a.to_string()).collect(),
            name: Some(h.name),
        })
        .collect();
    Ok(hosts)
}

/// Prints the host set found on the LAN after a few seconds of browsing.
async fn discover() -> Result<()> {
    let (_browser, mut rx) = Browser::start()?;
    let mut found = pt_discovery::HostList::default();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            break;
        }
        match tokio::time::timeout(left, rx.recv()).await {
            Ok(Some(d)) => found.apply(d),
            _ => break,
        }
    }
    if found.0.is_empty() {
        println!("no hosts found");
    }
    for h in found.0.values() {
        println!("{}\t{}\t{:?}", h.host_id, h.name, h.addrs);
    }
    Ok(())
}

/// Browses mDNS until `host_id` has a usable record (5 s deadline).
/// mDNS resolves addresses incrementally, so this waits for an IPv4
/// address — our session endpoint is IPv4-only on Windows — before
/// returning the freshest record.
async fn find_on_lan(host_id: &str) -> Result<pt_discovery::HostInfo> {
    let (_browser, mut rx) = Browser::start()?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let mut latest = None;
    while std::time::Instant::now() < deadline {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        match tokio::time::timeout(left, rx.recv()).await {
            Ok(Some(Discovery::Up(h))) if h.host_id == host_id => {
                let usable = h.addrs.iter().any(|a| a.is_ipv4());
                latest = Some(h);
                if usable {
                    break;
                }
            }
            Ok(Some(_)) => continue,
            _ => break,
        }
    }
    latest.with_context(|| format!("host {host_id} not found on the LAN"))
}

/// Logs host-originated control messages; echoes of our own frames
/// (RequestIdr, ClientStats) decode fine but carry no news.
fn log_control(m: &Msg) {
    match m {
        Msg::AssignPlayer { slot } => {
            if *slot < 0 {
                tracing::info!("joined as viewer (all player slots taken)");
            } else {
                tracing::info!(slot, "assigned player slot");
            }
        }
        Msg::PlayerRoster(players) => {
            let names: Vec<String> = players
                .iter()
                .map(|p| format!("{}={}", p.slot, p.name))
                .collect();
            tracing::info!(roster = %names.join(", "), "player roster");
        }
        Msg::SessionStart {
            width,
            height,
            refresh_milli_hz,
            audio,
            shared_screen,
            codec,
            ..
        } => {
            tracing::info!(
                width,
                height,
                refresh_milli_hz,
                audio,
                shared_screen,
                codec,
                "stream params"
            );
        }
        Msg::Error { code, detail } => {
            tracing::error!(?code, %detail, "host error");
        }
        _ => {}
    }
}

/// Datagram loop: reassemble video shards, decode, report fps. Waits for
/// a keyframe before feeding the decoder (mid-stream joins need an IDR).
/// With `show`, decoded frames go to a winit+D3D11 window on a helper
/// thread; otherwise frames are just counted.
/// Largest clipboard text exchanged with the host.
const MAX_CLIP_BYTES: usize = 1 << 20;

fn wall_us() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_micros() as i64)
        .unwrap_or(0)
}

/// Stream parameters announced by `Msg::SessionStart`, read by
/// whichever control consumer sees the message first.
#[derive(Clone)]
struct StreamInfo {
    /// Video codec (255 = not yet announced).
    codec: std::sync::Arc<std::sync::atomic::AtomicU8>,
    /// width<<32|height (0 = not yet announced).
    dims: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// Bumped whenever the host announces different parameters than
    /// before (resolution/codec change) so the decoder gets rebuilt.
    generation: std::sync::Arc<std::sync::atomic::AtomicU32>,
}

impl Default for StreamInfo {
    fn default() -> Self {
        Self {
            // `AtomicU8::default()` would be 0 (= H.264) and make the
            // "wait for the announce" loops below return immediately.
            codec: std::sync::Arc::new(std::sync::atomic::AtomicU8::new(255)),
            dims: Default::default(),
            generation: Default::default(),
        }
    }
}

impl StreamInfo {
    fn set(&self, codec: u8, width: u16, height: u16) {
        use std::sync::atomic::Ordering::Relaxed;
        let dims = ((width as u64) << 32) | height as u64;
        let old_codec = self.codec.swap(codec, Relaxed);
        let old_dims = self.dims.swap(dims, Relaxed);
        // The first announce is not a change.
        if old_dims != 0 && (old_dims != dims || old_codec != codec) {
            self.generation.fetch_add(1, Relaxed);
        }
    }
}

/// Estimate `host_clock - client_clock` from a burst of TimeProbe
/// exchanges; the minimum-RTT reply is least polluted by queueing.
/// `None` when the host predates TimeReply — offset 0 then, which is
/// still exact on loopback and merely wrong-clock elsewhere.
async fn time_sync(control: &pt_transport::SharedControl, stream: &StreamInfo) -> Option<i64> {
    let probes: Vec<u64> = (0..5).map(|_| wall_us() as u64).collect();
    for &t0 in &probes {
        control
            .send(&Msg::TimeProbe { client_us: t0 }.encode())
            .await
            .ok()?;
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(1200);
    let mut best: Option<(u64, i64)> = None; // (rtt_us, offset)
    let mut replies = 0usize;
    while std::time::Instant::now() < deadline {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        let frame = match tokio::time::timeout(left, control.recv()).await {
            Ok(Ok(Some(f))) => f,
            _ => break,
        };
        let (client_us, host_us) = match Msg::decode(&frame) {
            Ok(Msg::TimeReply { client_us, host_us }) => (client_us, host_us),
            Ok(Msg::SessionStart {
                codec,
                width,
                height,
                ..
            }) => {
                stream.set(codec, width, height);
                continue;
            }
            _ => continue,
        };
        let rtt = (wall_us() as u64).saturating_sub(client_us);
        let offset = host_us as i64 - (client_us as i64 + (rtt / 2) as i64);
        if best.map(|(r, _)| rtt < r).unwrap_or(true) {
            best = Some((rtt, offset));
        }
        replies += 1;
        if replies >= probes.len() {
            break; // every probe answered — no need to wait out the deadline
        }
    }
    if let Some((rtt, offset)) = best {
        tracing::info!(rtt_us = rtt, offset_us = offset, "clock synced");
    } else {
        tracing::warn!("clock sync: no TimeReply — latency stats assume same-clock host");
    }
    best.map(|(_, o)| o)
}

async fn watch(
    conn: &Connection,
    show: bool,
    control: pt_transport::SharedControl,
    pad: bool,
    pad_pick: Option<usize>,
    clock_offset: i64,
    stream: StreamInfo,
    no_clipboard: bool,
) -> Result<()> {
    use pt_decoder::Decoder;
    use pt_protocol::datagram::Datagram;

    // Mid-stream joins need an IDR before the decoder can start.
    control.send(&Msg::RequestIdr.encode()).await?;

    // Shared text clipboard: watcher thread reports local copies →
    // control channel; inbound clips are applied locally (SyncState
    // suppresses the round-trip echo both ways). `--no-clipboard`
    // parks the watcher and drops inbound clips.
    let clip_state = std::sync::Arc::new(pt_clipboard::SyncState::new());
    if !no_clipboard {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        let state = clip_state.clone();
        std::thread::spawn(move || {
            // Session channel closed → stop polling (reconnect gets a
            // fresh watcher instead of stacking dead pollers).
            pt_clipboard::watch(&state, move |t| tx.send(t).is_ok());
        });
        let control = control.clone();
        tokio::spawn(async move {
            while let Some(text) = rx.recv().await {
                if text.len() > MAX_CLIP_BYTES {
                    continue;
                }
                if control
                    .send(&Msg::Clipboard { text: text.clone() }.encode())
                    .await
                    .is_err()
                {
                    return;
                }
                tracing::info!(len = text.len(), "clipboard → host");
            }
        });
    }

    // Control reader: host broadcasts (roster, stream params, errors,
    // clipboard) arrive here; echoes of our own messages are ignored.
    {
        let control = control.clone();
        let stream = stream.clone();
        let clip = clip_state.clone();
        tokio::spawn(async move {
            while let Ok(Some(frame)) = control.recv().await {
                if let Ok(m) = Msg::decode(&frame) {
                    if let Msg::SessionStart {
                        codec,
                        width,
                        height,
                        ..
                    } = m
                    {
                        stream.set(codec, width, height);
                    }
                    if let Msg::Clipboard { ref text } = m {
                        if !no_clipboard && text.len() <= MAX_CLIP_BYTES {
                            clip.apply_remote(text);
                            tracing::info!(len = text.len(), "clipboard ← host");
                        }
                    }
                    log_control(&m);
                    if matches!(m, Msg::Error { .. }) {
                        return;
                    }
                }
            }
        });
    }

    // Input channel: window events → InputSender over the uni stream.
    let input_tx = match conn.open_input().await {
        Ok(sender) => {
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<InputEvent>();
            tokio::spawn(async move {
                while let Some(ev) = rx.recv().await {
                    if sender.send(&ev.encode()).await.is_err() {
                        return;
                    }
                }
            });
            Some(tx)
        }
        Err(e) => {
            tracing::warn!("input channel: {e:#}");
            None
        }
    };

    #[cfg(windows)]
    if let (true, Some(tx)) = (pad, input_tx.clone()) {
        std::thread::spawn(move || gamepad_loop(tx, pad_pick));
    }

    let (frame_tx, _window) = if show {
        let (tx, rx) = std::sync::mpsc::sync_channel::<(u32, u32, Vec<u8>)>(2);
        let handle = std::thread::spawn(move || render_window(rx, input_tx));
        (Some(tx), Some(handle))
    } else {
        (None, None)
    };

    // Decoder is created on the first keyframe AU — by then the
    // SessionStart codec has arrived (waits up to ~3 s for it).
    let mut dec: Option<pt_decoder::MfDecoder> = None;
    let mut seen_generation = 0u32;
    let mut codec_deadline: Option<std::time::Instant> = None;
    let mut reass = pt_fec::Reassembler::new();
    let mut adec = pt_audio::OpusDecoder::new().ok();
    let mut jitter = pt_audio::JitterBuffer::new();
    let player = match pt_audio::playback::Player::new() {
        Ok(p) => Some(p),
        Err(e) => {
            tracing::warn!("audio playback unavailable: {e:#}");
            None
        }
    };
    let (mut packets, mut concealed) = (0u64, 0u64);
    let mut saw_keyframe = false;
    // Loss recovery: a gap in completed AUs means FEC gave up on a
    // reference frame — skip P-frames and nag the host for an IDR
    // (rate-limited) instead of decoding corruption until the GOP ends.
    // Before that, the reorder buffer gives selective repeat ~2 RTT to
    // land retransmitted shards in order (BUD-style).
    let mut reorder = pt_fec::Reorder::new();
    // Hold covers ~2 NACK rounds: a first resend may itself be lost, so
    // the retry interval + RTT must fit before a gap is declared dead.
    let reorder_hold = {
        let ms = (conn.rtt().as_secs_f64() * 2000.0 + 80.0).clamp(30.0, 250.0);
        std::time::Duration::from_millis(ms as u64)
    };
    let mut emit_queue: std::collections::VecDeque<pt_fec::AssembledAu> =
        std::collections::VecDeque::new();
    let mut max_completed = 0u32;
    let mut dead_below = 0u32;
    let mut nack_times: std::collections::HashMap<u32, std::time::Instant> =
        std::collections::HashMap::new();
    const NACK_INTERVAL: std::time::Duration = std::time::Duration::from_millis(60);
    // NACK only shards older than ~1.5 RTT — younger ones may just be
    // reordered datagrams still in flight.
    let nack_grace = {
        let ms = (conn.rtt().as_secs_f64() * 1500.0 + 4.0).clamp(4.0, 60.0);
        std::time::Duration::from_millis(ms as u64)
    };
    let mut house_tick = tokio::time::interval(std::time::Duration::from_millis(30));
    house_tick.tick().await;
    let mut need_keyframe = false;
    const IDR_COOLDOWN: std::time::Duration = std::time::Duration::from_millis(500);
    // The watch-start RequestIdr covers t=0; re-requests start a
    // cooldown later (a requested IDR may itself be lost).
    let mut last_idr_req = std::time::Instant::now();
    let (mut frames, mut shards) = (0u64, 0u64);
    let mut last_log = std::time::Instant::now();
    let mut meter = WatchMeter::default();
    let mut stats_tick = tokio::time::interval(std::time::Duration::from_secs(1));
    stats_tick.tick().await;
    tracing::info!("watching video stream");

    // Dedicated drain task: quinn silently drops "stale" datagrams once
    // its incoming buffer fills, and this loop reads only one datagram
    // per iteration — decode work in the same loop would starve the
    // drain, lose shards, and trigger phantom-loss NACK storms. Pull
    // datagrams into an unbounded channel the moment they arrive.
    let (dg_tx, mut dg_rx) = tokio::sync::mpsc::unbounded_channel::<bytes::Bytes>();
    {
        let drain = conn.clone();
        tokio::spawn(async move {
            while let Ok(d) = drain.recv_datagram().await {
                if dg_tx.send(d).is_err() {
                    break;
                }
            }
        });
    }

    loop {
        let buf = tokio::select! {
            r = dg_rx.recv() => match r {
                Some(d) => Some(d),
                // Drain task died: connection is gone.
                None => return Ok(()),
            },
            // Housekeeping: expire the reorder hold and NACK pending
            // frames left behind by newer completions.
            _ = house_tick.tick() => {
                let emit = reorder.tick(reorder_hold);
                if emit.gap > 0 {
                    need_keyframe = true;
                    dead_below = emit.aus.first().map(|a| a.frame_seq).unwrap_or(dead_below);
                    reass.drop_below(dead_below);
                    tracing::info!(lost = emit.gap, "unrecoverable frame loss");
                }
                emit_queue.extend(emit.aus);
                if !need_keyframe && saw_keyframe {
                    // Retry cadence for frames the resend itself lost.
                    for (seq, missing) in reass.missing_before(max_completed, nack_grace) {
                        if seq < dead_below || missing.is_empty() {
                            continue;
                        }
                        if nack_times.get(&seq).is_none_or(|t| t.elapsed() >= NACK_INTERVAL) {
                            let _ = control
                                .send(&Msg::Nack { frame_seq: seq, shards: missing }.encode())
                                .await;
                            nack_times.insert(seq, std::time::Instant::now());
                        }
                    }
                }
                None
            }
            _ = stats_tick.tick() => {
                let s = meter.flush();
                let dg_rx = conn.stats().frame_rx.datagram;
                tracing::debug!(
                    latency_ms = s.latency_ms,
                    latency_max = s.latency_max,
                    decode_ms = s.decode_ms,
                    loss_permille = s.loss_permille,
                    shards,
                    dg_rx,
                    "client stats"
                );
                let msg = Msg::ClientStats {
                    rtt_ms: conn.rtt().as_secs_f32() * 1e3,
                    loss_permille: s.loss_permille,
                    decode_ms: s.decode_ms,
                    bitrate_kbps: s.bitrate_kbps,
                    latency_ms: s.latency_ms,
                };
                control.send(&msg.encode()).await?;
                None
            }
        };
        // Process the selected datagram plus everything already queued —
        // a burst lands in the drain channel faster than one-per-iteration
        // clears it, and queued-up shards look like losses to the NACK scan.
        let mut backlog = std::collections::VecDeque::new();
        backlog.extend(buf);
        while let Ok(b) = dg_rx.try_recv() {
            backlog.push_back(b);
        }
        for buf in backlog {
            meter.bytes(buf.len() as u64);
            let dgm = match Datagram::decode(&buf) {
                Ok(d) => d,
                Err(e) => {
                    tracing::debug!("bad datagram: {e}");
                    continue;
                }
            };
            match dgm {
                Datagram::Video(shard) => {
                    shards += 1;
                    meter.shard(shard.frame_seq, shard.shard_count);
                    if let Some(au) = reass.push(shard) {
                        max_completed = max_completed.max(au.frame_seq);
                        let done_seq = au.frame_seq;
                        let emit = reorder.push(au, reorder_hold);
                        if emit.gap > 0 {
                            need_keyframe = true;
                            dead_below =
                                emit.aus.first().map(|a| a.frame_seq).unwrap_or(dead_below);
                            reass.drop_below(dead_below);
                            tracing::info!(lost = emit.gap, "unrecoverable frame loss");
                        }
                        emit_queue.extend(emit.aus);
                        // Leap detected: this frame finished while older
                        // ones are still pending — NACK them now, not at
                        // the next housekeeping tick (hold is ~2 RTT).
                        if !need_keyframe && saw_keyframe {
                            for (seq, missing) in reass.missing_before(done_seq, nack_grace) {
                                if seq < dead_below || missing.is_empty() {
                                    continue;
                                }
                                if nack_times
                                    .get(&seq)
                                    .is_none_or(|t| t.elapsed() >= NACK_INTERVAL)
                                {
                                    let _ = control
                                        .send(
                                            &Msg::Nack {
                                                frame_seq: seq,
                                                shards: missing,
                                            }
                                            .encode(),
                                        )
                                        .await;
                                    nack_times.insert(seq, std::time::Instant::now());
                                }
                            }
                        }
                    }
                }
                Datagram::Audio(pkt) => {
                    for item in jitter.push(pkt) {
                        if let (Some(d), Some(p)) = (adec.as_mut(), player.as_ref()) {
                            match item.as_deref() {
                                Some(payload) => {
                                    packets += 1;
                                    if let Ok(pcm) = d.decode(Some(payload)) {
                                        p.push(pcm);
                                    }
                                }
                                None => {
                                    concealed += 1;
                                    if let Ok(pcm) = d.decode(None) {
                                        p.push(pcm);
                                    }
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        // Bound the decode backlog: when the decoder falls behind,
        // latency would otherwise grow without limit. Drop leading
        // P-frames and resync — a skipped reference corrupts the whole
        // GOP anyway, so this converts unbounded lag into a clean IDR
        // wait (bounded by the next keyframe interval).
        const MAX_EMIT_BACKLOG: usize = 8;
        while emit_queue.len() > MAX_EMIT_BACKLOG {
            match emit_queue.front() {
                Some(f) if !f.keyframe => {
                    emit_queue.pop_front();
                    need_keyframe = true;
                }
                _ => break,
            }
        }
        // Emit-queue processing: AUs released by the reorder buffer in
        // sequence order (from the video arm or the housekeeping tick).
        while let Some(au) = emit_queue.pop_front() {
            // While waiting for a keyframe (startup or post-loss),
            // re-request at cooldown cadence — a requested IDR may
            // itself be lost to the same burst that ate the refs.
            if (!saw_keyframe || need_keyframe) && last_idr_req.elapsed() >= IDR_COOLDOWN {
                let _ = control.send(&Msg::RequestIdr.encode()).await;
                last_idr_req = std::time::Instant::now();
            }
            if !saw_keyframe {
                if !au.keyframe {
                    continue;
                }
                saw_keyframe = true;
                dead_below = au.frame_seq;
                reass.drop_below(au.frame_seq);
                tracing::info!(frame_seq = au.frame_seq, "first keyframe, decoding");
            }
            if need_keyframe {
                if au.keyframe {
                    need_keyframe = false;
                    dead_below = au.frame_seq;
                    reass.drop_below(au.frame_seq);
                    tracing::info!(seq = au.frame_seq, "resynced on keyframe");
                } else {
                    continue;
                }
            }
            // The host changed resolution/codec mid-stream: the old
            // decoder is configured for the old picture. Rebuild it on
            // the next keyframe (the host's new encoder opens with one).
            let generation = stream.generation.load(std::sync::atomic::Ordering::Relaxed);
            if dec.is_some() && generation != seen_generation {
                tracing::info!("stream parameters changed — rebuilding the decoder");
                dec = None;
                codec_deadline = None;
                if !au.keyframe {
                    need_keyframe = true;
                    if last_idr_req.elapsed() >= IDR_COOLDOWN {
                        let _ = control.send(&Msg::RequestIdr.encode()).await;
                        last_idr_req = std::time::Instant::now();
                    }
                    continue;
                }
            }
            if dec.is_none() {
                seen_generation = generation;
                // Wait briefly for SessionStart to deliver the codec;
                // unknown after ~3 s means an old host → H.264.
                let deadline = *codec_deadline
                    .get_or_insert(std::time::Instant::now() + std::time::Duration::from_secs(3));
                let mut codec = stream.codec.load(std::sync::atomic::Ordering::Relaxed);
                while codec == 255 && std::time::Instant::now() < deadline {
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                    codec = stream.codec.load(std::sync::atomic::Ordering::Relaxed);
                }
                if codec == 255 {
                    codec = 0;
                }
                let dims = stream.dims.load(std::sync::atomic::Ordering::Relaxed);
                tracing::info!(codec, "decoder init");
                dec = Some(
                    pt_decoder::for_codec(codec, (dims >> 32) as u32, dims as u32)
                        .context("decoder init")?,
                );
            }
            let dec_mut = dec.as_mut().unwrap();
            let t0 = std::time::Instant::now();
            let mut dec_err = dec_mut
                .submit(&au.data, std::time::Duration::from_micros(au.pts_us))
                .err();
            let mut decoded = false;
            if dec_err.is_none() {
                loop {
                    match dec_mut.poll_frame() {
                        Ok(Some(f)) => {
                            frames += 1;
                            decoded = true;
                            if frames == 1 {
                                tracing::info!(w = f.width, h = f.height, "first decoded frame");
                            }
                            if let Some(tx) = &frame_tx {
                                // Latest-wins: drop the frame if the window is behind.
                                let _ = tx.try_send((f.width, f.height, f.nv12));
                            }
                        }
                        Ok(None) => break,
                        Err(e) => {
                            dec_err = Some(e);
                            break;
                        }
                    }
                }
            }
            if let Some(e) = dec_err {
                // Decoder rejected the AU — reset and resync rather
                // than dying on one corrupt access unit.
                tracing::warn!("decoder error: {e:#} — resetting, requesting IDR");
                dec = None;
                need_keyframe = true;
                if last_idr_req.elapsed() >= IDR_COOLDOWN {
                    let _ = control.send(&Msg::RequestIdr.encode()).await;
                    last_idr_req = std::time::Instant::now();
                }
                continue;
            }
            meter.decode(t0.elapsed());
            if decoded {
                // au.pts_us is the host's wall clock at capture;
                // clock_offset translates it into our clock domain.
                let cap_client = au.pts_us as i64 - clock_offset;
                let lat_ms = (wall_us() - cap_client) as f64 / 1e3;
                if (0.0..10_000.0).contains(&lat_ms) {
                    meter.latency(lat_ms as f32);
                }
            }
        }
        if last_log.elapsed() >= std::time::Duration::from_secs(5) {
            tracing::info!(frames, shards, packets, concealed, "stream stats");
            last_log = std::time::Instant::now();
        }
    }
}

/// Per-second accounting for `Msg::ClientStats`: shard loss is counted
/// against frames old enough that their shards won't straggle in,
/// decode time is an average of per-AU submit+drain, and bitrate is
/// received datagram bytes per second.
#[derive(Default)]
struct WatchMeter {
    bytes: u64,
    /// frame_seq → (expected shard_count, received).
    frames: std::collections::HashMap<u32, (u16, u16, std::time::Instant)>,
    lost: u64,
    total: u64,
    decode_ns: u64,
    decode_n: u64,
    lat_sum: f64,
    lat_max: f32,
    lat_n: u64,
}

struct MeterSnapshot {
    loss_permille: u16,
    decode_ms: f32,
    bitrate_kbps: u32,
    latency_ms: f32,
    latency_max: f32,
}

impl WatchMeter {
    fn bytes(&mut self, n: u64) {
        self.bytes += n;
    }

    fn shard(&mut self, seq: u32, count: u16) {
        let e = self
            .frames
            .entry(seq)
            .or_insert((count, 0, std::time::Instant::now()));
        e.0 = count;
        e.1 += 1;
        // Age out settled frames continuously so the map stays small.
        let now = std::time::Instant::now();
        self.frames.retain(|_, (cnt, got, t)| {
            if now.duration_since(*t) < std::time::Duration::from_millis(1500) {
                true
            } else {
                self.lost += u64::from(cnt.saturating_sub(*got));
                self.total += u64::from(*cnt);
                false
            }
        });
    }

    fn decode(&mut self, d: std::time::Duration) {
        self.decode_ns += d.as_nanos() as u64;
        self.decode_n += 1;
    }

    fn latency(&mut self, ms: f32) {
        self.lat_sum += ms as f64;
        self.lat_max = self.lat_max.max(ms);
        self.lat_n += 1;
    }

    fn flush(&mut self) -> MeterSnapshot {
        let loss_permille = (self.lost * 1000).checked_div(self.total).unwrap_or(0) as u16;
        let decode_ms = if self.decode_n > 0 {
            (self.decode_ns as f32 / self.decode_n as f32) / 1e6
        } else {
            0.0
        };
        let latency_ms = if self.lat_n > 0 {
            (self.lat_sum / self.lat_n as f64) as f32
        } else {
            0.0
        };
        let snap = MeterSnapshot {
            loss_permille,
            decode_ms,
            bitrate_kbps: (self.bytes * 8 / 1000) as u32,
            latency_ms,
            latency_max: self.lat_max,
        };
        self.bytes = 0;
        self.lost = 0;
        self.total = 0;
        self.decode_ns = 0;
        self.decode_n = 0;
        self.lat_sum = 0.0;
        self.lat_max = 0.0;
        self.lat_n = 0;
        snap
    }
}

/// winit event loop + D3D11 presenter; frames arrive via `rx`
/// (latest-wins — a slow renderer never backs up the decoder).
#[cfg(windows)]
fn render_window(
    rx: std::sync::mpsc::Receiver<(u32, u32, Vec<u8>)>,
    input_tx: Option<tokio::sync::mpsc::UnboundedSender<InputEvent>>,
) {
    use raw_window_handle::HasWindowHandle;
    use winit::application::ApplicationHandler;
    use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
    use winit::event_loop::{ActiveEventLoop, EventLoop};
    use winit::platform::scancode::PhysicalKeyExtScancode;
    use winit::window::{Window, WindowId};

    struct App {
        rx: std::sync::mpsc::Receiver<(u32, u32, Vec<u8>)>,
        input_tx: Option<tokio::sync::mpsc::UnboundedSender<InputEvent>>,
        window: Option<Window>,
        renderer: Option<pt_render::Renderer>,
        hwnd: Option<windows::Win32::Foundation::HWND>,
        /// Size of the last presented frame — the letterboxed picture's
        /// aspect, needed to map the mouse onto the video, not the window.
        video: (u32, u32),
        held_keys: std::collections::HashSet<u32>,
        held_buttons: std::collections::HashSet<u8>,
        last_recover: Option<std::time::Instant>,
    }

    impl App {
        fn send(&self, ev: InputEvent) {
            if let Some(tx) = &self.input_tx {
                let _ = tx.send(ev);
            }
        }

        /// Let go of every key / button we pressed on the host. Without
        /// this, Alt-Tab (Alt down here, Alt up in another window) leaves
        /// the host's Alt stuck down.
        fn release_all(&mut self) {
            let keys: Vec<u32> = self.held_keys.drain().collect();
            for scancode in keys {
                self.send(InputEvent::Key {
                    scancode,
                    down: false,
                });
            }
            let buttons: Vec<u8> = self.held_buttons.drain().collect();
            for button in buttons {
                self.send(InputEvent::MouseButton {
                    button,
                    down: false,
                });
            }
        }

        /// A failed `Present` means the GPU device was removed or reset
        /// (driver update, TDR, sleep/resume). Rebuild the renderer —
        /// at most once a second — instead of staying black forever.
        fn recover_renderer(&mut self) {
            if self
                .last_recover
                .is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(1))
            {
                return;
            }
            self.last_recover = Some(std::time::Instant::now());
            let (Some(hwnd), Some(win)) = (self.hwnd, self.window.as_ref()) else {
                return;
            };
            let size = win.inner_size();
            self.renderer = None; // release the dead swapchain first
            match pt_render::Renderer::new(hwnd, size.width, size.height) {
                Ok(r) => {
                    tracing::info!("renderer recreated after a present failure");
                    self.renderer = Some(r);
                }
                Err(e) => tracing::warn!("renderer recreate failed: {e:#}"),
            }
        }

        /// Window position → 0..65535 over the *video* rectangle: the
        /// renderer letterboxes, so bars must not count.
        fn video_norm(&self, x: f64, y: f64) -> Option<(u16, u16)> {
            let sz = self.window.as_ref()?.inner_size();
            if sz.width == 0 || sz.height == 0 {
                return None;
            }
            let (ww, wh) = (sz.width as f64, sz.height as f64);
            let (x0, y0, vw, vh) = match self.video {
                (vw, vh) if vw > 0 && vh > 0 => {
                    let va = vw as f64 / vh as f64;
                    if ww / wh > va {
                        let w = wh * va;
                        ((ww - w) / 2.0, 0.0, w, wh)
                    } else {
                        let h = ww / va;
                        (0.0, (wh - h) / 2.0, ww, h)
                    }
                }
                _ => (0.0, 0.0, ww, wh),
            };
            let n = |v: f64, o: f64, len: f64| ((v - o) / len).clamp(0.0, 1.0) * 65535.0;
            Some((n(x, x0, vw) as u16, n(y, y0, vh) as u16))
        }
    }

    impl ApplicationHandler for App {
        fn resumed(&mut self, el: &ActiveEventLoop) {
            let attrs = Window::default_attributes()
                .with_title("Play Together")
                .with_inner_size(winit::dpi::LogicalSize::new(1280u32, 720u32));
            let window = match el.create_window(attrs) {
                Ok(w) => w,
                Err(e) => {
                    tracing::error!("create window: {e}");
                    el.exit();
                    return;
                }
            };
            let size = window.inner_size();
            let hwnd = match window.window_handle().map(|h| h.as_raw()) {
                Ok(raw_window_handle::RawWindowHandle::Win32(h)) => {
                    windows::Win32::Foundation::HWND(h.hwnd.get() as _)
                }
                _ => {
                    tracing::error!("not a win32 window");
                    el.exit();
                    return;
                }
            };
            match pt_render::Renderer::new(hwnd, size.width, size.height) {
                Ok(r) => {
                    self.renderer = Some(r);
                    self.window = Some(window);
                    self.hwnd = Some(hwnd);
                }
                Err(e) => {
                    tracing::error!("renderer init: {e:#}");
                    el.exit();
                }
            }
        }

        fn window_event(&mut self, el: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
            match event {
                WindowEvent::CloseRequested => el.exit(),
                WindowEvent::Resized(s) => {
                    if let Some(r) = &mut self.renderer {
                        let _ = r.resize(s.width, s.height);
                    }
                }
                WindowEvent::Focused(false) => self.release_all(),
                WindowEvent::KeyboardInput { event, .. } => {
                    if let Some(scan) = event.physical_key.to_scancode() {
                        let down = event.state == ElementState::Pressed;
                        if down {
                            self.held_keys.insert(scan);
                        } else {
                            self.held_keys.remove(&scan);
                        }
                        self.send(InputEvent::Key {
                            scancode: scan,
                            down,
                        });
                    }
                }
                WindowEvent::CursorMoved { position, .. } => {
                    if let Some((x, y)) = self.video_norm(position.x, position.y) {
                        self.send(InputEvent::MouseMove(pt_protocol::input::MousePos::Abs { x, y }));
                    }
                }
                WindowEvent::MouseInput { state, button, .. } => {
                    let b = match button {
                        MouseButton::Left => 0,
                        MouseButton::Right => 1,
                        MouseButton::Middle => 2,
                        MouseButton::Back => 3,
                        MouseButton::Forward => 4,
                        MouseButton::Other(n) => (n.min(255)) as u8,
                    };
                    let down = state == ElementState::Pressed;
                    if down {
                        self.held_buttons.insert(b);
                    } else {
                        self.held_buttons.remove(&b);
                    }
                    self.send(InputEvent::MouseButton { button: b, down });
                }
                WindowEvent::MouseWheel { delta, .. } => {
                    let (dx, dy) = match delta {
                        MouseScrollDelta::LineDelta(x, y) => {
                            ((x * 120.0) as i32, (y * 120.0) as i32)
                        }
                        MouseScrollDelta::PixelDelta(p) => (p.x as i32, p.y as i32),
                    };
                    self.send(InputEvent::MouseWheel { dx, dy });
                }
                WindowEvent::RedrawRequested => {
                    let mut latest = None;
                    while let Ok(f) = self.rx.try_recv() {
                        latest = Some(f);
                    }
                    if let Some((w, h, nv12)) = latest {
                        self.video = (w, h);
                        if self.renderer.is_none() {
                            self.recover_renderer(); // an earlier rebuild failed
                        }
                        let failed = match self.renderer.as_mut() {
                            Some(r) => r.present_nv12(w, h, &nv12).err(),
                            None => None,
                        };
                        if let Some(e) = failed {
                            tracing::warn!("present: {e:#}");
                            self.recover_renderer();
                        }
                    }
                }
                _ => {}
            }
        }

        fn about_to_wait(&mut self, _el: &ActiveEventLoop) {
            if let Some(w) = &self.window {
                w.request_redraw();
            }
        }
    }

    use winit::platform::windows::EventLoopBuilderExtWindows;
    let el = match EventLoop::builder().with_any_thread(true).build() {
        Ok(e) => e,
        Err(e) => {
            tracing::error!("event loop: {e}");
            return;
        }
    };
    let mut app = App {
        rx,
        input_tx,
        window: None,
        renderer: None,
        hwnd: None,
        video: (0, 0),
        held_keys: Default::default(),
        held_buttons: Default::default(),
        last_recover: None,
    };
    let _ = el.run_app(&mut app);
}

#[cfg(not(windows))]
fn render_window(
    _rx: std::sync::mpsc::Receiver<(u32, u32, Vec<u8>)>,
    _input_tx: Option<tokio::sync::mpsc::UnboundedSender<InputEvent>>,
) {
    tracing::error!("--show is only implemented on Windows today");
}

/// Poll connected gamepads ~every 8 ms and forward XInput-shaped state
/// changes as `InputEvent::Gamepad` on pad slot 0.
///
/// Two sources: XInput slots 0–3 (Xbox-class pads — including ViGEmBus
/// virtuals — whose state WGI/gilrs reads back as zeros) and gilrs for
/// HID pads XInput doesn't cover (DS4 etc.). `pick` pins one pad by its
/// index in the unified enumeration (XInput first); without it the most
/// recently active pad wins, and states identical to what we sent are
/// ignored — on a shared box the host's virtual pad echoes them back.
#[cfg(windows)]
fn gamepad_loop(tx: tokio::sync::mpsc::UnboundedSender<InputEvent>, pick: Option<usize>) {
    use gilrs::{Axis, Button, Gilrs};
    use std::collections::{HashMap, VecDeque};
    use windows::Win32::UI::Input::XboxController::*;

    type State = (u16, u8, u8, i16, i16, i16, i16);

    #[derive(Clone, Copy, PartialEq, Eq, Hash)]
    enum PadRef {
        Xi(u32),
        Gilrs(gilrs::GamepadId),
    }

    const MAP: &[(Button, u16)] = &[
        (Button::DPadUp, 0x0001),
        (Button::DPadDown, 0x0002),
        (Button::DPadLeft, 0x0004),
        (Button::DPadRight, 0x0008),
        (Button::Start, 0x0010),
        (Button::Select, 0x0020),
        (Button::LeftThumb, 0x0040),
        (Button::RightThumb, 0x0080),
        (Button::LeftTrigger, 0x0100),
        (Button::RightTrigger, 0x0200),
        (Button::Mode, 0x0400),
        (Button::South, 0x1000),
        (Button::East, 0x2000),
        (Button::West, 0x4000),
        (Button::North, 0x8000),
    ];

    let gilrs_state = |p: &gilrs::Gamepad| -> State {
        let mut buttons = 0u16;
        for (btn, bit) in MAP {
            if p.is_pressed(*btn) {
                buttons |= bit;
            }
        }
        let stick = |v: f32| (v.clamp(-1.0, 1.0) * 32767.0) as i16;
        let trig = |v: f32| (v.clamp(0.0, 1.0) * 255.0) as u8;
        (
            buttons,
            trig(p.value(Axis::LeftZ)),
            trig(p.value(Axis::RightZ)),
            stick(p.value(Axis::LeftStickX)),
            stick(p.value(Axis::LeftStickY)),
            stick(p.value(Axis::RightStickX)),
            stick(p.value(Axis::RightStickY)),
        )
    };

    let xi_state = |slot: u32| -> Option<State> {
        let mut st = XINPUT_STATE::default();
        // SAFETY: `st` is a valid out-pointer; any user index is allowed.
        if unsafe { XInputGetState(slot, &mut st) } != 0 {
            return None;
        }
        let g = &st.Gamepad;
        Some((
            g.wButtons.0,
            g.bLeftTrigger,
            g.bRightTrigger,
            g.sThumbLX,
            g.sThumbLY,
            g.sThumbRX,
            g.sThumbRY,
        ))
    };

    let mut gilrs = match Gilrs::new() {
        Ok(g) => Some(g),
        Err(e) => {
            tracing::warn!("gamepad init: {e}");
            None
        }
    };
    let mut last: Option<State> = None;
    let mut states: HashMap<PadRef, State> = HashMap::new();
    let mut active: Option<PadRef> = None;
    let mut sent: VecDeque<State> = VecDeque::with_capacity(16);
    let mut logged: Vec<PadRef> = Vec::new();
    loop {
        let mut pads: Vec<(PadRef, State)> = Vec::new();
        for slot in 0..4u32 {
            if let Some(state) = xi_state(slot) {
                pads.push((PadRef::Xi(slot), state));
            }
        }
        if let Some(g) = gilrs.as_mut() {
            while g.next_event().is_some() {}
            for (id, p) in g.gamepads() {
                pads.push((PadRef::Gilrs(id), gilrs_state(&p)));
            }
        }
        if pads.len() != logged.len() || !pads.iter().all(|(r, _)| logged.contains(r)) {
            for (i, (r, _)) in pads.iter().enumerate() {
                let (kind, id) = match r {
                    PadRef::Xi(s) => ("xinput", *s as usize),
                    PadRef::Gilrs(id) => ("gilrs", usize::from(*id)),
                };
                tracing::info!(i, kind, id, "gamepad enumerated");
            }
            logged = pads.iter().map(|(r, _)| *r).collect();
        }

        let chosen = match pick {
            Some(i) => pads.get(i).map(|(r, _)| *r),
            None => {
                for (r, state) in &pads {
                    if sent.contains(state) || states.get(r) == Some(state) {
                        continue;
                    }
                    states.insert(*r, *state);
                    if active != Some(*r) {
                        active = Some(*r);
                        let (kind, id) = match r {
                            PadRef::Xi(s) => ("xinput", *s as usize),
                            PadRef::Gilrs(id) => ("gilrs", usize::from(*id)),
                        };
                        tracing::info!(kind, id, "gamepad now active");
                    }
                }
                active.or_else(|| pads.first().map(|(r, _)| *r))
            }
        };
        let Some(state) = chosen.and_then(|r| pads.iter().find(|(p, _)| *p == r).map(|(_, s)| *s))
        else {
            std::thread::sleep(std::time::Duration::from_millis(250));
            continue;
        };
        if last != Some(state) {
            last = Some(state);
            sent.push_back(state);
            if sent.len() > 16 {
                sent.pop_front();
            }
            let (buttons, left_trigger, right_trigger, lx, ly, rx, ry) = state;
            if tx
                .send(InputEvent::Gamepad {
                    pad: 0,
                    buttons,
                    left_trigger,
                    right_trigger,
                    lx,
                    ly,
                    rx,
                    ry,
                })
                .is_err()
            {
                return;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(8));
    }
}
