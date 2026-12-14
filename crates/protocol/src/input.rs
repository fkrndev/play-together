//! Client → host input events, length-prefixed over the input stream.
//! HID-style and transport-agnostic (pattern: tether-input, qr-proto input).

use crate::codec::{CodecError, Reader, Result, Writer};

/// Mouse coordinate space.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MousePos {
    /// Absolute, normalized 0..=65535 over the shared screen.
    Abs { x: u16, y: u16 },
    /// Relative movement (mouse-look / pointer lock).
    Rel { dx: i32, dy: i32 },
}

/// One input event on the input stream.
#[derive(Debug, Clone, PartialEq)]
pub enum InputEvent {
    /// Keyboard key state. `scancode` is the platform-neutral HID usage id.
    Key {
        scancode: u32,
        down: bool,
    },
    MouseMove(MousePos),
    MouseButton {
        button: u8,
        down: bool,
    },
    MouseWheel {
        dx: i32,
        dy: i32,
    },
    /// XInput-style gamepad state for this client's virtual pad.
    /// `pad` is the client's local pad index; the host maps it to a
    /// player slot (pattern: punktfunk PadSlotMap).
    Gamepad {
        pad: u8,
        buttons: u16,
        left_trigger: u8,
        right_trigger: u8,
        lx: i16,
        ly: i16,
        rx: i16,
        ry: i16,
    },
    /// Unicode text (chat, non-US layouts where keycodes don't suffice).
    Text(String),
}

impl InputEvent {
    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::new();
        match self {
            Self::Key { scancode, down } => {
                w.u8(0x01).u32(*scancode).bool(*down);
            }
            Self::MouseMove(MousePos::Abs { x, y }) => {
                w.u8(0x02).u16(*x).u16(*y);
            }
            Self::MouseMove(MousePos::Rel { dx, dy }) => {
                w.u8(0x03).i32(*dx).i32(*dy);
            }
            Self::MouseButton { button, down } => {
                w.u8(0x04).u8(*button).bool(*down);
            }
            Self::MouseWheel { dx, dy } => {
                w.u8(0x05).i32(*dx).i32(*dy);
            }
            Self::Gamepad {
                pad,
                buttons,
                left_trigger,
                right_trigger,
                lx,
                ly,
                rx,
                ry,
            } => {
                w.u8(0x06)
                    .u8(*pad)
                    .u16(*buttons)
                    .u8(*left_trigger)
                    .u8(*right_trigger)
                    .i16(*lx)
                    .i16(*ly)
                    .i16(*rx)
                    .i16(*ry);
            }
            Self::Text(t) => {
                w.u8(0x07).str(t);
            }
        }
        w.finish()
    }

    pub fn decode(buf: &[u8]) -> Result<Self> {
        let mut r = Reader::new(buf);
        let ev = match r.u8()? {
            0x01 => Self::Key {
                scancode: r.u32()?,
                down: r.bool()?,
            },
            0x02 => Self::MouseMove(MousePos::Abs {
                x: r.u16()?,
                y: r.u16()?,
            }),
            0x03 => Self::MouseMove(MousePos::Rel {
                dx: r.i32()?,
                dy: r.i32()?,
            }),
            0x04 => Self::MouseButton {
                button: r.u8()?,
                down: r.bool()?,
            },
            0x05 => Self::MouseWheel {
                dx: r.i32()?,
                dy: r.i32()?,
            },
            0x06 => Self::Gamepad {
                pad: r.u8()?,
                buttons: r.u16()?,
                left_trigger: r.u8()?,
                right_trigger: r.u8()?,
                lx: r.i16()?,
                ly: r.i16()?,
                rx: r.i16()?,
                ry: r.i16()?,
            },
            0x07 => Self::Text(r.str()?.to_owned()),
            tag => return Err(CodecError::UnknownTag { what: "input", tag }),
        };
        r.done()?;
        Ok(ev)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip(e: InputEvent) {
        assert_eq!(InputEvent::decode(&e.encode()).unwrap(), e);
    }

    #[test]
    fn roundtrips() {
        roundtrip(InputEvent::Key {
            scancode: 0x1e,
            down: true,
        });
        roundtrip(InputEvent::MouseMove(MousePos::Abs { x: 32768, y: 100 }));
        roundtrip(InputEvent::MouseMove(MousePos::Rel { dx: -15, dy: 4 }));
        roundtrip(InputEvent::MouseButton {
            button: 2,
            down: false,
        });
        roundtrip(InputEvent::MouseWheel { dx: 0, dy: -120 });
        roundtrip(InputEvent::Gamepad {
            pad: 0,
            buttons: 0x5010,
            left_trigger: 0xff,
            right_trigger: 0,
            lx: -32768,
            ly: 32767,
            rx: 1,
            ry: -1,
        });
        roundtrip(InputEvent::Text("halo 👋".into()));
    }
}
