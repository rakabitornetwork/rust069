# RACS: TR-069 ACS (Rust)

**RACS** adalah Auto Configuration Server (ACS) **TR-069 / CWMP** dalam satu binary Rust (~7 MB): server CWMP untuk CPE (ONT/router), database SQLite (WAL, auto-migrate), dan dashboard admin web yang ikut di-embed di dalam binary. Tidak butuh Node.js/npm, database eksternal, maupun file template terpisah.

| Komponen | Port default | Fungsi |
|---|---|---|
| CWMP | `7547` | `POST /`, `POST /acs`, `POST /cwmp` (sesi CPE), `GET /files/{nama}` (firmware/config untuk RPC Download) |
| Admin | `8080` | Dashboard web + REST API `/api/*` (wajib login), `GET /healthz` |

## Fitur

- **State machine CWMP lengkap**: `Inform` → `InformResponse` (+cookie sesi) → POST kosong → RPC dari antrean → balasan/`Fault` → RPC berikutnya → `204 No Content`.
- **RPC**: `GetParameterNames`, `GetParameterValues`, `SetParameterValues`, `Reboot`, `FactoryReset`, `Download`. ACS juga menangani `TransferComplete`, `AutonomousTransferComplete`, dan `GetRPCMethods` dari CPE.
- **Toleran terhadap XML vendor** (ZTE, Huawei, FiberHome, TP-Link, MikroTik, …). Elemen dicocokkan lewat *local name*, jadi prefix apa pun diterima (`SOAP-ENV:`, `soapenv:`, `soap:`, tanpa prefix). Namespace `cwmp-1-0` … `cwmp-1-4` di-echo balik ke CPE. Juga menangani BOM, sampah sebelum `<?xml`, prefix yang tidak dideklarasikan (lewat fallback strip-prefix), CDATA, dan `xsi:type` tanpa prefix.
- **Autentikasi CPE**: Basic atau Digest (MD5, qop=auth, nonce ber-TTL). Sesi berikutnya cukup memakai cookie. CPE yang tidak mengembalikan cookie dilacak lewat IP sebagai cadangan.
- **Connection Request (Summon)**: HTTP GET ke `ConnectionRequestURL` dengan Basic/Digest otomatis sesuai challenge CPE.
- **Discovery otomatis**: Refresh = `GetParameterNames(root, false)`, lalu `GetParameterValues` untuk semua leaf (dipecah per 100). Deteksi TR-098 (`InternetGatewayDevice.`) dan TR-181 (`Device.`) berjalan otomatis.
- **Keamanan antrean**: task identik yang masih `pending` tidak diduplikasi. Task yang masih `sent` saat CPE memulai sesi baru ditandai `failed`, bukan dikirim ulang, supaya tidak terjadi loop Reboot/Download. Ada batas 1000 RPC per sesi.
- **Presets / auto-provisioning** dipicu event Inform (`0 BOOTSTRAP`, `1 BOOT`, `2 PERIODIC`, …, `*`) atau dijalankan manual. Filter ProductClass mendukung wildcard (`HG8*`), dan `{root}` dipetakan otomatis ke TR-098/TR-181.
- **Dashboard** (Tailwind + Alpine.js + Lucide via CDN):
  - statistik online/offline dan ringkasan per model;
  - pencarian perangkat;
  - quick action Wi-Fi/PPPoE/Periodic Inform/kredensial CR/Reboot/Factory Reset/Download firmware;
  - parameter explorer (cari real-time, edit → SPV, refresh → GPV);
  - task queue dengan detail SOAP Fault (retry/hapus) dan task RPC kustom;
  - **Live XML Packet Inspector** (IN/OUT per perangkat);
  - preset editor dan file manager (upload dengan progress).
- **Log CWMP** tersimpan di `cwmp_logs`. Log dibersihkan otomatis berdasarkan umur (`LOG_RETENTION_DAYS`) dan jumlah baris (`LOG_MAX_ROWS`).

## Build

Membutuhkan Rust stable (≥ 1.80) dan compiler C (`gcc`/`cc`) untuk SQLite bawaan.

```bash
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
source ~/.cargo/env

cargo test               # 25 test: unit + simulator sesi CPE + REST API
cargo build --release    # hasil: target/release/acs-tr069
```

Binary-nya mandiri: template HTML sudah ter-embed dan SQLite di-link statis. Cukup salin `target/release/acs-tr069` ke server tujuan (Linux x86_64 dengan glibc yang setara atau lebih baru).

## Menjalankan

```bash
cp .env.example .env      # lalu WAJIB ubah password
./target/release/acs-tr069
```

Binary membaca `.env` dari *working directory* lalu environment variables (environment variable menang).

### Contoh `.env`

