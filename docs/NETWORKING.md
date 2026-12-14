# Play Together — Networking

Prinsip: WAN-first, LAN-compatible, P2P-first, relay fallback (TODO.MD §1,
§9). Desain mengadaptasi `qr-net`/`qr-relay` QuickRemote, yang merupakan
satu-satunya referensi audited yang benar-benar membangun koneksi lewat
internet tanpa infra eksternal (Tether LAN-only; Punktfunk mendelegasikan
WAN ke Tailscale/Porthole/port-forwarding).

## Komponen

| Component | Implementasi Play Together | Referensi |
|---|---|---|
| Discovery LAN | mDNS (`mdns-sd`) + direct QUIC | qr-net/discovery.rs |
| Signaling (rendezvous) | `apps/signaling-server`: QUIC server; host register + stay connected; client lookup | qr-net/rendezvous.rs + qr-relay |
| Public address discovery | Observed address dari rendezvous (peran STUN) | qr-relay |
| NAT traversal | UDP hole punch simultan pakai observed+local candidates | qr-net rendezvous PUNCH_MAGIC |
| Relay fallback | `apps/relay-server`: alokasi UDP port per session, forward ciphertext | qr-relay |
| Transport | QUIC (quinn, rustls, datagrams) | qr-net, tether-transport, punktfunk-core |
| Congestion control | bawaan quinn + monitor; eksperimen BBR di Phase 7 | tether issue #41 |
| FEC | Reed-Solomon shard untuk video datagram | qr-fec, punktfunk fec-rs |
| Adaptive bitrate | controller hysteresis dari stats client + path stats | tether-session AbrController |

## Kenapa bukan ICE/STUN/TURN penuh

TODO.MD menyebut ICE/STUN/TURN karena itu kosakata WebRTC. Untuk QUIC
native client, mekanisme QuickRemote lebih sederhana dan setara fungsinya:

- Rendezvous server melihat observed address tiap peer (peran STUN).
- Kedua sisi bertukar observed + local candidate lewat rendezvous, lalu
  mengirim magic token ke semua candidate bersamaan (peran ICE punch).
- Relay port-forward UDP menggantikan TURN — dan karena session tetap
  QUIC end-to-end (TLS 1.3), relay hanya memindahkan ciphertext. Lebih
  sederhana dan aman dari TURN+DTLS WebRTC.

ICE penuh tetap opsi jika nanti browser client memakai WebRTC (`str0m`)
atau jika hole punching terbukti tidak cukup untuk CGNAT keras.

## Alur koneksi

### LAN

```text
client: mDNS browse → host record (device id, addr, port)
  → QUIC connect langsung → handshake → pairing bila device belum dikenal
```

Tidak menyentuh signaling/relay sama sekali.

### WAN

```text
host → signaling-server: REGISTER (device id + signature + local candidates)
     (koneksi dijaga terbuka)

client → signaling-server: LOOKUP host_id
server → host: INTRODUCE (client observed + local candidates)
server → client: host observed + local candidates
both: kirim PUNCH_MAGIC ‖ token ke semua candidate bersamaan (timeout ~2.5s)
  → QUIC connect di jalur yang menembus
gagal → client minta RELAY → server alokasi port → kedua peer kirim token
  → relay forward paket antar address yang ter-register
```

Detail persis mengacu `quick-remote/crates/qr-relay/main.rs` dan
`qr-net/src/rendezvous.rs` — keduanya ~500 baris dan MIT/Apache.

## Optimisasi

LAN:

- Utamakan local candidates dulu (host dan client bisa satu LAN walau lewat
  rendezvous) — overlap LAN/WAN path.
- Minimalkan buffering; bitrate default lebih agresif.

WAN:

- Prioritaskan jalur direct; ukur RTT/loss untuk memilih candidate.
- FEC + adaptive bitrate dari awal (jaringan antar kota lossy).
- Monitor RTT, jitter, packet loss, bitrate, frame latency → `metrics` →
  stats overlay + ABR input.

## Yang harus diuji (Phase 4)

- CGNAT kedua sisi (mobile hotspot) — relay wajib jalan.
- NAT restrictive/symmetric — catat rate keberhasilan punch.
- Relay bandwidth cap + max sessions (konfig ala qr-relay args).
- LAN+WAN campuran: beberapa client LAN, beberapa WAN ke host yang sama.
