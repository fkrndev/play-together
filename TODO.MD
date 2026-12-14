# Play Together

**Open-source multiplayer game streaming platform built with Rust.**

Play Together adalah aplikasi game streaming multiplayer yang memungkinkan satu PC Windows berperforma tinggi menjalankan game, kemudian membagikan tampilan dan audio game tersebut kepada beberapa pemain melalui jaringan lokal maupun internet.

Konsepnya terinspirasi dari Parsec, dengan fokus pada low-latency streaming, konektivitas lintas kota, dan dukungan multiplayer melalui virtual gamepad untuk setiap pemain.

> **Project Status:** Research & Architecture Planning  
> Belum merupakan produk siap produksi. Repository referensi perlu diaudit sebelum integrasi dan implementasi.

---

## 1. Project Vision

Membangun platform multiplayer game streaming yang memungkinkan:

- Satu PC Windows menjadi host dan menjalankan game.
- Beberapa pemain bergabung dari perangkat berbeda.
- Pemain dapat berada di jaringan LAN yang sama atau di kota dan lokasi berbeda.
- Pemain menggunakan Android, Windows, atau browser sebagai client.
- Setiap pemain memiliki kontrol gamepad virtual masing-masing.
- Video dan audio dikirim secara real-time dengan latensi serendah mungkin.

### Networking Priority

**WAN-first, LAN-compatible.**

Koneksi antar kota melalui internet merupakan prioritas pengembangan utama. LAN tetap didukung sebagai jalur koneksi langsung dengan overhead dan latensi seminimal mungkin.

| Mode | Prioritas | Deskripsi |
|---|---|---|
| WAN / Internet | Primary | Koneksi pemain dari kota atau jaringan berbeda |
| P2P | Primary | Koneksi langsung antar host dan client |
| LAN | Supported | Koneksi langsung melalui jaringan lokal |
| Relay | Fallback | Jalur alternatif ketika P2P gagal |

Aplikasi harus mampu mendeteksi kondisi jaringan dan memilih jalur koneksi yang sesuai secara otomatis.

---

## 2. Core Features

### 2.1 Windows Host

- Menjalankan game secara lokal.
- Desktop capture menggunakan Windows Graphics Capture atau DXGI.
- GPU-accelerated video encoding.
- Mendukung NVIDIA NVENC, AMD AMF, dan Intel QSV jika tersedia.
- System audio capture.
- Multiple client connections.
- Per-player input routing.
- Virtual gamepad management.
- Session management.
- Real-time network statistics.

### 2.2 Client Applications

Target platform:

- Windows Desktop.
- Android.
- Web Browser.

Fitur client:

- Join session menggunakan pairing code atau invitation.
- Hardware video decoding jika tersedia.
- Audio playback menggunakan Opus.
- Touchscreen gamepad.
- Keyboard dan mouse input.
- Physical controller support.
- Adjustable resolution, FPS, dan bitrate.
- Network quality indicator.

### 2.3 Multiplayer Input

Setiap client harus mempunyai identitas pemain dan input device yang independen.

Contoh:

| Player | Device | Virtual Controller |
|---|---|---|
| Player 1 | Host PC | Gamepad 1 |
| Player 2 | Android | Gamepad 2 |
| Player 3 | Windows PC | Gamepad 3 |
| Player 4 | Browser | Gamepad 4 |

Input dari setiap pemain harus diteruskan ke virtual gamepad yang sesuai.

Catatan: Game yang dijalankan tetap harus mendukung local multiplayer atau split-screen. Sistem input tidak otomatis mengubah game single-player menjadi multiplayer.

---

## 3. Networking Architecture

Networking merupakan bagian terpenting proyek ini.

Targetnya bukan hanya membuat streaming bekerja pada jaringan lokal, tetapi memastikan pemain dari berbagai kota dapat bergabung dengan pengalaman yang stabil.

### 3.1 Connection Strategy

Prioritas koneksi:

1. Direct LAN connection.
2. Direct P2P connection melalui internet.
3. TURN atau dedicated relay fallback.

LAN tidak membutuhkan koneksi ke relay server apabila host dan client dapat berkomunikasi langsung.

Untuk WAN, sistem menggunakan signaling, ICE/STUN, dan NAT traversal untuk mencoba membangun koneksi langsung.

Jika koneksi langsung gagal, sistem dapat menggunakan relay.

### 3.2 Networking Components

