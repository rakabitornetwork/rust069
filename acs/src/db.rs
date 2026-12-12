//! Koneksi SQLite (WAL) + auto-migration + query helper.

use std::{str::FromStr, time::Duration};

use sqlx::{
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous},
    Row, SqlitePool,
};

use crate::models::{Device, DeviceTask, ParamValue};

/// Daftar migrasi berurutan. Indeks + 1 = `PRAGMA user_version` setelah migrasi dijalankan.
const MIGRATIONS: &[&str] = &[
    // v1: skema awal
    r#"
CREATE TABLE IF NOT EXISTS devices (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    serial_number TEXT NOT NULL UNIQUE,
    oui TEXT NOT NULL DEFAULT '',
    product_class TEXT NOT NULL DEFAULT '',
    manufacturer TEXT NOT NULL DEFAULT '',
    software_version TEXT NOT NULL DEFAULT '',
    hardware_version TEXT NOT NULL DEFAULT '',
    ip_address TEXT NOT NULL DEFAULT '',
    connection_request_url TEXT NOT NULL DEFAULT '',
    connection_request_username TEXT NOT NULL DEFAULT '',
    connection_request_password TEXT NOT NULL DEFAULT '',
    data_model_root TEXT NOT NULL DEFAULT 'InternetGatewayDevice',
    tags TEXT NOT NULL DEFAULT '[]',
    last_events TEXT NOT NULL DEFAULT '',
    last_inform_at TEXT,
    created_at TEXT NOT NULL DEFAULT (datetime('now')),
    updated_at TEXT NOT NULL DEFAULT (datetime('now'))
);
CREATE INDEX IF NOT EXISTS idx_devices_last_inform ON devices(last_inform_at);
CREATE INDEX IF NOT EXISTS idx_devices_product_class ON devices(product_class);

CREATE TABLE IF NOT EXISTS device_parameters (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    device_id INTEGER NOT NULL REFERENCES devices(id) ON DELETE CASCADE,
    path TEXT NOT NULL,
    value TEXT NOT NULL DEFAULT '',
    value_type TEXT NOT NULL DEFAULT 'xsd:string',
    writable INTEGER,
    updated_at TEXT NOT NULL DEFAULT (datetime('now')),
    UNIQUE(device_id, path)
);

CREATE TABLE IF NOT EXISTS device_tasks (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    device_id INTEGER NOT NULL REFERENCES devices(id) ON DELETE CASCADE,
    rpc_method TEXT NOT NULL,
    payload_json TEXT NOT NULL DEFAULT '{}',
    status TEXT NOT NULL DEFAULT 'pending',
    fault_code TEXT,
    fault_string TEXT,
    created_at TEXT NOT NULL DEFAULT (datetime('now')),
    executed_at TEXT
);
CREATE INDEX IF NOT EXISTS idx_tasks_device_status ON device_tasks(device_id, status);
CREATE INDEX IF NOT EXISTS idx_tasks_status ON device_tasks(status);

CREATE TABLE IF NOT EXISTS provision_presets (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    trigger_event TEXT NOT NULL DEFAULT '0 BOOTSTRAP',
    match_product_class TEXT NOT NULL DEFAULT '',
    actions_json TEXT NOT NULL DEFAULT '[]',
    is_active INTEGER NOT NULL DEFAULT 1,
    created_at TEXT NOT NULL DEFAULT (datetime('now'))
);

CREATE TABLE IF NOT EXISTS firmware_files (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    filename TEXT NOT NULL UNIQUE,
    file_type TEXT NOT NULL DEFAULT '1 Firmware Upgrade Image',
    product_class TEXT NOT NULL DEFAULT '',
    version TEXT NOT NULL DEFAULT '',
    file_size INTEGER NOT NULL DEFAULT 0,
    uploaded_at TEXT NOT NULL DEFAULT (datetime('now'))
);

CREATE TABLE IF NOT EXISTS cwmp_logs (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    serial_number TEXT NOT NULL DEFAULT '',
    direction TEXT NOT NULL,
    rpc_name TEXT NOT NULL DEFAULT '',
    raw_xml TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL DEFAULT (datetime('now'))
);
CREATE INDEX IF NOT EXISTS idx_logs_serial ON cwmp_logs(serial_number, id);
CREATE INDEX IF NOT EXISTS idx_logs_created ON cwmp_logs(created_at);

INSERT INTO provision_presets (name, description, trigger_event, match_product_class, actions_json, is_active)
VALUES (
    'Contoh: Bootstrap default',
    'Contoh preset (nonaktif). Set PeriodicInformInterval 300 detik dan tarik parameter dasar saat 0 BOOTSTRAP.',
    '0 BOOTSTRAP',
    '',
    '[{"type":"set","name":"{root}.ManagementServer.PeriodicInformEnable","value":"true","value_type":"xsd:boolean"},{"type":"set","name":"{root}.ManagementServer.PeriodicInformInterval","value":"300","value_type":"xsd:unsignedInt"},{"type":"get","names":["{root}.DeviceInfo."]}]',
    0
);
"#,
    // v2: pengaturan aplikasi (mis. hash password admin yang diganti dari panel)
    r#"
CREATE TABLE IF NOT EXISTS settings (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL,
    updated_at TEXT NOT NULL DEFAULT (datetime('now'))
);
"#,
];

