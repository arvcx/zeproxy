# ZephyrProxy

MITM proxy untuk Growtopia, ditulis dalam Rust. Berada di antara client game dan server asli: membaca, meneruskan, dan bisa mengubah paket ke dua arah, lengkap dengan perintah in-game tambahan.

```
Growtopia.exe ──HTTPS──> ZephyrProxy :443    ──HTTPS──> www.growtopia1.com  (server_data.php)
Growtopia.exe ──ENet───> ZephyrProxy :17091  ──ENet───> server asli / sub-server
```

## Fitur

- Bridge HTTPS `server_data.php` + bridge ENet, termasuk redirect sub-server (`OnSendToServer`)
- SOCKS5 upstream untuk login HTTPS, ENet UDP, dan telemetry (`socks5h`, DNS di proxy)
- Login ltoken opsional — password tidak perlu diketik, token tidak pernah di-log
- Console terminal (TUI): status, log langsung, dan command line dengan tab-completion
- Perintah in-game: `/warp`, `/tp`, `/spin`, `/vendfind`, `/scan`, `/collect`, `/autosurg`, `/crime`, `/socks`, dan masih banyak lagi — ketik `/proxyhelp` di dalam game untuk daftar lengkap

## Build

Butuh Rust stable:

```bash
cargo build --release
```

Hasilnya: `target\release\zephyrproxy.exe`. File `config.toml` dan folder `certs/` (CA lokal) dibuat otomatis saat run pertama.

## Menjalankan

1. Sekali saja, percaya CA lokal ke Windows user saat ini (akan muncul dialog persetujuan):

   ```bash
   zephyrproxy cert install
   ```

2. Jalankan:

   ```bash
   zephyrproxy
   ```

   Program minta izin administrator (UAC), menulis block hosts, lalu langsung menyalakan proxy — tidak ada tombol Start. Kalau `system.launch_game = true` di config, Growtopia terbuka otomatis. Login seperti biasa.

3. Berhenti: ketik `quit` di console atau tekan Ctrl+C. Hosts file dikembalikan seperti semula.

Sisa-sisa hosts setelah crash bisa dibersihkan manual:

```bash
zephyrproxy hosts remove
zephyrproxy cert uninstall   # cabut CA dari Windows user store
```

## Config (`config.toml`)

Dibuat otomatis saat run pertama. Yang paling sering diubah:

| Key | Default | Keterangan |
|---|---|---|
| `login.ltoken` | kosong | ltoken Growtopia. Perlakukan seperti password: jangan dibagikan |
| `upstream.socks5` | kosong | SOCKS5 upstream, mis. `socks5h://user:pass@host:1080` |
| `upstream.socks5_udp` | `true` | ENet UDP lewat SOCKS5 UDP relay (matikan hanya untuk proxy TCP-only) |
| `system.launch_game` | `false` | Buka Growtopia otomatis saat proxy jalan |
| `system.manage_hosts` | `true` | Ubah hosts file otomatis (matikan untuk urus hosts manual) |
| `report.enabled` | `true` | Kirim telemetry (vend, spin, error) ke web panel; GrowID, token, chat tidak pernah dikirim |

## Console

| Perintah | Keterangan |
|---|---|
| `help` / `help all` | Perintah console / semua perintah in-game |
| `status` | Ringkasan koneksi, sesi, fitur |
| `quit` | Stop proxy + restore hosts |

Perintah lain yang diketik di console diteruskan ke proxy persis seperti perintah in-game (mis. `warp WORLD`, `spin csn`).

## Test

```bash
cargo test
```

## Catatan

Tool ini dapat melanggar ketentuan penggunaan Growtopia. Risiko ditanggung sendiri, termasuk risiko akun dibanned.

## Credits

Proyek ini dibuat oleh [Serhatz](https://github.com/Serhatz/gtproxy). Repo ini hanya hasil editan dan pengembangan lanjutan dari karya beliau.

Lisensi: MIT — lihat `LICENSE`.
