//! Host/client session lifecycle: handshake, player roster, ABR, stats. Accepts transport role traits so it runs over loopback in tests (pattern: tether-session).
//!
//! Phase 1 scope: version-checked `Hello`/`HelloAck` handshake and the
//! player roster. Pairing (SPAKE2 via `pt-pairing`) and ABR land next.

use anyhow::{Context, Result, bail};
use pt_protocol::{ErrorCode, Msg, PROTOCOL_VERSION};
use pt_transport::SharedControl;

pub mod abr;
pub mod roster;

pub use abr::{AbrController, Report};
pub use roster::{MAX_PLAYERS, Roster};

/// What the host learned from a client's `Hello`.
#[derive(Debug, Clone)]
pub struct ClientHello {
    pub device_fp: String,
    pub name: String,
    pub want_audio: bool,
    /// True when the device is unknown and must complete PIN pairing.
    pub need_pin: bool,
}

/// Result of a client's `Hello`.
#[derive(Debug, Clone)]
pub struct HelloAck {
    pub version: u16,
    pub need_pin: bool,
}

/// Host side of the handshake, over any [`pt_transport::ControlChannel`].
pub struct HostSession {
    control: SharedControl,
    /// Device fingerprints trusted without PIN pairing.
    known_devices: Vec<String>,
    /// Hex fingerprint of the certificate the peer proved in the TLS
    /// handshake. When set, the `Hello`'s claimed `device_fp` must equal
    /// it — otherwise anyone could claim a trusted device's fingerprint
    /// and skip the PIN.
    peer_fp: Option<String>,
}

impl HostSession {
    pub fn new(control: SharedControl, known_devices: Vec<String>) -> Self {
        Self {
            control,
            known_devices,
            peer_fp: None,
        }
    }

    /// Requires the client's claimed `device_fp` to match the fingerprint
    /// of the certificate it authenticated with (hex, any case).
    pub fn with_peer_fp(mut self, peer_fp: String) -> Self {
        self.peer_fp = Some(peer_fp.to_ascii_lowercase());
        self
    }

    /// Receives `Hello`, answers `HelloAck` (or `Error` + bail).
    pub async fn accept(&self) -> Result<ClientHello> {
        let frame = self
            .control
            .recv()
            .await?
            .context("connection closed before Hello")?;
        let Msg::Hello {
            version,
            device_fp,
            name,
            want_audio,
        } = Msg::decode(&frame)?
        else {
            bail!("expected Hello as first message");
        };
        if version != PROTOCOL_VERSION {
            self.control
                .send(
                    &Msg::Error {
                        code: ErrorCode::VersionMismatch,
                        detail: format!("protocol v{PROTOCOL_VERSION} required"),
                    }
                    .encode(),
                )
                .await?;
            bail!("client version {version} != {PROTOCOL_VERSION}");
        }
        if let Some(peer) = &self.peer_fp
            && !peer.eq_ignore_ascii_case(&device_fp)
        {
            self.control
                .send(
                    &Msg::Error {
                        code: ErrorCode::Rejected,
                        detail: "device fingerprint does not match its certificate".into(),
                    }
                    .encode(),
                )
                .await?;
            bail!("client claimed device_fp {device_fp} but authenticated as {peer}");
        }
        let need_pin = !self
            .known_devices
            .iter()
            .any(|d| d.eq_ignore_ascii_case(&device_fp));
        self.control
            .send(
                &Msg::HelloAck {
                    version: PROTOCOL_VERSION,
                    need_pin,
                }
                .encode(),
            )
            .await?;
        Ok(ClientHello {
            device_fp,
            name,
            want_audio,
            need_pin,
        })
    }

    /// Host side of the PIN exchange: `PairSpake` ↔ `PairSpake`, then
    /// verify the client's `PairConfirm` and answer with ours. On a
    /// wrong PIN an `Error(PinWrong)` is sent before bailing.
    pub async fn pair(&self, pin: &str, t: &pt_pairing::Transcript) -> Result<()> {
        let frame = self
            .control
            .recv()
            .await?
            .context("connection closed before PairSpake")?;
        let Msg::PairSpake(msg_c) = Msg::decode(&frame)? else {
            bail!("expected PairSpake from client");
        };
        let (state, msg_h) = pt_pairing::Pairing::host(pin);
        self.control.send(&Msg::PairSpake(msg_h).encode()).await?;
        let frame = self
            .control
            .recv()
            .await?
            .context("connection closed before PairConfirm")?;
        let Msg::PairConfirm(mac_c) = Msg::decode(&frame)? else {
            bail!("expected PairConfirm from client");
        };
        let keys = state
            .finish(&msg_c, t)
            .context("malformed client SPAKE2 message")?;
        if !keys.check(true, &mac_c) {
            self.control
                .send(
                    &Msg::Error {
                        code: ErrorCode::PinWrong,
                        detail: "PIN confirmation failed".into(),
                    }
                    .encode(),
                )
                .await?;
            bail!("PIN confirmation failed (wrong PIN or MITM)");
        }
        self.control
            .send(&Msg::PairConfirm(keys.host_mac()).encode())
            .await?;
        Ok(())
    }

    pub fn control(&self) -> SharedControl {
        self.control.clone()
    }
}

/// Client side of the handshake.
pub struct ClientSession {
    control: SharedControl,
}

