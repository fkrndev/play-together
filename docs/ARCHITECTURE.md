# Play Together — Architecture

Status: draft, berdasarkan TODO.MD + hasil audit repo (docs/REPOSITORY_AUDIT.md).

Prinsip: WAN-first, LAN-compatible, P2P-first, relay fallback. Satu host
Windows menjalankan satu game; beberapa client melihat layar dan audio yang
sama; tiap client punya identitas pemain dan virtual gamepad sendiri.

## Workspace layout

Struktur mengikuti §6 TODO.MD, dikalibrasi ke batasan crate di referensi
(Tether: protocol tanpa I/O + role traits; Punktfunk: core bersama +
client/; QuickRemote: conformance-tested protocol + net crate).

```text
play-together/
├── apps/
│   ├── host/                  # Windows host executable (engine)
│   ├── client/                # Windows native client
│   ├── desktop/               # Tauri v2 shell (control plane, tray)
│   ├── signaling-server/      # rendezvous: registrasi host + introduksi
│   └── relay-server/          # UDP relay fallback (hanya ciphertext)
├── crates/
│   ├── protocol/              # wire types + framing, TANPA I/O
│   ├── transport/             # QUIC (quinn) + trait per-channel + loopback
│   ├── session/               # handshake, lifecycle, ABR, stats, player roster
│   ├── signaling/             # sisi peer dari protokol rendezvous
│   ├── discovery/             # LAN host discovery (mDNS)
│   ├── pairing/               # SPAKE2 PIN pairing (native + WASM)
│   ├── capture/               # DXGI Desktop Duplication / WGC
│   ├── encoder/               # NVENC / AMF / QSV / Media Foundation
│   ├── decoder/               # D3D11VA client decode
│   ├── gpuconvert/            # BGRA→NV12/P010 via D3D11 video processor
│   ├── render/                # presentasi client (D3D11/wgpu)
│   ├── audio/                 # WASAPI loopback → Opus → cpal
│   ├── input/                 # HID events, capture sisi client
│   ├── virtual-gamepad/       # pad slot pool + routing per player
│   ├── fec/                   # Reed-Solomon FEC untuk video datagram
│   ├── metrics/               # RTT/jitter/loss/bitrate/frame latency
│   └── security/              # device identity, sertifikat, keystore
├── clients/
│   ├── android/               # Kotlin + Rust FFI ke crates bersama
│   └── web/                   # TS + WASM (WebTransport ke host)
└── docs/
```

Catatan deviasi dari §6 TODO.MD:

- `congestion-control` dan `adaptive-bitrate` digabung ke `session/abr`
  (keduanya satu feedback loop; referensi: punktfunk-core/abr,
  tether-session AbrController).
- `nat-traversal` dipecah: `signaling` (rendezvous client) + logika hole
  punching di `transport` — NAT traversal QuickRemote adalah UDP punch
  simultan, bukan ICE/STUN/TURN penuh (lihat docs/NETWORKING.md).
- `virtual-gamepad` mengadopsi desain `PadSlotPool`/`PadSlotMap`/
  `PadIdentity` dari Punktfunk `pf-inject`: slot = nomor player yang dibaca
  game co-op; identity di-key ke fingerprint pairing.
- `discovery` (mDNS) diangkat jadi crate sendiri — LAN-first tanpa cloud.

## Frame pipeline (host Windows)

```text
game/desktop → DXGI Desktop Duplication (BGRA)
  → D3D11 ID3D11VideoProcessor BGRA→NV12/P010
  → encode by vendor: Intel→QSV, AMD→AMF, NVIDIA→NVENC, fallback Media Foundation
  → fragmentasi NAL + FEC shard → QUIC datagrams (unreliable)
```

Referensi: tether-capture/codec (DXGI + vendor select), desktop-streaming
(DXGI→nvenc-rs minimal), punktfunk pf-capture/pf-encode-win (production).

- Codec: H.264 floor → HEVC → AV1. Negosiasi probe-driven (iklan hanya apa
  yang lolos live probe — pola `tether-probe`), bukan tabel kemampuan.
