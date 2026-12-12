Buatkan aplikasi **ACS (Auto Configuration Server) berbasis protokol TR-069 / CWMP** dari nol menggunakan bahasa pemrograman **Rust**. Aplikasi ini harus dikompilasi menjadi satu binary mandiri (`single binary`) yang ringan, aman, tahan terhadap variasi XML vendor ONT/router (ZTE, Huawei, FiberHome, TP-Link, MikroTik, dll.), dan memiliki Web Dashboard admin tanpa memerlukan Node.js/npm build pipeline.

### 1. Tech Stack & Arsitektur
- **Bahasa & Runtime:** Rust (Edition 2021/2024) + `tokio` (async multi-threaded runtime).
- **HTTP Server:** `axum` dengan dukungan session cookie (`tower-cookies` / `axum-extra`) untuk melacak siklus sesi CWMP dan login admin.
- **Database:** `sqlx` dengan **SQLite** (mode WAL, auto-migration saat startup) sehingga tidak butuh server DB eksternal, mudah di-backup, dan memiliki performa tinggi.
- **XML / SOAP Parser & Builder:** `quick-xml` atau `roxmltree` untuk parsing SOAP CWMP yang toleran terhadap variasi namespace vendor (`cwmp:`, `soap-env:`, `SOAP-ENV:`, `xsd:`, `xsi:`, dll.).
- **Frontend Dashboard Admin:** Server-rendered HTML (`askama` atau `minijinja`) yang di-embed langsung ke dalam binary Rust (`include_str!`), menggunakan **Tailwind CSS CDN**, **Alpine.js CDN**, dan **Lucide Icons CDN**. Tidak boleh ada dependensi Node.js atau `npm run build`.
- **Konfigurasi:** Menggunakan file `.env` dan environment variables (`CWMP_PORT=7547`, `ADMIN_PORT=8080`, `DATABASE_URL=sqlite:acs.db?mode=rwc`, `CWMP_USERNAME`, `CWMP_PASSWORD`, `ADMIN_USER`, `ADMIN_PASS`).

---

### 2. Spesifikasi Inti Protokol TR-069 / CWMP (Port 7547)
Bangun endpoint utama `POST /` (dan `POST /acs`) yang mematuhi alur state-machine CWMP:
1. **Autentikasi CPE:** Mendukung HTTP Basic Auth dan HTTP Digest Auth (opsional/dapat dikonfigurasi via `.env`).
2. **State Machine Sesi CWMP:**
   - **Tahap 1 (Inform):** Menerima `cwmp:Inform` dari CPE. Ekstrak `DeviceId` (`Manufacturer`, `OUI`, `ProductClass`, `SerialNumber`), `Event` (`0 BOOTSTRAP`, `1 BOOT`, `2 PERIODIC`, `4 VALUE CHANGE`, `6 CONNECTION REQUEST`), `CurrentTime`, dan `ParameterList` (termasuk `ConnectionRequestURL`, `SoftwareVersion`, `HardwareVersion`, IP WAN, dll.). Simpan/update data perangkat ke SQLite dan balas dengan `cwmp:InformResponse` (`MaxEnvelopes = 1`) disertai HTTP Cookie sesi.
   - **Tahap 2 (Empty POST & Task Execution):** Saat CPE mengirim HTTP POST kosong (`Content-Length: 0`), periksa antrean task (`device_tasks`) dengan status `pending` untuk perangkat tersebut. Kirim satu per satu RPC yang diminta:
     - `cwmp:GetParameterNames` (untuk discovery struktur TR-098 `InternetGatewayDevice.` atau TR-181 `Device.`).
     - `cwmp:GetParameterValues` (membaca parameter spesifik seperti SSID, password Wi-Fi, PPPoE username, RX/TX optical power, status LAN, dll.).
     - `cwmp:SetParameterValues` (mengubah konfigurasi Wi-Fi, PPPoE, DNS, PeriodicInformInterval, dll.).
     - `cwmp:Reboot` (me-restart CPE dengan `CommandKey`).
     - `cwmp:FactoryReset` (reset pabrik CPE).
     - `cwmp:Download` (mengirim file firmware `.bin` atau vendor config XML dari endpoint `/files/{filename}`).
   - **Tahap 3 (Response Handling & Fault Handling):** Tangkap balasan CPE (`GetParameterValuesResponse`, `SetParameterValuesResponse`, `GetParameterNamesResponse`, `RebootResponse`, `DownloadResponse`, atau `SOAP-ENV:Fault`), simpan hasil parameter ke tabel `device_parameters`, tandai task sebagai `completed` atau `failed` beserta pesan error-nya.
   - **Tahap 4 (Session Close):** Jika tidak ada lagi task `pending` dan CPE mengirim POST kosong, balas dengan `HTTP 204 No Content` untuk menutup sesi dengan bersih.
3. **Connection Request Trigger (Summon CPE):**
   - Implementasikan fitur untuk memicu CPE agar segera terhubung ke ACS dengan mengirim HTTP GET (mendukung Basic & Digest Auth) ke `ConnectionRequestURL` milik CPE.
4. **File Server Firmware & Config:**
   - Sediakan route `GET /files/{filename}` untuk melayani file firmware/konfigurasi yang diunggah admin saat eksekusi RPC `Download`.

---

