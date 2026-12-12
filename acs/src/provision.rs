//! Pembuatan task RPC, eksekusi preset auto-provisioning, dan pemetaan path TR-098 / TR-181
//! untuk quick action (Wi-Fi, PPPoE, refresh).

use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::SqlitePool;

use crate::{
    db,
    models::{validate_task_payload, Device, FirmwareFile, ProvisionPreset, SpvValue},
    state::AppState,
};

/// Buat task baru. Jika sudah ada task `pending` identik untuk perangkat yang sama,
/// id task tersebut dikembalikan (mencegah antrean menumpuk akibat Inform periodik).
pub async fn create_task(pool: &SqlitePool, device_id: i64, method: &str, payload: Value) -> Result<i64, String> {
    validate_task_payload(method, &payload)?;
    let payload_json = payload.to_string();
    let existing: Option<i64> = sqlx::query_scalar(
        "SELECT id FROM device_tasks WHERE device_id = ? AND status = 'pending' AND rpc_method = ? AND payload_json = ? LIMIT 1",
    )
    .bind(device_id)
    .bind(method)
    .bind(&payload_json)
    .fetch_optional(pool)
    .await
    .map_err(|e| e.to_string())?;
    if let Some(id) = existing {
        return Ok(id);
    }
    let id = sqlx::query(
        "INSERT INTO device_tasks (device_id, rpc_method, payload_json, status, created_at) VALUES (?, ?, ?, 'pending', ?)",
    )
    .bind(device_id)
    .bind(method)
    .bind(&payload_json)
    .bind(db::now())
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?
    .last_insert_rowid();
    Ok(id)
}

pub fn expand_root(s: &str, root: &str) -> String {
    s.replace("{root}", root)
}

/// Lengkapi tipe xsd untuk nilai SPV: pakai tipe eksplisit, atau tipe tersimpan dari device_parameters.
pub async fn resolve_types(pool: &SqlitePool, device_id: i64, values: &mut [SpvValue]) {
    for v in values.iter_mut() {
        if v.value_type.as_deref().map(str::is_empty).unwrap_or(true) {
            let stored = db::parameter_value(pool, device_id, &v.name).await.ok().flatten();
            v.value_type = Some(stored.map(|(_, t)| t).unwrap_or_else(|| "xsd:string".into()));
        }
    }
}

pub async fn set_values_task(pool: &SqlitePool, device: &Device, mut values: Vec<SpvValue>) -> Result<i64, String> {
    if values.is_empty() {
        return Err("tidak ada parameter yang di-set".into());
    }
    resolve_types(pool, device.id, &mut values).await;
    create_task(pool, device.id, "SetParameterValues", json!({ "values": values, "parameter_key": "" })).await
}

/// Refresh penuh: GetParameterNames dari root lalu otomatis GetParameterValues untuk semua leaf.
pub async fn refresh_task(pool: &SqlitePool, device: &Device) -> Result<i64, String> {
    let root = format!("{}.", device.data_model_root);
    create_task(
        pool,
        device.id,
        "GetParameterNames",
        json!({ "path": root, "next_level": false, "then_get_values": true }),
    )
    .await
}

pub async fn download_task(st: &AppState, device: &Device, file: &FirmwareFile) -> Result<i64, String> {
    let url = format!("{}/files/{}", st.cfg.acs_public_url, file.filename);
    create_task(
        &st.db,
        device.id,
        "Download",
        json!({
            "file_type": file.file_type,
            "url": url,
            "file_size": file.file_size,
            "target_filename": file.filename,
            "delay_seconds": 0,
        }),
    )
    .await
}

// ---------------------------------------------------------------- quick actions

async fn first_existing(pool: &SqlitePool, device_id: i64, candidates: &[String]) -> Option<String> {
    for c in candidates {
        if let Ok(Some(_)) = db::parameter_value(pool, device_id, c).await {
            return Some(c.clone());
        }
    }
    None
}

