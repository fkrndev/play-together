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
    /// device_fp → id of the live session that currently owns the slot.
    /// A device that reconnects takes ownership; the stale session's later
    /// `leave_session` must not evict it.
    owners: std::collections::HashMap<String, u64>,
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
        self.owners.remove(device_fp);
        Some(self.players.remove(at).slot)
    }

    /// Like [`join`](Self::join), recording `session` as the slot's owner.
    pub fn join_session(&mut self, device_fp: &str, name: &str, session: u64) -> Option<u8> {
        let slot = self.join(device_fp, name)?;
        self.owners.insert(device_fp.to_owned(), session);
        Some(slot)
    }

    /// Like [`leave`](Self::leave), but only when `session` still owns the
    /// slot (a reconnect from the same device has taken it over otherwise).
    pub fn leave_session(&mut self, device_fp: &str, session: u64) -> Option<u8> {
        if self.owners.get(device_fp).is_some_and(|o| *o != session) {
            return None;
        }
        self.leave(device_fp)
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
    fn stale_session_does_not_evict_reconnect() {
        let mut r = Roster::new();
        assert_eq!(r.join_session("ani", "Ani", 1), Some(0));
        // Same device reconnects on session 2 before session 1 is reaped.
        assert_eq!(r.join_session("ani", "Ani", 2), Some(0));
        assert_eq!(r.leave_session("ani", 1), None);
        assert_eq!(r.slot_of("ani"), Some(0));
        assert_eq!(r.leave_session("ani", 2), Some(0));
        assert_eq!(r.slot_of("ani"), None);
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