pub async fn connect(database_url: &str) -> anyhow::Result<SqlitePool> {
    let in_memory = database_url.contains(":memory:");
    let opts = SqliteConnectOptions::from_str(database_url)?
        .create_if_missing(true)
        .journal_mode(if in_memory { SqliteJournalMode::Memory } else { SqliteJournalMode::Wal })
        .synchronous(SqliteSynchronous::Normal)
        .foreign_keys(true)
        .busy_timeout(Duration::from_secs(10));
    let pool = SqlitePoolOptions::new()
        // Database in-memory hanya hidup di satu koneksi.
        .max_connections(if in_memory { 1 } else { 8 })
        .min_connections(if in_memory { 1 } else { 0 })
        .idle_timeout(if in_memory { None } else { Some(Duration::from_secs(600)) })
        .max_lifetime(if in_memory { None } else { Some(Duration::from_secs(3600)) })
        .connect_with(opts)
        .await?;
    migrate(&pool).await?;
    Ok(pool)
}

pub async fn migrate(pool: &SqlitePool) -> anyhow::Result<()> {
    let current: i64 = sqlx::query_scalar("PRAGMA user_version").fetch_one(pool).await?;
    for (idx, sql) in MIGRATIONS.iter().enumerate() {
        let version = idx as i64 + 1;
        if version <= current {
            continue;
        }
        let mut tx = pool.begin().await?;
        sqlx::raw_sql(sql).execute(&mut *tx).await?;
        sqlx::raw_sql(&format!("PRAGMA user_version = {version}"))
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        tracing::info!("migrasi database v{version} diterapkan");
    }
    Ok(())
}

pub fn now() -> String {
    chrono::Utc::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

// ---------------------------------------------------------------- settings

pub const ADMIN_PASSWORD_HASH_KEY: &str = "admin_password_hash";

/// (nilai, updated_at)
pub async fn get_setting(pool: &SqlitePool, key: &str) -> sqlx::Result<Option<(String, String)>> {
    sqlx::query_as("SELECT value, updated_at FROM settings WHERE key = ?")
        .bind(key)
        .fetch_optional(pool)
        .await
}

pub async fn set_setting(pool: &SqlitePool, key: &str, value: &str) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO settings (key, value, updated_at) VALUES (?, ?, ?) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
    )
    .bind(key)
    .bind(value)
    .bind(now())
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn delete_setting(pool: &SqlitePool, key: &str) -> sqlx::Result<bool> {
    Ok(sqlx::query("DELETE FROM settings WHERE key = ?").bind(key).execute(pool).await?.rows_affected() > 0)
}

// ---------------------------------------------------------------- devices

pub async fn device_by_id(pool: &SqlitePool, id: i64) -> sqlx::Result<Option<Device>> {
    sqlx::query_as::<_, Device>("SELECT * FROM devices WHERE id = ?")
        .bind(id)
        .fetch_optional(pool)
        .await
}

pub async fn device_by_serial(pool: &SqlitePool, serial: &str) -> sqlx::Result<Option<Device>> {
    sqlx::query_as::<_, Device>("SELECT * FROM devices WHERE serial_number = ?")
        .bind(serial)
        .fetch_optional(pool)
        .await
}

