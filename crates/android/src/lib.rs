//! Android client core: QUIC session + FEC reassembly behind a small
//! JNI surface. Video AUs (Annex-B) and Opus audio frames are handed to
//! the Kotlin layer, which decodes with MediaCodec and renders on a
//! Surface. Input events flow back on the session's input stream.
//!
//! Java class: `dev.playtogether.PtNative`.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use anyhow::{Context as _, Result};
use jni::JNIEnv;
use jni::objects::{JByteArray, JClass, JString};
use jni::sys::{jboolean, jint, jlong, jstring};
use pt_fec::Reassembler;
use pt_protocol::datagram::Datagram;
use pt_protocol::input::{InputEvent, MousePos};
use pt_protocol::{Msg, SESSION_ALPN};
use pt_transport::Connection;

/// Public rendezvous used when the user enters a bare `pt-` code.
/// Hardcoded — shipped clients can't be repointed at another server.
const DEFAULT_SIGNALING: &str = "signal.id-chess.my.id:9776";

async fn resolve(s: &str) -> Result<std::net::SocketAddr> {
    tokio::net::lookup_host(s)
        .await
        .with_context(|| format!("resolve {s}"))?
        .next()
        .with_context(|| format!("no addresses for {s}"))
}

fn runtime() -> &'static tokio::runtime::Runtime {
    static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("tokio runtime")
    })
}

/// Bounded drop-oldest queue with blocking-pop for JNI threads.
struct OutQ {
    inner: Mutex<VecDeque<Vec<u8>>>,
    cv: Condvar,
    cap: usize,
}

impl OutQ {
    fn new(cap: usize) -> Self {
        Self {
            inner: Mutex::new(VecDeque::new()),
            cv: Condvar::new(),
            cap,
        }
    }

    /// `true` when an item was evicted to make room.
    fn push(&self, v: Vec<u8>) -> bool {
        let mut q = self.inner.lock().unwrap();
        let evicted = q.len() >= self.cap;
        if evicted {
            q.pop_front();
        }
        q.push_back(v);
        self.cv.notify_one();
        evicted
    }

    fn pop(&self, ms: u64) -> Option<Vec<u8>> {
        let q = self.inner.lock().unwrap();
        let (mut guard, _) = self
            .cv
            .wait_timeout_while(q, std::time::Duration::from_millis(ms), |q| q.is_empty())
            .ok()?;
        guard.pop_front()
    }
}

#[derive(Default)]
struct Stats {
    aus: u64,
    shards: u64,
    audio: u64,
    /// JSON from the host's `SessionStart` once it arrives.
    info: Option<String>,
    /// `SessionStart::codec` (0=h264, 1=hevc); -1 until it arrives.
    codec: i64,
    /// `InputGrants` bitmask (bit0 = mouse, bit1 = kbd, bit2 = pad). Defaults to all —
    /// older hosts never send the message.
    grants: i64,
    /// Smoothed RTT from the QUIC connection, refreshed by the drive loop.
    rtt_ms: i64,
    /// AUs delivered over the last ~1s window (user-facing FPS).
    fps: i64,
    aus_mark: u64,
    mark_at: Option<std::time::Instant>,
    /// AUs that completed shard reassembly (before the saw_idr gate).
    au_done: u64,
    /// NACK control messages sent.
    nacks: u64,
    /// RequestIdr control messages sent.
    idrs: u64,
    /// Resync flag snapshot for the stats line.
    resyncing: bool,
}

impl Stats {
    fn new() -> Self {
        Self {
            codec: -1,
            grants: 0x7,
            ..Default::default()
        }
    }
}

/// One live session.
struct PtSession {
    video: Arc<OutQ>,
    audio: Arc<OutQ>,
    input_tx: SyncSender<Vec<u8>>,
    control: pt_transport::SharedControl,
    stats: Arc<Mutex<Stats>>,
    close: Arc<AtomicBool>,
    /// Flipped when the connection died (control read or datagram pump
    /// exited) — the UI polls this to tear the session down instead of
    /// staring at a frozen last frame.
    dead: Arc<AtomicBool>,
    /// Host→client clipboard text awaiting Java pickup (take-once slot).
    clip_in: Arc<Mutex<Option<String>>>,
}

static SESSIONS: OnceLock<Mutex<HashMap<jlong, PtSession>>> = OnceLock::new();
static NEXT_ID: AtomicU64 = AtomicU64::new(1);
static LAST_ERR: OnceLock<Mutex<String>> = OnceLock::new();

