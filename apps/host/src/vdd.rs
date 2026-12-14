//! Parsec Virtual Display Driver client — opens the IddCx adapter's
//! device interface and keeps created monitors alive with the watchdog
//! IOCTL. Protocol per the public reverse-engineering notes in
//! nomi-san/parsec-vdd (`docs/PARSEC_VDD_RE.md`, MIT code in `core/`).
//!
//! The driver drops every monitor ~1 s after the last keepalive, so
//! letting `ParsecVdd` drop is a complete cleanup — no orphan displays
//! survive a host exit or crash.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, HDEVINFO, SP_DEVICE_INTERFACE_DATA,
    SP_DEVICE_INTERFACE_DETAIL_DATA_W, SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces,
    SetupDiGetClassDevsW, SetupDiGetDeviceInterfaceDetailW,
};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_OVERLAPPED, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::IO::{
    CancelIoEx, DeviceIoControl, GetOverlappedResult, GetOverlappedResultEx, OVERLAPPED,
};
use windows::Win32::System::Threading::CreateEventW;
use windows::core::{GUID, PCWSTR};

/// Device interface GUID registered by the Parsec VDA adapter's INF.
const INTERFACE_GUID: GUID = GUID::from_u128(0x00b41627_04c4_429e_a26e_0265cf50c8fa);

const IOCTL_ADD: u32 = 0x22E004;
const IOCTL_UPDATE: u32 = 0x22A00C;
const IOCTL_VERSION: u32 = 0x22E010;

/// The driver holds ADD/REMOVE ~3 s behind the previous call.
const IOCTL_TIMEOUT_MS: u32 = 5000;
/// Watchdog interval — the driver drops monitors ~1 s after the last
/// UPDATE; 400 ms keeps two pings of slack.
const KEEPALIVE: Duration = Duration::from_millis(400);

/// Handle to the Parsec VDA control device. Drop stops the keepalive
/// thread and closes the device; the driver then reaps the monitors.
pub struct ParsecVdd {
    dev: HANDLE,
    stop: Arc<AtomicBool>,
    pinger: Option<JoinHandle<()>>,
    /// Driver-assigned monitor indexes owned by this handle.
    pub monitors: Vec<i32>,
}

unsafe impl Send for ParsecVdd {}
unsafe impl Sync for ParsecVdd {}

impl ParsecVdd {
    /// `Ok(None)` when the Parsec VDD driver isn't installed.
    pub fn open() -> Result<Option<Self>> {
        let Some(dev) = open_interface()? else {
            return Ok(None);
        };
        let mut v = Self {
            dev,
            stop: Arc::new(AtomicBool::new(false)),
            pinger: None,
            monitors: Vec::new(),
        };
        // The driver needs a keepalive within ~1 s of opening anyway —
        // start pinging immediately so nothing races the first ADD.
        v.start_pinger();
        Ok(Some(v))
    }

    /// Driver version as `major.minor` (e.g. "0.45").
    pub fn version(&self) -> Result<String> {
        let v = self.ioctl(IOCTL_VERSION, &[], true, 1000)?;
        Ok(format!("{}.{}", (v >> 16) & 0xFFFF, v & 0xFFFF))
    }

    /// Create a virtual monitor; returns its driver index (0..15).
    pub fn add_display(&mut self) -> Result<i32> {
        let idx = self
            .ioctl(IOCTL_ADD, &[], true, IOCTL_TIMEOUT_MS)
            .context("vdd add")? as i32;
        self.monitors.push(idx);
        Ok(idx)
    }

    /// Thread pinging IOCTL_UPDATE until `stop` or drop.
    fn start_pinger(&mut self) {
        let dev = self.dev.0 as usize;
        let stop = self.stop.clone();
        self.pinger = Some(std::thread::spawn(move || {
            let dev = HANDLE(dev as _);
            while !stop.load(Ordering::Relaxed) {
                let input = [0u8; 32];
                let mut out = 0u32;
                let _ = ioctl(dev, IOCTL_UPDATE, &input, Some(&mut out), 1000);
                std::thread::sleep(KEEPALIVE);
            }
        }));
    }