/// Upsert hasil Inform; mengembalikan (device_id, is_new).
#[allow(clippy::too_many_arguments)]
pub async fn upsert_device_from_inform(
    pool: &SqlitePool,
    serial: &str,
    oui: &str,
    product_class: &str,
    manufacturer: &str,
    software_version: &str,
    hardware_version: &str,
    ip_address: &str,
    cr_url: &str,
    data_model_root: &str,
    events: &str,
) -> sqlx::Result<(i64, bool)> {
    let existing: Option<i64> = sqlx::query_scalar("SELECT id FROM devices WHERE serial_number = ?")
        .bind(serial)
        .fetch_optional(pool)
        .await?;
    let ts = now();
    // Kolom yang tidak dikirim di Inform kali ini tidak ditimpa dengan string kosong.
    sqlx::query(
        r#"INSERT INTO devices (serial_number, oui, product_class, manufacturer, software_version,
               hardware_version, ip_address, connection_request_url, data_model_root, last_events,
               last_inform_at, created_at, updated_at)
           VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?11, ?11)
           ON CONFLICT(serial_number) DO UPDATE SET
               oui = CASE WHEN excluded.oui <> '' THEN excluded.oui ELSE devices.oui END,
               product_class = CASE WHEN excluded.product_class <> '' THEN excluded.product_class ELSE devices.product_class END,
               manufacturer = CASE WHEN excluded.manufacturer <> '' THEN excluded.manufacturer ELSE devices.manufacturer END,
               software_version = CASE WHEN excluded.software_version <> '' THEN excluded.software_version ELSE devices.software_version END,
               hardware_version = CASE WHEN excluded.hardware_version <> '' THEN excluded.hardware_version ELSE devices.hardware_version END,
               ip_address = CASE WHEN excluded.ip_address <> '' THEN excluded.ip_address ELSE devices.ip_address END,
               connection_request_url = CASE WHEN excluded.connection_request_url <> '' THEN excluded.connection_request_url ELSE devices.connection_request_url END,
               data_model_root = excluded.data_model_root,
               last_events = excluded.last_events,
               last_inform_at = excluded.last_inform_at,
               updated_at = excluded.updated_at"#,
    )
    .bind(serial)
    .bind(oui)
    .bind(product_class)
    .bind(manufacturer)
    .bind(software_version)
    .bind(hardware_version)
    .bind(ip_address)
    .bind(cr_url)
    .bind(data_model_root)
    .bind(events)
    .bind(&ts)
    .execute(pool)
    .await?;
    let id: i64 = sqlx::query_scalar("SELECT id FROM devices WHERE serial_number = ?")
        .bind(serial)
        .fetch_one(pool)
        .await?;
    Ok((id, existing.is_none()))
}

// ---------------------------------------------------------------- parameters