fn last_err() -> &'static Mutex<String> {
    LAST_ERR.get_or_init(|| Mutex::new(String::new()))
}

fn sessions() -> &'static Mutex<HashMap<jlong, PtSession>> {
    SESSIONS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn identity() -> &'static pt_security::Identity {
    static ID: OnceLock<pt_security::Identity> = OnceLock::new();
    ID.get_or_init(|| {
        let dir = std::env::var("PT_IDENTITY_DIR").unwrap_or_else(|_| "/data/local/tmp/pt".into());
        pt_security::Identity::load_or_create(std::path::Path::new(&dir), "android")
            .expect("identity")
    })
}

fn jstr(env: &mut JNIEnv, s: &JString) -> String {
    env.get_string(s).map(|v| v.into()).unwrap_or_default()
}

/// `long connect(String identityDir, String hostAddr, String pin)` —
/// `hostAddr` is either `ip:port` for a direct QUIC session or
/// `host_id@signaling_ip:port` to reach the host through the rendezvous
/// (NAT punch, relay fallback); `pin` pairs when the host asks for it.
/// Returns a session handle, 0 on failure.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_playtogether_PtNative_nativeConnect(
    mut env: JNIEnv,
    _c: JClass,
    dir: JString,
    addr: JString,
    pin: JString,
    name: JString,
) -> jlong {
    let dir_s = jstr(&mut env, &dir);
    let addr_s = jstr(&mut env, &addr).trim().to_string();
    let pin_s = jstr(&mut env, &pin);
    // Roster display name; bounded so it can't bloat every broadcast.
    let name_s: String = jstr(&mut env, &name).chars().take(32).collect();
    let name_s = if name_s.trim().is_empty() {
        "android".to_string()
    } else {
        name_s
    };
    // Where trusted-host pins live: next to the identity.
    let pin_dir = std::path::PathBuf::from(if dir_s.is_empty() {
        std::env::var("PT_IDENTITY_DIR").unwrap_or_else(|_| "/data/local/tmp/pt".into())
    } else {
        dir_s.clone()
    });
    if !dir_s.is_empty() {
        unsafe { std::env::set_var("PT_IDENTITY_DIR", dir_s) };
    }
    let (input_tx, input_rx) = sync_channel::<Vec<u8>>(256);
    let result = runtime().block_on(async {
        tokio::time::timeout(std::time::Duration::from_secs(25), async {
            let id = identity();
            let (ep, raw) = pt_transport::endpoint::endpoint_with_raw(
                "0.0.0.0:0".parse()?,
                id,
                false,
                &[SESSION_ALPN],
            )?;
            // Entries containing ':' are direct `host:port` dials;
            // anything else is a share code that rendezvouses only
            // through the built-in server. Old `pt-…@…`/dashed codes
            // are trimmed back to the bare 8-char id.
            let (conn, pin_key) = if addr_s.contains(':') {
                let remote = resolve(&addr_s).await?;
                (
                    Connection::new(ep.connect(remote, "play-together")?.await?),
                    format!("direct@{remote}"),
                )
            } else {
                let norm = addr_s.to_lowercase();
                let host_id: String = norm
                    .trim_start_matches("pt-")
                    .split('@')
                    .next()
                    .unwrap_or_default()
                    .chars()
                    .filter(|c| c.is_ascii_alphanumeric())
                    .collect();
                let srv = resolve(DEFAULT_SIGNALING).await?;
                let (qc, path) =
                    pt_signaling::client_connect(&ep, &raw, srv, id, &host_id, false)
                        .await?;
                tracing::info!(?path, "reached host via rendezvous");
                // `client_connect` already checked the certificate hashes
                // to this code.
                (Connection::new(qc), host_id)
            };
            // The certificate must stay the one this key was first seen
            // with (a 40-bit code alone can be ground by an impersonator).
            let host_fp = conn
                .peer_fingerprint()
                .context("host presented no certificate")?;
            pt_security::known_hosts::check_or_pin(&pin_dir, &pin_key, &host_fp)?;
            let control = conn.open_control().await?;
            let session = pt_session::ClientSession::new(Arc::new(control));
            let ack = session
                .hello(&pt_security::hex(&id.fingerprint), &name_s, true)
                .await?;
            if ack.need_pin {
                anyhow::ensure!(!pin_s.is_empty(), "host requires pairing PIN");
                let transcript = pt_pairing::Transcript {
                    client_fp: id.fingerprint,
                    host_fp: conn
                        .peer_fingerprint()
                        .context("host presented no certificate")?,
                    exporter: conn.exporter()?,
                };
                session.pair(&pin_s, &transcript).await?;
            }
            anyhow::Ok((conn, session))
        })
        .await
        .map_err(|_| anyhow::anyhow!("connect timed out"))?
    });
    let (conn, session) = match result {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!("connect: {e:#}");
            *last_err().lock().unwrap() = format!("{e:#}");
            return 0;
        }
    };
    last_err().lock().unwrap().clear();
    let control = session.control();

    let sess = PtSession {
        video: Arc::new(OutQ::new(180)),
        audio: Arc::new(OutQ::new(200)),
        input_tx,
        control,
        stats: Arc::new(Mutex::new(Stats::new())),
        close: Arc::new(AtomicBool::new(false)),
        dead: Arc::new(AtomicBool::new(false)),
        clip_in: Arc::new(Mutex::new(None)),
    };
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed) as jlong;

    // Clone shareable parts for the drive + control-reader tasks.
    let video = sess.video.clone();
    let audio = sess.audio.clone();
    let stats = sess.stats.clone();
    let close = sess.close.clone();
    let ctrl = sess.control.clone();
    let clip_in = sess.clip_in.clone();
    let dead = sess.dead.clone();
    sessions().lock().unwrap().insert(id, sess);

    // Input pump thread.
    {
        let rt = runtime().handle().clone();
        let input = conn.clone();
        std::thread::spawn(move || {
            let sender = rt.block_on(input.open_input());
            let Ok(sender) = sender else { return };
            while let Ok(payload) = input_rx.recv() {
                if rt.block_on(sender.send(&payload)).is_err() {
                    break;
                }
            }
        });
    }

    // Control reader → SessionStart info.
    {
        let stats = stats.clone();
        let close = close.clone();
        let dead = dead.clone();
        runtime().spawn(async move {
            while !close.load(Ordering::Relaxed) {
                match ctrl.recv().await {
                    Ok(Some(frame)) => match Msg::decode(&frame) {
                        Ok(Msg::SessionStart {
                            width,
                            height,
                            refresh_milli_hz,
                            audio,
                            codec,
                            ..
                        }) => {
                            let mut st = stats.lock().unwrap();
                            st.codec = codec as i64;
                            st.info = Some(format!(
                                "{{\"w\":{width},\"h\":{height},\"refresh_hz\":{},\"audio\":{audio},\"codec\":{codec}}}",
                                refresh_milli_hz as f64 / 1000.0
                            ));
                        }
                        Ok(Msg::InputGrants { mouse, kbd, pad }) => {
                            stats.lock().unwrap().grants = (mouse as i64)
                                | ((kbd as i64) << 1)
                                | ((pad as i64) << 2);
                        }
                        // Shared clipboard: park host text for the Java
                        // poller (take-once slot — latest wins).
                        Ok(Msg::Clipboard { text }) if text.len() <= 1 << 20 => {
                            *clip_in.lock().unwrap() = Some(text);
                        }
                        _ => {}
                    },
                    _ => break,
                }
            }
            dead.store(true, Ordering::Relaxed);
        });
    }

    runtime().spawn(async move {
        let mut reass = Reassembler::new();
        // Reorder buffer + NACK: hold ~2 RTT for retransmitted shards,
        // then declare the gap dead and resync via IDR.
        let mut reorder = pt_fec::Reorder::new();
        // Hold covers ~2 NACK rounds: first resend may itself be lost.
        let reorder_hold = {
            let ms = (conn.rtt().as_secs_f64() * 2000.0 + 80.0).clamp(30.0, 250.0);
            std::time::Duration::from_millis(ms as u64)
        };
        // NACK only shards older than ~1.5 RTT.
        let nack_grace = {
            let ms = (conn.rtt().as_secs_f64() * 1500.0 + 4.0).clamp(4.0, 60.0);
            std::time::Duration::from_millis(ms as u64)
        };
        let mut emit_queue: std::collections::VecDeque<pt_fec::AssembledAu> =
            std::collections::VecDeque::new();
        let mut max_completed = 0u32;
        let mut dead_below = 0u32;
        let mut nack_times: std::collections::HashMap<u32, std::time::Instant> =
            std::collections::HashMap::new();
        let mut saw_idr = false;
        // Ask for a keyframe immediately — mid-GOP joins otherwise wait
        // for the host's next natural IDR (tens of seconds on a static
        // desktop where DXGI produces frames only on change).
        let mut need_idr = true;
        // Resync state: a gap in completed AUs means a reference frame
        // is gone for good — hold P-frames until an IDR lands.
        let mut resync = false;
        let mut last_idr = std::time::Instant::now() - std::time::Duration::from_millis(500);
        // Dedicated drain task: quinn silently drops stale datagrams
        // when its incoming buffer fills — pulling into a channel
        // keeps the buffer empty so shards can't vanish mid-flight.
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
        while !close.load(Ordering::Relaxed) {
            if need_idr {
                need_idr = false;
                // Rate-limit: one outstanding request is enough since
                // the control stream is reliable.
                if last_idr.elapsed() >= std::time::Duration::from_millis(500) {
                    last_idr = std::time::Instant::now();
                    stats.lock().unwrap().idrs += 1;
                    let _ = ctrl_send_idr(&session).await;
                }
            }
            // Expire the reorder hold and NACK left-behind frames.
            let emit = reorder.tick(reorder_hold);
            if emit.gap > 0 {
                // Pin the cutoff at the FIRST gap only — advancing it
                // while resyncing would destroy the awaited keyframe's
                // partial reassembly and deadlock the resync.
                if !resync {
                    dead_below =
                        emit.aus.first().map(|a| a.frame_seq).unwrap_or(dead_below);
                }
                resync = true;
                reass.drop_below(dead_below);
            }
            emit_queue.extend(emit.aus);
            {
                for (seq, missing) in reass.missing_before(max_completed, nack_grace) {
                    if seq < dead_below || missing.is_empty() {
                        continue;
                    }
                    if nack_times
                        .get(&seq)
                        .is_none_or(|t| t.elapsed() >= std::time::Duration::from_millis(60))
                    {
                        let _ = session
                            .control()
                            .send(
                                &Msg::Nack {
                                    frame_seq: seq,
                                    shards: missing,
                                }
                                .encode(),
                            )
                            .await;
                        nack_times.insert(seq, std::time::Instant::now());
                        stats.lock().unwrap().nacks += 1;
                    }
                }
            }
            // Take the next datagram plus the whole queued burst —
            // shards waiting in the channel look like losses to the
            // NACK scan.
            let dg =
                tokio::time::timeout(std::time::Duration::from_millis(500), dg_rx.recv()).await;
            let mut backlog = std::collections::VecDeque::new();
            if let Ok(Some(buf)) = dg {
                backlog.push_back(buf);
            }
            while let Ok(b) = dg_rx.try_recv() {
                backlog.push_back(b);
            }
            for buf in backlog {
                match Datagram::decode(&buf) {
                    Ok(Datagram::Video(shard)) => {
                        stats.lock().unwrap().shards += 1;
                        if let Some(au) = reass.push(shard) {
                            stats.lock().unwrap().au_done += 1;
                            max_completed = max_completed.max(au.frame_seq);
                            let done_seq = au.frame_seq;
                            let emit = reorder.push(au, reorder_hold);
                            if emit.gap > 0 {
                                if !resync {
                                    dead_below =
                                        emit.aus.first().map(|a| a.frame_seq).unwrap_or(dead_below);
                                }
                                resync = true;
                                reass.drop_below(dead_below);
                            }
                            emit_queue.extend(emit.aus);
                            {
                                for (seq, missing) in reass.missing_before(done_seq, nack_grace) {
                                    if seq < dead_below || missing.is_empty() {
                                        continue;
                                    }
                                    if nack_times.get(&seq).is_none_or(|t| {
                                        t.elapsed() >= std::time::Duration::from_millis(60)
                                    }) {
                                        let _ = session
                                            .control()
                                            .send(
                                                &Msg::Nack {
                                                    frame_seq: seq,
                                                    shards: missing,
                                                }
                                                .encode(),
                                            )
                                            .await;
                                        nack_times.insert(seq, std::time::Instant::now());
                                        stats.lock().unwrap().nacks += 1;
                                    }
                                }
                            }
                        }
                    }
                    Ok(Datagram::Audio(pkt)) => {
                        if !audio.push(pkt.data) {
                            stats.lock().unwrap().audio += 1;
                        }
                    }
                    _ => {}
                }
            }
            if conn.is_closed() {
                dead.store(true, Ordering::Relaxed);
                return;
            }
            // Drain AUs released in sequence order — from shard pushes
            // or the reorder tick above.
            while let Some(au) = emit_queue.pop_front() {
                if !saw_idr {
                    if !au.keyframe {
                        // Startup IDR may have been lost too —
                        // keep asking (rate-limited at send site).
                        need_idr = true;
                        continue;
                    }
                    saw_idr = true;
                    dead_below = au.frame_seq;
                    reass.drop_below(au.frame_seq);
                }
                if resync {
                    if au.keyframe {
                        resync = false;
                        dead_below = au.frame_seq;
                        reass.drop_below(au.frame_seq);
                    } else {
                        need_idr = true;
                        continue;
                    }
                }
                if video.push(au.data) {
                    // Queue overflow dropped an AU the decoder will
                    // never see — that's another reference hole.
                    need_idr = true;
                    resync = true;
                }
                {
                    let mut st = stats.lock().unwrap();
                    st.aus += 1;
                    st.rtt_ms = conn.rtt().as_millis() as i64;
                    st.resyncing = resync;
                }
            }
        }
    });
    id
}

