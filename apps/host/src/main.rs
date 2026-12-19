//! Windows host engine: capture, encode, audio, input injection, multi-client fan-out, virtual gamepad routing.
//!
//! Minimal skeleton for now: session endpoint + rendezvous registration +
//! handshake + control-channel echo, proving the transport/session path
//! between real processes. Media pipeline lands next.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};

#[cfg(windows)]
mod vdd;
use clap::Parser;
use pt_protocol::SESSION_ALPN;
use pt_security::Identity;
use pt_session::HostSession;
use pt_signaling::host_loop;
use pt_transport::{Connection, SharedControl};

#[derive(Parser)]
#[command(about = "Play Together host engine")]
struct Args {
    /// UDP socket the session endpoint binds.
    #[arg(long, default_value = "0.0.0.0:9777")]
    bind: SocketAddr,

    /// Identity storage directory.
    #[arg(long)]
    identity_dir: Option<PathBuf>,

    /// Rendezvous server address (`host:port`, DNS names allowed). When
    /// set, the host registers and answers NAT-punch introductions.
    #[arg(long)]
    signaling: Option<String>,

    /// Client device fingerprints (hex) trusted without PIN pairing.
    /// Merged with `<identity-dir>/known_devices.txt`.
    #[arg(long = "known-device")]
    known_devices: Vec<String>,

    /// PIN clients must present to pair. Unknown devices are rejected
    /// when no PIN is configured.
    #[arg(long)]
    pin: Option<String>,

    /// Display name shown to LAN clients (defaults to the PC name).
    #[arg(long, default_value_t = pt_discovery::computer_name())]
    name: String,

    /// Disable mDNS LAN advertising.
    #[arg(long)]
    no_mdns: bool,

    /// Stream video to each connected session.
    #[arg(long)]
    stream: bool,

    /// Video source: `synthetic` test pattern or `dxgi` desktop capture.
    #[arg(long, default_value = "synthetic", requires = "stream")]
    source: String,

    /// Reed-Solomon parity as a percent of data shards per frame
    /// (0 disables). Recovers that many lost datagrams per frame.
    #[arg(long, default_value = "10", requires = "stream")]
    fec: u8,

    /// Encode framerate. The encoder submits at this rate while the
    /// source produces frames; on a static desktop it drops to a
    /// ~4 Hz keepalive instead of re-encoding duplicates.
    #[arg(long, default_value = "30", requires = "stream", value_parser = clap::value_parser!(u32).range(5..=120))]
    fps: u32,

    /// Video codec: `h264` (universal) or `hevc` (~40% smaller stream,
    /// needs AMF on the host and a HEVC-capable decoder on clients).
    #[arg(long, default_value = "h264", requires = "stream")]
    codec: String,

    /// Display index for `--source dxgi` (see `--list-displays`).
    /// Use for multi-monitor setups or a virtual display driver's
    /// monitor on a headless host.
    #[arg(long, requires = "stream")]
    display: Option<u32>,

    /// Print capturable displays (adapter + output + dims) and exit.
    /// A headless host shows nothing — install a virtual display
    /// driver (e.g. MttVDD, usbmmidd_v2) then re-run this.
    #[arg(long)]
    list_displays: bool,

    /// Add a virtual monitor via an installed Parsec VDD before
    /// streaming — for headless hosts. The monitor is removed when
    /// the host exits. Without `--display`, the new output is used.
    #[arg(long, requires = "stream")]
    vdd: bool,

    /// Input channels clients may use: `mouse`, `kbd` (keys + text),
    /// and/or `pad` (virtual gamepad). Comma-separated or repeated;
    /// `none` disables client input entirely. Default allows all.
    #[arg(long, value_delimiter = ',', default_value = "mouse,kbd,pad")]
    allow: Vec<String>,

    /// Testing aid: drop this percent of video datagrams before send,
    /// simulating WAN loss. FEC absorbs what it can; clients should
    /// detect the rest and resync via IDR requests.
    #[arg(long, default_value = "0", requires = "stream", value_parser = clap::value_parser!(f32))]
    drop_pct: f32,

    /// Exclude one app's audio from the shared stream — clients still
    /// hear everything else while the host keeps hearing the app.
    /// Accepts a PID or an image name like `discord.exe` resolved at
    /// stream start (Windows 11 / build 20348+).
    #[arg(long, requires = "stream", value_name = "PID|EXE")]
    exclude_audio: Option<String>,

    /// Target video bitrate in Mbps — also the ABR ceiling, so a low
    /// value caps quality permanently rather than letting ABR climb.
    #[arg(long, default_value = "8", requires = "stream", value_parser = clap::value_parser!(f64))]
    bitrate: f64,