| Component | Responsibility |
|---|---|
| Signaling | Session negotiation dan player discovery |
| STUN | Public address discovery |
| ICE | Candidate gathering dan connection selection |
| NAT Traversal | Membantu membangun P2P connection |
| TURN | Relay fallback |
| QUIC / UDP | Data transport |
| Congestion Control | Mengatur pengiriman data |
| FEC | Mengurangi dampak packet loss |
| Adaptive Bitrate | Menyesuaikan bitrate dengan jaringan |

### 3.3 Transport Strategy

Transport harus dibuat modular agar beberapa pendekatan dapat dibandingkan.

Kandidat:

- QUIC menggunakan `quinn`.
- WebRTC menggunakan `webrtc-rs`.
- Custom UDP transport.
- BUD protocol sebagai referensi penelitian dari implementasi EvoParseq.

BUD merupakan protokol proprietary Parsec. Implementasinya dalam EvoParseq perlu diperiksa untuk mengetahui ketergantungan terhadap infrastruktur dan layanan Parsec.

Jangan menggabungkan BUD dan QUIC secara langsung. Buat abstraction layer agar transport dapat dipilih dan diuji secara terpisah.

### 3.4 LAN Optimization

Ketika host dan client berada di jaringan lokal:

- Deteksi host melalui LAN discovery.
- Utamakan koneksi langsung menggunakan alamat lokal.
- Hindari TURN relay.
- Hindari ketergantungan pada cloud signaling jika sesi dapat dibentuk secara lokal.
- Gunakan pengaturan bitrate dan resolusi yang sesuai.
- Minimalkan buffering untuk mengurangi input latency.

### 3.5 WAN Optimization

Ketika pemain berada di jaringan berbeda:

- Gunakan signaling untuk menemukan host.
- Gunakan ICE/STUN untuk NAT traversal.
- Prioritaskan koneksi P2P langsung.
- Gunakan TURN ketika direct connection gagal.
- Implementasikan congestion control.
- Gunakan adaptive bitrate.
- Terapkan packet-loss handling dan FEC.
- Pantau RTT, jitter, packet loss, bitrate, dan frame latency.

---

## 4. Reference Repositories

Repository berikut menjadi referensi untuk membangun sistem. Tidak semuanya harus digabungkan secara langsung.

Setiap repository harus melalui audit source code, lisensi, dependensi, platform support, dan kelengkapan fitur.

### 4.1 Rubylight

**Role:** Windows Game Streaming Host Reference

Repository: https://github.com/RamazanKara/Rubylight

Komponen yang perlu diteliti:

- Windows desktop capture.
- GPU hardware encoding.
- Audio capture.
- Virtual display.
- Virtual gamepad.
- FEC.
- Adaptive bitrate.
- Input forwarding.

**Target penggunaan:** Referensi implementasi Windows host, khususnya capture, encoding, dan virtual gamepad.

**License:** GPL-3.0 (verify current repository license and dependencies).

### 4.2 QuickRemote

**Role:** Internet Streaming and Networking Reference

Repository: https://github.com/tuanpham-dev/quick-remote

Komponen yang perlu diteliti:

- QUIC transport.
- Video and audio datagrams.
- FEC.
- Rendezvous server.
- Relay server.
- Pairing system.
- Android client.
- Browser client.

**Target penggunaan:** Referensi koneksi internet, session establishment, rendezvous, dan relay.

### 4.3 Tether

**Role:** Modular Rust Streaming Engine Reference

Repository: https://github.com/nchapman/tether

Komponen yang perlu diteliti:

- Capture abstraction.
- Encoder and decoder abstraction.
- Transport abstraction.
- Session management.
- Audio pipeline.
- Input handling.
- Host-client architecture.

**Target penggunaan:** Referensi struktur modular Rust dan pemisahan komponen engine.

### 4.4 EvoParseq

**Role:** BUD Protocol Research

Repository: https://github.com/vampywiz17/EvoParseq

Komponen yang perlu diteliti:

- BUD transport implementation.
- UDP packet handling.
- Reliability mechanisms.
- Connection handling.
- STUN and TURN integration.
- Hardware decoding.
- Controller handling.

**Target penggunaan:** Penelitian implementasi transport BUD dalam Rust.

Catatan: EvoParseq adalah client Parsec independen, bukan implementasi server streaming independen. Jangan mengasumsikan seluruh implementasinya dapat digunakan tanpa infrastruktur Parsec.

### 4.5 desktop-streaming

**Role:** Windows Capture and WebRTC Reference

Repository: https://github.com/JRF63/desktop-streaming

