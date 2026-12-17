//! Engine process lifecycle for the launcher: spawn `pt-client.exe`,
//! pin it inside a kill-on-close Job Object so a launcher crash can
//! never orphan it, connect its named pipe, and relay `FromEngine`
//! JSON Lines to the webview as `engine://event` emissions.

use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use pt_ipc::pipe;
use pt_ipc::proto::{FromEngine, ToEngine};
use tauri::{AppHandle, Emitter};

/// Frontend event carrying a serialized `FromEngine` message.
pub const ENGINE_EVENT: &str = "engine://event";
/// Frontend event fired when the engine process exits unexpectedly.
pub const ENGINE_EXIT: &str = "engine://exit";

/// Shared launcher state held in `tauri::Manager`.
#[derive(Default)]
pub struct EngineState {
    inner: Mutex<Option<Engine>>,
}

struct Engine {
    child: Child,
    outlet: pipe::Outlet,
    /// Held for its `Drop` — closing the job kills the engine.
    #[allow(dead_code)]
    job: Job,
    pipe_name: String,
}

// ---------------------------------------------------------------------------
// Public command surface (called from Tauri commands)

impl EngineState {
    /// Spawn the engine if it isn't running; verify the pipe answers.
    pub fn ensure(&self, app: &AppHandle) -> Result<()> {
        let mut guard = self.inner.lock().map_err(|_| anyhow!("state poisoned"))?;
        if let Some(e) = guard.as_mut() {
            match e.child.try_wait() {
                Ok(None) => return Ok(()), // still alive
                _ => *guard = None,       // corpse → respawn below
            }
        }
        let engine = spawn_engine(app)?;
        *guard = Some(engine);
        Ok(())
    }

    /// Reliable control message to the engine. Spawns it on demand.
    pub fn send(&self, app: &AppHandle, msg: &ToEngine) -> Result<()> {
        self.ensure(app)?;
        let guard = self.inner.lock().map_err(|_| anyhow!("state poisoned"))?;
        let e = guard.as_ref().context("engine unavailable")?;
        e.outlet.emit(msg);
        Ok(())
    }

    /// Terminate the engine (and with it any active session).
    pub fn kill(&self) -> Result<()> {
        let mut guard = self.inner.lock().map_err(|_| anyhow!("state poisoned"))?;
        if let Some(mut e) = guard.take() {
            let _ = e.child.kill();
            let _ = e.child.wait();
            tracing::info!(pipe = e.pipe_name, "engine stopped");
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Spawn + monitor

fn engine_exe() -> Result<std::path::PathBuf> {
    let exe = std::env::current_exe()?;
    let dir = exe.parent().context("no exe dir")?;
    // Packaged layout: engine sits next to the launcher.
    let bundled = dir.join("pt-client.exe");
    if bundled.exists() {
        return Ok(bundled);
    }
    // Dev layout: workspace target dir. launcher binary lives in
    // target/{debug,release} alongside pt-client.exe already, so the
    // bundled check covers dev too once `cargo build -p pt-client` ran.
    bail!("pt-client.exe not found next to launcher ({})", dir.display())
}

fn spawn_engine(app: &AppHandle) -> Result<Engine> {
    let exe = engine_exe()?;
    let pipe_name = format!("pt-engine-{}", std::process::id());
    tracing::info!(exe = %exe.display(), pipe = pipe_name, "spawning engine");

    let mut cmd = Command::new(&exe);
    cmd.args(["--ipc", &pipe_name])
        .stdin(Stdio::null())
        // Engine logs to its own stderr — inherit so `tauri dev` shows both.
        .stderr(Stdio::inherit())
        .stdout(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
    let child = cmd
        .spawn()
        .with_context(|| format!("spawn {}", exe.display()))?;

    let mut child = child;
    let job = match Job::create_assign(child.id()) {
        Ok(j) => j,
        Err(e) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(e);
        }
    };

    // Let the engine's render window take foreground despite the launcher
    // being the foreground process (Windows focus restrictions).
    #[cfg(windows)]
    allow_foreground(child.id());

    // Attach to the pipe inside the async runtime — `into_outlet` spawns
    // the writer task and would panic outside a tokio context.
    let app2 = app.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    let pname = pipe_name.clone();
    tauri::async_runtime::spawn(async move {
        let r = pipe::connect(&pname, Duration::from_secs(10))
            .await
            .map(|conn| conn.into_outlet());
        let _ = tx.send(r);
    });
    let (mut rx_pipe, outlet) = rx
        .recv_timeout(Duration::from_secs(12))
        .context("pipe connect never completed")??;

    // Reader task: forward every line to the webview, then report exit.
    let app3 = app2.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            match rx_pipe.recv::<FromEngine>().await {
                Ok(Some(m)) => {
                    let _ = app3.emit(ENGINE_EVENT, &m);
                }
                Ok(None) => break,
                Err(e) => {
                    tracing::warn!(%e, "bad line from engine");
                }
            }
        }
        tracing::info!("engine pipe closed");
    });

    // Watcher thread: surface unexpected engine death to the UI.
    let pid = child.id();
    std::thread::spawn(move || {
        // Cheap poll — engine lifetime >> poll interval.
        loop {
            std::thread::sleep(Duration::from_millis(500));
            if !process_alive(pid) {
                let _ = app2.emit(ENGINE_EXIT, ());
                break;
            }
        }
    });

    Ok(Engine {
        child,
        outlet,
        job,
        pipe_name,
    })
}

#[cfg(windows)]
fn process_alive(pid: u32) -> bool {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return false;
        };
        let mut code = 0u32;
        let alive = GetExitCodeProcess(h, &mut code).is_ok() && code == 259; // STILL_ACTIVE
        let _ = CloseHandle(h);
        alive
    }
}

#[cfg(not(windows))]
fn process_alive(_pid: u32) -> bool {
    true
}

#[cfg(windows)]
fn allow_foreground(pid: u32) {
    use windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow;
    unsafe {
        let _ = AllowSetForegroundWindow(pid);
    }
}

// ---------------------------------------------------------------------------
// Job Object — kill-on-close so the engine can't outlive the launcher.

#[cfg(windows)]
pub(crate) struct Job {
    handle: windows::Win32::Foundation::HANDLE,
}

#[cfg(windows)]
impl Job {
    pub(crate) fn create_assign(pid: u32) -> Result<Self> {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JobObjectExtendedLimitInformation,
            SetInformationJobObject,
        };
        use windows::Win32::System::Threading::{OpenProcess, PROCESS_SET_QUOTA, PROCESS_TERMINATE};
        unsafe {
            let job = CreateJobObjectW(None, None).context("CreateJobObjectW")?;
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const _,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
            .context("SetInformationJobObject")?;
            let proc =
                OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, false, pid).context("OpenProcess")?;
            AssignProcessToJobObject(job, proc).context("AssignProcessToJobObject")?;
            let _ = CloseHandle(proc);
            Ok(Self { handle: job })
        }
    }
}

#[cfg(windows)]
impl Drop for Job {
    fn drop(&mut self) {
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(self.handle);
        }
    }
}

#[cfg(windows)]
unsafe impl Send for Job {}
#[cfg(windows)]
unsafe impl Sync for Job {}

#[cfg(not(windows))]
pub(crate) struct Job;

#[cfg(not(windows))]
impl Job {
    pub(crate) fn create_assign(_pid: u32) -> Result<Self> {
        Ok(Self)
    }
}