    /// Disable the shared text clipboard: the host clipboard is never
    /// watched or written, and client clips aren't relayed either.
    #[arg(long)]
    no_clipboard: bool,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,pt_host=debug,pt_signaling=debug".into()),
        )
        .init();
    let mut args = Args::parse();
    // The launcher hands the PIN over through the environment so it never
    // shows up in the process list; `--pin` stays for manual runs.
    if args.pin.is_none() {
        args.pin = std::env::var("PT_PIN").ok().filter(|p| !p.is_empty());
    }

    #[cfg(windows)]
    if args.list_displays {
        let outs = pt_capture::list_outputs();
        if outs.is_empty() {
            println!(
                "No displays found — headless host. Install a virtual display \
                 driver (MttVDD or usbmmidd_v2), then re-run --list-displays."
            );
        }
        for (i, o) in outs.iter().enumerate() {
            println!(
                "[{i}] {}:{} \"{}\" {}x{} {}{}",
                o.adapter_idx,
                o.output_idx,
                o.adapter_desc,
                o.width,
                o.height,
                o.name,
                if o.attached { "" } else { " (detached)" },
            );
        }
        return Ok(());
    }

    let dir = args
        .identity_dir
        .unwrap_or_else(|| pt_security::default_dir("host"));
    let id = Identity::load_or_create(&dir, "host")?;
    tracing::info!(host_id = %id.host_id(), bind = %args.bind, "pt-host");

    // Trusted devices: persisted file + --known-device flags.
    let devices_path = dir.join("known_devices.txt");
    if let Ok(text) = std::fs::read_to_string(&devices_path) {
        for line in text.lines() {
            let fp = line.trim();
            if !fp.is_empty() && !args.known_devices.iter().any(|d| d == fp) {
                args.known_devices.push(fp.to_owned());
            }
        }
    }
    if !args.known_devices.is_empty() {
        tracing::info!(n = args.known_devices.len(), "known devices loaded");
    }

    let (ep, raw) =
        pt_transport::endpoint::endpoint_with_raw(args.bind, &id, true, &[SESSION_ALPN])?;
    let local = ep.local_addr()?;
    tracing::info!(addr = %local, "session endpoint bound");

    // LAN advertising; kept alive for the process lifetime.
    let _advertiser = if args.no_mdns {
        None
    } else {
        let a = pt_discovery::Advertiser::start(
            &args.name,
            &id.host_id(),
            std::env::consts::OS,
            local.port(),
        )?;
        tracing::info!("advertising on LAN via mDNS");
        Some(a)
    };

    if let Some(srv) = &args.signaling {
        // Early resolve only to fail fast on a typo'd host — host_loop
        // itself re-resolves on every attempt (DNS failover-safe).
        let _ = tokio::net::lookup_host(srv.as_str())
            .await
            .with_context(|| format!("resolve {srv}"))?
            .next()
            .with_context(|| format!("no addresses for {srv}"))?;
        let (tx, mut rx) = tokio::sync::watch::channel(None);
        tokio::spawn(host_loop(
            ep.clone(),
            raw,
            srv.clone(),
            id.clone(),
            Arc::new(Mutex::new(Vec::new())),
            tx,
        ));
        let host_id = id.host_id();
        tokio::spawn(async move {
            while rx.changed().await.is_ok()
                && let Some(observed) = &*rx.borrow()
            {
                tracing::info!(%observed, "registered as {host_id}");
            }
        });
    }

    let source = match args.source.as_str() {
        "synthetic" => VideoSource::Synthetic,
        "dxgi" => VideoSource::Dxgi,
        other => {
            tracing::warn!("unknown --source {other}, using synthetic");
            VideoSource::Synthetic
        }
    };

    // One capture+encode producer fans out to every session — the host
    // desktop is a single shared stream (and DXGI allows exactly one
    // duplicator per output anyway).
    let viewers: Viewers = Arc::new(Mutex::new(Vec::new()));
    let idr_request = Arc::new(std::sync::atomic::AtomicBool::new(false));
    // Recent encoded shards per frame_seq — the NACK retransmit cache.
    let recent_shards: RecentShards = Arc::new(Mutex::new(std::collections::BTreeMap::new()));
    // Shared-screen roster — the host itself is player 0 (local pad).
    let roster = Arc::new(Mutex::new(pt_session::Roster::new()));
    roster
        .lock()
        .unwrap()
        .join(&pt_security::hex(&id.fingerprint), &args.name);
    let want_codec = match args.codec.as_str() {
        "hevc" | "h265" => 1u8,
        _ => 0u8,
    };
    // Virtual display for headless hosts: Parsec VDD adds a monitor
    // held by a keepalive IOCTL; drop on exit reaps it (~1 s watchdog).
    // Keep `_vdd` alive for the whole process.
    #[cfg(windows)]
    let (mut _vdd, vdd_output) = if args.vdd {
        match vdd::ParsecVdd::open() {
            Ok(Some(mut v)) => {
                tracing::info!(ver = %v.version().unwrap_or_default(), "parsec vdd");
                let before: Vec<(u32, u32)> = pt_capture::list_outputs()
                    .iter()
                    .map(|o| (o.adapter_idx, o.output_idx))
                    .collect();
                match v.add_display() {
                    Ok(idx) => {
                        tracing::info!(idx, "virtual display added");
                        // Wait for Windows to attach the new output.
                        let mut found = None;
                        for _ in 0..20 {
                            // The new monitor is the attached output that
                            // was not there before `add_display`.
                            let outs = pt_capture::list_outputs();
                            if let Some(i) = outs.iter().position(|o| {
                                o.attached && !before.contains(&(o.adapter_idx, o.output_idx))
                            }) {
                                found = Some(i as u32);
                                break;
                            }
                            std::thread::sleep(std::time::Duration::from_millis(100));
                        }
                        (Some(v), found)
                    }
                    Err(e) => {
                        tracing::warn!("vdd add display: {e:#}");
                        (Some(v), None)
                    }
                }
            }
            Ok(None) => {
                tracing::warn!("--vdd: parsec vdd driver not installed");
                (None, None)
            }
            Err(e) => {
                tracing::warn!("--vdd: {e:#}");
                (None, None)
            }
        }
    } else {
        (None, None)
    };
    #[cfg(not(windows))]
    let vdd_output: Option<u32> = None;

    // Producer publishes its output dims + codec for `SessionStart`.
    let stream_dims: Arc<Mutex<Option<(u32, u32, u8)>>> = Arc::new(Mutex::new(None));
    if args.stream {
        let v = viewers.clone();
        let idr = idr_request.clone();
        let dims = stream_dims.clone();
        let cfg = StreamCfg {
            source,
            // Explicit --display wins; otherwise the fresh VDD output.
            display: args.display.or(vdd_output),
            fec_pct: args.fec,
            fps: args.fps,
            codec: want_codec,
            drop_pct: args.drop_pct,
            bitrate: (args.bitrate * 1e6) as u64,
        };
        let recent = recent_shards.clone();
        let rt = tokio::runtime::Handle::current();
        // Supervisor: a capture/encoder failure (display mode change,
        // GPU reset, lost desktop) restarts the producer instead of
        // leaving connected clients on a frozen picture forever. The
        // sharder outlives restarts so `frame_seq` stays monotonic and
        // clients' reorder buffers accept the new stream.
        std::thread::spawn(move || {
            let mut sharder = pt_fec::Sharder::new();
            let mut backoff = 1u64;
            loop {
                let started = std::time::Instant::now();
                stream_loop(&cfg, &v, &idr, &dims, &recent, &mut sharder, &rt);
                idr.store(true, std::sync::atomic::Ordering::Relaxed);
                if started.elapsed() > std::time::Duration::from_secs(30) {
                    backoff = 1;
                }
                tracing::warn!("video producer stopped — restarting in {backoff} s");
                std::thread::sleep(std::time::Duration::from_secs(backoff));
                backoff = (backoff * 2).min(15);
            }
        });
        let v = viewers.clone();
        let ex_pid = resolve_exclude_pid(args.exclude_audio.as_deref());
        // Same supervision as video: losing the loopback device (default
        // output switched, driver reset) must not silence the stream for
        // good. The sequence counter outlives restarts so clients' jitter
        // buffers keep accepting packets.
        std::thread::spawn(move || {
            let mut seq = 0u32;
            loop {
                audio_loop(&v, ex_pid, &mut seq);
                #[cfg(not(windows))]
                return;
                #[cfg(windows)]
                {
                    tracing::warn!("audio producer stopped — restarting in 3 s");
                    std::thread::sleep(std::time::Duration::from_secs(3));
                }
            }
        });
    }

    let allow = InputAllow {
        mouse: args.allow.iter().any(|a| a == "mouse"),
        kbd: args.allow.iter().any(|a| a == "kbd"),
        pad: args.allow.iter().any(|a| a == "pad"),
        target: if args.stream {
            mouse_target(args.display.or(vdd_output))
        } else {
            None
        },
    };
    for a in &args.allow {
        if !matches!(a.as_str(), "mouse" | "kbd" | "pad" | "none") {
            anyhow::bail!(
                "unknown --allow channel {a:?} (expected mouse|kbd|pad|none)"
            );
        }
    }
    tracing::info!(
        mouse = allow.mouse,
        kbd = allow.kbd,
        pad = allow.pad,
        "client input channels"
    );

    let pair = Arc::new(PairCfg {
        pin: args.pin.clone(),
        host_fp: id.fingerprint,
        devices_path,
        known: Mutex::new(args.known_devices.clone()),
        limiter: Mutex::new(PinLimiter::default()),
        pads: Arc::new(Mutex::new(pt_virtual_gamepad::PadPool::new())),
        preauth: std::sync::atomic::AtomicUsize::new(0),
        next_session: std::sync::atomic::AtomicU64::new(1),
    });

    // Shared text clipboard: a watcher thread reports local copies, an
    // async task fans them out to every client; client clips coming in
    // are applied locally and relayed to the other viewers.
    // `--no-clipboard` parks the watcher and turns inbound clips into
    // no-ops in `serve`.
    let clip_state = Arc::new(pt_clipboard::SyncState::new());
    if !args.no_clipboard {
        let state = clip_state.clone();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        std::thread::spawn(move || {
            pt_clipboard::watch(&state, move |t| tx.send(t).is_ok());
        });
        let v = viewers.clone();
        tokio::spawn(async move {
            while let Some(text) = rx.recv().await {
                if text.len() > MAX_CLIP_BYTES {
                    continue;
                }
                broadcast(&v, &pt_protocol::Msg::Clipboard { text }).await;
            }
        });
    }

    while let Some(inc) = ep.accept().await {
        let viewers = viewers.clone();
        let idr = idr_request.clone();
        let pair = pair.clone();
        let roster = roster.clone();
        let dims = stream_dims.clone();
        let recent = recent_shards.clone();
        let clip = (!args.no_clipboard).then(|| clip_state.clone());
        let fps = args.fps;
        tokio::spawn(async move {
            if let Err(e) =
                serve(inc, viewers, idr, pair, roster, dims, fps, recent, allow, clip)
                    .await
            {
                tracing::warn!("session ended: {e:#}");
            }
        });
    }
    Ok(())
}

/// Which input channels the host accepts from clients, set by `--allow`.
#[derive(Clone, Copy)]
struct InputAllow {
    mouse: bool,
    kbd: bool,
    pad: bool,
    /// Desktop rectangle `(left, top, width, height)` of the captured
    /// monitor when it is not the primary one — absolute mouse moves are
    /// mapped onto it instead of the primary display.
    target: Option<(i32, i32, i32, i32)>,
}

/// Desktop rectangle of the captured monitor, so absolute mouse moves
/// land on it. `None` for the primary monitor (the default).
fn mouse_target(display: Option<u32>) -> Option<(i32, i32, i32, i32)> {
    #[cfg(windows)]
    {
        let o = pt_capture::list_outputs().into_iter().nth(display? as usize)?;
        Some((o.left, o.top, o.width as i32, o.height as i32))
    }
    #[cfg(not(windows))]
    {
        let _ = display;
        None
    }
}

/// Virtual pads of every player, keyed by roster slot.
type SharedPads = Arc<Mutex<pt_virtual_gamepad::PadPool>>;

/// Longest `Text` event the host replays (UTF-16 units).
const MAX_TEXT_UNITS: usize = 4096;
/// Largest clipboard text relayed in either direction.
const MAX_CLIP_BYTES: usize = 1 << 20;

/// Which grant covers an event: keys + text need `kbd`, the virtual pad
/// needs `pad`, motion/buttons/wheel need `mouse`.
fn event_allowed(ev: &pt_protocol::input::InputEvent, allow: InputAllow) -> bool {
    use pt_protocol::input::InputEvent as IE;
    match ev {
        IE::Gamepad { .. } => allow.pad,
        IE::Key { .. } | IE::Text(_) => allow.kbd,
        IE::MouseMove(_) | IE::MouseButton { .. } | IE::MouseWheel { .. } => allow.mouse,
    }
}

/// Decode input frames off the stream and hand them to a dedicated
/// injector thread (SendInput and ViGEm calls block, so they must not
/// run on the async runtime). Events outside the granted channels are
/// dropped before reaching it — the grant is enforced here, not trusted
/// to clients. `has_slot`: viewers without a player slot get no pad.
async fn inject_loop(
    rx: pt_transport::InputReceiver,
    allow: InputAllow,
    slot: Option<u8>,
    pads: SharedPads,
) {
    use pt_protocol::input::InputEvent as IE;
    let has_slot = slot.is_some();
    let (tx, thread_rx) = std::sync::mpsc::sync_channel::<IE>(1024);
    std::thread::spawn(move || inject_worker(thread_rx, allow.target));
    // The virtual pad has its own thread: plugging it in can block for
    // seconds in the driver and must not stall keys and mouse.
    let (pad_tx, pad_rx) = std::sync::mpsc::sync_channel::<pt_virtual_gamepad::X360State>(256);
    if let Some(slot) = slot.filter(|_| allow.pad) {
        std::thread::spawn(move || pad_worker(pad_rx, slot, pads));
    }
    loop {
        match rx.recv().await {
            Ok(Some(frame)) => {
                let Some(ev) = pt_input::decode_event(&frame) else {
                    continue;
                };
                if !event_allowed(&ev, allow) {
                    continue;
                }
                match &ev {
                    // One virtual pad per client (every client sends pad
                    // 0), and only for devices that hold a player slot.
                    IE::Gamepad {
                        pad,
                        buttons,
                        left_trigger,
                        right_trigger,
                        lx,
                        ly,
                        rx,
                        ry,
                    } => {
                        if has_slot && *pad == 0 {
                            let _ = pad_tx.try_send(pt_virtual_gamepad::X360State {
                                buttons: *buttons,
                                left_trigger: *left_trigger,
                                right_trigger: *right_trigger,
                                lx: *lx,
                                ly: *ly,
                                rx: *rx,
                                ry: *ry,
                            });
                        }
                        continue;
                    }
                    IE::Text(t) if t.encode_utf16().count() > MAX_TEXT_UNITS => continue,
                    _ => {}
                }
                // A full queue means the injector is behind: drop, the
                // next state update supersedes it.
                let _ = tx.try_send(ev);
            }
            Ok(None) => return,
            Err(e) => {
                tracing::debug!("input recv: {e:#}");
                return;
            }
        }
    }
}

