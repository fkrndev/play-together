# License Audit — Play Together

Target license project: **MIT OR Apache-2.0** (dual).

| Repo | License | Boleh copy/adaptasi? |
|---|---|---|
| punktfunk | MIT OR Apache-2.0 | Ya — dengan attribution |
| quick-remote | MIT OR Apache-2.0 | Ya — dengan attribution |
| tether | MIT (file) / Apache-2.0 OR MIT (Cargo.toml) | Ya — dengan attribution |
| EvoParseq (+ vendored lowlat-*) | MIT | Secara hukum ya, tapi jangan — terikat protokol Parsec |
| desktop-streaming (+ nvenc-rs, webrtc-helper, client-android) | MIT OR Apache-2.0 | Ya — dengan attribution |
| webrtc-rs/sfu | MIT OR Apache-2.0 | Ya — dengan attribution |
| Rubylight | **GPL-3.0-only** | **Tidak** — copyleft; study only. Meng-copy/derive mewajibkan rilis GPL |

## Aturan

- Kode yang diadaptasi dari repo permissive: cantumkan copyright notice
  di header file atau `THIRD-PARTY-NOTICES`.
- Rubylight hanya dibaca untuk memahami desain — jangan copy struktur
  file, nama simbol, atau blok kode.
- Dependensi baru dicek lisensinya saat ditambahkan (cargo-deny `deny.toml`
  di setup CI nanti; EvoParseq punya contoh `deny.toml`).
- Driver Windows nanti: verifikasi lisensi driver pihak ketiga
  (ViGEmBus fork/vJoy) atau buat sendiri.
