//! Shared text clipboard: read/write the OS clipboard and watch it for
//! changes. Windows implements the real thing (CF_UNICODETEXT via
//! `GetClipboardSequenceNumber` polling — no message-window needed);
//! other platforms stub out so callers compile unchanged.
//!
//! Loop suppression is the caller's job via [`SyncState`]: applying a
//! remote clip stores the text there, and the watcher compares each
//! read against it so our own `set_text` never echoes back.

use std::sync::Mutex;

#[cfg(windows)]
mod win32;

/// Largest clipboard text synced (bytes). Both ends drop anything bigger,
/// so there is no point reading and sending it.
pub const MAX_TEXT_BYTES: usize = 1 << 20;

/// Text applied from the remote side (or already sent). The watcher
/// compares freshly read clipboard text against this so locally
/// applied remote clips aren't broadcast straight back.
pub struct SyncState {
    last: Mutex<Option<String>>,
}

impl SyncState {
    pub fn new() -> Self {
        Self {
            last: Mutex::new(None),
        }
    }

    /// Apply remote clipboard text and mark it as seen so the watcher
    /// skips it. Holds the state lock across the OS write to close the
    /// race with a watcher tick.
    pub fn apply_remote(&self, text: &str) {
        let mut last = self.last.lock().unwrap();
        if last.as_deref() == Some(text) {
            return;
        }
        if set_text(text) {
            *last = Some(text.to_owned());
        }
    }

    /// Poll the clipboard once; returns `Some(text)` when it changed to
    /// something we did not apply/send ourselves — the caller should
    /// broadcast it. Cheap: a sequence-number read unless changed.
    pub fn poll(&self) -> Option<String> {
        let mut last = self.last.lock().unwrap();
        let text = get_text()?;
        if text.is_empty() || text.len() > MAX_TEXT_BYTES || last.as_deref() == Some(text.as_str())
        {
            return None;
        }
        *last = Some(text.clone());
        Some(text)
    }
}

impl Default for SyncState {
    fn default() -> Self {
        Self::new()
    }
}

/// Watch the clipboard, calling `on_change` with new local text.
/// Blocks the calling thread until `on_change` returns `false`
/// (e.g. the session channel closed — a reconnect gets a fresh
/// watcher instead of stacking dead pollers).
pub fn watch(state: &SyncState, on_change: impl FnMut(String) -> bool) {
    #[cfg(windows)]
    win32::watch(state, on_change);
    #[cfg(not(windows))]
    {
        let _ = state;
        let _ = on_change;
    }
}

/// Current clipboard text, or `None` when empty/unavailable/non-text.
pub fn get_text() -> Option<String> {
    #[cfg(windows)]
    {
        win32::get_text()
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Set the clipboard to `text`. `false` when the OS call failed — the
/// caller keeps its old `last` so a later poll can still report the
/// real contents.
pub fn set_text(text: &str) -> bool {
    #[cfg(windows)]
    {
        win32::set_text(text)
    }
    #[cfg(not(windows))]
    {
        let _ = text;
        false
    }
}
