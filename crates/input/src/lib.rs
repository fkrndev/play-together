//! Client → host input injection. Events ride the input stream as
//! length-prefixed `InputEvent`s; the host replays them locally.
//! Gamepad events are accepted but no-op until pt-virtual-gamepad lands.
//! (pattern: tether-input, qr-proto input)

use pt_protocol::input::InputEvent;

#[cfg(windows)]
mod win32;

#[cfg(windows)]
pub use win32::Injector;

/// Framing on the input stream: u32 LE length + `InputEvent::encode`
/// payload — the transport layer already frames, this decodes one.
pub fn decode_event(frame: &[u8]) -> Option<InputEvent> {
    InputEvent::decode(frame).ok()
}

/// Injector fallback for non-Windows builds.
#[cfg(not(windows))]
pub struct Injector;

#[cfg(not(windows))]
impl Injector {
    pub fn new() -> std::io::Result<Self> {
        Ok(Self)
    }

    pub fn inject(&mut self, _event: &InputEvent) -> std::io::Result<()> {
        Ok(())
    }

    pub fn set_target(&mut self, _rect: Option<(i32, i32, i32, i32)>) {}
}