- Audio: WASAPI loopback → Opus → datagram unreliable → jitter buffer →
  cpal playback (pola `tether-audio`).
- Fan-out N client: satu encode per sesi, fragment dikirim ke tiap client
  (model "shared screen" Punktfunk Play together — device pertama menentukan
  resolusi layar; device lain di-scale sisi client). Jika kapasitas
  encoder/bandwidth kurang, tolak client baru dengan diagnostik eksplisit.
- IDR on join: client baru memicu IDR coalesced (pola tether-session) supaya
  tidak memaksa keyframe beruntun saat banyak join bersamaan.

## Channel model (per koneksi QUIC, TLS 1.3)

| Channel | Pembuat | Isi |
|---|---|---|
| Control stream (bidirectional pertama) | client | handshake, session msgs, stats, roster |
| Input stream (unidirectional `0x01`) | client | InputEvent per session |
| Datagrams | dua arah | video (FEC-sharded), audio Opus, control ringan |

Referensi: QuickRemote `docs/protocol.md` v1.2 + conformance vectors,
tether-transport (role traits `ControlChannel`/`InputChannel`/`VideoChannel`
agar session logic testable via loopback channel tanpa jaringan).

## Multiplayer input

```text
client input → InputEvent (HID-style) → input stream → host
  → session memetakan client → player slot
  → virtual-gamepad pool: slot = player number
  → inject ke game (driver/OS-level virtual pad)
```

- Tiap client punya `PlayerIdentity` (dari pairing fingerprint, bukan IP).
- `PadSlotPool` host-wide meng-claim OS slot; `PadSlotMap` per-session
  memetakan wire pad index → slot; preferensi slot bisa operator-set
  ("Shares Player N" nanti).
- Keyboard/mouse dari client di-route ke desktop pointer host (bukan pad).
- Implementasi driver Windows: desain own-driver Punktfunk
  (`pf-driver-proto` + SwDeviceCreate + shared-memory mailbox) — spike di
  Phase 5. Alternatif MVP: fork ViGEmBus/vJoy.
- Batasan: game tetap harus mendukung local multiplayer.

## Connection strategy (lihat docs/NETWORKING.md)

1. LAN: mDNS discovery → direct QUIC ke alamat lokal. Tanpa cloud.
2. WAN: signaling server (rendezvous over QUIC) → tukar observed+local
   address → UDP hole punch simultan → direct QUIC end-to-end.
3. Fallback: session dialokasikan port relay; relay forward ciphertext saja.
   QUIC end-to-end tetap berlaku — relay tidak melihat plaintext.

## Pairing & security

- Device identity: self-signed ECDSA P-256 cert + keystore (pola qr-net
  identity/keystore + tether-pairing).
- Pairing: SPAKE2 PIN 6 digit; transcript di-bind ke fingerprint kedua
  device + TLS exporter; HMAC confirm; rate-limit percobaan.
  `crates/pairing` dibuat WASM-compatible dari awal agar web client memakai
  kode yang sama (pola qr-wasm).
- Host menyetujui device sekali; guest access = controller-only dengan
  expiry (model access-levels Punktfunk — cocok untuk "teman join sesekali").

## Client web

Browser tidak bisa QUIC mentah — jalur resmi: **WebTransport** (HTTP/3) ke
gateway di host, WASM core berbagi `pairing` + `fec` + `protocol`.
Referensi: `qr-host/src/web.rs` + `qr-wasm` + `quick-remote/web`.
WebRTC (str0m; webrtc-rs sudah unmaintained) hanya opsi jika WebTransport
terbukti kurang — keputusan dievaluasi di Phase 6.

## Out of scope / disengaja ditunda

- BUD/lowlat (EvoParseq): research only, terikat infra Parsec.
- Virtual display driver (pf-vdisplay-style): bagus untuk Phase lanjut,
  tidak dibutuhkan untuk shared-screen MVP (capture desktop yang berjalan).
- SFU: tidak relevan untuk model host→client langsung.
- Per-client virtual display (mode "Default" Punktfunk): model kita adalah
  satu layar bersama; virtual display bukan kebutuhan.
