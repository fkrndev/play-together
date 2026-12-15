# Play Together

Peer-to-peer game streaming. One PC runs the game; friends watch the
screen and play along with touch, mouse/keyboard, or a virtual gamepad
each — over LAN or the internet.

## How it works

```
host PC ──register──▶ signaling server (rendezvous)
   ▲                      │
   └──── NAT punch ───────┘  client looks up the 8-char code
        (relay fallback)     → direct QUIC P2P media path
```

- The host captures the desktop (DXGI), encodes H.264/HEVC with AMF or
  Media Foundation, and streams video shards (FEC) + Opus audio over QUIC.
- The client decodes with hardware codecs, renders, and sends input back
  (mouse, keyboard, per-client virtual gamepad via ViGEm).
- Pairing uses a 4-digit PIN through SPAKE2; trusted devices skip the PIN.
- Hosts are identified by an **8-character code** (e.g. `u5nuuadh`)
  derived from their identity key — no IP addresses, no port forwarding.
- Text clipboards sync both ways while a session runs (host ⇄ every
  client). One app's audio can be excluded from the shared stream
  (`--exclude-audio`, Windows 11+) while the host still hears it.
- Host flags worth knowing: `--bitrate <Mbps>` (target + ABR cap),
  `--fps`, `--codec h264|hevc`, `--allow kbd,pad`, `--exclude-audio`.

## Components

| Path | Role |
|---|---|
| `apps/launcher` | Tauri shell — the app users see: share this PC / join a friend |
| `apps/host` | Windows host engine (`pt-host`) — capture, encode, serve |
| `apps/client` | Windows client engine (`pt-client`) — driven by the launcher over IPC |
| `apps/signaling-server` | Rendezvous server (registration + NAT-punch introductions) |
| `apps/relay-server` | UDP relay fallback for un-punchable NATs (ciphertext only) |
| `apps/android` | Android client (MediaCodec decode, touch/gamepad overlay) |
| `crates/*` | Shared libraries: protocol, transport, security, signaling, fec, encoder/decoder, capture, render, input, audio, virtual-gamepad, session, discovery, pairing, ipc, metrics |

## Rendezvous server

Clients have the rendezvous address compiled in (`signal.id-chess.my.id`)
— end users never see or configure it, and shipped clients can't be
repointed at third-party servers. The server only brokers introductions
and, when hole punching fails, relays encrypted datagrams; it never sees
plaintext media.

To run your own (for development):

```bash
cargo run --release -p pt-signaling-server -- \
  --listen 0.0.0.0:9776 --public-ip <your-ip>
```

## Build

Requires Rust 1.90+ (edition 2024).

```bash
cargo build --release -p pt-launcher -p pt-host -p pt-client
```

The launcher (`apps/launcher`) also needs Node for its Svelte frontend:

```bash
cd apps/launcher && npm install && npm run build
cargo build --release -p pt-launcher
```

### Android client

The APK ships `armeabi-v7a`, `arm64-v8a`, and `x86_64` (many entry-level
devices run 32-bit Android) — build **all three** ABIs or a stale `.so`
silently packages in:

```bash
cargo ndk -t armeabi-v7a -t arm64-v8a -t x86_64 \
    -o target/android-jni build --release -p pt-android
cd apps/android && gradle assembleDebug
```

## Usage

**Share your PC:** open the launcher → **MULAI BERBAGI** → it shows an
8-character code and a PIN. Send both to your friend.

**Join a friend:** open the app (desktop launcher or Android) → enter the
code + PIN → connect. No servers, IPs, or ports to configure.

`pt-host` can also run headless for testing:

```bash
pt-host --stream --source dxgi --pin 1234 --name my-pc \
  --signaling signal.id-chess.my.id:9776
```

## License

MIT OR Apache-2.0
