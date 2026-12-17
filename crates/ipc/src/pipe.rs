//! Windows named-pipe transport for launcher ⇄ engine JSON Lines.
//!
//! The engine creates the pipe (one instance per engine process) with a
//! restrictive DACL — owner and SYSTEM only — so `\\<host>\pipe` remote
//! clients (NETWORK SID) are refused. The launcher connects through
//! `ClientOptions`.

use anyhow::{Context, Result, anyhow};
use std::io;
use std::pin::Pin;
use std::task::{Context as TaskContext, Poll};
use std::time::Duration;
use tokio::io::{
    AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader, Lines, ReadBuf, ReadHalf,
};
use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeClient, NamedPipeServer};
use tokio::sync::mpsc;
use windows::Win32::Security::Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW;
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows::Win32::Storage::FileSystem::{
    FILE_FLAGS_AND_ATTRIBUTES, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED,
    PIPE_ACCESS_DUPLEX,
};
use windows::Win32::System::Pipes::{
    CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows::core::{HSTRING, PCWSTR};

/// Owner + SYSTEM only, no inheritance — nobody else (incl. remote) can
/// open the pipe.
const SDDL: &str = "D:P(A;;GA;;;SY)(A;;GA;;;OW)";
const PIPE_PREFIX: &str = r"\\.\pipe\";

// FILE_FLAG_OVERLAPPED (required for tokio to own the handle) |
// FILE_FLAG_FIRST_PIPE_INSTANCE (fail loudly on a name collision).
const OPEN_MODE: FILE_FLAGS_AND_ATTRIBUTES = FILE_FLAGS_AND_ATTRIBUTES(
    PIPE_ACCESS_DUPLEX.0 | FILE_FLAG_OVERLAPPED.0 | FILE_FLAG_FIRST_PIPE_INSTANCE.0,
);

fn wide(name: &str) -> HSTRING {
    HSTRING::from(format!("{PIPE_PREFIX}{name}"))
}

fn security_attributes() -> Result<SECURITY_ATTRIBUTES> {
    let sddl = HSTRING::from(SDDL);
    let mut sd = PSECURITY_DESCRIPTOR::default();
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            PCWSTR(sddl.as_ptr()),
            1, // SDDL_REVISION_1
            &mut sd,
            None,
        )
        .context("ConvertStringSDDL")?;
    }
    // The OS copies the descriptor at pipe creation; leaking the small
    // buffer keeps lifetimes trivial.
    Ok(SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd.0,
        bInheritHandle: false.into(),
    })
}

/// Engine side: create the pipe and wait for the launcher to attach.
pub struct EnginePipe {
    server: NamedPipeServer,
}

impl EnginePipe {
    /// First (and only) instance; the engine process owns the pipe name.
    pub fn bind(name: &str) -> Result<Self> {
        let attrs = security_attributes()?;
        let h = unsafe {
            CreateNamedPipeW(
                PCWSTR(wide(name).as_ptr()),
                OPEN_MODE,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                // One instance: the launcher is the only peer.
                1,
                64 * 1024,
                64 * 1024,
                0,
                Some(&attrs),
            )
        };
        if h.is_invalid() {
            return Err(std::io::Error::last_os_error()).context("CreateNamedPipeW");
        }
        // SAFETY: we own `h`; tokio takes over overlapped plumbing.
        let server = unsafe { NamedPipeServer::from_raw_handle(h.0 as _) }
            .map_err(|e| anyhow!("wrap pipe handle: {e}"))?;
        Ok(Self { server })
    }

    /// Completes when the launcher attaches.
    pub async fn accept(self) -> Result<Conn> {
        self.server.connect().await.context("pipe connect")?;
        Ok(Conn {
            lines: BufReader::new(Duplex::Server(self.server)).lines(),
        })
    }
}

/// Launcher side: dial the engine's pipe, retrying while it spins up.
pub async fn connect(name: &str, timeout: Duration) -> Result<Conn> {
    let path = format!("{PIPE_PREFIX}{name}");
    let fut = async {
        loop {
            match ClientOptions::new().open(&path) {
                Ok(c) => return Ok(c),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                Err(e) => return Err(e).context("open pipe"),
            }
        }
    };
    let client: NamedPipeClient = tokio::time::timeout(timeout, fut)
        .await
        .context("pipe connect timed out")??;
    Ok(Conn {
        lines: BufReader::new(Duplex::Client(client)).lines(),
    })
}

/// Either end of a connected duplex pipe.
enum Duplex {
    Server(NamedPipeServer),
    Client(NamedPipeClient),
}