Komponen yang perlu diteliti:

- DXGI Desktop Duplication.
- NVENC.
- WebRTC.
- WebSocket signaling.

**Target penggunaan:** Referensi integrasi capture Windows dan WebRTC.

### 4.6 webrtc-rs SFU

**Role:** Optional Media Server

Repository: https://github.com/webrtc-rs/sfu

Komponen yang perlu diteliti:

- Selective Forwarding Unit.
- RTP forwarding.
- Participant management.
- WebRTC media routing.

**Target penggunaan:** Opsi infrastruktur media untuk kebutuhan yang berkembang.

SFU bukan keharusan untuk arsitektur satu host ke banyak client. Host dapat mengirim stream langsung ke setiap client apabila kapasitas jaringan dan encoder mencukupi.

---

## 5. Target Architecture

```text
                    PLAY TOGETHER
                          |
             +------------+------------+
             |                         |
        WINDOWS HOST              BACKEND SERVICES
             |                         |
       Game Execution              Signaling
             |                     Matchmaking
       Screen Capture             STUN / ICE
             |                     TURN Relay
       Hardware Encoder                |
             |                         |
             +-----------+-------------+
                         |
                  NETWORK ENGINE
                         |
              +----------+----------+
              |                     |
          Direct P2P            Relay Fallback
              |                     |
              +----------+----------+
                         |
                    GAME STREAM
                         |
           +-------------+-------------+
           |             |             |
        Android       Windows       Browser
         Client        Client        Client
           |             |             |
        Input 2       Input 3       Input 4
           |             |             |
           +-------------+-------------+
                         |
                 HOST INPUT ROUTER
                         |
                VIRTUAL GAMEPADS
                         |
                  RUNNING GAME
```

---

## 6. Proposed Rust Workspace

```text
play-together/
│
├── apps/
│   ├── desktop/               # Tauri v2 application
│   ├── host/                  # Windows host executable
│   ├── client/                # Native client executable
│   ├── relay-server/          # Optional relay service
│   └── signaling-server/      # Session negotiation
│
├── crates/
│   ├── capture/               # DXGI / Windows capture
│   ├── encoder/               # NVENC / AMF / QSV
│   ├── decoder/               # D3D11VA / hardware decoding
│   ├── transport/             # QUIC / WebRTC / UDP abstraction
│   ├── signaling/             # Session negotiation
│   ├── nat-traversal/         # ICE / STUN / TURN
│   ├── congestion-control/    # Congestion management
│   ├── adaptive-bitrate/      # Dynamic bitrate
│   ├── fec/                   # Forward error correction
│   ├── audio/                 # WASAPI / Opus
│   ├── input/                 # Keyboard / mouse / touch
│   ├── virtual-gamepad/       # Per-player gamepad
│   ├── session/               # Host-client lifecycle
│   ├── protocol/              # Shared packet definitions
│   ├── discovery/             # LAN host discovery
│   ├── security/              # Authentication / encryption
│   └── metrics/               # Network and streaming statistics
│
├── clients/
│   ├── android/
│   ├── web/
│   └── windows/
│
├── docs/
│   ├── ARCHITECTURE.md
│   ├── PROTOCOL.md
│   ├── NETWORKING.md
│   ├── REPOSITORY_AUDIT.md
│   ├── INTEGRATION_PLAN.md
│   ├── LICENSE_AUDIT.md
│   └── IMPLEMENTATION_ROADMAP.md
│
├── Cargo.toml
└── README.md
```

---

## 7. Technology Stack

| Layer | Preferred Technology |
|---|---|
| Core engine | Rust |
| Desktop application | Tauri v2 |
| Desktop UI | TypeScript / Svelte |
| Windows capture | DXGI / Windows Graphics Capture |
| Hardware encoding | NVENC / AMF / QSV |
| Hardware decoding | D3D11VA / platform-specific decoders |
| Audio capture | WASAPI |
| Audio codec | Opus |
| Video codec | H.264 / HEVC / AV1 |
| Network transport | QUIC / WebRTC / UDP |
| NAT traversal | ICE / STUN / TURN |
| Gamepad | Virtual gamepad driver |
| Signaling | WebSocket or WebRTC signaling |
| Relay | TURN or dedicated relay |
| Serialization | Versioned binary protocol |

Technologies listed above are candidates, not mandatory dependencies. Final choices must follow repository audits and benchmarks.

---

## 8. Development Roadmap

### Phase 1 — Repository Audit