async fn ctrl_send_idr(session: &pt_session::ClientSession) -> Result<()> {
    session.control().send(&Msg::RequestIdr.encode()).await
}

fn out_bytes(q: &OutQ, ms: i32) -> Option<Vec<u8>> {
    q.pop(ms.max(0) as u64)
}

/// `byte[] nextAu(long h, int timeoutMs)` — next reassembled Annex-B
/// AU, or null on timeout/close.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_playtogether_PtNative_nativeNextAu<'local>(
    env: JNIEnv<'local>,
    _c: JClass<'local>,
    h: jlong,
    timeout_ms: jint,
) -> JByteArray<'local> {
    // Clone the queue handle and RELEASE the registry lock before
    // waiting: `pop` blocks for up to `timeout_ms`, and holding the global
    // lock meanwhile stalled every other JNI call (input, stats, the
    // other media thread) behind this wait.
    let queue = sessions()
        .lock()
        .ok()
        .and_then(|m| m.get(&h).map(|s| s.video.clone()));
    let v = queue.and_then(|q| out_bytes(&q, timeout_ms));
    match v {
        Some(b) => env.byte_array_from_slice(&b).unwrap_or_default(),
        None => JByteArray::default(),
    }
}

/// `byte[] nextAudio(long h, int timeoutMs)` — next Opus packet or null.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_playtogether_PtNative_nativeNextAudio<'local>(
    env: JNIEnv<'local>,
    _c: JClass<'local>,
    h: jlong,
    timeout_ms: jint,
) -> JByteArray<'local> {
    // Clone the queue handle and RELEASE the registry lock before
    // waiting: `pop` blocks for up to `timeout_ms`, and holding the global
    // lock meanwhile stalled every other JNI call (input, stats, the
    // other media thread) behind this wait.
    let queue = sessions()
        .lock()
        .ok()
        .and_then(|m| m.get(&h).map(|s| s.audio.clone()));
    let v = queue.and_then(|q| out_bytes(&q, timeout_ms));
    match v {
        Some(b) => env.byte_array_from_slice(&b).unwrap_or_default(),
        None => JByteArray::default(),
    }
}