/// Simpan banyak nilai parameter sekaligus (satu transaksi).
pub async fn upsert_parameters(pool: &SqlitePool, device_id: i64, params: &[ParamValue]) -> sqlx::Result<()> {
    if params.is_empty() {
        return Ok(());
    }
    let ts = now();
    let mut tx = pool.begin().await?;
    for p in params {
        if p.name.is_empty() {
            continue;
        }
        sqlx::query(
            r#"INSERT INTO device_parameters (device_id, path, value, value_type, updated_at)
               VALUES (?, ?, ?, ?, ?)
               ON CONFLICT(device_id, path) DO UPDATE SET
                   value = excluded.value, value_type = excluded.value_type, updated_at = excluded.updated_at"#,
        )
        .bind(device_id)
        .bind(&p.name)
        .bind(&p.value)
        .bind(if p.value_type.is_empty() { "xsd:string" } else { p.value_type.as_str() })
        .bind(&ts)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await
}

/// Simpan hasil GetParameterNames (nama + writable) tanpa menimpa nilai yang sudah ada.
pub async fn upsert_parameter_names(pool: &SqlitePool, device_id: i64, names: &[(String, bool)]) -> sqlx::Result<()> {
    let ts = now();
    let mut tx = pool.begin().await?;
    for (name, writable) in names {
        if name.is_empty() || name.ends_with('.') {
            continue;
        }
        sqlx::query(
            r#"INSERT INTO device_parameters (device_id, path, value, value_type, writable, updated_at)
               VALUES (?, ?, '', 'xsd:string', ?, ?)
               ON CONFLICT(device_id, path) DO UPDATE SET writable = excluded.writable"#,
        )
        .bind(device_id)
        .bind(name)
        .bind(*writable as i64)
        .bind(&ts)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await
}

pub async fn parameter_value(pool: &SqlitePool, device_id: i64, path: &str) -> sqlx::Result<Option<(String, String)>> {
    let row = sqlx::query("SELECT value, value_type FROM device_parameters WHERE device_id = ? AND path = ?")
        .bind(device_id)
        .bind(path)
        .fetch_optional(pool)
        .await?;
    Ok(row.map(|r| (r.get::<String, _>(0), r.get::<String, _>(1))))
}

/// Cari path parameter dengan pola LIKE (mis. `%.WANPPPConnection.%.Username`).
pub async fn parameter_paths_like(pool: &SqlitePool, device_id: i64, pattern: &str) -> sqlx::Result<Vec<String>> {
    sqlx::query_scalar("SELECT path FROM device_parameters WHERE device_id = ? AND path LIKE ? ORDER BY path")
        .bind(device_id)
        .bind(pattern)
        .fetch_all(pool)
        .await
}

/// Parameter `Username` PPPoE perangkat: (path, nilai). Memilih koneksi PPP yang username-nya terisi
/// (ONT sering punya beberapa WANPPPConnection, mis. TR-069/VoIP/Internet); bila semuanya kosong,
/// yang pertama menurut urutan path. `None` jika ONT belum pernah melaporkan parameter PPP.
pub async fn pppoe_username_param(pool: &SqlitePool, device_id: i64, root: &str) -> sqlx::Result<Option<(String, String)>> {
    let pattern = if root == "Device" {
        "Device.PPP.Interface.%.Username"
    } else {
        "%.WANPPPConnection.%.Username"
    };
    let rows: Vec<(String, String)> =
        sqlx::query_as("SELECT path, value FROM device_parameters WHERE device_id = ? AND path LIKE ? ORDER BY path")
            .bind(device_id)
            .bind(pattern)
            .fetch_all(pool)
            .await?;
    let rows: Vec<(String, String)> = rows.into_iter().filter(|(p, _)| !p.contains("X_CU_Function")).collect();
    Ok(rows.iter().find(|(_, v)| !v.is_empty()).or_else(|| rows.first()).cloned())
}

// ---------------------------------------------------------------- tasks

pub async fn next_pending_task(pool: &SqlitePool, device_id: i64) -> sqlx::Result<Option<DeviceTask>> {
    sqlx::query_as::<_, DeviceTask>(
        "SELECT * FROM device_tasks WHERE device_id = ? AND status = 'pending' ORDER BY id LIMIT 1",
    )
    .bind(device_id)
    .fetch_optional(pool)
    .await
}

pub async fn task_by_id(pool: &SqlitePool, id: i64) -> sqlx::Result<Option<DeviceTask>> {
    sqlx::query_as::<_, DeviceTask>("SELECT * FROM device_tasks WHERE id = ?")
        .bind(id)
        .fetch_optional(pool)
        .await
}

pub async fn mark_task_sent(pool: &SqlitePool, id: i64) -> sqlx::Result<()> {
    sqlx::query("UPDATE device_tasks SET status = 'sent', executed_at = ? WHERE id = ?")
        .bind(now())
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn complete_task(pool: &SqlitePool, id: i64) -> sqlx::Result<()> {
    sqlx::query("UPDATE device_tasks SET status = 'completed', fault_code = NULL, fault_string = NULL WHERE id = ?")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn fail_task(pool: &SqlitePool, id: i64, code: &str, msg: &str) -> sqlx::Result<()> {
    sqlx::query("UPDATE device_tasks SET status = 'failed', fault_code = ?, fault_string = ? WHERE id = ?")
        .bind(code)
        .bind(msg)
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Task yang masih `sent` dari sesi sebelumnya (CPE putus sebelum membalas) ditandai gagal,
/// bukan dikirim ulang, agar tidak terjadi loop Reboot/Download.
pub async fn fail_stale_sent_tasks(pool: &SqlitePool, device_id: i64) -> sqlx::Result<u64> {
    let r = sqlx::query(
        "UPDATE device_tasks SET status = 'failed', fault_code = 'ACS', \
         fault_string = 'Sesi CWMP berakhir sebelum CPE membalas RPC' \
         WHERE device_id = ? AND status = 'sent'",
    )
    .bind(device_id)
    .execute(pool)
    .await?;
    Ok(r.rows_affected())
}

// ---------------------------------------------------------------- logs

const MAX_LOG_BYTES: usize = 512 * 1024;

pub async fn log_cwmp(pool: &SqlitePool, serial: &str, direction: &str, rpc_name: &str, raw: &str) {
    let raw = if raw.len() > MAX_LOG_BYTES {
        let mut cut = MAX_LOG_BYTES;
        while !raw.is_char_boundary(cut) {
            cut -= 1;
        }
        format!("{}\n<!-- ... dipotong, total {} byte -->", &raw[..cut], raw.len())
    } else {
        raw.to_string()
    };
    if let Err(e) = sqlx::query(
        "INSERT INTO cwmp_logs (serial_number, direction, rpc_name, raw_xml, created_at) VALUES (?, ?, ?, ?, ?)",
    )
    .bind(serial)
    .bind(direction)
    .bind(rpc_name)
    .bind(raw)
    .bind(now())
    .execute(pool)
    .await
    {
        tracing::warn!("gagal menulis cwmp_logs: {e}");
    }
}

/// Hapus log lama (berdasarkan umur dan jumlah baris maksimum).
pub async fn cleanup_logs(pool: &SqlitePool, retention_days: i64, max_rows: i64) -> sqlx::Result<u64> {
    let a = sqlx::query("DELETE FROM cwmp_logs WHERE created_at < datetime('now', ?)")
        .bind(format!("-{retention_days} days"))
        .execute(pool)
        .await?
        .rows_affected();
    let b = sqlx::query(
        "DELETE FROM cwmp_logs WHERE id <= (SELECT id FROM cwmp_logs ORDER BY id DESC LIMIT 1 OFFSET ?)",
    )
    .bind(max_rows)
    .execute(pool)
    .await?
    .rows_affected();
    Ok(a + b)
}