- [ ] Clone all reference repositories.
- [ ] Inspect actual source implementations.
- [ ] Identify reusable Rust crates.
- [ ] Verify Windows compatibility.
- [ ] Review third-party dependencies.
- [ ] Review license compatibility.
- [ ] Compare QUIC, WebRTC, and BUD.
- [ ] Produce repository audit documentation.

### Phase 2 — Windows Host Foundation

- [ ] Implement Windows desktop capture.
- [ ] Implement hardware video encoding.
- [ ] Implement audio capture.
- [ ] Implement host session manager.
- [ ] Implement one-client streaming.
- [ ] Implement keyboard and mouse forwarding.

### Phase 3 — LAN Streaming

- [ ] Implement LAN discovery.
- [ ] Implement direct local connections.
- [ ] Test host-client streaming.
- [ ] Optimize LAN latency.
- [ ] Test different resolutions and frame rates.
- [ ] Verify audio synchronization.

### Phase 4 — Internet Connectivity

- [ ] Implement signaling server.
- [ ] Implement STUN/ICE integration.
- [ ] Implement P2P connection establishment.
- [ ] Implement TURN relay fallback.
- [ ] Test CGNAT and restrictive NAT scenarios.
- [ ] Test connections between different cities.
- [ ] Implement network quality monitoring.

### Phase 5 — Multiplayer Input

- [ ] Implement multiple simultaneous clients.
- [ ] Implement player identity.
- [ ] Implement virtual gamepad creation.
- [ ] Map each player to an independent gamepad.
- [ ] Implement player join/leave lifecycle.
- [ ] Test four-player local multiplayer games.

### Phase 6 — Client Applications

- [ ] Windows client.
- [ ] Android client.
- [ ] Browser client.
- [ ] Hardware video decoding.
- [ ] Touchscreen controller.
- [ ] Physical controller support.
- [ ] Client-side network settings.

### Phase 7 — Streaming Optimization

- [ ] Adaptive bitrate.
- [ ] Congestion control.
- [ ] Packet-loss handling.
- [ ] FEC optimization.
- [ ] Dynamic resolution.
- [ ] Frame pacing.
- [ ] Audio/video synchronization.
- [ ] Network latency benchmarking.

### Phase 8 — Production Readiness

- [ ] Authentication.
- [ ] Secure pairing.
- [ ] Session permissions.
- [ ] Relay scalability.
- [ ] Crash recovery.
- [ ] Connection diagnostics.
- [ ] Cross-platform testing.
- [ ] Installer and auto-update.

---

## 9. Important Engineering Principles

1. **WAN-first:** Internet connectivity between different cities is the primary networking requirement.
2. **LAN-compatible:** Local connections must work without cloud dependencies or unnecessary relay traffic.
3. **P2P-first:** Direct connections should be preferred whenever possible.
4. **Relay fallback:** The system must handle NAT environments where direct P2P cannot be established.
5. **Modular transport:** QUIC, WebRTC, and experimental BUD implementations must be independently replaceable.
6. **Hardware acceleration:** Encoding and decoding should use available hardware instead of relying on CPU-only processing.
7. **Independent player input:** Each client must have its own input identity and virtual gamepad.
8. **No blind repository merging:** Reuse only components that are technically compatible and legally suitable.
9. **Measure before optimizing:** Benchmark latency, packet loss, jitter, bitrate, CPU, and GPU utilization.
10. **Security first:** Authentication, encryption, and session authorization are required before exposing host services to the internet.

---

## 10. Initial Acceptance Criteria

The project should not be considered successful merely because a video stream appears on another device.

Initial milestones must prove:

- A Windows host can stream to another Windows device over LAN.
- A Windows host can stream to another city over the internet.
- Direct P2P is used when available.
- Relay fallback works when direct connectivity fails.
- LAN sessions do not unnecessarily depend on relay infrastructure.
- Multiple clients can join one host.
- Each client controls a different virtual gamepad.
- Video and audio remain synchronized.
- Network degradation triggers appropriate bitrate adaptation.
- Low-end clients can decode the stream without excessive resource usage.

---

## 11. Final Project Direction

Play Together aims to become an independent alternative to Parsec for multiplayer game streaming.

The main differentiator is not simply remote desktop functionality, but the ability to share one running game with multiple remote players, each with independent controller input.

**Primary priority:** Reliable internet streaming between cities.

**Secondary priority:** Optimized direct LAN streaming.

**Core principle:** One host, multiple players, one shared game session.