/// `String stats(long h)` — counters + session info as a short string.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_playtogether_PtNative_nativeStats(
    env: JNIEnv,
    _c: JClass,
    h: jlong,
) -> jstring {
    let s = sessions()
        .lock()
        .ok()
        .and_then(|m| {
            m.get(&h).map(|s| {
                let st = s.stats.lock().unwrap();
                format!(
                    "aus={} shards={} audio={} audone={} nack={} idr={} rs={}{}",
                    st.aus,
                    st.shards,
                    st.audio,
                    st.au_done,
                    st.nacks,
                    st.idrs,
                    st.resyncing as i32,
                    st.info
                        .as_deref()
                        .map(|i| format!(" {i}"))
                        .unwrap_or_default()
                )
            })
        })
        .unwrap_or_else(|| "closed".into());
    env.new_string(s).map(|o| o.into_raw()).unwrap_or_default()
}

/// `String perf(long h)` — `"<fps> <rtt_ms>"`, the only numbers the UI
/// shows; `stats()` stays for logcat debugging.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_playtogether_PtNative_nativePerf(
    env: JNIEnv,
    _c: JClass,
    h: jlong,
) -> jstring {
    let s = sessions()
        .lock()
        .ok()
        .and_then(|m| {
            m.get(&h).map(|s| {
                let mut st = s.stats.lock().unwrap();
                let now = std::time::Instant::now();
                if let Some(at) = st.mark_at {
                    let dt = now.duration_since(at).as_secs_f64();
                    if dt >= 0.8 {
                        st.fps = ((st.aus - st.aus_mark) as f64 / dt).round() as i64;
                        st.aus_mark = st.aus;
                        st.mark_at = Some(now);
                    }
                } else {
                    st.aus_mark = st.aus;
                    st.mark_at = Some(now);
                }
                format!("{} {}", st.fps, st.rtt_ms)
            })
        })
        .unwrap_or_else(|| "0 0".into());
    env.new_string(s).map(|o| o.into_raw()).unwrap_or_default()
}