/// Feeds one player's virtual pad. The pad is plugged in as soon as the
/// worker starts (keyed by roster slot in a pool shared by all clients, so
/// a reconnect reuses it and pads reach games in join order) and released
/// — not unplugged — when the client goes away.
fn pad_worker(
    rx: std::sync::mpsc::Receiver<pt_virtual_gamepad::X360State>,
    slot: u8,
    pads: SharedPads,
) {
    let mut errors = 0u64;
    let mut log = |e: String| {
        errors += 1;
        if errors == 1 || errors % 200 == 0 {
            tracing::warn!(errors, slot, "virtual pad: {e}");
        }
    };
    if let Err(e) = pads.lock().unwrap().ensure(slot) {
        log(format!("{e:?}"));
    }
    while let Ok(state) = rx.recv() {
        if let Err(e) = pads.lock().unwrap().update(slot, &state) {
            log(format!("{e:?}"));
        }
    }
    let _ = pads
        .lock()
        .unwrap()
        .update(slot, &pt_virtual_gamepad::X360State::default());
}

/// Replays events on its own thread; when the channel closes (client
/// left) every key and mouse button still held is released so nothing
/// stays stuck on the host.
fn inject_worker(
    rx: std::sync::mpsc::Receiver<pt_protocol::input::InputEvent>,
    target: Option<(i32, i32, i32, i32)>,
) {
    use pt_protocol::input::InputEvent as IE;
    let mut injector = match pt_input::Injector::new() {
        Ok(mut i) => {
            i.set_target(target);
            i
        }
        Err(e) => {
            tracing::warn!("injector init: {e:#}");
            return;
        }
    };
    let mut held_keys = std::collections::HashSet::<u32>::new();
    let mut held_buttons = std::collections::HashSet::<u8>::new();
    let mut errors = 0u64;
    while let Ok(ev) = rx.recv() {
        match &ev {
            IE::Key { scancode, down } => {
                if *down {
                    held_keys.insert(*scancode);
                } else {
                    held_keys.remove(scancode);
                }
            }
            IE::MouseButton { button, down } => {
                if *down {
                    held_buttons.insert(*button);
                } else {
                    held_buttons.remove(button);
                }
            }
            _ => {}
        }
        let res = injector.inject(&ev).map_err(|e| format!("inject: {e:#}"));
        // A failed SendInput (secure desktop, UAC prompt) is transient:
        // keep serving the channel instead of going deaf until reconnect.
        if let Err(e) = res {
            errors += 1;
            if errors == 1 || errors % 200 == 0 {
                tracing::warn!(errors, "{e}");
            }
        }
    }
    for scancode in held_keys {
        let _ = injector.inject(&IE::Key {
            scancode,
            down: false,
        });
    }
    for button in held_buttons {
        let _ = injector.inject(&IE::MouseButton {
            button,
            down: false,
        });
    }
}

/// Video source selected by `--source`.
#[derive(Clone, Copy, Debug)]
enum VideoSource {
    Synthetic,
    Dxgi,
}

/// Live sessions receiving video datagrams; each carries the latest
/// `ClientStats` report for the shared-stream ABR controller and its
/// control channel for broadcast messages (roster, stream params).
#[derive(Clone)]
struct Viewer {
    conn: Connection,
    control: pt_transport::SharedControl,
    stats: Arc<Mutex<Option<pt_session::Report>>>,
    /// Last (sent, lost) QUIC path counters — windowed loss for viewers
    /// that never send `ClientStats` (Android).
    prev_path: Arc<Mutex<(u64, u64)>>,
    /// The client asked for audio in its `Hello`.
    audio: bool,
}

type Viewers = Arc<Mutex<Vec<Viewer>>>;
/// frame_seq → encoded shard datagrams, kept for NACK retransmission.
type RecentShards = Arc<Mutex<std::collections::BTreeMap<u32, Vec<bytes::Bytes>>>>;

/// Broadcast a control message to every live viewer.
async fn broadcast(viewers: &Viewers, msg: &pt_protocol::Msg) {
    let bytes = msg.encode();
    let targets: Vec<pt_transport::SharedControl> = viewers
        .lock()
        .unwrap()
        .iter()
        .map(|v| v.control.clone())
        .collect();
    for c in targets {
        let _ = c.send(&bytes).await;
    }
}

/// Most clients that may watch at once (players + spectators).
const MAX_VIEWERS: usize = 8;
/// Most connections allowed in the pre-auth phase (handshake / PIN).
const MAX_PREAUTH: usize = 16;
/// Time a connection gets to finish its TLS + hello + pairing handshake.
const HANDSHAKE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);
/// Failed PIN attempts allowed before pairing is locked out.
const PIN_FREE_ATTEMPTS: u32 = 5;

/// Failed PIN attempts allowed process-wide (all addresses together)
/// before pairing is locked for everyone. Higher than the per-address
/// allowance so one noisy peer can't lock out the others, but still
/// bounded so spreading guesses over many addresses doesn't help.
const PIN_GLOBAL_FREE_ATTEMPTS: u32 = 20;
/// Tracked addresses; the oldest entry is evicted past this.
const MAX_TRACKED_IPS: usize = 1024;
/// A failure counter older than this is forgotten.
const PIN_FORGET_AFTER: std::time::Duration = std::time::Duration::from_secs(600);

/// Escalating lockout for one counter: free attempts, then 30 s doubling
/// (capped at 30 min).
#[derive(Default, Clone)]
struct Backoff {
    failures: u32,
    locked_until: Option<std::time::Instant>,
    last_failure: Option<std::time::Instant>,
}

impl Backoff {
    fn wait(&self, now: std::time::Instant) -> Option<std::time::Duration> {
        self.locked_until.and_then(|t| t.checked_duration_since(now)).filter(|d| !d.is_zero())
    }

    fn failed(&mut self, free: u32, now: std::time::Instant) {
        if self
            .last_failure
            .is_some_and(|t| now.duration_since(t) > PIN_FORGET_AFTER)
            && self.wait(now).is_none()
        {
            self.failures = 0;
        }
        self.failures += 1;
        self.last_failure = Some(now);
        if self.failures >= free {
            let secs = (30u64 << (self.failures - free).min(6)).min(1800);
            self.locked_until = Some(now + std::time::Duration::from_secs(secs));
        }
    }
}

/// Limiter for PIN guesses. A 6-digit PIN still falls to unthrottled
/// brute force, so after a few failures pairing is shut for a growing
/// period. The lockout is per remote address (an IPv6 /64 counts as one),
/// so a stranger burning guesses doesn't lock out a friend on another
/// connection; a looser global counter backstops attackers who rotate
/// addresses. Known devices never reach this. Connections that arrive
/// through the relay all share the relay's address.
#[derive(Default)]
struct PinLimiter {
    global: Backoff,
    per_ip: std::collections::HashMap<std::net::IpAddr, Backoff>,
}

/// Collapse an address to the unit an attacker controls cheaply.
fn limiter_key(ip: std::net::IpAddr) -> std::net::IpAddr {
    match ip.to_canonical() {
        std::net::IpAddr::V6(v6) => {
            let mut o = v6.octets();
            o[8..].fill(0);
            std::net::IpAddr::V6(o.into())
        }
        v4 => v4,
    }
}

impl PinLimiter {
    /// `Err(wait)` while this address (or everyone) is locked out.
    fn check(&self, ip: std::net::IpAddr) -> Result<(), std::time::Duration> {
        let now = std::time::Instant::now();
        let mine = self.per_ip.get(&limiter_key(ip)).and_then(|b| b.wait(now));
        match (self.global.wait(now), mine) {
            (None, None) => Ok(()),
            (a, b) => Err(a.into_iter().chain(b).max().unwrap_or_default()),
        }
    }

    fn failed(&mut self, ip: std::net::IpAddr) {
        let now = std::time::Instant::now();
        self.global.failed(PIN_GLOBAL_FREE_ATTEMPTS, now);
        let key = limiter_key(ip);
        if !self.per_ip.contains_key(&key) && self.per_ip.len() >= MAX_TRACKED_IPS {
            // Drop expired entries first, then the stalest one.
            self.per_ip.retain(|_, b| {
                b.wait(now).is_some()
                    || b.last_failure.is_some_and(|t| now.duration_since(t) < PIN_FORGET_AFTER)
            });
            if self.per_ip.len() >= MAX_TRACKED_IPS {
                if let Some(old) = self
                    .per_ip
                    .iter()
                    .min_by_key(|(_, b)| b.last_failure)
                    .map(|(k, _)| *k)
                {
                    self.per_ip.remove(&old);
                }
            }
        }
        self.per_ip
            .entry(key)
            .or_default()
            .failed(PIN_FREE_ATTEMPTS, now);
    }

