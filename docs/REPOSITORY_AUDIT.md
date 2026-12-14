# Repository Audit — Play Together

Tanggal audit: 2026-12-14
Sumber: clone shallow dari 6 repo referensi di `reference/` (TODO.MD §4)
ditambah 1 temuan riset (punktfunk). Repo yang ditinjau-tapi-ditolak ada
di section 7.

Ringkasan lisensi dan reusability. Detail per repo di bawah.

| Repo | License | Ukuran (.rs) | Role | Verdict |
|---|---|---|---|---|
| **Punktfunk** | MIT OR Apache-2.0 | ~5600 files | **Temuan baru — referensi terlengkap** | **Primary reference** untuk shared-screen multiplayer, pad pool, driver, transport |
| Rubylight | **GPL-3.0-only** | ~2939 | Windows host reference | Study only — copyleft, jangan copy kode |
| QuickRemote | MIT OR Apache-2.0 | ~93 | Networking reference | **Reuse candidate utama** untuk WAN layer (rendezvous/relay/pairing/WebTransport) |
| Tether | MIT / Apache-2.0 | ~175 | Modular engine reference | Blueprint pemisahan crate yang bersih |
| EvoParseq | MIT | ~168 | BUD research | Research only — client Parsec, butuh infra Parsec |
| desktop-streaming | MIT OR Apache-2.0 | ~100 | DXGI + WebRTC reference | Referensi minimalis path Windows→browser |
| webrtc-rs/sfu | MIT OR Apache-2.0 | ~16 | Optional SFU | Optional, hanya jika pakai WebRTC browser client |

---

## 1. Rubylight — `reference/Rubylight`

**License: GPL-3.0-only** (copyleft kuat). Meng-copy atau mengadaptasi kode akan
mewajibkan Play Together rilis GPL. Gunakan hanya untuk mempelajari desain,
bukan sebagai dependensi atau sumber kode.

Rubylight adalah host game-streaming Windows skala penuh (kompatibel
Sunshine/Moonlight, fork dari lini Apollo) dengan client Android sendiri
(Nightjar). Workspace-nya besar: `rust/core/{crypto,config,media-policy,
input-policy,session}`, `rust/windows/{abi,pnp,graphics,display,io}`,
`rust/host{,/stream,/webrtc,/web}`, plus driver Windows sendiri.

Yang layak dipelajari (konsep, bukan kode):

- `rust/drivers/rubylight-vdisplay` dan `rubylight-vgamepad` — driver
  virtual display dan virtual gamepad signed buatan sendiri (toolchain WDK,
  workspace terpisah). Ini membuktikan pendekatan "own driver" feasible dan
  relevan untuk `virtual-gamepad` crate kita, tapi implementasinya harus
  ditulis ulang atau diganti solusi lain (ViGEmBus sudah berhenti; alternatif:
  HidHide/vJoy, atau driver sendiri).
- `rust/host/stream` — orkestrasi session/display/controller per pemain
  (`controller_sessions.rs`, `display_session/`, `internet_play/`).
- Transport-nya memakai `rusty_enet` yang di-patch, bukan QUIC — keputusan
  yang perlu dicatat saat membandingkan transport.
- `NOTICE`, `docs/`, `rust/PERFORMANCE.md` — berguna untuk ekspektasi
  latency budget Windows.

Risiko: codebase sangat besar dan ber-evolusi cepat; audit mendalam mahal.
Perlakukan sebagai "bagaimana host production-grade menstruktur diri", bukan
sumber implementasi.

## 2. QuickRemote — `reference/quick-remote`

**License: MIT OR Apache-2.0** — aman untuk dijadikan dependensi/adaptasi.

Workspace Rust ramping dan modern (edition 2024), dengan Android client
(Gradle/Kotlin) dan **web client** (`web/` + `qr-wasm`). Struktur crate:

- `qr-proto` — wire protocol v1.2 yang terdokumentasi penuh di
  `docs/protocol.md`, plus conformance test vectors di
  `conformance/vectors.json`. Model bagus untuk `crates/protocol` kita.
- `qr-net` — QUIC (quinn 0.11, rustls, TLS 1.3 self-signed ECDSA P-256),
  `discovery.rs` (mDNS via `mdns-sd` → LAN discovery), `rendezvous.rs`
  (server-mediated session setup), `session.rs`, `pairing.rs`,
  `identity.rs`/`keystore.rs` (device cert + trust store).
- `qr-pair` — **SPAKE2 PIN pairing**: 6-digit PIN, transcript di-bind ke
  fingerprint sertifikat kedua sisi + TLS exporter, rate-limit 5
  percobaan/menit. Persis pola "secure pairing" yang dibutuhkan Phase 8 kita,
  dan bisa dipakai dari awal.