/// `int codec(long h)` — `SessionStart::codec` (0=h264, 1=hevc), or -1
/// until the host announces it. Java waits on this before picking the
/// MediaCodec mime.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_playtogether_PtNative_nativeCodec(
    _env: JNIEnv,
    _c: JClass,
    h: jlong,
) -> jint {
    sessions()
        .lock()
        .ok()
        .and_then(|m| m.get(&h).map(|s| s.stats.lock().unwrap().codec as jint))
        .unwrap_or(-1)
}

/// `int grants(long h)` — `InputGrants` bitmask: bit0 = mouse,
/// bit1 = keyboard, bit2 = gamepad. Defaults to 0x7 until the
/// host's message arrives.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_playtogether_PtNative_nativeGrants(
    _env: JNIEnv,
    _c: JClass,
    h: jlong,
) -> jint {
    sessions()
        .lock()
        .ok()
        .and_then(|m| m.get(&h).map(|s| s.stats.lock().unwrap().grants as jint))
        .unwrap_or(0x7)
}

/// `boolean alive(long h)` — session exists and its connection hasn't
/// died. The UI polls this; `false` means tear down (peer vanished).
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_playtogether_PtNative_nativeAlive(
    _e: JNIEnv,
    _c: JClass,
    h: jlong,
) -> jboolean {
    let alive = sessions()
        .lock()
        .ok()
        .and_then(|m| {
            m.get(&h)
                .map(|s| !s.dead.load(Ordering::Relaxed) && !s.close.load(Ordering::Relaxed))
        })
        .unwrap_or(false);
    alive as jboolean
}