/// Nilai SPV untuk ganti SSID/password Wi-Fi. `index` = nomor instance WLAN (1 = 2.4GHz umumnya).
pub async fn wifi_values(
    pool: &SqlitePool,
    device: &Device,
    index: u32,
    ssid: Option<&str>,
    password: Option<&str>,
) -> Vec<SpvValue> {
    let mut out = Vec::new();
    let s = |name: String, value: &str| SpvValue { name, value: value.to_string(), value_type: Some("xsd:string".into()) };
    if device.data_model_root == "Device" {
        if let Some(ssid) = ssid.filter(|v| !v.is_empty()) {
            out.push(s(format!("Device.WiFi.SSID.{index}.SSID"), ssid));
        }
        if let Some(pw) = password.filter(|v| !v.is_empty()) {
            out.push(s(format!("Device.WiFi.AccessPoint.{index}.Security.KeyPassphrase"), pw));
        }
    } else {
        let base = format!("InternetGatewayDevice.LANDevice.1.WLANConfiguration.{index}");
        if let Some(ssid) = ssid.filter(|v| !v.is_empty()) {
            out.push(s(format!("{base}.SSID"), ssid));
        }
        if let Some(pw) = password.filter(|v| !v.is_empty()) {
            // Vendor berbeda memakai path berbeda; pakai yang memang ada di perangkat.
            let candidates = vec![
                format!("{base}.PreSharedKey.1.KeyPassphrase"),
                format!("{base}.KeyPassphrase"),
                format!("{base}.PreSharedKey.1.PreSharedKey"),
            ];
            let path = first_existing(pool, device.id, &candidates)
                .await
                .unwrap_or_else(|| candidates[0].clone());
            out.push(s(path, pw));
        }
    }
    out
}

/// Nilai SPV untuk setting PPPoE (username/password).
pub async fn pppoe_values(pool: &SqlitePool, device: &Device, username: Option<&str>, password: Option<&str>) -> Vec<SpvValue> {
    let base = if device.data_model_root == "Device" {
        db::parameter_paths_like(pool, device.id, "Device.PPP.Interface.%.Username")
            .await
            .ok()
            .and_then(|v| v.into_iter().next())
            .map(|p| p.trim_end_matches(".Username").to_string())
            .unwrap_or_else(|| "Device.PPP.Interface.1".into())
    } else {
        db::parameter_paths_like(
            pool,
            device.id,
            "InternetGatewayDevice.WANDevice.%.WANConnectionDevice.%.WANPPPConnection.%.Username",
        )
        .await
        .ok()
        .and_then(|v| v.into_iter().next())
        .map(|p| p.trim_end_matches(".Username").to_string())
        .unwrap_or_else(|| "InternetGatewayDevice.WANDevice.1.WANConnectionDevice.1.WANPPPConnection.1".into())
    };
    let mut out = Vec::new();
    if let Some(u) = username.filter(|v| !v.is_empty()) {
        out.push(SpvValue { name: format!("{base}.Username"), value: u.into(), value_type: Some("xsd:string".into()) });
    }
    if let Some(p) = password.filter(|v| !v.is_empty()) {
        out.push(SpvValue { name: format!("{base}.Password"), value: p.into(), value_type: Some("xsd:string".into()) });
    }
    out
}

// ---------------------------------------------------------------- presets

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PresetAction {
    Set {
        name: String,
        value: String,
        #[serde(default, alias = "type_")]
        value_type: Option<String>,
    },
    Get {
        names: Vec<String>,
    },
    GetNames {
        path: String,
        #[serde(default)]
        next_level: bool,
    },
    Refresh,
    Reboot,
    FactoryReset,
    Download {
        filename: String,
    },
}

pub fn parse_actions(json_text: &str) -> Result<Vec<PresetAction>, String> {
    serde_json::from_str::<Vec<PresetAction>>(json_text).map_err(|e| format!("actions_json tidak valid: {e}"))
}

