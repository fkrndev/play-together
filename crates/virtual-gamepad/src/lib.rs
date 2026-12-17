//! Virtual Xbox 360 pads on the Windows host via ViGEmBus.
//!
//! `InputEvent::Gamepad` carries an XInput-shaped state (16-bit button
//! mask, u8 triggers, i16 sticks) which maps 1:1 onto `X360Report`.
//! Pads are materialized lazily per `pad` slot so a client that never
//! sends gamepad input never creates a device.

#![cfg(windows)]

use std::collections::HashMap;

use vigem_rust::{Client, ClientError, Ready, TargetHandle, X360Button, X360Report, Xbox360};

/// XInput-shaped pad state — mirrors `InputEvent::Gamepad`'s fields.
#[derive(Debug, Clone, Copy, Default)]
pub struct X360State {
    pub buttons: u16,
    pub left_trigger: u8,
    pub right_trigger: u8,
    pub lx: i16,
    pub ly: i16,
    pub rx: i16,
    pub ry: i16,
}

/// One virtual pad per `InputEvent::Gamepad::pad` slot, connected to a
/// shared bus client. Constructing does not touch the driver — the bus
/// is opened on first `update`.
#[derive(Default)]
pub struct PadPool {
    client: Option<Client>,
    pads: HashMap<u8, TargetHandle<Xbox360, Ready>>,
    /// After a failed plug-in, don't retry (each try can block for the
    /// driver's ready timeout) until this instant.
    retry_after: Option<std::time::Instant>,
}

impl PadPool {
    pub fn new() -> Self {
        Self::default()
    }

    fn client(&mut self) -> Result<&Client, ClientError> {
        if self.client.is_none() {
            self.client = Some(Client::connect()?);
        }
        Ok(self.client.as_ref().unwrap())
    }

    /// Plugs virtual pad `slot` in now (instead of on its first state
    /// update) so Windows hands out XInput user indexes in join order.
    pub fn ensure(&mut self, slot: u8) -> Result<(), ClientError> {
        self.update(slot, &X360State::default())
    }

    /// Unplugs virtual pad `slot` (its player left).
    pub fn remove(&mut self, slot: u8) {
        if self.pads.remove(&slot).is_some() {
            tracing::info!(slot, "virtual x360 pad unplugged");
        }
    }

    /// Push one XInput state onto virtual pad `slot`.
    pub fn update(&mut self, slot: u8, state: &X360State) -> Result<(), ClientError> {
        if !self.pads.contains_key(&slot) {
            if let Some(t) = self.retry_after
                && std::time::Instant::now() < t
            {
                // Still backing off: report the earlier ready-timeout.
                return Err(ClientError::ReadyTimeout {
                    timeout: t - std::time::Instant::now(),
                });
            }
            let plugged = self
                .client()
                .and_then(|c| c.new_x360_target().plug())
                .and_then(|p| p.wait_for_ready());
            let pad = match plugged {
                Ok(p) => p,
                Err(e) => {
                    self.retry_after =
                        Some(std::time::Instant::now() + std::time::Duration::from_secs(5));
                    return Err(e);
                }
            };
            tracing::info!(slot, "virtual x360 pad plugged in");
            self.pads.insert(slot, pad);
        }
        let report = X360Report {
            buttons: X360Button::from_bits_retain(state.buttons),
            left_trigger: state.left_trigger,
            right_trigger: state.right_trigger,
            thumb_lx: state.lx,
            thumb_ly: state.ly,
            thumb_rx: state.rx,
            thumb_ry: state.ry,
        };
        self.pads.get_mut(&slot).unwrap().update(&report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Full chain: bus connect → plug → report → `XInputGetState` sees a
    /// real XInput controller with the same buttons held. Needs
    /// ViGEmBus installed: `cargo test -p pt-virtual-gamepad -- --ignored`.
    #[test]
    #[ignore = "requires ViGEmBus driver installed"]
    fn pad_report_reaches_xinput() {
        use windows::Win32::UI::Input::XboxController::*;

        let mut pool = PadPool::new();
        pool.update(
            0,
            &X360State {
                buttons: 0x1000,
                lx: 1000,
                ly: -2000,
                ..Default::default()
            },
        )
        .unwrap(); // A + sticks

        let mut state = XINPUT_STATE::default();
        let mut found = None;
        unsafe {
            for i in 0..XUSER_MAX_COUNT {
                if XInputGetState(i, &mut state) == 0 {
                    found = Some(i);
                    break;
                }
            }
        }
        let idx = found.expect("no XInput controller enumerated");
        assert_eq!(state.Gamepad.wButtons.0 & 0x1000, 0x1000);
        assert_eq!(state.Gamepad.sThumbLX, 1000);
        assert_eq!(state.Gamepad.sThumbLY, -2000);

        pool.update(0, &X360State::default()).unwrap();
        unsafe { XInputGetState(idx, &mut state) };
        assert_eq!(state.Gamepad.wButtons.0 & 0x1000, 0);
    }
}