/// `String lastError()` — the last connect failure, "" when none.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_playtogether_PtNative_nativeLastError(
    env: JNIEnv,
    _c: JClass,
) -> jstring {
    let s = last_err().lock().map(|e| e.clone()).unwrap_or_default();
    env.new_string(s).map(|o| o.into_raw()).unwrap_or_default()
}

fn send_input(h: jlong, ev: InputEvent) {
    if let Ok(m) = sessions().lock()
        && let Some(s) = m.get(&h)
    {
        let _ = s.input_tx.try_send(ev.encode());
    }
}

/// `void key(long h, int scancode, boolean down)` — PS/2 set-1 scancode.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_playtogether_PtNative_nativeKey(
    _e: JNIEnv,
    _c: JClass,
    h: jlong,
    scancode: jint,
    down: jboolean,
) {
    send_input(
        h,
        InputEvent::Key {
            scancode: scancode as u32,
            down: down != 0,
        },
    );
}

/// `void mouseRel(long h, int dx, int dy)` — relative cursor delta
/// (touchpad-style input; screen pixels before host scaling).
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_playtogether_PtNative_nativeMouseRel(
    _e: JNIEnv,
    _c: JClass,
    h: jlong,
    dx: jint,
    dy: jint,
) {
    send_input(
        h,
        InputEvent::MouseMove(MousePos::Rel {
            dx: dx as i32,
            dy: dy as i32,
        }),
    );
}

/// `void mouseAbs(long h, int x, int y)` — normalized 0..65535.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_playtogether_PtNative_nativeMouseAbs(
    _e: JNIEnv,
    _c: JClass,
    h: jlong,
    x: jint,
    y: jint,
) {
    send_input(
        h,
        InputEvent::MouseMove(MousePos::Abs {
            x: x.clamp(0, 65535) as u16,
            y: y.clamp(0, 65535) as u16,
        }),
    );
}

