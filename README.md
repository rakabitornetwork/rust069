# RACS: Teslatech TR-069 ACS

**RACS** adalah Auto Configuration Server **TR-069 / CWMP** yang ditulis dengan Rust untuk mengelola ONT/router pelanggan dari jarak jauh, misalnya mengganti Wi-Fi, PPPoE, reboot, upgrade firmware, dan auto-provisioning.

Semuanya ada dalam **satu binary** (~7 MB):
- server CWMP;
- database SQLite;
- dashboard admin web.

Tidak perlu Node.js, MongoDB/MySQL, atau web server terpisah.

| Layanan | Port default | Dipakai oleh |
|---|---|---|
| CWMP | `7547/tcp` | ONT/router (CPE) |
| Dashboard + REST API | `8080/tcp` | Admin / NOC |

---

## Daftar isi

- [Fitur](#fitur)
- [Instalasi cepat di VPS](#instalasi-cepat-di-vps)
- [Berdampingan dengan GenieACS](#berdampingan-dengan-genieacs)
- [Setting di ONT / router](#setting-di-ont--router)
- [Memakai dashboard](#memakai-dashboard)
- [Konfigurasi](#konfigurasi)
- [Operasional: upgrade, backup, uninstall](#operasional-upgrade-backup-uninstall)
- [Troubleshooting](#troubleshooting)
- [Pengembangan](#pengembangan)
- [Batasan](#batasan)
- [Lisensi](#lisensi)

---

## Fitur

- **CWMP lengkap**: Inform, `GetParameterNames`, `GetParameterValues`, `SetParameterValues`, `Reboot`, `FactoryReset`, `Download`, `TransferComplete`, dan `GetRPCMethods`.
- **Toleran terhadap berbagai vendor**: ZTE, Huawei, FiberHome, TP-Link, MikroTik, dan lain-lain. Diterima: prefix XML apa pun, namespace `cwmp-1-0` … `cwmp-1-4`, BOM, CDATA, dan `xsi:type` tanpa prefix.
- **TR-098 & TR-181**: data model dikenali otomatis (`InternetGatewayDevice.` / `Device.`).
- **Autentikasi**: CPE → ACS memakai Basic atau Digest. Connection Request ACS → CPE (Summon) memakai Basic atau Digest sesuai challenge dari CPE.
- **Discovery otomatis**: perangkat baru langsung dipindai seluruh parameternya.
- **Quick action**: Wi-Fi (SSID/password), PPPoE, Periodic Inform, kredensial Connection Request, Reboot, Factory Reset, dan Download firmware.
- **Preset / auto-provisioning**: preset dijalankan otomatis saat event tertentu (`0 BOOTSTRAP`, `1 BOOT`, `2 PERIODIC`, …) dan bisa difilter per model (wildcard `HG8*`).
- **Antrean task yang aman**: task identik tidak terkirim dobel, dan tidak ada loop reboot/download saat sesi CPE terputus.
- **Dashboard**:
  - statistik online/offline;
  - pencarian perangkat;
  - parameter explorer dengan edit langsung;
  - riwayat task dan SOAP Fault;
  - **Live XML Packet Inspector**;
  - editor preset dan manajemen file firmware.
- **Keamanan**:
  - password admin di-hash dengan Argon2id dan bisa diganti dari panel;
  - proteksi CSRF dan cookie HttpOnly;
  - batas percobaan login;
  - security headers.
- **Ringan**: SQLite mode WAL dengan migrasi otomatis. Log CWMP dibersihkan otomatis berdasarkan umur dan jumlah baris.

---

## Instalasi cepat di VPS

Kebutuhan:
- Linux dengan systemd (Ubuntu 22.04+, Debian 12+, AlmaLinux/Rocky 9+);
- akses root;
- port 7547 bisa dijangkau dari jaringan pelanggan.

### Opsi A: dari paket rilis (paling cepat, tanpa compile)

```bash
curl -fLO https://github.com/rakabitornetwork/rust069/releases/latest/download/acs-deploy.tar.gz
curl -fLO https://github.com/rakabitornetwork/rust069/releases/latest/download/acs-deploy.tar.gz.sha256
sha256sum -c acs-deploy.tar.gz.sha256
tar xzf acs-deploy.tar.gz && cd acs-deploy
sudo ./install.sh
```

### Opsi B: dari source (git clone)

```bash
git clone https://github.com/rakabitornetwork/rust069.git
cd rust069/acs/deploy
sudo ./install.sh
```

Installer akan meng-compile otomatis. Proses ini memasang Rust, butuh ±1 GB disk, dan memakan beberapa menit.

### Yang dilakukan installer

1. Mengecek bentrok port (lihat [GenieACS](#berdampingan-dengan-genieacs)).
2. Membuat user sistem `acs` dan folder `/opt/acs`, `/var/lib/acs`, `/etc/acs`. Kalau nama `acs` sudah dipakai akun biasa, misalnya akun hosting Virtualmin, installer memakai user sistem `acs-tr069`. Instalasi lama yang berjalan sebagai akun biasa otomatis dipindahkan.
3. Memasang binary. Jika binary bawaan tidak cocok, misalnya glibc < 2.34 atau arsitektur bukan x86_64, installer otomatis build dari source.
4. Membuat `/etc/acs/acs.env` dengan **password acak** dan mendeteksi IP publik secara otomatis.
5. Memasang service systemd `acs`. Service otomatis jalan saat boot dan restart sendiri jika crash.
6. Membuka port CWMP di firewall `ufw`/`firewalld` jika aktif.
7. Melakukan health check, lalu menampilkan URL dashboard, login, dan nilai yang perlu diisi di ONT.

> **Simpan password yang ditampilkan di akhir instalasi.** Password juga bisa dilihat lagi di `/etc/acs/acs.env`.

### Opsi installer

Semua opsi diberikan sebagai environment variable dan bersifat opsional:

| Variabel | Contoh | Fungsi |
|---|---|---|
| `ACS_PUBLIC_URL` | `http://203.0.113.10:7547` | URL CWMP yang dijangkau CPE (default: IP publik otomatis) |
| `ADMIN_ALLOW_IP` | `203.0.113.5` | Dashboard hanya dibuka di firewall untuk IP ini |
| `CWMP_PORT` | `7548` | Port CWMP (juga berlaku saat upgrade) |
| `ADMIN_PORT` | `3000` | Port dashboard (juga berlaku saat upgrade) |
| `ON_CONFLICT` | `ask` / `port` / `stop` / `stop-genieacs` / `abort` | Tindakan jika port sudah dipakai layanan lain |
| `STOP_GENIEACS` | `1` | Hentikan & nonaktifkan semua layanan GenieACS sebelum instalasi |
| `FORCE_BUILD` | `1` | Selalu build dari source |

Contoh:

```bash
sudo ADMIN_ALLOW_IP=203.0.113.5 ./install.sh
```

---

## Berdampingan dengan GenieACS

GenieACS memakai port **7547** (CWMP), 7557, 7567, dan **3000** (UI), sehingga bisa bentrok dengan port CWMP maupun dashboard RACS. Installer mendeteksi ini dan menawarkan pilihan:

```
! Port 7547 (CWMP_PORT) sudah dipakai oleh proses 'node' (unit: genieacs-cwmp.service)
   1) Pakai port lain untuk RACS (saran: 7548) — layanan lain tetap jalan
   2) Nonaktifkan service systemd genieacs-cwmp.service — CPE yang mengarah ke port 7547 akan pindah ke RACS
   3) Hentikan SEMUA layanan GenieACS (genieacs-cwmp.service genieacs-fs.service genieacs-nbi.service genieacs-ui.service)
   4) Batal
```

| Pilihan | Cocok untuk | Perintah tanpa tanya |
|---|---|---|
| 1. Port lain | Uji coba atau migrasi bertahap: kedua ACS berjalan, ONT dipindah satu per satu ke port baru | `sudo ON_CONFLICT=port ./install.sh` |
| 2. Nonaktifkan pemilik port | Hanya mematikan layanan yang bentrok, misalnya `genieacs-cwmp`. ONT yang mengarah ke `:7547` langsung ditangani RACS | `sudo ON_CONFLICT=stop ./install.sh` |
| 3. Hentikan semua GenieACS | Pindah total. GenieACS (cwmp, nbi, fs, ui) berhenti dan port 7547 serta 3000 bebas | `sudo STOP_GENIEACS=1 ./install.sh` |

**Contoh: mengganti GenieACS sepenuhnya dan memakai port 3000 untuk dashboard RACS**

```bash
sudo STOP_GENIEACS=1 ADMIN_PORT=3000 ./install.sh
```

Perintah ini juga bisa dijalankan di atas instalasi RACS yang sudah ada. `ADMIN_PORT` baru akan ditulis ke `/etc/acs/acs.env`.

Catatan:
- Pilihan 2 hanya mematikan layanan yang memakai port tersebut (atau container Docker-nya). Pilihan 3 mematikan semua unit `genieacs-*` dan container berimage `genieacs`. MongoDB tidak disentuh, jadi data GenieACS tetap utuh.
- Layanan penting seperti docker, sshd, dan systemd-* **tidak pernah** dimatikan oleh installer.
- Layanan yang dimatikan dicatat di `/etc/acs/disabled-by-installer`. Saat `./install.sh --uninstall`, installer menawarkan untuk menyalakannya kembali.

---

## Setting di ONT / router

Buka menu **TR-069 / Remote Management / ACS** di ONT, lalu isi sesuai ringkasan dari installer:

| Field di ONT | Nilai |
|---|---|
| ACS URL | `http://<IP-VPS>:7547/`, atau port lain jika diubah |
| ACS Username / Password | `CWMP_USERNAME` / `CWMP_PASSWORD` dari `/etc/acs/acs.env` |
| Connection Request Username / Password | `CR_USERNAME` / `CR_PASSWORD` |
| Periodic Inform | Aktif, interval 300 detik |

Setelah disimpan, ONT akan muncul di menu **Perangkat** dalam beberapa detik sampai beberapa menit, saat ONT mengirim Inform.

> **Summon (Connection Request)** membuat ONT langsung terhubung ke ACS tanpa menunggu Periodic Inform. Fitur ini butuh ACS bisa menjangkau IP ONT, misalnya lewat IP publik, VPN, atau VLAN management. Jika ONT berada di belakang CGNAT, perintah tetap akan dijalankan saat Periodic Inform berikutnya.

---

## Memakai dashboard

Buka `http://<IP-VPS>:8080` lalu login dengan akun dari installer.

| Menu | Isi |
|---|---|
| **Dashboard** | Jumlah perangkat online/offline, model terbanyak, aktivitas terakhir |
| **Perangkat** | Daftar dan pencarian (serial, model, IP, tag) |
| ↳ Ringkasan | Info perangkat dan quick action: Wi-Fi, PPPoE, Reboot, Factory Reset, Firmware, Summon |
| ↳ Parameter | Semua parameter TR-069. Bisa dicari, diedit (Set), atau di-refresh (Get) |
| ↳ Task | Antrean perintah beserta status dan detail Fault. Task bisa di-retry atau dihapus |
| ↳ XML Inspector | Paket SOAP masuk/keluar secara live, untuk debugging vendor |
| **Presets** | Aturan provisioning otomatis berdasarkan event Inform dan model |
| **Files** | Upload firmware/config untuk dikirim lewat RPC Download |
| **Akun & Keamanan** | Ganti password admin |

Contoh preset yang mengaktifkan Periodic Inform 300 detik untuk perangkat baru (event `0 BOOTSTRAP`):

```json
[
  {"type": "set", "name": "{root}.ManagementServer.PeriodicInformEnable", "value": "true", "value_type": "xsd:boolean"},
  {"type": "set", "name": "{root}.ManagementServer.PeriodicInformInterval", "value": "300", "value_type": "xsd:unsignedInt"}
]
```

`{root}` otomatis menjadi `InternetGatewayDevice` atau `Device` sesuai perangkat.

---

## Konfigurasi

File: **`/etc/acs/acs.env`**. Setelah mengubahnya, jalankan `sudo systemctl restart acs`.

| Variabel | Default | Keterangan |
|---|---|---|
| `BIND_ADDR` | `0.0.0.0` | Alamat listen. Isi `127.0.0.1` jika dashboard diakses lewat reverse proxy/SSH tunnel |
| `CWMP_PORT` / `ADMIN_PORT` | `7547` / `8080` | Port CWMP dan dashboard |
| `DATABASE_URL` | `sqlite:/var/lib/acs/acs.db?mode=rwc` | Lokasi database |
| `CWMP_AUTH` | `digest` | `none` / `basic` / `digest` untuk autentikasi CPE |
| `CWMP_USERNAME` / `CWMP_PASSWORD` | `acs` / acak | Kredensial yang diisi di ONT |
| `ADMIN_USER` / `ADMIN_PASS` | `admin` / acak | Login awal dashboard |
| `ADMIN_COOKIE_SECURE` | `false` | Isi `true` jika dashboard di belakang HTTPS |
| `CR_USERNAME` / `CR_PASSWORD` | `acs` / acak | Kredensial Connection Request default (bisa diatur per perangkat). Pemasangan lama tetap memakai nilainya sendiri; ganti jika masih `msn` |
| `CR_TIMEOUT_SECS` | `10` | Timeout Summon |
| `FILES_DIR` | `/var/lib/acs/files` | Folder firmware/config |
| `ACS_PUBLIC_URL` | otomatis | URL CWMP publik untuk link download firmware |
| `MAX_UPLOAD_MB` | `512` | Batas ukuran upload |
| `ONLINE_THRESHOLD_SECS` | `600` | Perangkat dianggap online jika Inform terakhir < 10 menit |
| `LOG_RETENTION_DAYS` / `LOG_MAX_ROWS` | `7` / `50000` | Pembersihan log CWMP |
| `AUTO_REFRESH_ON_BOOTSTRAP` | `true` | Pindai parameter otomatis untuk perangkat baru |
| `RUST_LOG` | `info` | Isi `debug` untuk troubleshooting |

### Password admin

- Ganti password dari menu **Akun & Keamanan**. Password disimpan sebagai hash Argon2id di database, dan sejak itu `ADMIN_PASS` tidak dipakai lagi.
- Jika lupa password, kembalikan login ke `ADMIN_PASS` di `acs.env` dengan:

  ```bash
  sudo -u acs bash -c 'set -a; . /etc/acs/acs.env; /opt/acs/acs-tr069 --reset-admin-password'
  sudo systemctl restart acs
  ```

### Mengamankan dashboard

Port 8080 adalah HTTP polos. Pilih salah satu cara berikut:
- batasi lewat firewall dengan `ADMIN_ALLOW_IP=<IP-ANDA>` saat instalasi, atau `ufw allow from <IP> to any port 8080`;
- atau isi `BIND_ADDR=127.0.0.1`, pasang reverse proxy HTTPS (Nginx/Caddy), lalu isi `ADMIN_COOKIE_SECURE=true`;
- atau akses lewat SSH tunnel: `ssh -L 8080:127.0.0.1:8080 root@<IP-VPS>`.

> Jika `BIND_ADDR=127.0.0.1`, port CWMP juga hanya listen di localhost. Pakai cara ini hanya jika CWMP juga dilewatkan reverse proxy.

### Dashboard lewat domain (Apache/Virtualmin + Cloudflare)

Cloudflare hanya meneruskan port tertentu (80/443, 8080, 8443, …), jadi `https://domain:3000` tidak bisa dibuka lewat proxy Cloudflare. Teruskan domain ke port dashboard lewat Apache. Di Virtualmin: *Web Configuration → Edit Directives*, untuk VirtualHost :443 dan :80, tambahkan setelah `ProxyPass /.well-known !`:

```apache
ProxyPreserveHost On
ProxyPass        / http://127.0.0.1:3000/
ProxyPassReverse / http://127.0.0.1:3000/
RequestHeader set X-Forwarded-Proto "https"
```

Lalu isi `ADMIN_COOKIE_SECURE=true` dan jalankan `systemctl reload apache2 && systemctl restart acs`. Batas percobaan login otomatis memakai IP asli pengunjung (`CF-Connecting-IP` / `X-Forwarded-For`), tapi hanya bila koneksi datang dari proxy di localhost.

CWMP (7547) **tidak bisa** lewat proxy Cloudflare. Untuk ONT, pakai subdomain DNS-only (awan abu-abu) atau IP publik langsung.

---

## Operasional: upgrade, backup, uninstall

```bash
# Status & log
sudo systemctl status acs
journalctl -u acs -f

# Upgrade: jalankan installer dari paket/clone versi baru (konfigurasi & data tetap)
sudo ./install.sh

# Backup online (aman saat RACS berjalan)
sudo sqlite3 /var/lib/acs/acs.db ".backup '/root/acs-$(date +%F).db'"
sudo tar czf /root/acs-files-$(date +%F).tgz /var/lib/acs/files /etc/acs

# Uninstall (data /var/lib/acs & /etc/acs tetap disimpan)
sudo ./install.sh --uninstall
```

---

## Troubleshooting

| Gejala | Penyebab & solusi |
|---|---|
| ONT tidak muncul di daftar | Cek ACS URL di ONT dan pastikan port 7547 terbuka di firewall/security group VPS. Pantau `journalctl -u acs -f` saat ONT di-reboot |
| Log berisi `401` terus-menerus | Username/password ACS di ONT tidak sama dengan `CWMP_USERNAME`/`CWMP_PASSWORD` |
| Summon gagal / timeout | ONT di belakang NAT/CGNAT, atau kredensial CR salah. Perintah tetap jalan saat Periodic Inform |
| Task berstatus `failed` dengan Fault 9005 | Path parameter tidak ada di model itu. Cek di tab **Parameter** |
| Download firmware gagal | `ACS_PUBLIC_URL` harus bisa dijangkau ONT. Cek juga ukuran dan tipe file |
| Installer: port sudah dipakai | Lihat [Berdampingan dengan GenieACS](#berdampingan-dengan-genieacs) |
| Service gagal start | `journalctl -u acs -n 50`. Biasanya disebabkan salah ketik di `/etc/acs/acs.env` |

Untuk masalah spesifik vendor, buka tab **XML Inspector** di halaman perangkat. Di sana terlihat persis apa yang dikirim ONT dan apa yang dibalas ACS.

---

## Pengembangan

Kode berada di folder [`acs/`](acs/). Dokumentasi teknisnya, termasuk REST API, format preset, dan struktur kode, ada di [`acs/README.md`](acs/README.md).

```bash
cd acs
cp .env.example .env          # isi password
cargo test                    # unit test + simulator sesi CPE + REST API
cargo run --release           # dashboard di http://127.0.0.1:8080
```

Teknologi yang dipakai:
- Rust, tokio, axum;
- sqlx (SQLite WAL);
- roxmltree;
- minijinja (template di-embed ke dalam binary);
- Tailwind, Alpine.js, dan Lucide via CDN.

---

## Batasan

- Connection Request hanya via HTTP. STUN/UDP (TR-111) belum didukung.
- CWMP berjalan di HTTP polos. Untuk HTTPS, pasang reverse proxy TLS di depan port CWMP.
- `AddObject`, `DeleteObject`, `ScheduleInform`, dan `Upload` belum diimplementasikan.
- Hanya ada satu akun admin.

---

## Lisensi

[MIT](LICENSE) © 2026 amon