impl AsyncRead for Duplex {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Server(s) => Pin::new(s).poll_read(cx, buf),
            Self::Client(c) => Pin::new(c).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for Duplex {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            Self::Server(s) => Pin::new(s).poll_write(cx, buf),
            Self::Client(c) => Pin::new(c).poll_write(cx, buf),
        }
    }
    fn poll_flush(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Server(s) => Pin::new(s).poll_flush(cx),
            Self::Client(c) => Pin::new(c).poll_flush(cx),
        }
    }
    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Server(s) => Pin::new(s).poll_shutdown(cx),
            Self::Client(c) => Pin::new(c).poll_shutdown(cx),
        }
    }
}

/// A connected duplex pipe speaking JSON Lines both ways.
pub struct Conn {
    lines: Lines<BufReader<Duplex>>,
}

impl Conn {
    /// Write one JSON line (bypasses the read buffer).
    pub async fn send<T: serde::Serialize>(&mut self, msg: &T) -> Result<()> {
        let mut line = serde_json::to_vec(msg)?;
        line.push(b'\n');
        let w = self.lines.get_mut().get_mut();
        w.write_all(&line).await?;
        w.flush().await?;
        Ok(())
    }

    /// Read one JSON line; `Ok(None)` on EOF.
    pub async fn recv<T: serde::de::DeserializeOwned>(&mut self) -> Result<Option<T>> {
        recv_line(&mut self.lines).await
    }

    /// Split: read half stays with the caller; a writer task feeds on a
    /// reliable control channel plus a droppable telemetry channel.
    pub fn into_outlet(self) -> (PipeIn, Outlet) {
        let io = self.lines.into_inner().into_inner();
        let (read, mut write) = tokio::io::split(io);
        let (ctrl_tx, mut ctrl_rx) = mpsc::unbounded_channel::<serde_json::Value>();
        let (tele_tx, mut tele_rx) = mpsc::channel::<serde_json::Value>(4);
        tokio::spawn(async move {
            loop {
                let v = tokio::select! {
                    v = ctrl_rx.recv() => match v { Some(v) => v, None => break },
                    v = tele_rx.recv() => match v { Some(v) => v, None => continue },
                };
                let mut line = match serde_json::to_vec(&v) {
                    Ok(l) => l,
                    Err(_) => continue,
                };
                line.push(b'\n');
                if write.write_all(&line).await.is_err() || write.flush().await.is_err() {
                    break;
                }
            }
        });
        (
            PipeIn {
                lines: BufReader::new(read).lines(),
            },
            Outlet { ctrl_tx, tele_tx },
        )
    }
}

/// Read half after `into_outlet`.
pub struct PipeIn {
    lines: Lines<BufReader<ReadHalf<Duplex>>>,
}

impl PipeIn {
    pub async fn recv<T: serde::de::DeserializeOwned>(&mut self) -> Result<Option<T>> {
        recv_line(&mut self.lines).await
    }
}

/// Longest JSON line accepted from the peer.
const MAX_LINE: usize = 1 << 20;

/// Next JSON message; `Ok(None)` only on a real EOF. Blank lines are
/// skipped — treating one as EOF would make a stray `\n` shut the engine
/// down.
async fn recv_line<R, T>(lines: &mut Lines<BufReader<R>>) -> Result<Option<T>>
where
    R: AsyncRead + Unpin,
    T: serde::de::DeserializeOwned,
{
    loop {
        let Some(line) = lines.next_line().await? else {
            return Ok(None);
        };
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if line.len() > MAX_LINE {
            return Err(anyhow!("IPC message too large ({} bytes)", line.len()));
        }
        return serde_json::from_str(line)
            .map(Some)
            .map_err(|e| anyhow!("malformed IPC message: {e}"));
    }
}

/// Engine→launcher send handle: reliable control + droppable telemetry.
#[derive(Clone)]
pub struct Outlet {
    ctrl_tx: mpsc::UnboundedSender<serde_json::Value>,
    tele_tx: mpsc::Sender<serde_json::Value>,
}

impl Outlet {
    /// Reliable — control/state/summary messages. Unbounded channel, so
    /// it never blocks the caller on pipe backpressure.
    pub fn emit<T: serde::Serialize>(&self, msg: &T) {
        if let Ok(v) = serde_json::to_value(msg) {
            let _ = self.ctrl_tx.send(v);
        }
    }

    /// Low-priority telemetry — dropped when the pipe is behind, never
    /// blocks the render/decode path.
    pub fn emit_stats<T: serde::Serialize>(&self, msg: &T) {
        if let Ok(v) = serde_json::to_value(msg) {
            let _ = self.tele_tx.try_send(v);
        }
    }
}

/// Build a fresh pipe name for one engine instance.
pub fn pipe_name(tag: &str) -> String {
    format!("play-together-{tag}-{}", std::process::id())
}