```ini
BIND_ADDR=0.0.0.0
CWMP_PORT=7547
ADMIN_PORT=8080
DATABASE_URL=sqlite:/var/lib/acs/acs.db?mode=rwc

# Autentikasi CPE -> ACS: none | basic | digest (CWMP_USERNAME kosong = none)
CWMP_AUTH=digest
CWMP_USERNAME=acs
CWMP_PASSWORD=ganti-password-cpe

# Login dashboard
ADMIN_USER=admin
ADMIN_PASS=ganti-password-admin-yang-panjang
ADMIN_COOKIE_SECURE=false        # true jika dashboard di belakang HTTPS

# Kredensial default Connection Request (ACS -> CPE), bisa dioverride per perangkat
CR_USERNAME=
CR_PASSWORD=
CR_TIMEOUT_SECS=10

# File firmware/config
FILES_DIR=/var/lib/acs/files
ACS_PUBLIC_URL=http://203.0.113.10:7547   # URL port CWMP yang bisa dijangkau CPE
MAX_UPLOAD_MB=512

ONLINE_THRESHOLD_SECS=600          # online = Inform < 10 menit terakhir
CWMP_SESSION_TIMEOUT_SECS=120
LOG_RETENTION_DAYS=7
LOG_MAX_ROWS=50000
AUTO_REFRESH_ON_BOOTSTRAP=true     # discovery parameter otomatis untuk perangkat baru / 0 BOOTSTRAP
RUST_LOG=info                      # debug untuk troubleshooting
```

### Konfigurasi di sisi CPE

Contoh untuk ONT ZTE/Huawei, di menu *TR-069 / Remote Management*:

- **ACS URL**: `http://<ip-server>:7547/` (atau `/acs`)
- **ACS Username/Password**: sama dengan `CWMP_USERNAME` / `CWMP_PASSWORD`
- **Connection Request Username/Password**: sama dengan `CR_USERNAME` / `CR_PASSWORD`. Nilai ini juga bisa di-set dari dashboard (tab Ringkasan → Kredensial Connection Request → centang "Juga set di CPE").
- **Periodic Inform**: aktif, misalnya 300 detik.

Connection Request membutuhkan ACS dapat menjangkau `ConnectionRequestURL` CPE (biasanya IP WAN/management VLAN, port 7547/58000/30005). Di belakang CGNAT, Summon tidak akan sampai. Perubahan tetap diterapkan pada Inform periodik berikutnya.

## Password admin

Saat pertama kali dijalankan, login memakai `ADMIN_USER` / `ADMIN_PASS` dari `.env`. Password bisa diganti dari menu **Akun & Keamanan** di dashboard. Password baru disimpan sebagai hash Argon2id di tabel `settings`, dan sejak itu `ADMIN_PASS` tidak dipakai lagi. Mengganti password juga mengeluarkan semua sesi login lain.

Kalau lupa password, jalankan perintah berikut. Login akan kembali memakai `ADMIN_PASS` dari `.env`:

```bash
./target/release/acs-tr069 --reset-admin-password
systemctl --user restart acs   # atau: sudo systemctl restart acs
```

## Format preset (`actions_json`)

```json
[
  {"type": "set", "name": "{root}.ManagementServer.PeriodicInformEnable", "value": "true", "value_type": "xsd:boolean"},
  {"type": "set", "name": "{root}.ManagementServer.PeriodicInformInterval", "value": "300", "value_type": "xsd:unsignedInt"},
  {"type": "get", "names": ["{root}.DeviceInfo."]},
  {"type": "get_names", "path": "{root}.WANDevice.", "next_level": false},
  {"type": "refresh"},
  {"type": "download", "filename": "F660_V6.0.10P2.bin"},
  {"type": "reboot"},
  {"type": "factory_reset"}
]
```

`set` yang berurutan digabung menjadi satu `SetParameterValues`. Jika `value_type` dikosongkan, tipe diambil dari parameter yang tersimpan (default `xsd:string`). Kredensial `ManagementServer.ConnectionRequestUsername/Password` yang berhasil di-set otomatis disimpan ke data perangkat.

## REST API (ringkas)

Semua endpoint membutuhkan cookie login. Request selain `GET` wajib membawa header `x-acs-csrf: 1`. Hampir semua aksi menerima `"summon": true|false` (default `true`) untuk langsung mengirim Connection Request.