/// Ubah daftar aksi preset menjadi task. Aksi `set` berurutan digabung menjadi satu SetParameterValues.
pub async fn apply_actions(st: &AppState, device: &Device, actions: &[PresetAction]) -> Result<Vec<i64>, String> {
    let root = device.data_model_root.as_str();
    let mut ids = Vec::new();
    let mut pending_set: Vec<SpvValue> = Vec::new();
    for a in actions {
        if !matches!(a, PresetAction::Set { .. }) && !pending_set.is_empty() {
            ids.push(set_values_task(&st.db, device, std::mem::take(&mut pending_set)).await?);
        }
        match a {
            PresetAction::Set { name, value, value_type } => pending_set.push(SpvValue {
                name: expand_root(name, root),
                value: value.clone(),
                value_type: value_type.clone(),
            }),
            PresetAction::Get { names } => {
                let names: Vec<String> = names.iter().map(|n| expand_root(n, root)).collect();
                ids.push(create_task(&st.db, device.id, "GetParameterValues", json!({ "names": names })).await?);
            }
            PresetAction::GetNames { path, next_level } => ids.push(
                create_task(
                    &st.db,
                    device.id,
                    "GetParameterNames",
                    json!({ "path": expand_root(path, root), "next_level": next_level }),
                )
                .await?,
            ),
            PresetAction::Refresh => ids.push(refresh_task(&st.db, device).await?),
            PresetAction::Reboot => ids.push(create_task(&st.db, device.id, "Reboot", json!({})).await?),
            PresetAction::FactoryReset => ids.push(create_task(&st.db, device.id, "FactoryReset", json!({})).await?),
            PresetAction::Download { filename } => {
                let file = sqlx::query_as::<_, FirmwareFile>("SELECT * FROM firmware_files WHERE filename = ?")
                    .bind(filename)
                    .fetch_optional(&st.db)
                    .await
                    .map_err(|e| e.to_string())?
                    .ok_or_else(|| format!("file {filename} tidak ditemukan"))?;
                ids.push(download_task(st, device, &file).await?);
            }
        }
    }
    if !pending_set.is_empty() {
        ids.push(set_values_task(&st.db, device, pending_set).await?);
    }
    Ok(ids)
}

pub fn product_class_matches(pattern: &str, product_class: &str) -> bool {
    let pattern = pattern.trim();
    if pattern.is_empty() || pattern == "*" {
        return true;
    }
    pattern.split(',').map(str::trim).filter(|p| !p.is_empty()).any(|p| {
        if let Some(prefix) = p.strip_suffix('*') {
            product_class.to_ascii_lowercase().starts_with(&prefix.to_ascii_lowercase())
        } else {
            p.eq_ignore_ascii_case(product_class)
        }
    })
}

/// Jalankan preset aktif yang trigger-nya cocok dengan salah satu event Inform.
pub async fn run_presets_for_events(st: &AppState, device: &Device, events: &[String]) {
    let presets = match sqlx::query_as::<_, ProvisionPreset>("SELECT * FROM provision_presets WHERE is_active = 1 ORDER BY id")
        .fetch_all(&st.db)
        .await
    {
        Ok(p) => p,
        Err(e) => {
            tracing::error!("gagal membaca preset: {e}");
            return;
        }
    };
    for p in presets {
        let trig = p.trigger_event.trim();
        if trig.eq_ignore_ascii_case("MANUAL") {
            continue;
        }
        let hit = trig == "*" || events.iter().any(|e| e.eq_ignore_ascii_case(trig));
        if !hit || !product_class_matches(&p.match_product_class, &device.product_class) {
            continue;
        }
        match parse_actions(&p.actions_json) {
            Ok(actions) => match apply_actions(st, device, &actions).await {
                Ok(ids) => tracing::info!(
                    "preset '{}' diterapkan ke {} ({} task)",
                    p.name,
                    device.serial_number,
                    ids.len()
                ),
                Err(e) => tracing::warn!("preset '{}' gagal untuk {}: {e}", p.name, device.serial_number),
            },
            Err(e) => tracing::warn!("preset '{}': {e}", p.name),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn product_class_patterns() {
        assert!(product_class_matches("", "F660"));
        assert!(product_class_matches("f660, HG8245H", "HG8245H"));
        assert!(product_class_matches("HG8*", "HG8245H"));
        assert!(!product_class_matches("F609", "F660"));
    }

    #[test]
    fn parse_preset_actions() {
        let a = parse_actions(
            r#"[{"type":"set","name":"{root}.X","value":"1"},{"type":"get","names":["{root}.Y"]},{"type":"refresh"},{"type":"reboot"}]"#,
        )
        .unwrap();
        assert_eq!(a.len(), 4);
        assert_eq!(expand_root("{root}.X", "Device"), "Device.X");
    }
}