- `qr-relay` — binary relay standalone (fallback path kita).
- `qr-fec` — Reed-Solomon FEC (`reed-solomon-erasure`) untuk datagram video.
- `qr-media` — pipeline media berbasis **GStreamer** (bukan hw-native
  Windows path). Ini kelemahan terbesarnya untuk kasus kita: capture/encode
  Windows production perlu DXGI + D3D11, bukan GStreamer.
- `qr-latency`, `qr-clip` (clipboard), `qr-win`, `qr-ffi` (binding Android).

Verdict: **kandidat terkuat untuk dijadikan dasar network/session layer**.
QUIC datagram channel model (control stream + input stream + datagram),
rendezvous + relay + mDNS discovery, dan SPAKE2 pairing persis sesuai
kebutuhan WAN-first + LAN-compatible di TODO.MD §3. Media pipeline-nya
jangan diadopsi — pakai path ala Tether/desktop-streaming.

## 3. Tether — `reference/tether`

**License: MIT** (LICENSE file) / `Apache-2.0 OR MIT` di Cargo.toml — aman.

Remote desktop low-latency pre-MVP, LAN-only, hardware-codec-only. Poin
utamanya adalah **pemisahan crate yang hampir 1:1 dengan proposal §6**:

| Tether | Play Together (usulan) |
|---|---|
| `tether-protocol` (pure types, no I/O) | `protocol` |
| `tether-transport` (quinn + role traits `ControlChannel`/`InputChannel`/`VideoChannel`) | `transport` |
| `tether-capture` (DXGI/SCK/PipeWire/test pattern) | `capture` |
| `tether-codec` / `tether-decode` | `encoder` / `decoder` |
| `tether-session` (handshake, ABR, stats) | `session` + `adaptive-bitrate` |
| `tether-pairing`, `tether-ipc`, `tether-input` | `session`, shell IPC, `input` |
| `tether-audio` (Opus + cpal) | `audio` |

Pola desain yang layak ditiru:

- **Protocol crate tanpa I/O** — kontrak wire murni, bisa diuji conformance.
- **Role traits pada transport** — `HostSession`/`ClientSession` menerima
  `Arc<dyn ControlChannel>` sehingga session logic bisa diuji via loopback
  channel tanpa jaringan. Ini kunci testability kita.
- **Probe-driven codec negotiation** — tiap sisi hanya mengiklankan apa yang
  sudah dibuktikan lewat live probe (`tether-probe`), bukan asumsi dari
  tabel kemampuan.
- Path Windows-nya lengkap: DXGI Desktop Duplication → `ID3D11VideoProcessor`
  BGRA→NV12/P010 → encode by vendor (Intel→QSV, AMD→AMF, NVIDIA→NVENC,
  Media Foundation fallback) → D3D11VA decode → native D3D11 render. Ini
  blueprint langsung untuk Phase 2 host kita.
- `tether-shell` (Tauri tray, IPC JSON-lines ke engine) — pola untuk
  `apps/desktop` kita.

Keterbatasan: tidak ada NAT traversal/signaling/relay (LAN direct only,
client jalan dengan host IP), single client orientation, tidak ada multi-
player input routing. Gap WAN kita harus diisi dari QuickRemote/desain sendiri.

## 4. EvoParseq — `reference/EvoParseq`

**License: MIT** (root + vendored `lowlat-*` crates juga MIT).

Peringatan dari README: dikembangkan dengan AI assistance berat — audit kode
tetap wajib. Yang terpenting: **ini client, bukan host**. EvoParseq
terhubung ke host Parsec yang belum dimodifikasi; implementasi BUD-nya ada di
`src-native/crates/bud` sebagai adapter tipis di atas crate vendored
`lowlat-client`/`lowlat-net`/`lowlat-core`/`lowlat-crypto` (reverse-engineered
Parsec protocol oleh nomi-san).

Konsekuensi untuk kita:

- BUD di sini **tidak bisa dipakai sebagai transport** — protokolnya
  terikat ke wire format Parsec (signaling, crypto, session) dan diasumsikan
  butuh akun/infra Parsec. Sesuai catatan TODO.MD §4.4.
- Yang masih layak dipelajari: `crates/socket-qos` (QoS marking untuk UDP —
  ada `docs/windows-tcp-qos.md`), pendekatan reliability/ordering di
  lowlat-net sebagai bahan bandingan saat merancang FEC/reliability kita,
  dan pemisahan `native-core` vs UI shell.
- `docs/code-audit-2026-11-16.md` dan `native-core.md` berguna untuk
  memahami batasan reuse.