| Method & path | Keterangan |
|---|---|
| `GET /api/stats` | statistik dashboard |
| `GET /api/devices?q=&status=online\|offline&model=&page=&per_page=` | daftar perangkat |
| `GET/PUT/DELETE /api/devices/{id}` | detail; update `tags`, `connection_request_username/password`; hapus |
| `GET /api/devices/{id}/parameters?q=&limit=` | parameter tersimpan |
| `GET/POST /api/devices/{id}/tasks` | riwayat task; buat task kustom `{rpc_method, payload, summon}` |
| `POST /api/devices/{id}/summon` | Connection Request |
| `POST /api/devices/{id}/reboot` · `/factory-reset` · `/refresh` | quick action |
| `POST /api/devices/{id}/wifi` | `{index, ssid, password}` |
| `POST /api/devices/{id}/pppoe` | `{username, password}` |
| `POST /api/devices/{id}/set` · `/get` | `{values:[{name,value,value_type}]}` · `{names:[...]}` |
| `POST /api/devices/{id}/download` | `{file_id}` |
| `GET /api/devices/{id}/logs` · `GET /api/logs/{id}` | XML inspector |
| `GET /api/tasks?status=` · `DELETE /api/tasks/{id}` · `POST /api/tasks/{id}/retry` | task global |
| `GET/POST /api/presets` · `PUT/DELETE /api/presets/{id}` · `POST /api/presets/{id}/run` | preset |
| `GET/POST /api/files` (multipart: `file`, `file_type`, `product_class`, `version`) · `DELETE /api/files/{id}` | file |

Contoh dengan curl:

```bash
curl -c jar -d 'username=admin&password=RAHASIA' http://acs:8080/login
curl -b jar -H 'x-acs-csrf: 1' -H 'content-type: application/json' \
     -d '{"ssid":"Rumah","password":"rahasia123"}' http://acs:8080/api/devices/1/wifi
```

## Deploy di Linux VPS (systemd)

> Cara yang disarankan adalah memakai installer otomatis `deploy/install.sh`. Installer ini mengurus user, binary, `/etc/acs/acs.env`, service, firewall, dan bentrok port dengan GenieACS. Lihat [README utama](../README.md#instalasi-cepat-di-vps). Langkah manual di bawah ini hanya untuk referensi.

```bash
sudo useradd --system --home /var/lib/acs --shell /usr/sbin/nologin acs
sudo mkdir -p /opt/acs /var/lib/acs/files
sudo cp target/release/acs-tr069 /opt/acs/
sudo cp .env.example /etc/acs.env && sudo nano /etc/acs.env   # set path DB & password
sudo chown -R acs:acs /var/lib/acs
sudo chmod 600 /etc/acs.env
```

Buat `/etc/systemd/system/acs.service`:

```ini
[Unit]
Description=RACS - TR-069 ACS (CWMP) server
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
User=acs
Group=acs
WorkingDirectory=/var/lib/acs
EnvironmentFile=/etc/acs.env
ExecStart=/opt/acs/acs-tr069
Restart=always
RestartSec=3
LimitNOFILE=65535

# Hardening
NoNewPrivileges=true
ProtectSystem=strict
ProtectHome=true
PrivateTmp=true
ReadWritePaths=/var/lib/acs
# Hanya perlu jika memakai port < 1024
# AmbientCapabilities=CAP_NET_BIND_SERVICE

[Install]
WantedBy=multi-user.target
```

```bash
sudo systemctl daemon-reload
sudo systemctl enable --now acs
journalctl -u acs -f
```

Firewall: buka `7547/tcp` untuk jaringan CPE. Batasi `8080/tcp` hanya untuk IP admin, atau taruh di belakang reverse proxy HTTPS (Nginx/Caddy) dan set `ADMIN_COOKIE_SECURE=true`.

### Backup

SQLite memakai mode WAL, jadi backup online aman dilakukan dengan:

```bash
sqlite3 /var/lib/acs/acs.db ".backup '/backup/acs-$(date +%F).db'"
```

Sertakan juga folder `FILES_DIR`.

## Struktur kode

```
src/
  main.rs        entry point
  lib.rs         bootstrap server, maintenance task, graceful shutdown
  config.rs      .env / environment
  db.rs          koneksi SQLite WAL, migrasi (PRAGMA user_version), query helper
  models.rs      struct tabel + payload task
  soap.rs        parser/builder SOAP CWMP toleran vendor (+ unit test)
  cwmp.rs        endpoint CWMP: auth, sesi, state machine, file server
  auth.rs        Basic/Digest (server & klien)
  conn_req.rs    Connection Request ke CPE
  provision.rs   task, preset, pemetaan TR-098/TR-181
  state.rs       state bersama (sesi CWMP/admin, nonce)
  web/mod.rs     halaman, login, middleware auth/CSRF
  web/api.rs     REST API
templates/       HTML (di-embed ke binary via include_str!)
tests/           cwmp_session_test.rs (simulator CPE), web_api_test.rs
```

## Catatan & batasan

- Connection Request hanya mendukung `http://` (praktik umum CPE). STUN/UDP Connection Request (TR-111) belum didukung.
- Server CWMP berjalan di HTTP polos. Untuk HTTPS, pasang reverse proxy TLS di depan port 7547 dan pastikan proxy meneruskan cookie.
- `AddObject`/`DeleteObject`, `ScheduleInform`, dan `Upload` belum diimplementasikan.
- Sesi CWMP disimpan di memori. Restart ACS memutus sesi yang sedang berjalan, dan task `sent` akan ditandai gagal pada Inform berikutnya.
