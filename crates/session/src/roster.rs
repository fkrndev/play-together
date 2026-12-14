//! Player roster: which device owns which virtual-gamepad slot.
//!
//! The slot is the player number a co-op game reads. Identities are
//! device fingerprints, never addresses (pattern: punktfunk PadIdentity).

use pt_protocol::PlayerSlot;

/// Maximum simultaneous player pads (0..=3).
pub const MAX_PLAYERS: u8 = 4;

/// Shared-screen player registry for one host.
#[derive(Default)]
pub struct Roster {
    players: Vec<PlayerSlot>,
}

impl Roster {
    pub fn new() -> Self {
        Self::default()
    }

    /// The slot this device holds, if it already joined.
    pub fn slot_of(&self, device_fp: &str) -> Option<u8> {
        self.players
            .iter()
            .find(|p| p.device_fp == device_fp)
            .map(|p| p.slot)
    }

    /// Registers `device_fp` (keyed by pairing fingerprint) and returns its
    /// slot: the existing one on rejoin, else the lowest free number.
    /// `None` when every slot is taken (host still lets the device watch).
    pub fn join(&mut self, device_fp: &str, name: &str) -> Option<u8> {
        if let Some(s) = self.slot_of(device_fp) {
            return Some(s);
        }
        let slot = (0..MAX_PLAYERS).find(|s| self.players.iter().all(|p| p.slot != *s))?;
        self.players.push(PlayerSlot {
            slot,
            device_fp: device_fp.to_owned(),
            name: name.to_owned(),
        });
        Some(slot)
    }

    /// Removes a device; its slot becomes claimable again.
    pub fn leave(&mut self, device_fp: &str) -> Option<u8> {
        let at = self.players.iter().position(|p| p.device_fp == device_fp)?;
        Some(self.players.remove(at).slot)
    }

    /// Wire form for `Msg::PlayerRoster`.
    pub fn players(&self) -> Vec<PlayerSlot> {
        self.players.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn assigns_lowest_free_and_rejoins_stable() {
        let mut r = Roster::new();
        assert_eq!(r.join("host", "Host"), Some(0));
        assert_eq!(r.join("ani", "Ani"), Some(1));
        assert_eq!(r.join("budi", "Budi"), Some(2));
        // Rejoin keeps the slot.
        assert_eq!(r.join("ani", "Ani"), Some(1));
        assert_eq!(r.leave("ani"), Some(1));
        // Freed slot is reused.
        assert_eq!(r.join("cici", "Cici"), Some(1));
    }

    #[test]
    fn saturates_at_max_players() {
        let mut r = Roster::new();
        for i in 0..MAX_PLAYERS {
            assert_eq!(r.join(&format!("d{i}"), "p"), Some(i));
        }
        assert_eq!(r.join("extra", "p"), None);
    }
}