Verdict: tetap **research-only**. Jangan jadikan dependensi; jangan asumsikan
BUD membantu roadmap — QUIC+datagrams (Tether/QuickRemote) atau webrtc-rs
sudah menutupi kebutuhan transport dengan jejak legal yang bersih.

## 5. desktop-streaming — `reference/desktop-streaming`

**License: MIT OR Apache-2.0** (termasuk submodule `nvenc-rs`,
`webrtc-helper`, `client-android`).

Satu binary server Windows kecil: DXGI Desktop Duplication → `nvenc-rs`
(NVIDIA only) → fragmentasi NAL → `webrtc-rs` → browser client di port 9090,
signaling via WebSocket. Latency klaim ~50 ms (16 encoder + <1 network +
~33 decode browser).

- **Berguna sebagai bukti minimal**: path DXGI→NVENC→WebRTC→browser itu
  ~100 file Rust. Referensi langsung untuk "browser client" kita kalau
  memilih WebRTC di sisi client web.
- Input via `InjectSyntheticPointerInput` (touch/pen passthrough).
- Keterbatasan: hanya NVENC (tidak ada AMF/QSV), tidak ada audio, tidak ada
  gamepad, signaling WebSocket tanpa TLS/auth (ada di TODO repo mereka).
- `nvenc-rs` adalah binding NVENC mandiri yang bersih — bisa dijadikan
  dependensi nyata untuk encoder NVIDIA kita, atau dibandingkan dengan
  path FFmpeg/di `tether-codec`.

## 6. Punktfunk — `reference/punktfunk` (tambahan hasil riset)

**License: MIT OR Apache-2.0** — aman untuk dijadikan dependensi/adaptasi.

Remote desktop + game streaming production-grade (16k commits), host
Linux/Windows/macOS, client Windows/Linux/Android/Apple/CLI/browser
(`punktfunk/client-web` repo terpisah). Yang paling penting: **fitur "Play
together" bawaan persis sama dengan model Play Together kita** — beberapa
device connect ke satu host, melihat layar yang sama, mendengar audio yang
sama, dan tiap controller menjadi player sendiri dengan opsi "Shares
Player N" (docs `(guide)/(host)/play-together.md`).

Struktur yang relevan:

- `crates/core/punktfunk-core` — shared protocol/transport: `quic/`
  (QUIC satu port UDP), `tls/`, `packet/`, `fec/` (GF(2^16) Leopard-RS +
  AES-GCM media plane), `abr/`, `audio/`, `input/`, `session/`,
  `discovery`, `fp` (fingerprint), SPAKE2 PIN pairing.
- `crates/host/pf-inject` — input injection lengkap. `inject/pad_pool.rs`
  adalah jawaban untuk multiplayer input kita: `PadSlotPool` mengelola
  slot virtual-pad OS-level per host, `PadSlotMap` memetakan wire-index
  per session ke slot, `PadIdentity` di-key ke fingerprint pairing +
  preferred player slot — slot = nomor player yang dibaca game co-op.
- `crates/host/pf-driver-proto` — kontrak binary ke driver Windows
  sendiri (shared-memory mailbox `Global\pfxusb-boot-<i>`,
  `SwDeviceCreate`). `pf-vdisplay` adalah driver IddCx signed yang bahkan
  punya encode plane sendiri; gamepad pakai mekanisme serupa.
- `crates/host/pf-capture`, `pf-encode*`, `pf-gpu`, `pf-frame`,
  `pf-seats`/`punktfunk-seats` — capture/encode worker, multi-client
  sessions ("seats"), konfigurasi.
- `clients/` — referensi client native (windows, linux, android, apple,
  decky/Steam Deck, cli, session) + web client di repo `client-web`.

Gap relatif TODO.MD: **tidak ada NAT traversal/signaling/relay** —
akses internet didelegasikan ke Tailscale machine-sharing, Porthole
(Steam), atau port forwarding manual. Layer WAN (signaling + ICE/STUN +
TURN relay) tetap harus dibangun sendiri mengikuti pola QuickRemote.

Verdict: **referensi utama baru** — menggeser Tether sebagai blueprint
karena sama domainnya (game streaming + shared-screen multiplayer) dan
jauh lebih matang. Untuk WAN layer tetap QuickRemote; untuk keputusan
"adaptasi vs tulis sendiri", kode ini cukup besar sehingga lebih realistis
dipakai sebagai referensi desain daripada diimpor utuh.

## 7. Repo lain yang ditinjau dan ditolak

- **Fernsicht** (github.com/firsttris/fernsicht) — Rust, low-latency,
  PIN pairing, browser viewer. Tapi **AGPL-3.0** (copyleft) dan
  Linux-only (KMS capture). Skip.
