//! SendInput-based injector (pattern: tether-input win32 backend).

use pt_protocol::input::{InputEvent, MousePos};
use std::io;
use std::mem::size_of;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
    SM_YVIRTUALSCREEN,
};

/// Replays `InputEvent`s against the local desktop.
pub struct Injector {
    inputs: Vec<INPUT>,
    /// `(left, top, width, height)` of the captured monitor on the
    /// virtual desktop; `None` = the primary monitor.
    target: Option<(i32, i32, i32, i32)>,
}

impl Injector {
    pub fn new() -> io::Result<Self> {
        Ok(Self {
            inputs: Vec::with_capacity(8),
            target: None,
        })
    }

    /// Maps absolute mouse moves onto this desktop rectangle instead of
    /// the primary monitor (for `--display` / virtual displays).
    pub fn set_target(&mut self, rect: Option<(i32, i32, i32, i32)>) {
        self.target = rect.filter(|r| r.2 > 0 && r.3 > 0);
    }

    /// Normalized 0..=65535 position over the whole virtual desktop for
    /// a point given in 0..=65535 over the target monitor.
    fn virtual_abs(&self, x: u16, y: u16) -> Option<(i32, i32)> {
        let (l, t, w, h) = self.target?;
        let (vx, vy, vw, vh) = unsafe {
            (
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
                GetSystemMetrics(SM_CXVIRTUALSCREEN),
                GetSystemMetrics(SM_CYVIRTUALSCREEN),
            )
        };
        if vw <= 1 || vh <= 1 {
            return None;
        }
        let px = l as i64 + x as i64 * (w as i64 - 1) / 65535;
        let py = t as i64 + y as i64 * (h as i64 - 1) / 65535;
        let nx = (px - vx as i64) * 65535 / (vw as i64 - 1);
        let ny = (py - vy as i64) * 65535 / (vh as i64 - 1);
        Some((nx.clamp(0, 65535) as i32, ny.clamp(0, 65535) as i32))
    }

    /// Replay one event. Keyboard `scancode` is a PS/2 set-1 code
    /// (winit `PhysicalKeyExtScancode::to_scancode`).
    pub fn inject(&mut self, event: &InputEvent) -> io::Result<()> {
        self.inputs.clear();
        match event {
            InputEvent::Key { scancode, down } => {
                self.push_key(*scancode, *down);
            }
            InputEvent::MouseMove(MousePos::Abs { x, y }) => {
                match self.virtual_abs(*x, *y) {
                    Some((nx, ny)) => self.push_mouse(
                        MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                        nx,
                        ny,
                        0,
                    ),
                    None => self.push_mouse(
                        MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE,
                        *x as i32,
                        *y as i32,
                        0,
                    ),
                }
            }
            InputEvent::MouseMove(MousePos::Rel { dx, dy }) => {
                self.push_mouse(MOUSEEVENTF_MOVE, *dx, *dy, 0);
            }
            InputEvent::MouseButton { button, down } => {
                let flag = match (*button, *down) {
                    (0, true) => MOUSEEVENTF_LEFTDOWN,
                    (0, false) => MOUSEEVENTF_LEFTUP,
                    (1, true) => MOUSEEVENTF_RIGHTDOWN,
                    (1, false) => MOUSEEVENTF_RIGHTUP,
                    (2, true) => MOUSEEVENTF_MIDDLEDOWN,
                    (2, false) => MOUSEEVENTF_MIDDLEUP,
                    (_, true) => MOUSEEVENTF_XDOWN,
                    (_, false) => MOUSEEVENTF_XUP,
                };
                // XBUTTON1/XBUTTON2 values for mouseData (Winuser.h).
                let data = match button {
                    3 => 0x0001,
                    4 => 0x0002,
                    _ => 0,
                };
                self.push_mouse(flag, 0, 0, data);
            }
            InputEvent::MouseWheel { dx, dy } => {
                if *dy != 0 {
                    self.push_mouse(MOUSEEVENTF_WHEEL, 0, 0, *dy as u32);
                }
                if *dx != 0 {
                    self.push_mouse(MOUSEEVENTF_HWHEEL, 0, 0, *dx as u32);
                }
            }
            InputEvent::Text(text) => {
                for unit in text.encode_utf16() {
                    self.push_unicode(unit);
                }
            }
            InputEvent::Gamepad { .. } => {
                tracing::debug!("gamepad input skipped (virtual pad deferred)");
            }
        }
        self.flush()
    }

    /// `scancode` bit16 marks E0-prefixed (extended) keys — arrows,
    /// right modifiers, numpad enter/divide — matching the convention
    /// the Android client uses in its keyCode map.
    fn push_key(&mut self, scancode: u32, down: bool) {
        let mut flags = if down {
            KEYEVENTF_SCANCODE
        } else {
            KEYEVENTF_SCANCODE | KEYEVENTF_KEYUP
        };
        if scancode & 0x10000 != 0 {
            flags |= KEYEVENTF_EXTENDEDKEY;
        }
        self.inputs.push(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(0),
                    wScan: (scancode & 0xffff) as u16,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        });
    }

    fn push_unicode(&mut self, unit: u16) {
        for flags in [KEYEVENTF_UNICODE, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP] {
            self.inputs.push(INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VIRTUAL_KEY(0),
                        wScan: unit,
                        dwFlags: flags,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            });
        }
    }

    fn push_mouse(&mut self, flags: MOUSE_EVENT_FLAGS, dx: i32, dy: i32, data: u32) {
        self.inputs.push(INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx,
                    dy,
                    mouseData: data,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        });
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.inputs.is_empty() {
            return Ok(());
        }
        let sent = unsafe { SendInput(&self.inputs, size_of::<INPUT>() as i32) };
        if sent as usize != self.inputs.len() {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Inject into our own process — harmless events only.
    #[test]
    fn inject_harmless_events() {
        let mut inj = Injector::new().unwrap();
        inj.inject(&InputEvent::MouseMove(MousePos::Rel { dx: 0, dy: 0 }))
            .unwrap();
        inj.inject(&InputEvent::MouseWheel { dx: 0, dy: 0 })
            .unwrap();
    }
}