    fn ioctl(&self, code: u32, input: &[u8], want_out: bool, timeout_ms: u32) -> Result<u32> {
        let mut buf = [0u8; 32];
        buf[..input.len().min(32)].copy_from_slice(&input[..input.len().min(32)]);
        let mut out = 0u32;
        ioctl(
            self.dev,
            code,
            &buf,
            want_out.then_some(&mut out),
            timeout_ms,
        )?;
        Ok(out)
    }
}

impl Drop for ParsecVdd {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.pinger.take() {
            let _ = t.join();
        }
        let _ = unsafe { CloseHandle(self.dev) };
        // No explicit REMOVE: the driver's watchdog reaps the monitors
        // ~1 s after the last ping regardless of handle closure.
    }
}

/// First device interface for the VDA adapter, opened overlapped.
fn open_interface() -> Result<Option<HANDLE>> {
    unsafe {
        let set = SetupDiGetClassDevsW(
            Some(&INTERFACE_GUID),
            PCWSTR::null(),
            None,
            DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
        )
        .context("SetupDiGetClassDevsW")?;
        struct Guard(HDEVINFO);
        impl Drop for Guard {
            fn drop(&mut self) {
                let _ = unsafe { SetupDiDestroyDeviceInfoList(self.0) };
            }
        }
        let _set = Guard(set);

        for i in 0..16 {
            let mut iface = SP_DEVICE_INTERFACE_DATA {
                cbSize: std::mem::size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
                ..Default::default()
            };
            match SetupDiEnumDeviceInterfaces(set, None, &INTERFACE_GUID, i, &mut iface) {
                Ok(()) => tracing::debug!(i, "vdd interface enumerated"),
                Err(e) => {
                    tracing::debug!(i, ?e, "vdd enum stop");
                    break;
                }
            }
            // Detail data: two-call size probe, then the device path.
            let mut needed = 0u32;
            let _ = SetupDiGetDeviceInterfaceDetailW(set, &iface, None, 0, Some(&mut needed), None);
            if needed == 0 {
                continue;
            }
            let mut buf = vec![0u8; needed as usize];
            let detail = buf.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
            (*detail).cbSize = std::mem::size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
            if SetupDiGetDeviceInterfaceDetailW(set, &iface, Some(detail), needed, None, None)
                .is_err()
            {
                continue;
            }
            let path = PCWSTR::from_raw((*detail).DevicePath.as_ptr());
            let h = CreateFileW(
                path,
                0xC000_0000, // GENERIC_READ | GENERIC_WRITE
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                None,
            );
            match h {
                Ok(h) => return Ok(Some(h)),
                Err(e) => tracing::debug!(?e, "vdd interface CreateFile"),
            }
        }
        Ok(None)
    }
}

/// Overlapped DeviceIoControl + bounded wait, per the driver contract.
fn ioctl(
    dev: HANDLE,
    code: u32,
    input: &[u8; 32],
    out: Option<&mut u32>,
    timeout_ms: u32,
) -> Result<()> {
    unsafe {
        let event = CreateEventW(None, true, false, PCWSTR::null()).context("CreateEventW")?;
        let mut ov = OVERLAPPED {
            hEvent: event,
            ..Default::default()
        };
        let out_len = if out.is_some() { 4 } else { 0 };
        let out_ptr = out.map_or(std::ptr::null_mut(), |o| o as *mut u32 as _);
        let _ = DeviceIoControl(
            dev,
            code,
            Some(input.as_ptr() as _),
            32,
            Some(out_ptr),
            out_len,
            None,
            Some(&mut ov),
        );
        let mut transferred = 0u32;
        let ok = GetOverlappedResultEx(dev, &ov, &mut transferred, timeout_ms, false);
        if ok.is_err() {
            // The IO may still be pending — cancel and block until it
            // truly finishes, or the kernel writes into a dead frame.
            let _ = CancelIoEx(dev, Some(&ov));
            let mut n = 0u32;
            let _ = GetOverlappedResult(dev, &ov, &mut n, true);
            let _ = CloseHandle(event);
            return Err(anyhow!("vdd ioctl {code:#x}: {:?}", ok.err()));
        }
        let _ = CloseHandle(event);
        Ok(())
    }
}