### 3. Skema Database SQLite (Auto-Migrate)
Buat migrasi SQLite otomatis saat aplikasi dijalankan:
- `devices`: `id`, `serial_number` (UNIQUE), `oui`, `product_class`, `manufacturer`, `software_version`, `hardware_version`, `ip_address`, `connection_request_url`, `connection_request_username`, `connection_request_password`, `data_model_root` (`InternetGatewayDevice` atau `Device`), `tags` (JSON/text), `last_inform_at`, `created_at`, `updated_at`.
- `device_parameters`: `id`, `device_id` (FK), `path` (contoh: `InternetGatewayDevice.LANDevice.1.WLANConfiguration.1.SSID`), `value`, `value_type` (`xsd:string`, `xsd:unsignedInt`, `xsd:boolean`, dll.), `updated_at` (UNIQUE constraint pada `device_id, path`).
- `device_tasks`: `id`, `device_id` (FK), `rpc_method` (`GetParameterValues`, `SetParameterValues`, `GetParameterNames`, `Reboot`, `Download`, `FactoryReset`), `payload_json`, `status` (`pending`, `sent`, `completed`, `failed`), `fault_code`, `fault_string`, `created_at`, `executed_at`.
- `provision_presets`: `id`, `name`, `description`, `trigger_event` (`0 BOOTSTRAP`, `2 PERIODIC`, `MANUAL`), `match_product_class`, `actions_json`, `is_active`, `created_at`.
- `firmware_files`: `id`, `filename`, `file_type` (`1 Firmware Upgrade Image`, `3 Vendor Configuration File`), `product_class`, `version`, `file_size`, `uploaded_at`.
- `cwmp_logs`: `id`, `serial_number`, `direction` (`IN` / `OUT`), `rpc_name`, `raw_xml`, `created_at` (dengan auto-cleanup log lama agar SQLite tetap ramping).

---

### 4. Web Admin Dashboard & REST API (Port 8080)
Buat antarmuka web modern (dark/light clean UI) yang dilindungi autentikasi session login admin:
1. **Halaman Login:** Autentikasi menggunakan `ADMIN_USER` & `ADMIN_PASS` dari `.env`.
2. **Dashboard Overview:** Statistik total perangkat, perangkat online (Inform < 10 menit terakhir), offline, antrean task pending/failed, serta grafik/ringkasan per model CPE (`ProductClass`).
3. **Daftar Perangkat (Devices):** Tabel pencarian & filter berdasarkan Serial Number, IP, Model, atau Status Online/Offline, lengkap dengan tombol cepat **Summon (Connection Request)** dan **Reboot**.
4. **Detail Perangkat & Parameter Explorer:**
   - Informasi lengkap perangkat (SN, OUI, MAC/IP, Firmware, Last Inform).
   - **Quick Actions:** Form cepat untuk ganti SSID & Password Wi-Fi, setting PPPoE, Reboot, dan Refresh Parameters (otomatis mendeteksi TR-098 vs TR-181).
   - **Parameter Tree / Table:** Pencarian parameter secara real-time, tombol edit value langsung (membuat task `SetParameterValues`), dan tombol refresh nilai (`GetParameterValues`).
   - **Task Queue & History:** Melihat status task yang sedang berjalan atau gagal beserta detail SOAP Fault.
   - **Live XML Packet Inspector:** Melihat log pertukaran SOAP XML mentah (`IN` / `OUT`) khusus perangkat tersebut untuk debugging vendor quirks.
5. **Presets & Auto-Provisioning:** Membuat aturan otomatis (misalnya saat perangkat baru melakukan `0 BOOTSTRAP`, otomatis set `PeriodicInformInterval = 300`, set password admin CPE, dan tarik parameter dasar).
6. **Firmware & File Manager:** Upload dan kelola file firmware/config untuk dikirim ke CPE.

---

### 5. Tahapan Eksekusi (Kerjakan Secara Bertahap)
Kerjakan proyek ini fase demi fase dan pastikan `cargo check` / `cargo build` lolos tanpa error di setiap akhir fase sebelum lanjut ke fase berikutnya:

- **Fase 1 (Inisialisasi & Database):** Setup `Cargo.toml`, konfigurasi `.env`, koneksi SQLite dengan auto-migration seluruh tabel, dan struktur modular (`src/main.rs`, `src/config.rs`, `src/db.rs`, `src/models.rs`).
- **Fase 2 (Parser SOAP XML & State Machine CWMP):** Implementasikan parser XML yang tahan variasi namespace vendor, builder response SOAP XML valid, handler lengkap siklus `Inform` -> `Empty POST` -> `RPC Execution` -> `Fault/Response` -> `204 No Content`, serta fungsi HTTP Digest/Basic Connection Request.
- **Fase 3 (Simulator CPE / Unit & Integration Test):** Buat modul test (`tests/cwmp_session_test.rs`) yang mensimulasikan siklus sesi penuh CPE (mengirim SOAP `Inform`, mengirim POST kosong, menerima `GetParameterValues` / `SetParameterValues`, dan membalasnya) untuk membuktikan state-machine bekerja 100% akurat.
- **Fase 4 (REST API & Web Dashboard):** Bangun seluruh endpoint API internal dan template HTML/Tailwind/Alpine.js (embedded dalam binary) untuk Login, Dashboard, Device Explorer, Quick Wi-Fi/PPPoE Provisioning, XML Inspector, Presets, dan Firmware Manager.
- **Fase 5 (Verifikasi Akhir & Dokumentasi Deploy):** Jalankan `cargo test` dan `cargo build --release`, pastikan tidak ada warning kritis, lalu buatkan `README.md` berisi cara menjalankan binary, contoh konfigurasi `.env`, dan contoh konfigurasi systemd service di Linux VPS.

Mulai sekarang dari **Fase 1** dan laporkan progres setiap selesai satu fase.