impl ClientSession {
    pub fn new(control: SharedControl) -> Self {
        Self { control }
    }

    /// Sends `Hello`, returns the host's `HelloAck` (or its `Error`).
    pub async fn hello(&self, device_fp: &str, name: &str, want_audio: bool) -> Result<HelloAck> {
        self.control
            .send(
                &Msg::Hello {
                    version: PROTOCOL_VERSION,
                    device_fp: device_fp.to_owned(),
                    name: name.to_owned(),
                    want_audio,
                }
                .encode(),
            )
            .await?;
        let frame = self
            .control
            .recv()
            .await?
            .context("connection closed before HelloAck")?;
        match Msg::decode(&frame)? {
            Msg::HelloAck { version, need_pin } => Ok(HelloAck { version, need_pin }),
            Msg::Error { code, detail } => bail!("host rejected: {code:?} ({detail})"),
            other => bail!("expected HelloAck, got {other:?}"),
        }
    }

    /// Client side of the PIN exchange (mirror of
    /// [`HostSession::pair`]). A wrong PIN surfaces as either a
    /// `PairConfirm` mismatch or the host's `Error(PinWrong)`.
    pub async fn pair(&self, pin: &str, t: &pt_pairing::Transcript) -> Result<()> {
        let (state, msg_c) = pt_pairing::Pairing::client(pin);
        self.control.send(&Msg::PairSpake(msg_c).encode()).await?;
        let frame = self
            .control
            .recv()
            .await?
            .context("connection closed before PairSpake")?;
        let Msg::PairSpake(msg_h) = Msg::decode(&frame)? else {
            match Msg::decode(&frame)? {
                Msg::Error { code, detail } => {
                    bail!("host rejected pairing: {code:?} ({detail})")
                }
                other => bail!("expected PairSpake, got {other:?}"),
            }
        };
        let keys = state
            .finish(&msg_h, t)
            .context("malformed host SPAKE2 message")?;
        self.control
            .send(&Msg::PairConfirm(keys.client_mac()).encode())
            .await?;
        let frame = self
            .control
            .recv()
            .await?
            .context("connection closed before PairConfirm")?;
        match Msg::decode(&frame)? {
            Msg::PairConfirm(mac_h) => {
                if keys.check(false, &mac_h) {
                    Ok(())
                } else {
                    bail!("host confirmation mismatch (MITM?)");
                }
            }
            Msg::Error { code, detail } => {
                bail!("pairing failed: {code:?} ({detail})")
            }
            other => bail!("expected PairConfirm, got {other:?}"),
        }
    }

    pub fn control(&self) -> SharedControl {
        self.control.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pt_transport::test_support::DuplexChannel;

    #[tokio::test]
    async fn hello_ack_known_device_no_pin() {
        let (host_end, client_end) = DuplexChannel::pair();
        let host = HostSession::new(host_end, vec!["fp-ani".into()]);
        let client = ClientSession::new(client_end);

        let (hello, ack) = tokio::join!(host.accept(), client.hello("fp-ani", "Ani", true),);
        let hello = hello.unwrap();
        let ack = ack.unwrap();
        assert_eq!(hello.device_fp, "fp-ani");
        assert!(hello.want_audio);
        assert_eq!(ack.version, PROTOCOL_VERSION);
        assert!(!ack.need_pin);
    }

    fn transcript() -> pt_pairing::Transcript {
        pt_pairing::Transcript {
            client_fp: [1; 32],
            host_fp: [2; 32],
            exporter: [3; 32],
        }
    }

    #[tokio::test]
    async fn pair_correct_pin_succeeds() {
        let (host_end, client_end) = DuplexChannel::pair();
        let host = HostSession::new(host_end, vec![]);
        let client = ClientSession::new(client_end);
        let t = transcript();

        let (h, c) = tokio::join!(host.pair("123456", &t), client.pair("123456", &t),);
        h.unwrap();
        c.unwrap();
    }

    #[tokio::test]
    async fn pair_wrong_pin_rejected() {
        let (host_end, client_end) = DuplexChannel::pair();
        let host = HostSession::new(host_end, vec![]);
        let client = ClientSession::new(client_end);
        let t = transcript();

        let (h, c) = tokio::join!(host.pair("123456", &t), client.pair("000000", &t),);
        assert!(h.is_err());
        assert!(c.is_err());
    }

    #[tokio::test]
    async fn spoofed_device_fp_is_rejected() {
        let (host_end, client_end) = DuplexChannel::pair();
        let host = HostSession::new(host_end, vec!["fp-ani".into()]).with_peer_fp("fp-evil".into());
        let client = ClientSession::new(client_end);
        let (hello, ack) = tokio::join!(host.accept(), client.hello("fp-ani", "Evil", true),);
        assert!(hello.is_err());
        assert!(ack.is_err());
    }

    #[tokio::test]
    async fn hello_ack_unknown_device_needs_pin() {
        let (host_end, client_end) = DuplexChannel::pair();
        let host = HostSession::new(host_end, vec![]);
        let client = ClientSession::new(client_end);

        let (hello, ack) = tokio::join!(host.accept(), client.hello("fp-new", "Budi", false),);
        assert_eq!(hello.unwrap().name, "Budi");
        assert!(ack.unwrap().need_pin);
    }
}