    fn succeeded(&mut self, ip: std::net::IpAddr) {
        self.per_ip.remove(&limiter_key(ip));
        self.global = Backoff::default();
    }
}

/// PIN pairing configuration shared across sessions.
struct PairCfg {
    pin: Option<String>,
    host_fp: [u8; 32],
    devices_path: PathBuf,
    /// Devices trusted in this process lifetime (paired or pre-seeded).
    known: Mutex<Vec<String>>,
    limiter: Mutex<PinLimiter>,
    pads: SharedPads,
    /// Connections currently in the pre-auth phase.
    preauth: std::sync::atomic::AtomicUsize,
    next_session: std::sync::atomic::AtomicU64,
}

/// Counts one pre-auth connection; released on drop.
struct PreauthSlot(Arc<PairCfg>);

impl PreauthSlot {
    fn acquire(pair: &Arc<PairCfg>) -> Option<Self> {
        use std::sync::atomic::Ordering::SeqCst;
        if pair.preauth.fetch_add(1, SeqCst) >= MAX_PREAUTH {
            pair.preauth.fetch_sub(1, SeqCst);
            return None;
        }
        Some(Self(pair.clone()))
    }
}

impl Drop for PreauthSlot {
    fn drop(&mut self) {
        self.0.preauth.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

fn session_start_msg(w: u32, h: u32, codec: u8, fps: u32, audio: bool) -> pt_protocol::Msg {
    pt_protocol::Msg::SessionStart {
        video_stream_id: 0,
        width: w as u16,
        height: h as u16,
        refresh_milli_hz: fps * 1000,
        audio,
        shared_screen: true,
        codec,
    }
}

async fn reject(control: &SharedControl, code: pt_protocol::ErrorCode, detail: &str) {
    let _ = control
        .send(
            &pt_protocol::Msg::Error {
                code,
                detail: detail.into(),
            }
            .encode(),
        )
        .await;
    // Let the Error frame reach the client before the connection drops.
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
}

/// Handshake, PIN-pair unknown devices, then serve control frames. While
/// the session lives its connection stays in `viewers` for the producer.
#[allow(clippy::too_many_arguments)]
async fn serve(
    inc: quinn::Incoming,
    viewers: Viewers,
    idr_request: Arc<std::sync::atomic::AtomicBool>,
    pair: Arc<PairCfg>,
    roster: Arc<Mutex<pt_session::Roster>>,
    stream_dims: Arc<Mutex<Option<(u32, u32, u8)>>>,
    fps: u32,
    recent: RecentShards,
    allow: InputAllow,
    clip: Option<Arc<pt_clipboard::SyncState>>,
) -> Result<()> {
    use pt_protocol::ErrorCode;
    let Some(preauth) = PreauthSlot::acquire(&pair) else {
        inc.refuse();
        anyhow::bail!("too many connections in the handshake phase");
    };
    let conn = Connection::new(
        tokio::time::timeout(HANDSHAKE_TIMEOUT, inc)
            .await
            .context("handshake timed out")?
            .context("handshake")?,
    );
    let remote = conn.remote_address();
    // The TLS handshake proved this certificate; it — not whatever the
    // client writes in `Hello` — is the device's identity.
    let peer_fp = conn
        .peer_fingerprint()
        .context("client presented no certificate")?;
    let peer = pt_security::hex(&peer_fp);
    let control: SharedControl = Arc::new(
        tokio::time::timeout(HANDSHAKE_TIMEOUT, conn.accept_control())
            .await
            .context("no control stream")??,
    );
    let session = HostSession::new(control.clone(), pair.known.lock().unwrap().clone())
        .with_peer_fp(peer.clone());
    let hello = tokio::time::timeout(HANDSHAKE_TIMEOUT, session.accept())
        .await
        .context("hello timed out")??;
    if hello.need_pin {
        let Some(pin) = pair.pin.clone() else {
            reject(
                &control,
                ErrorCode::Rejected,
                "PIN pairing required (host has no --pin)",
            )
            .await;
            anyhow::bail!("unpaired device {peer} and no --pin configured");
        };
        let locked = pair.limiter.lock().unwrap().check(remote.ip());
        if let Err(wait) = locked {
            reject(
                &control,
                ErrorCode::Rejected,
                &format!("too many wrong PINs, try again in {} s", wait.as_secs() + 1),
            )
            .await;
            anyhow::bail!("pairing locked out for {} s ({peer})", wait.as_secs());
        }
        let transcript = pt_pairing::Transcript {
            client_fp: peer_fp,
            host_fp: pair.host_fp,
            exporter: conn.exporter()?,
        };
        let paired = tokio::time::timeout(HANDSHAKE_TIMEOUT, session.pair(&pin, &transcript))
            .await
            .unwrap_or_else(|_| Err(anyhow::anyhow!("pairing timed out")));
        if let Err(e) = paired {
            pair.limiter.lock().unwrap().failed(remote.ip());
            // Let the Error frame reach the client before we drop the
            // connection.
            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
            return Err(e);
        }
        pair.limiter.lock().unwrap().succeeded(remote.ip());
        // Trust on first successful pairing — persist + trust in-memory.
        // `hello.device_fp` was verified equal to the certificate's
        // fingerprint, so it is plain hex and safe to write.
        let mut known = pair.known.lock().unwrap();
        if !known.iter().any(|d| d.eq_ignore_ascii_case(&peer)) {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&pair.devices_path)?;
            writeln!(f, "{peer}")?;
            known.push(peer.clone());
        }
        tracing::info!(%remote, peer, "client paired and trusted");
    }
    drop(preauth);
    if viewers.lock().unwrap().len() >= MAX_VIEWERS {
        reject(&control, ErrorCode::SessionFull, "the host is full").await;
        anyhow::bail!("session full, rejecting {peer}");
    }
    // The name is client-chosen: strip control characters and bound it.
    let display_name: String = hello
        .name
        .chars()
        .filter(|c| !c.is_control())
        .take(32)
        .collect();
    tracing::info!(%remote, peer, client = %display_name, want_audio = hello.want_audio, "client joined");
    // A mid-stream joiner always misses the last keyframe — force one
    // now instead of waiting for its RequestIdr round-trip.
    idr_request.store(true, std::sync::atomic::Ordering::Relaxed);

    // Player slot + roster broadcast (shared-screen co-op model).
    let sid = pair
        .next_session
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let slot = roster
        .lock()
        .unwrap()
        .join_session(&hello.device_fp, &display_name, sid);
    let want_audio = hello.want_audio;

    let r: Result<()> = async {
        let control = session.control();
        control
            .send(
                &pt_protocol::Msg::AssignPlayer {
                    slot: slot.map(i32::from).unwrap_or(-1),
                }
                .encode(),
            )
            .await?;
        // Tell the client which input surfaces it may use so it can show
        // only those controls; enforcement itself lives in `inject_loop`.
        control
            .send(
                &pt_protocol::Msg::InputGrants {
                    mouse: allow.mouse,
                    kbd: allow.kbd,
                    pad: allow.pad,
                }
                .encode(),
            )
            .await?;
        // `SessionStart` follows once the producer knows its dims (≤5 s).
        {
            let control = control.clone();
            let dims = stream_dims.clone();
            tokio::spawn(async move {
                for _ in 0..100 {
                    let d = *dims.lock().unwrap();
                    if let Some((w, h, codec)) = d {
                        let _ = control
                            .send(&session_start_msg(w, h, codec, fps, want_audio).encode())
                            .await;
                        return;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                }
            });
        }

        let viewer = Viewer {
            conn: conn.clone(),
            control: control.clone(),
            stats: Arc::new(Mutex::new(None)),
            prev_path: Arc::new(Mutex::new((0, 0))),
            audio: want_audio,
        };
        let stats = viewer.stats.clone();
        viewers.lock().unwrap().push(viewer);
        let players = roster.lock().unwrap().players();
        broadcast(&viewers, &pt_protocol::Msg::PlayerRoster(players)).await;

        // Input channel (uni stream tagged 0x01) → SendInput injection.
        let conn_in = conn.clone();
        let pads = pair.pads.clone();
        tokio::spawn(async move {
            match conn_in.accept_input().await {
                Ok(rx) => inject_loop(rx, allow, slot, pads).await,
                Err(e) => tracing::debug!("input stream: {e:#}"),
            }
        });

        while let Some(frame) = control.recv().await? {
            match pt_protocol::Msg::decode(&frame) {
                Ok(pt_protocol::Msg::RequestIdr) => {
                    idr_request.store(true, std::sync::atomic::Ordering::Relaxed);
                }
                // Selective repeat: resend the cached shards the client
                // missed — beats an IDR for isolated datagram loss.
                Ok(pt_protocol::Msg::Nack { frame_seq, shards }) => {
                    let cached = recent.lock().unwrap().get(&frame_seq).cloned();
                    if let Some(list) = cached {
                        let mut resent = 0u32;
                        // A frame never has more than a few hundred shards.
                        for idx in shards.into_iter().take(512) {
                            // Respects the same drop-new gate: a full
                            // send buffer skips the resend — the client
                            // re-NACKs at its own cadence.
                            if let Some(bytes) = list.get(idx as usize)
                                && bytes.len() <= conn.datagram_send_buffer_space()
                                && conn.send_datagram(bytes.clone()).is_ok()
                            {
                                resent += 1;
                            }
                        }
                        tracing::debug!(frame_seq, resent, "nack resend");
                    }
                }
                Ok(pt_protocol::Msg::ClientStats {
                    rtt_ms,
                    loss_permille,
                    decode_ms,
                    bitrate_kbps,
                    latency_ms,
                }) => {
                    *stats.lock().unwrap() = Some(pt_session::Report {
                        rtt_ms,
                        loss_permille,
                        decode_ms,
                        bitrate_kbps,
                        latency_ms,
                    });
                }
                // Clock sync: stamp the probe and return it.
                Ok(pt_protocol::Msg::TimeProbe { client_us }) => {
                    let reply = pt_protocol::Msg::TimeReply {
                        client_us,
                        host_us: wall_us(),
                    };
                    let _ = control.send(&reply.encode()).await;
                }
                // Shared clipboard: apply locally, then relay to every
                // viewer — including the sender, whose own watcher
                // suppresses the round-trip echo. Only clients that may
                // type or click can write the host clipboard, and
                // `--no-clipboard` drops the message entirely.
                Ok(pt_protocol::Msg::Clipboard { text }) => {
                    if let Some(clip) = &clip
                        && (allow.kbd || allow.mouse)
                        && text.len() <= MAX_CLIP_BYTES
                    {
                        clip.apply_remote(&text);
                        broadcast(&viewers, &pt_protocol::Msg::Clipboard { text }).await;
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }
    .await;
    let id = conn.stable_id();
    viewers.lock().unwrap().retain(|c| c.conn.stable_id() != id);
    // Only evicts the slot while this session still owns it (a reconnect
    // of the same device may have taken it over).
    let freed = roster
        .lock()
        .unwrap()
        .leave_session(&hello.device_fp, sid);
    if let Some(slot) = freed {
        pair.pads.lock().unwrap().remove(slot);
    }
    if freed.is_some() {
        let players = roster.lock().unwrap().players();
        broadcast(&viewers, &pt_protocol::Msg::PlayerRoster(players)).await;
    }
    conn.close(0, b"bye");
    tracing::info!(%remote, "client left");
    r
}

/// A frame ready for the encoder: CPU NV12 or a GPU texture on the
/// encoder's DXGI device. `capture_us` is the host wall clock
/// (µs since UNIX_EPOCH) when the source produced the frame — it rides
/// through to the shard `pts_us` so clients can measure glass-to-glass
/// latency. Keepalive resubmits keep the original stamp.
enum Submit {
    Cpu(u32, u32, Vec<u8>, u64),
    #[cfg(windows)]
    Gpu(
        u32,
        u32,
        windows::Win32::Graphics::Direct3D11::ID3D11Texture2D,
        u64,
    ),
}

fn wall_us() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_micros() as u64)
        .unwrap_or(0)
}

/// Zero-copy DXGI path pieces: VideoProcessor BGRA→NV12 into `out`,
/// then a copy into one of `ring` — the MFT consumes the plain ring
/// texture, never a VP output surface (pattern: pf-encode-win).
#[cfg(windows)]
struct GpuPipe {
    conv: pt_gpuconvert::vp::BgraToNv12,
    out: windows::Win32::Graphics::Direct3D11::ID3D11Texture2D,
    ring: Vec<windows::Win32::Graphics::Direct3D11::ID3D11Texture2D>,
    context: windows::Win32::Graphics::Direct3D11::ID3D11DeviceContext,
    next: usize,
}

#[cfg(windows)]
impl GpuPipe {
    fn new(
        device: &windows::Win32::Graphics::Direct3D11::ID3D11Device,
        context: &windows::Win32::Graphics::Direct3D11::ID3D11DeviceContext,
        w: u32,
        h: u32,
    ) -> anyhow::Result<Self> {
        let conv = pt_gpuconvert::vp::BgraToNv12::new(device, context, w, h, w, h)?;
        let out = conv.create_output(device)?;
        let ring = (0..4)
            .map(|_| pt_gpuconvert::vp::BgraToNv12::nv12_texture(device, w, h))
            .collect::<anyhow::Result<Vec<_>>>()?;
        Ok(Self {
            conv,
            out,
            ring,
            context: context.clone(),
            next: 0,
        })
    }

    /// BGRA texture → next ring slot; the returned texture is what the
    /// encoder's DXGI-surface sample wraps.
    fn run(
        &mut self,
        src: &windows::Win32::Graphics::Direct3D11::ID3D11Texture2D,
    ) -> anyhow::Result<windows::Win32::Graphics::Direct3D11::ID3D11Texture2D> {
        use windows::Win32::Graphics::Direct3D11::ID3D11Resource;
        use windows::core::Interface;
        self.conv.convert_to(src, &self.out)?;
        let slot = self.next;
        self.next = (self.next + 1) % self.ring.len();
        let dst: ID3D11Resource = self.ring[slot].cast()?;
        let src: ID3D11Resource = self.out.cast()?;
        unsafe {
            self.context
                .CopySubresourceRegion(&dst, 0, 0, 0, 0, &src, 0, None);
            self.context.Flush();
        }
        Ok(self.ring[slot].clone())
    }
}

/// Producer knobs bundled for the stream thread.
#[derive(Clone)]
struct StreamCfg {
    source: VideoSource,
    /// `--display` index into `pt_capture::list_outputs()`, or the
    /// VDD-added output when `--vdd` created one.
    display: Option<u32>,
    fec_pct: u8,
    fps: u32,
    codec: u8,
    /// `--drop-pct` — simulated WAN loss for resilience testing.
    drop_pct: f32,
    /// `--bitrate` target/cap in bps.
    bitrate: u64,
}

/// Token-bucket send pacer — spreads frame bursts to the path's
/// sustainable rate so the QUIC datagram send queue stays near-empty
/// ("zero-buffer"). Rate ≈ cwnd/RTT of the slowest viewer; a shard
/// that doesn't fit the budget is dropped, not queued.
struct Pacer {
    rate: f64,   // bytes/sec sustainable across the slowest path
    tokens: f64, // burst allowance in bytes
    cap: f64,    // max burst (absorbs a typical IDR's data shards)
    last: std::time::Instant,
}

impl Pacer {
    fn new() -> Self {
        Self {
            // Generous default until the first path sample arrives —
            // pre-stats we don't want to throttle a healthy link.
            rate: 200e6,
            tokens: 256e3,
            cap: 256e3,
            last: std::time::Instant::now(),
        }
    }

    /// Refresh the sustainable rate from the slowest viewer path
    /// (`cwnd/rtt` ≈ the bottleneck bandwidth-delay product).
    fn tune(&mut self, conns: &[Viewer]) {
        let mut r = f64::INFINITY;
        for c in conns {
            let p = c.conn.stats().path;
            let rtt = p.rtt.as_secs_f64().max(50e-6);
            r = r.min(p.cwnd as f64 / rtt);
        }
        if r.is_finite() {
            // 1 MB/s floor keeps sending alive on a collapsing path;
            // 1 GB/s ceiling = no-op pacing on LAN/loopback.
            self.rate = r.clamp(1e6, 1e9);
        }
    }

    fn refill(&mut self) {
        let now = std::time::Instant::now();
        self.tokens =
            (self.tokens + self.rate * now.duration_since(self.last).as_secs_f64()).min(self.cap);
        self.last = now;
    }

    /// `true` when `n` bytes fit the budget (spent immediately). A
    /// small deficit sleeps it off — spreading the burst is the point;
    /// a deficit deeper than ~4 ms drops the shard instead of delaying
    /// the whole frame.
    fn allow(&mut self, n: usize) -> bool {
        if self.tokens >= n as f64 {
            self.tokens -= n as f64;
            return true;
        }
        let deficit = n as f64 - self.tokens;
        let wait = deficit / self.rate;
        if wait <= 0.004 {
            std::thread::sleep(std::time::Duration::from_secs_f64(wait));
            self.tokens = 0.0;
            return true;
        }
        false
    }
}

/// One producer → all sessions. Paces at `--fps`; each tick pulls a frame
/// from the source (if any), encodes, and broadcasts shards. Dead
/// viewers are pruned each tick — including on a static desktop where
/// no datagrams flow.
fn stream_loop(
    cfg: &StreamCfg,
    viewers: &Viewers,
    idr_request: &Arc<std::sync::atomic::AtomicBool>,
    dims_out: &Arc<Mutex<Option<(u32, u32, u8)>>>,
    recent: &RecentShards,
    sharder: &mut pt_fec::Sharder,
    rt: &tokio::runtime::Handle,
) {
    use pt_capture::PatternSource;
    use pt_encoder::Input;

    let StreamCfg {
        source,
        display,
        fec_pct,
        fps,
        codec,
        drop_pct,
        bitrate,
    } = cfg.clone();
    // --bitrate is both the starting point and the ABR ceiling: a
    // quality cap means "never exceed", not "start there and climb".
    let bitrate_cap = bitrate.max(1_500_000);
    // Static source: resubmit the cached frame at this rate so the MFT
    // keeps emitting and a forced IDR still applies quickly.
    const KEEPALIVE: std::time::Duration = std::time::Duration::from_millis(250);
    let mut src = PatternSource::new(1280, 720);
    #[cfg(windows)]
    let mut dup = match source {
        VideoSource::Synthetic => None,
        VideoSource::Dxgi => {
            let r = match display {
                // Default: primary output on the hardware adapter.
                None => pt_capture::Duplicator::new(0),
                // Explicit: index into `list_outputs()` — resolves
                // adapter+output, so virtual-display monitors on
                // their own IddCx adapter work.
                Some(i) => pt_capture::list_outputs()
                    .get(i as usize)
                    .map(|o| (o.adapter_idx, o.output_idx))
                    .ok_or_else(|| {
                        pt_capture::CaptureError::Unsupported(format!("--display {i} out of range"))
                    })
                    .and_then(|(a, o)| pt_capture::Duplicator::new_at(a, o)),
            };
            match r {
                Ok(d) => Some(d),
                Err(e) => {
                    tracing::warn!(
                        "dxgi init: {e:#} — headless? install a virtual display \
                         driver, then pick it with --display N (--list-displays)"
                    );
                    return;
                }
            }
        }
    };
    // GPU pipeline for the DXGI path — `None` until the first frame
    // (needs dims) or permanently after an init failure falls the
    // source back to the CPU readback path.
    #[cfg(windows)]
    let mut gpu_pipe: Option<GpuPipe> = None;
    #[cfg(windows)]
    let mut gpu_ok = matches!(source, VideoSource::Dxgi);
    let mut enc: Option<Box<dyn pt_encoder::Encoder>> = None;
    let mut dims = (0u32, 0u32);
    let mut announce_dims = false;
    // 1.5 Mbps floor: below that 720p+ looks mushy anyway — rather
    // drop frames than encode unwatchable video.
    let mut abr = pt_session::AbrController::new(bitrate_cap, 1_500_000, bitrate_cap);
    // xorshift64 for --drop-pct shard dropping.
    let mut rng: u64 = 0x9E3779B97F4A7C15 ^ (wall_us() | 1);
    let mut last_abr = std::time::Instant::now();
    // Quinn (lost, congestion-event) counters per viewer — a kick needs
    // BOTH to grow: a cwnd cut alone is pacing noise, not congestion.
    let mut cong_prev: std::collections::HashMap<usize, (u64, u64)> =
        std::collections::HashMap::new();
    // Quinn path counters per viewer (stable_id → last snapshot) — the
    // host's own loss/congestion truth, merged with client reports.
    let mut path_prev: std::collections::HashMap<usize, (u64, u64, u64)> =
        std::collections::HashMap::new();
    // Zero-buffer pacing (Parsec-style): shard sends are token-bucket
    // limited to the slowest path's sustainable rate (cwnd/RTT ≈ BDP),
    // so a frame burst never outruns what quinn can transmit and the
    // send queue stays near-empty. On LAN the rate is effectively
    // unbounded — bursts pass through at line rate.
    let mut pacer = Pacer::new();
    let mut frame_idx = 0u64;
    let started = std::time::Instant::now();
    let mut last_cpu: Option<(u32, u32, Vec<u8>, u64)> = None;
    #[cfg(windows)]
    let mut last_gpu: Option<(
        u32,
        u32,
        windows::Win32::Graphics::Direct3D11::ID3D11Texture2D,
        u64,
    )> = None;
    // Capture stamps of accepted submits, in order — the encoder emits
    // AUs in submit order (no B-frames in low-latency mode), so each
    // drained AU takes the head of this queue as its `pts_us`.
    let mut cap_fifo: std::collections::VecDeque<u64> = std::collections::VecDeque::new();
    let mut last_submit = std::time::Instant::now();
    let (mut n_sub, mut n_def, mut n_au, mut n_dg) = (0u64, 0u64, 0u64, 0u64);
    let (mut n_pace, mut n_buf) = (0u64, 0u64);
    let mut stat_log = std::time::Instant::now();
    // While set, resubmit at full rate until a keyframe AU leaves the
    // encoder — a forced IDR sits in the MFT's lookahead until enough
    // inputs push it out.
    let mut idr_pending = false;
    // Set when an IDR was explicitly requested (join, RequestIdr): the
    // next keyframe's shards get doubled sends and skip the pacer —
    // first-frame latency hinges on that one frame landing intact,
    // and a big IDR burst is exactly what the token bucket strangles.
    let mut boost_idr = false;
    tracing::info!(?source, "stream producer started");

    loop {
        frame_idx += 1;
        let pts = started.elapsed();
        let want_idr = idr_request.swap(false, std::sync::atomic::Ordering::Relaxed);
        if want_idr {
            idr_pending = true;
            boost_idr = true;
        }
        let frame: Option<Submit> = match source {
            VideoSource::Synthetic => {
                let f = src.next_frame();
                let nv12 = pt_gpuconvert::cpu::bgra_to_nv12(&f.pixels, f.width, f.height);
                Some(Submit::Cpu(f.width, f.height, nv12, wall_us()))
            }
            #[cfg(windows)]
            VideoSource::Dxgi => {
                let dup = dup.as_mut().unwrap();
                match dup.next_frame(std::time::Duration::from_millis(33)) {
                    Ok(frame) => {
                        let (w, h) = frame.dimensions();
                        if gpu_ok && gpu_pipe.is_none() {
                            match GpuPipe::new(dup.device(), dup.context(), w, h) {
                                Ok(p) => {
                                    gpu_pipe = Some(p);
                                    tracing::info!("zero-copy GPU pipeline up");
                                }
                                Err(e) => {
                                    tracing::warn!("gpu convert init: {e:#} — CPU fallback");
                                    gpu_ok = false;
                                }
                            }
                        }
                        let pt_capture::FrameBody::Gpu(gf) = &frame.body else {
                            continue;
                        };
                        match gpu_pipe.as_mut() {
                            Some(p) => match p.run(&gf.texture) {
                                Ok(tex) => Some(Submit::Gpu(w, h, tex, wall_us())),
                                Err(e) => {
                                    tracing::warn!("gpu convert: {e:#}");
                                    gpu_pipe = None;
                                    gpu_ok = false;
                                    None
                                }
                            },
                            None => match dup.readback() {
                                Ok(cpu) if cpu.width % 2 == 0 && cpu.height % 2 == 0 => {
                                    let nv12 = pt_gpuconvert::cpu::bgra_to_nv12(
                                        &cpu.pixels,
                                        cpu.width,
                                        cpu.height,
                                    );
                                    Some(Submit::Cpu(w, h, nv12, wall_us()))
                                }
                                Ok(cpu) => {
                                    tracing::warn!(
                                        "odd display {}x{} unsupported yet",
                                        cpu.width,
                                        cpu.height
                                    );
                                    None
                                }
                                Err(e) => {
                                    tracing::warn!("readback: {e:#}");
                                    return;
                                }
                            },
                        }
                    }
                    Err(pt_capture::CaptureError::Retry) => None,
                    Err(e) => {
                        tracing::warn!("capture: {e:#}");
                        return;
                    }
                }
            }
            #[cfg(not(windows))]
            VideoSource::Dxgi => None,
        };
        // When the source produced nothing new, resubmit the cached
        // frame only at the keepalive rate — except while an IDR is
        // still in the encoder's queue, where full-rate inputs push it
        // through faster.
        let submit = match frame {
            Some(s) => {
                match &s {
                    Submit::Cpu(w, h, nv12, cap) => {
                        last_cpu = Some((*w, *h, nv12.clone(), *cap));
                        #[cfg(windows)]
                        {
                            last_gpu = None;
                        }
                    }
                    #[cfg(windows)]
                    Submit::Gpu(w, h, tex, cap) => {
                        last_gpu = Some((*w, *h, tex.clone(), *cap));
                        last_cpu = None;
                    }
                }
                Some(s)
            }
            None => {
                let due = idr_pending || last_submit.elapsed() >= KEEPALIVE;
                if !due {
                    None
                } else {
                    #[cfg(windows)]
                    if let Some((w, h, tex, cap)) = &last_gpu {
                        Some(Submit::Gpu(*w, *h, tex.clone(), *cap))
                    } else if let Some((w, h, nv12, cap)) = &last_cpu {
                        Some(Submit::Cpu(*w, *h, nv12.clone(), *cap))
                    } else {
                        if want_idr {
                            // Nothing captured yet — retry next tick.
                            idr_request.store(true, std::sync::atomic::Ordering::Relaxed);
                        }
                        None
                    }
                    #[cfg(not(windows))]
                    if let Some((w, h, nv12, cap)) = &last_cpu {
                        Some(Submit::Cpu(*w, *h, nv12.clone(), *cap))
                    } else {
                        if want_idr {
                            idr_request.store(true, std::sync::atomic::Ordering::Relaxed);
                        }
                        None
                    }
                }
            }
        };

        if let Some(s) = submit {
            let (w, h) = match &s {
                Submit::Cpu(w, h, ..) => (*w, *h),
                #[cfg(windows)]
                Submit::Gpu(w, h, ..) => (*w, *h),
            };
            #[cfg(windows)]
            let want_device = gpu_ok.then(|| dup.as_ref().unwrap().device().clone());
            #[cfg(not(windows))]
            let want_device: Option<()> = None;
            if dims != (w, h) || enc.is_none() {
                dims = (w, h);
                announce_dims = true;
                let enc_device = want_device.as_ref();
                let make = |dev: Option<&windows::Win32::Graphics::Direct3D11::ID3D11Device>| {
                    match codec {
                        1 => pt_encoder::h265(w, h, fps, bitrate_cap, dev),
                        _ => pt_encoder::h264(w, h, fps, bitrate_cap, dev),
                    }
                };
                enc = match make(enc_device) {
                    Ok(e) => {
                        *dims_out.lock().unwrap() = Some((w, h, codec));
                        tracing::info!(
                            w,
                            h,
                            codec,
                            hw = enc_device.is_some(),
                            "video stream started"
                        );
                        Some(e)
                    }
                    Err(e) if codec == 1 => {
                        tracing::warn!("hevc encoder: {e:#} — falling back to h264");
                        match pt_encoder::h264(w, h, fps, bitrate_cap, enc_device) {
                            Ok(e) => {
                                *dims_out.lock().unwrap() = Some((w, h, 0));
                                Some(e)
                            }
                            Err(e) => {
                                tracing::warn!("encoder init: {e:#}");
                                return;
                            }
                        }
                    }
                    Err(e) if enc_device.is_some() => {
                        tracing::warn!("hw encoder: {e:#} — software fallback");
                        gpu_ok = false;
                        gpu_pipe = None;
                        match pt_encoder::h264(w, h, fps, bitrate_cap, None) {
                            Ok(e) => {
                                *dims_out.lock().unwrap() = Some((w, h, 0));
                                Some(e)
                            }
                            Err(e) => {
                                tracing::warn!("encoder init: {e:#}");
                                return;
                            }
                        }
                    }
                    Err(e) => {
                        tracing::warn!("encoder init: {e:#}");
                        return;
                    }
                };
            }
            if announce_dims {
                // A fresh encoder: capture stamps queued for the old one
                // would be paired with the new one's AUs.
                cap_fifo.clear();
                announce_dims = false;
                if let Some((w, h, c)) = *dims_out.lock().unwrap() {
                    let v = viewers.clone();
                    let msg = session_start_msg(w, h, c, fps, true);
                    rt.spawn(async move { broadcast(&v, &msg).await });
                }
            }
            let enc = enc.as_mut().unwrap();
            if want_idr {
                enc.force_keyframe();
                tracing::info!("IDR forced on client request");
            }
            let cap = match &s {
                Submit::Cpu(.., cap) => *cap,
                #[cfg(windows)]
                Submit::Gpu(.., cap) => *cap,
            };
            let input = match s {
                Submit::Cpu(_, _, nv12, _) => Input::Nv12(nv12),
                #[cfg(windows)]
                Submit::Gpu(_, _, tex, _) => Input::Texture(tex),
            };
            match enc.submit(input, pts) {
                Ok(true) => {
                    n_sub += 1;
                    last_submit = std::time::Instant::now();
                    cap_fifo.push_back(cap);
                }
                // No input credit — the MFT is busy; the frame stays
                // cached (latest-wins) and retries next tick.
                Ok(false) => n_def += 1,
                Err(e) => {
                    tracing::warn!("encode submit: {e:#}");
                    return;
                }
            }
        }

        // Smallest datagram budget across viewers — a peer with a
        // narrower path gets smaller shards.
        let (conns, payload, worst) = {
            let v = viewers.lock().unwrap();
            let payload = v
                .iter()
                .filter_map(|c| c.conn.max_datagram_size())
                .min()
                .map(|m| m.saturating_sub(32))
                .unwrap_or(pt_fec::SHARD_PAYLOAD);
            // Worst viewer drives ABR: the shared stream must stay
            // playable for the weakest link.
            let mut worst: Option<pt_session::Report> = None;
            for c in v.iter() {
                let report = c.stats.lock().unwrap().or_else(|| {
                    // No ClientStats sender (Android): derive a report
                    // from QUIC path stats — otherwise a slow viewer
                    // looks healthy and the stream keeps overrunning it.
                    let p = c.conn.stats().path;
                    let mut prev = c.prev_path.lock().unwrap();
                    let ds = p.sent_packets.saturating_sub(prev.0);
                    let dl = p.lost_packets.saturating_sub(prev.1);
                    *prev = (p.sent_packets, p.lost_packets);
                    (ds > 0).then(|| pt_session::Report {
                        rtt_ms: p.rtt.as_secs_f32() * 1000.0,
                        loss_permille: ((dl * 1000) / ds.max(1)).min(1000) as u16,
                        decode_ms: 0.0,
                        bitrate_kbps: 0,
                        latency_ms: 0.0,
                    })
                });
                if let Some(r) = report {
                    let w = worst.get_or_insert(r);
                    w.rtt_ms = w.rtt_ms.max(r.rtt_ms);
                    w.loss_permille = w.loss_permille.max(r.loss_permille);
                    w.decode_ms = w.decode_ms.max(r.decode_ms);
                    w.latency_ms = w.latency_ms.max(r.latency_ms);
                }
            }
            (v.clone(), payload, worst)
        };
        pacer.tune(&conns);
        pacer.refill();
        // Congestion+loss → bitrate within one frame: quinn's
        // controller already cut the send window, so shrink the next
        // frame to match. A bare cwnd cut with NO packet loss is just
        // pacing oscillation — don't chase it or the bitrate ratchets
        // down forever on a clean link.
        {
            let mut congested = false;
            for c in conns.iter() {
                let (lost, _, cong) = c.conn.path_stats();
                let id = c.conn.stable_id();
                let (prev_lost, prev_cong) =
                    cong_prev.insert(id, (lost, cong)).unwrap_or((lost, cong));
                if cong > prev_cong && lost > prev_lost {
                    congested = true;
                }
            }
            cong_prev.retain(|id, _| conns.iter().any(|c| c.conn.stable_id() == *id));
            if congested
                && let Some(e) = enc.as_mut()
                && let Some(bps) = abr.kick_down(0.85)
            {
                e.set_bitrate(bps);
                tracing::info!(bitrate_mbps = bps as f64 / 1e6, "ABR congestion kick");
            }
        }
        // Retune at most once per second — stats reports arrive 1 Hz.
        if last_abr.elapsed() >= std::time::Duration::from_secs(1) {
            last_abr = std::time::Instant::now();
            let mut worst = worst;
            // Host-side truth: quinn path deltas over the last second.
            // The client only sees video shards — the congestion
            // controller sees every lost packet on the connection.
            let mut live_ids = Vec::with_capacity(conns.len());
            for c in conns.iter() {
                live_ids.push(c.conn.stable_id());
                let (lost, sent, cong) = c.conn.path_stats();
                let prev = path_prev
                    .insert(c.conn.stable_id(), (lost, sent, cong))
                    .unwrap_or((lost, sent, cong));
                let d_sent = sent.saturating_sub(prev.1);
                if d_sent == 0 {
                    continue;
                }
                let measured = ((lost.saturating_sub(prev.0) * 1000) / d_sent).min(999) as u16;
                // A cwnd cut WITH packet loss means real congestion —
                // amplify it slightly. A cwnd cut alone is pacing
                // oscillation; ignoring it keeps the bitrate stable.
                let cong_loss = if cong > prev.2 && measured > 0 { 20 } else { 0 };
                if measured > 0 || cong_loss > 0 {
                    let w = worst.get_or_insert_with(|| pt_session::Report {
                        rtt_ms: c.conn.rtt().as_secs_f32() * 1e3,
                        loss_permille: 0,
                        decode_ms: 0.0,
                        bitrate_kbps: 0,
                        latency_ms: 0.0,
                    });
                    w.loss_permille = w.loss_permille.max(measured).max(cong_loss);
                }
            }
            path_prev.retain(|id, _| live_ids.contains(id));
            if let (Some(w), Some(e)) = (worst, enc.as_mut())
                && let Some(bps) = abr.update(w)
            {
                e.set_bitrate(bps);
                tracing::info!(
                    bitrate_mbps = bps as f64 / 1e6,
                    loss_permille = w.loss_permille,
                    rtt_ms = w.rtt_ms,
                    latency_ms = w.latency_ms,
                    "ABR retune"
                );
            }
        }
        // Drain ready output every tick — the MFT can hold output after
        // submits from earlier frames (e.g. a forced IDR on a static
        // desktop). Near-zero budget: a 50 ms wait here would drag the
        // tick far below the target fps; queued events keep for next tick.
        if let Some(enc) = enc.as_mut() {
            loop {
                match enc.next_au_within(std::time::Duration::from_millis(1)) {
                    Ok(Some(au)) => {
                        n_au += 1;
                        if au.keyframe {
                            idr_pending = false;
                        }
                        // Shard `pts_us` carries the frame's wall-clock
                        // capture stamp — clients measure e2e latency
                        // against it. Monotonic, so decoder submit is
                        // still happy.
                        let au_pts = cap_fifo.pop_front().unwrap_or_else(wall_us);
                        // IDRs are rare and everything depends on them
                        // — give keyframes boosted parity so a burst
                        // that kills the refs can't also kill resync.
                        let fec = if au.keyframe {
                            fec_pct.max(50)
                        } else {
                            fec_pct
                        };
                        let shards =
                            sharder.fragment_fec(au_pts, au.keyframe, &au.data, payload, fec);
                        // Every shard goes into the NACK cache indexed
                        // by shard_idx — including ones simulated-loss
                        // skips below, since NACKs ask for exactly those.
                        let frame_seq = shards.first().map(|s| s.frame_seq).unwrap_or(0);
                        // Requested keyframes are precious: double-send
                        // every shard and bypass the pacer so one
                        // lossy burst can't stall the client's decoder
                        // for another request round-trip.
                        let boosted = au.keyframe && std::mem::take(&mut boost_idr);
                        let mut cache: Vec<bytes::Bytes> = vec![bytes::Bytes::new(); shards.len()];
                        for shard in shards {
                            let bytes: bytes::Bytes = shard.encode().into();
                            cache[shard.shard_idx as usize] = bytes.clone();
                            // --drop-pct: simulated WAN loss — skip
                            // sends so clients exercise FEC recovery,
                            // NACK resend, and IDR resync.
                            if drop_pct > 0.0 {
                                rng ^= rng << 13;
                                rng ^= rng >> 7;
                                rng ^= rng << 17;
                                if (rng % 1000) as f32 / 10.0 < drop_pct {
                                    continue;
                                }
                            }
                            if !boosted && !pacer.allow(bytes.len()) {
                                // Over the path's sustainable rate —
                                // drop now; the NACK cache can still
                                // serve it if the client asks.
                                n_pace += 1;
                                continue;
                            }
                            for c in &conns {
                                // Drop-new instead of letting a full
                                // send buffer evict committed (older,
                                // more valuable) queued shards.
                                let reps = if boosted { 2 } else { 1 };
                                for _ in 0..reps {
                                    if bytes.len() > c.conn.datagram_send_buffer_space() {
                                        n_buf += 1;
                                        break;
                                    }
                                    match c.conn.send_datagram(bytes.clone()) {
                                        Ok(()) => n_dg += 1,
                                        Err(e) => {
                                            tracing::warn!("send_datagram: {e:#}");
                                        }
                                    }
                                }
                            }
                        }
                        {
                            let mut m = recent.lock().unwrap();
                            m.insert(frame_seq, cache);
                            while m.len() > 240 {
                                if let Some(k) = m.keys().next().copied() {
                                    m.remove(&k);
                                } else {
                                    break;
                                }
                            }
                        }
                    }
                    Ok(None) => break,
                    Err(e) => {
                        tracing::warn!("encode: {e:#}");
                        return;
                    }
                }
            }
        }
        // Prune closed connections on the shared list itself — writing
        // back the stale `conns` snapshot would clobber a viewer that
        // joined mid-tick.
        viewers.lock().unwrap().retain(|c| !c.conn.is_closed());
        if stat_log.elapsed() >= std::time::Duration::from_secs(5) {
            tracing::debug!(n_sub, n_def, n_au, n_dg, n_pace, n_buf, "producer 5s");
            for c in &conns {
                let s = c.conn.stats();
                let p = s.path;
                tracing::debug!(
                    sent = p.sent_packets,
                    lost = p.lost_packets,
                    cwnd = p.cwnd,
                    rtt_us = p.rtt.as_micros() as u64,
                    dg_tx = s.frame_tx.datagram,
                    dg_rx = s.frame_rx.datagram,
                    "path stats"
                );
            }
            stat_log = std::time::Instant::now();
        }
        pace(started, frame_idx, fps);
    }
}

/// Resolve `--exclude-audio` — a raw PID or an image name matched
/// case-insensitively against processes holding an audio session.
fn resolve_exclude_pid(arg: Option<&str>) -> Option<u32> {
    #[cfg(not(windows))]
    {
        let _ = arg;
        None
    }
    #[cfg(windows)]
    {
        let arg = arg?;
        if let Ok(pid) = arg.parse::<u32>() {
            return Some(pid);
        }
        match pt_audio::capture::audio_apps() {
            Ok(apps) => match apps
                .iter()
                .find(|a| a.name.eq_ignore_ascii_case(arg))
            {
                Some(a) => Some(a.pid),
                None => {
                    tracing::warn!(
                        "--exclude-audio {arg:?}: no audio session found \
                         (is the app producing sound?)"
                    );
                    None
                }
            },
            Err(e) => {
                tracing::warn!("audio session enumeration failed: {e:#}");
                None
            }
        }
    }
}

/// WASAPI loopback → Opus 10 ms frames → AudioPacket datagrams to all
/// viewers. Runs on its own cadence alongside `stream_loop`.
fn audio_loop(viewers: &Viewers, exclude_pid: Option<u32>, seq: &mut u32) {
    #[cfg(not(windows))]
    {
        let _ = viewers;
        tracing::warn!("audio capture is only implemented on Windows");
        return;
    }
    #[cfg(windows)]
    {
        use pt_audio::{FRAME_PCM, OpusEncoder};
        use pt_protocol::datagram::AudioPacket;

        let cap = match exclude_pid {
            Some(pid) => {
                tracing::info!(pid, "audio capture excludes one app");
                pt_audio::capture::LoopbackCapture::new_excluding(pid)
            }
            None => pt_audio::capture::LoopbackCapture::new(),
        };
        let mut cap = match cap {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!("loopback capture: {e:#}");
                return;
            }
        };
        let mut enc = match OpusEncoder::new(128_000) {
            Ok(e) => e,
            Err(e) => {
                tracing::warn!("opus encoder: {e:#}");
                return;
            }
        };
        let mut remainder: Vec<f32> = Vec::with_capacity(FRAME_PCM * 2);
        let started = std::time::Instant::now();
        tracing::info!("audio producer started (48kHz stereo Opus 128k)");

        loop {
            let pcm = match cap.pump(std::time::Duration::from_millis(50)) {
                Ok(p) => p,
                Err(e) => {
                    tracing::warn!("audio pump: {e:#}");
                    return;
                }
            };
            remainder.extend_from_slice(&pcm);
            while remainder.len() >= FRAME_PCM {
                let frame: Vec<f32> = remainder.drain(..FRAME_PCM).collect();
                let data = match enc.encode(&frame) {
                    Ok(d) => d,
                    Err(e) => {
                        tracing::warn!("opus encode: {e:#}");
                        return;
                    }
                };
                let pkt = AudioPacket {
                    seq: *seq,
                    pts_us: started.elapsed().as_micros() as u64,
                    data,
                };
                *seq = seq.wrapping_add(1);
                let bytes = pkt.encode();
                let mut v = viewers.lock().unwrap();
                v.retain(|c| !c.conn.is_closed());
                for c in v.iter().filter(|c| c.audio) {
                    let _ = c.conn.send_datagram(bytes.clone().into());
                }
            }
        }
    }
}

fn pace(started: std::time::Instant, frame_idx: u64, fps: u32) {
    let next = started + std::time::Duration::from_secs_f64(frame_idx as f64 / fps as f64);
    if let Some(d) = next.checked_duration_since(std::time::Instant::now()) {
        std::thread::sleep(d);
    }
}

#[cfg(test)]
mod tests {
    use super::{PIN_FREE_ATTEMPTS, PIN_GLOBAL_FREE_ATTEMPTS, Pacer, PinLimiter};
    use std::net::IpAddr;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn pin_lockout_is_per_address() {
        let mut l = PinLimiter::default();
        let attacker = ip("203.0.113.9");
        let friend = ip("198.51.100.4");
        for _ in 0..PIN_FREE_ATTEMPTS {
            assert!(l.check(attacker).is_ok());
            l.failed(attacker);
        }
        assert!(l.check(attacker).is_err(), "attacker is locked out");
        assert!(l.check(friend).is_ok(), "a different address is unaffected");
    }

    #[test]
    fn pin_lockout_groups_ipv6_by_64() {
        let mut l = PinLimiter::default();
        for i in 0..PIN_FREE_ATTEMPTS {
            l.failed(ip(&format!("2001:db8:1:2::{:x}", i + 1)));
        }
        assert!(l.check(ip("2001:db8:1:2:ffff::1")).is_err());
        assert!(l.check(ip("2001:db8:1:3::1")).is_ok());
    }

    #[test]
    fn pin_global_cap_stops_address_rotation() {
        let mut l = PinLimiter::default();
        for i in 0..PIN_GLOBAL_FREE_ATTEMPTS {
            l.failed(ip(&format!("10.0.{}.{}", i / 200, i % 200 + 1)));
        }
        assert!(l.check(ip("172.16.0.1")).is_err(), "everyone is locked");
    }

    #[test]
    fn pin_success_clears_the_counters() {
        let mut l = PinLimiter::default();
        let a = ip("192.0.2.1");
        for _ in 0..PIN_FREE_ATTEMPTS {
            l.failed(a);
        }
        assert!(l.check(a).is_err());
        l.succeeded(a);
        assert!(l.check(a).is_ok());
    }

    #[test]
    fn pacer_passes_within_budget() {
        let mut p = Pacer::new();
        p.rate = 100e6;
        p.tokens = 10_000.0;
        assert!(p.allow(5_000));
        assert!(p.allow(5_000));
        // Budget exhausted: deficit (1000B at 100MB/s = 10µs) sleeps instead.
        assert!(p.allow(1_000));
        assert_eq!(p.tokens, 0.0);
    }

    #[test]
    fn pacer_drops_deep_deficit() {
        let mut p = Pacer::new();
        p.rate = 1_000.0; // 1 KB/s — a 4 KB shard needs 4 s: drop.
        p.tokens = 0.0;
        assert!(!p.allow(4_000));
    }

    #[test]
    fn pacer_refill_is_rate_proportional() {
        let mut p = Pacer::new();
        p.rate = 1e6;
        p.tokens = 0.0;
        p.last = std::time::Instant::now() - std::time::Duration::from_millis(10);
        p.refill();
        // 10 ms at 1 MB/s ≈ 10 KB — allow ~10% timing slack.
        assert!(p.tokens > 9_000.0 && p.tokens <= p.cap);
    }
}