- **Moonshine** (github.com/hgaiser/moonshine) — Rust, Moonlight
  protocol, gamepad per stream. **Linux-only**, Vulkan video encode.
  Konsep "gamepad per stream" menarik tapi tidak ada Windows host. Skip.
- **games-on-whales/wolf** — multi-session streaming ke Moonlight
  client, virtual input via `inputtino` (uinput). **C++**, Linux/Docker
  only, protokol Moonlight. Skip.
- **Sunshine/Apollo (lini Rubylight)** — C++/GPL-3. Rubylight sudah
  mewakili keluarga ini. Skip tambahan.
- **webrtc-rs/webrtc** — crate yang dipakai desktop-streaming sudah
  tidak terawat (org diarsipkan). Kalau butuh WebRTC untuk browser,
  kandidat yang terawat adalah `str0m` — tapi lihat rekomendasi: jalur
  WebTransport ala QuickRemote lebih sederhana untuk kasus kita.

## 8. webrtc-rs/sfu — `reference/sfu`

**License: MIT OR Apache-2.0.** Library crate kecil (room, demuxer,
forwarder, rtcp_forwarder). Bukan aplikasi — dipakai kalau nanti kita
butuh distribusi media ke banyak browser client tanpa membebani host.

Verdict: **optional**. Arsitektur §5 kita adalah host→client langsung; SFU
hanya relevan jika jumlah penonton browser melebihi kapasitas uplink/encoder
host. Simpan sebagai opsi, jangan masukkan ke roadmap inti.

---

## Rekomendasi gabungan

1. **Blueprint struktur**: gabungkan batasan crate Tether (protocol tanpa
   I/O, transport role traits, session terpisah, probe-driven negotiation)
   dengan contoh production Punktfunk (core bersama + pf-* host crates +
   clients/). Struktur §6 TODO.MD sudah searah — tinggal adopsi konvensi
   ini. Punktfunk juga yang paling dekat semantiknya: mode "Play
   together"-nya persis model satu layar + satu controller per player.
2. **WAN layer (gap terbesar semua referensi)**: baik Tether maupun
   Punktfunk sengaja tidak punya NAT traversal — hanya QuickRemote yang
   punya rendezvous + relay + mDNS discovery + SPAKE2 PIN pairing
   (qr-net + qr-pair + qr-relay + qr-proto + conformance vectors). Ini
   pola yang diadaptasi untuk `signaling`, `nat-traversal`, dan relay
   fallback. Untuk ICE/STUN/TURN native di Rust: `webrtc-rs` sudah
   diarsipkan — evaluasi `str0m` (WebRTC, punya ICE lengkap) atau STUN
   client minimal + TURN relay sendiri.
3. **Browser client**: QuickRemote membuktikan jalur yang lebih sederhana
   daripada WebRTC — gateway WebTransport (HTTP/3) di host + WASM core
   yang berbagi SPAKE2 pairing dan FEC reassembly dengan client native.
   Satu protokol untuk semua client; WebRTC/str0m tetap opsi cadangan.
4. **Windows media path**: DXGI dup → D3D11 video processor →
   vendor-selected encode (referensi: tether-capture/codec,
   desktop-streaming+nvenc-rs, dan pf-capture/pf-encode-win Punktfunk).
   Prioritas H.264/HEVC; AV1 nanti.
5. **Virtual gamepad**: Punktfunk `pf-inject` adalah referensi paling
   lengkap — `PadSlotPool`/`PadSlotMap`/`PadIdentity` memetakan pad
   per-session ke slot player, dengan protokol driver sendiri
   (`pf-driver-proto` + `SwDeviceCreate` + shared-memory mailbox). Ini
   membuktikan own-driver feasible *dan* permissively licensed — tiru
   desainnya untuk `virtual-gamepad` + `input` crates. Alternatif lebih
   ringan untuk MVP: driver pihak ketiga (fork ViGEmBus/vJoy) — tapi
   per-device player routing tetap mengikuti pola pad_pool.
6. **Jangan** mengadopsi: GStreamer media path (QuickRemote), BUD/lowlat
   (EvoParseq), rusty_enet (Rubylight), kode Rubylight apa pun (GPL),
   webrtc-rs/webrtc (unmaintained) — untuk browser pakai WebTransport atau
   `str0m`.
7. **Transport decision**: QUIC/quinn untuk native client (ketiga
   referensi utama — Tether, QuickRemote, Punktfunk — sepakat). Untuk
   browser: WebTransport (bukan WebRTC) agar satu protokol dipakai semua
   client — kecuali ada kebutuhan P2P browser penuh nanti.
8. Lisensi target kita: MIT OR Apache-2.0 aman terhadap semua kandidat
   reuse (Punktfunk, QuickRemote, Tether, desktop-streaming, sfu,
   EvoParseq) selama Rubylight tetap study-only.
