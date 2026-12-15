//! Win32 clipboard: `CF_UNICODETEXT` read/write plus a
//! `GetClipboardSequenceNumber` poll loop. No clipboard-viewer window
//! — the sequence number already flips on every ownership change, so
//! ~400 ms polling catches changes without hooking a message pump.

use std::time::Duration;

use windows::Win32::Foundation::{GlobalFree, HGLOBAL, HANDLE};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
    IsClipboardFormatAvailable, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{
    GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};

const CF_UNICODETEXT: u32 = 13;
const POLL: Duration = Duration::from_millis(400);

/// Open → closure → close. Clipboard opens fail transiently while
/// another process holds it, so callers retry on `None`.
fn with_clipboard<T>(f: impl FnOnce() -> Option<T>) -> Option<T> {
    for _ in 0..4 {
        if unsafe { OpenClipboard(None) }.is_ok() {
            let out = f();
            let _ = unsafe { CloseClipboard() };
            return out;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    None
}

pub fn get_text() -> Option<String> {
    with_clipboard(|| unsafe {
        if IsClipboardFormatAvailable(CF_UNICODETEXT).is_err() {
            return None;
        }
        let h = HGLOBAL(GetClipboardData(CF_UNICODETEXT).ok()?.0);
        let ptr = GlobalLock(h);
        if ptr.is_null() {
            return None;
        }
        let chars = GlobalSize(h) / 2;
        let slice = std::slice::from_raw_parts(ptr as *const u16, chars);
        let end = slice.iter().position(|&c| c == 0).unwrap_or(chars);
        let s = String::from_utf16_lossy(&slice[..end]);
        let _ = GlobalUnlock(h);
        Some(s)
    })
}

pub fn set_text(text: &str) -> bool {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    with_clipboard(|| unsafe {
        if EmptyClipboard().is_err() {
            return Some(false);
        }
        let h = GlobalAlloc(GMEM_MOVEABLE, wide.len() * 2).ok()?;
        let ptr = GlobalLock(h);
        if ptr.is_null() {
            let _ = GlobalFree(Some(h));
            return Some(false);
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr as *mut u16, wide.len());
        let _ = GlobalUnlock(h);
        // The clipboard owns `h` on success — intentionally not freed.
        Some(SetClipboardData(CF_UNICODETEXT, Some(HANDLE(h.0))).is_ok())
    })
    .unwrap_or(false)
}

/// Poll the sequence number; on change, read and hand the text to the
/// callback when it isn't one we applied ourselves. `false` from the
/// callback ends the watch (session channel closed).
pub fn watch(state: &crate::SyncState, mut on_change: impl FnMut(String) -> bool) {
    let mut seq = unsafe { GetClipboardSequenceNumber() };
    loop {
        std::thread::sleep(POLL);
        let now = unsafe { GetClipboardSequenceNumber() };
        if now == seq {
            continue;
        }
        seq = now;
        if let Some(text) = state.poll() {
            if !on_change(text) {
                return;
            }
        }
    }
}