/// `void wheel(long h, int dx, int dy)` — scroll-wheel notches in the
/// usual ±120-per-notch units (positive dy = scroll up).
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_playtogether_PtNative_nativeWheel(
    _e: JNIEnv,
    _c: JClass,
    h: jlong,
    dx: jint,
    dy: jint,
) {
    send_input(h, InputEvent::MouseWheel {
        dx: dx as i32,
        dy: dy as i32,
    });
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_playtogether_PtNative_nativeMouseButton(
    _e: JNIEnv,
    _c: JClass,
    h: jlong,
    button: jint,
    down: jboolean,
) {
    send_input(
        h,
        InputEvent::MouseButton {
            button: button as u8,
            down: down != 0,
        },
    );
}

/// `void gamepad(long h, buttons, lt, rt, lx, ly, rx, ry)` — XInput-style
/// state: 16-bit button mask, 0..255 triggers, -32768..32767 sticks.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_playtogether_PtNative_nativeGamepad(
    _e: JNIEnv,
    _c: JClass,
    h: jlong,
    buttons: jint,
    lt: jint,
    rt: jint,
    lx: jint,
    ly: jint,
    rx: jint,
    ry: jint,
) {
    send_input(
        h,
        InputEvent::Gamepad {
            pad: 0,
            buttons: buttons as u16,
            left_trigger: lt as u8,
            right_trigger: rt as u8,
            lx: lx as i16,
            ly: ly as i16,
            rx: rx as i16,
            ry: ry as i16,
        },
    );
}

/// `void text(long h, String s)` — Unicode text input (soft keyboard);
/// the host replays it as KEYEVENTF_UNICODE, so layouts don't matter.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_playtogether_PtNative_nativeText(
    mut env: JNIEnv,
    _c: JClass,
    h: jlong,
    s: JString,
) {
    let Ok(text) = env.get_string(&s).map(String::from) else {
        return;
    };
    if text.is_empty() {
        return;
    }
    send_input(h, InputEvent::Text(text));
}

/// `String clipboard(long h)` — take the next host→client clipboard
/// text (null when none). Take-once: each clip is delivered once.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_playtogether_PtNative_nativeClipboard(
    env: JNIEnv,
    _c: JClass,
    h: jlong,
) -> jstring {
    let t = sessions()
        .lock()
        .ok()
        .and_then(|m| m.get(&h).map(|s| s.clip_in.lock().unwrap().take()))
        .flatten();
    match t {
        Some(t) => env.new_string(t).map(|o| o.into_raw()).unwrap_or_default(),
        None => JString::default().into_raw(),
    }
}

/// `void sendClipboard(long h, String text)` — client→host clipboard
/// push (the host applies it and relays to the other viewers).
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_playtogether_PtNative_nativeSendClipboard(
    mut env: JNIEnv,
    _c: JClass,
    h: jlong,
    s: JString,
) {
    let Ok(text) = env.get_string(&s).map(String::from) else {
        return;
    };
    if text.is_empty() || text.len() > 1 << 20 {
        return;
    }
    let ctrl = sessions()
        .lock()
        .ok()
        .and_then(|m| m.get(&h).map(|s| s.control.clone()));
    if let Some(ctrl) = ctrl {
        runtime().spawn(async move {
            let _ = ctrl.send(&Msg::Clipboard { text }.encode()).await;
        });
    }
}

/// `void requestIdr(long h)` — asks the host for a keyframe.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_playtogether_PtNative_nativeRequestIdr(
    _e: JNIEnv,
    _c: JClass,
    h: jlong,
) {
    let ctrl = sessions()
        .lock()
        .ok()
        .and_then(|m| m.get(&h).map(|s| s.control.clone()));
    if let Some(ctrl) = ctrl {
        runtime().spawn(async move {
            let _ = ctrl.send(&Msg::RequestIdr.encode()).await;
        });
    }
}

/// `void close(long h)` — end and drop the session handle.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_playtogether_PtNative_nativeClose(
    _e: JNIEnv,
    _c: JClass,
    h: jlong,
) {
    if let Ok(mut m) = sessions().lock()
        && let Some(s) = m.remove(&h)
    {
        s.close.store(true, Ordering::Relaxed);
    }
}
