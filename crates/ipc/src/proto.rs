//! JSON Lines protocol shared by the launcher and the engine. One line =
//! one object, `type` discriminates.

use serde::{Deserialize, Serialize};

/// Session parameters — mirrors `pt-client`'s CLI surface. Secrets such as
/// `pin` only ever travel this channel, never the command line.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionConfig {
    /// Direct `ip:port` dial — mutually exclusive with `signaling`/`host`.
    #[serde(default)]
    pub direct: Option<String>,
    /// Rendezvous server `ip:port`; requires `host`.
    #[serde(default)]
    pub signaling: Option<String>,
    /// `pt-xxxx` host id (rendezvous lookup, or LAN mDNS without signaling).
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default)]
    pub force_relay: bool,
    #[serde(default = "default_name")]
    pub name: String,
    #[serde(default)]
    pub watch: bool,
    #[serde(default)]
    pub show: bool,
    #[serde(default)]
    pub pad: bool,
    #[serde(default)]
    pub pad_index: Option<u32>,
    #[serde(default)]
    pub pin: Option<String>,
    #[serde(default)]
    pub identity_dir: Option<String>,
    /// Opt out of the shared text clipboard (both directions).
    #[serde(default)]
    pub no_clipboard: bool,
}

fn default_name() -> String {
    "player".into()
}

impl Default for SessionConfig {
    fn default() -> Self {
        Self {
            direct: None,
            signaling: None,
            host: None,
            force_relay: false,
            name: default_name(),
            watch: false,
            show: false,
            pad: false,
            pad_index: None,
            pin: None,
            identity_dir: None,
            no_clipboard: false,
        }
    }
}

impl SessionConfig {
    /// Cheap structural validation before the engine spends sockets on it.
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.direct.is_some() && (self.host.is_some() || self.signaling.is_some()) {
            return Err("direct conflicts with host/signaling");
        }
        if self.signaling.is_some() && self.host.is_none() {
            return Err("signaling requires host");
        }
        if self.force_relay && self.signaling.is_none() {
            return Err("force_relay requires signaling");
        }
        if self.direct.is_none() && self.host.is_none() {
            return Err("need direct addr or host id");
        }
        Ok(())
    }
}

/// Launcher → engine.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToEngine {
    StartSession { config: SessionConfig },
    StopSession,
    GetStatus,
    /// mDNS scan for LAN hosts.
    Discover,
}

/// Coarse session lifecycle states reported to the launcher.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    Idle,
    Connecting,
    Connected,
    Disconnected,
    Error,
}

/// Low-frequency live telemetry (~1 Hz, droppable).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LiveStats {
    pub fps: f32,
    pub latency_ms: f32,
    pub decode_ms: f32,
    pub loss_permille: u32,
    pub rtt_ms: u32,
    pub bitrate_kbps: u32,
    pub resolution: Option<(u32, u32)>,
}

/// One LAN host found by `Discover`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostInfo {
    pub host_id: String,
    pub addrs: Vec<String>,
    pub name: Option<String>,
}

/// Rolled-up numbers emitted once when a session ends.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SessionSummary {
    pub duration_secs: f64,
    pub frames: u64,
    pub concealed: u64,
    pub avg_latency_ms: f32,
    pub avg_decode_ms: f32,
    pub peak_latency_ms: f32,
}

/// Engine → launcher.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FromEngine {
    EngineReady { version: String },
    State {
        state: SessionState,
        #[serde(default)]
        detail: Option<String>,
    },
    Stats(LiveStats),
    Hosts { hosts: Vec<HostInfo> },
    SessionSummary(SessionSummary),
    Error { message: String },
}

impl FromEngine {
    pub fn state(s: SessionState) -> Self {
        Self::State { state: s, detail: None }
    }
    pub fn err(e: impl std::fmt::Display) -> Self {
        Self::Error { message: e.to_string() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let m = ToEngine::StartSession {
            config: SessionConfig {
                direct: Some("192.168.1.2:9777".into()),
                pin: Some("1234".into()),
                show: true,
                ..Default::default()
            },
        };
        let line = serde_json::to_string(&m).unwrap();
        let back: ToEngine = serde_json::from_str(&line).unwrap();
        match back {
            ToEngine::StartSession { config } => {
                assert_eq!(config.pin.as_deref(), Some("1234"));
            }
            _ => panic!(),
        }
        let out: FromEngine = serde_json::from_str(
            r#"{"type":"state","state":"connected"}"#,
        )
        .unwrap();
        assert!(matches!(out, FromEngine::State { state: SessionState::Connected, .. }));
    }

    #[test]
    fn validation() {
        let c = SessionConfig {
            direct: Some("a".into()),
            host: Some("h".into()),
            ..Default::default()
        };
        assert!(c.validate().is_err());
        let c = SessionConfig {
            signaling: Some("s".into()),
            host: Some("h".into()),
            ..Default::default()
        };
        assert!(c.validate().is_ok());
    }
}
