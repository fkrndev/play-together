# Integration Plan — Play Together

Mapping komponen → sumber referensi → strategi. Prinsip: adaptasi desain,
bukan fork; impor kode hanya dari repo permissive (MIT/Apache); Rubylight
GPL-3.0 = study only.

| Komponen | Sumber utama | Sumber pendukung | Strategi |
|---|---|---|---|
| `protocol` wire format | QuickRemote qr-proto + conformance vectors | tether-protocol | Adaptasi pola: pure types, no I/O, test vectors |
| `transport` QUIC | QuickRemote qr-net (endpoint, tls, session) | tether-transport role traits, punktfunk-core/quic | Adaptasi; role traits untuk loopback testing |
| `pairing` SPAKE2 | QuickRemote qr-pair | punktfunk pairing | Adaptasi hampir langsung; WASM-compatible |
| `signaling` + `relay` | QuickRemote qr-relay | — | Adaptasi: rendezvous + UDP relay, satu binary atau dua |
| `discovery` mDNS | QuickRemote qr-net/discovery.rs | — | Adaptasi kecil |
| `capture` Windows | Tether tether-capture | desktop-streaming capture.rs, pf-capture | Tulis baru, pola trait + backend per API |
| `encoder` | Tether tether-codec | desktop-streaming nvenc-rs, pf-encode-win | Tulis baru; nvenc-rs bisa jadi dependency nyata |
| `decoder` + `render` | Tether tether-decode/render | — | Tulis baru (client Windows dulu) |
| `gpuconvert` | Tether tether-gpuconvert | — | Adaptasi D3D11 video processor path |
| `audio` | Tether tether-audio | QuickRemote qr-media (hanya konsep Opus) | Adaptasi: WASAPI → Opus → jitter buffer → cpal |
| `session` | Tether tether-session | punktfunk session/seats | Adaptasi + tambah player roster multi-client |
| `virtual-gamepad` | Punktfunk pf-inject (pad_pool, pad_slots, driver-proto) | Rubylight vgamepad (konsep, GPL) | Tulis baru mengikuti desain; spike driver di Phase 5 |
| `fec` | QuickRemote qr-fec | punktfunk fec-rs (Leopard) | Adaptasi reed-solomon-erasure dulu; Leopard nanti |
| `abr` | Tether AbrController | punktfunk abr/ | Adaptasi |
| Web client | QuickRemote web + qr-wasm + qr-host/web.rs | punktfunk/client-web | Adaptasi: WebTransport gateway + WASM |
| Android client | QuickRemote android + qr-ffi | punktfunk clients/android | Tulis baru di Phase 6, FFI ke crates bersama |

## Phase mapping (TODO.MD §8)

- Phase 1 (audit): selesai — docs/REPOSITORY_AUDIT.md.
- Phase 2 (host foundation): capture+encoder+audio dari pola Tether/
  Punktfunk; session single-client; input KM forwarding.
- Phase 3 (LAN): discovery mDNS + direct QUIC.
- Phase 4 (WAN): signaling-server + hole punching + relay-server dari pola
  QuickRemote; metrics.
- Phase 5 (multiplayer): session roster + virtual-gamepad pool (desain
  Punktfunk); multi-client fan-out + IDR-on-join.
- Phase 6 (clients): Windows native client (decoder/render/input capture);
  Web client (WebTransport+WASM); Android (FFI).
- Phase 7 (optimisasi): FEC tuning, ABR hysteresis, BBR experiment,
  frame pacing.
- Phase 8 (production): auth/access-levels (model Punktfunk guest
  approval), relay scaling, diagnostics, installer.

## Risiko terbesar

1. **Virtual gamepad driver Windows** — butuh signed driver (own-driver ala
   Punktfunk = effort besar; ViGEmBus retired). Mitigasi: spike awal Phase
   5; alternatif vJoy/fork ViGEm; evaluasi `SwDeviceCreate`+mailbox desain
   Punktfunk.
2. **Hole punching di CGNAT** — sebagian jaringan tidak bisa direct P2P;
   relay harus cukup baik (bandwidth + latency). Mitigasi: relay-cap
   config, metrics, accept relay-first saat punch cepat gagal.
3. **Multi-client encode fan-out** — satu encode, N pengirim: sinkronisasi
   IDR on join + per-client congestion. Mitigasi: pola IDR coalescing
   Tether; uji 4 client awal.
