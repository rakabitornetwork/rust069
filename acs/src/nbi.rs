//! API kompatibel **NBI GenieACS** (subset) agar aplikasi lain yang sebelumnya memakai GenieACS
//! tetap berfungsi tanpa diubah. Yang didukung:
//!
//! * `GET  /devices?query=&projection=&sort=&limit=&skip=` — daftar/cari perangkat, pohon parameter
//!   bersarang (`{"A":{"B":{"_value":..}}}`), `_id` berformat `OUI-ProductClass-Serial`,
//!   serta parameter virtual `VirtualParameters.RXPower` (dBm).
//! * `POST /devices/{id}/tasks[?connection_request&timeout=ms]` — `setParameterValues`, `refreshObject`,
//!   `getParameterValues`, `reboot`.
//!
//! Dilindungi Basic auth (`NBI_USERNAME`/`NBI_PASSWORD`) dan secara bawaan hanya mendengarkan di
//! `127.0.0.1`. Filter `query` yang tidak dikenal ditolak (HTTP 400), bukan diabaikan diam-diam.

use std::{collections::HashMap, time::Duration};

use axum::{
    extract::{Path, Query, Request, State},
    http::{header, HeaderMap, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde_json::{json, Map, Value};

use crate::{auth, db, models::{Device, SpvValue}, optical, provision, state::AppState};

pub fn router(st: AppState) -> Router {
    Router::new()
        .route("/devices", get(list_devices))
        .route("/devices/", get(list_devices))
        .route("/devices/{id}/tasks", post(post_task))
        .layer(middleware::from_fn_with_state(st.clone(), basic_auth))
        .with_state(st)
}

fn err(code: StatusCode, msg: impl Into<String>) -> Response {
    (code, msg.into()).into_response()
}

async fn basic_auth(State(st): State<AppState>, req: Request, next: Next) -> Response {
    let ok = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .map(auth::split_scheme)
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("basic"))
        .and_then(|(_, rest)| auth::decode_basic(rest))
        // Kedua pembanding selalu dievaluasi (tidak short-circuit) agar waktunya konstan.
        .map(|(u, p)| auth::ct_eq(&u, &st.cfg.nbi_username) & auth::ct_eq(&p, &st.cfg.nbi_password))
        .unwrap_or(false);
    if ok {
        next.run(req).await
    } else {
        let mut h = HeaderMap::new();
        h.insert(header::WWW_AUTHENTICATE, "Basic realm=\"nbi\"".parse().unwrap());
        (StatusCode::UNAUTHORIZED, h, "Unauthorized").into_response()
    }
}

/// `encodeURIComponent` ala JavaScript, sama seperti GenieACS membentuk `_id`.
fn uri_component(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn genie_id(d: &Device) -> String {
    format!("{}-{}-{}", uri_component(&d.oui), uri_component(&d.product_class), uri_component(&d.serial_number))
}

/// Cocok dengan `_id` bentuk ter-encode maupun hasil decode URL.
fn id_matches(d: &Device, id: &str) -> bool {
    genie_id(d) == id || format!("{}-{}-{}", d.oui, d.product_class, d.serial_number) == id
}

fn iso(ts: &str) -> Option<String> {
    chrono::NaiveDateTime::parse_from_str(ts, "%Y-%m-%d %H:%M:%S")
        .ok()
        .map(|t| format!("{}.000Z", t.format("%Y-%m-%dT%H:%M:%S")))
}

fn typed_value(value: &str, ty: &str) -> Value {
    let t = ty.to_ascii_lowercase();
    if t.contains("int") || t.contains("long") {
        if let Ok(n) = value.parse::<i64>() {
            return json!(n);
        }
    } else if t.contains("boolean") {
        match value.to_ascii_lowercase().as_str() {
            "1" | "true" => return json!(true),
            "0" | "false" => return json!(false),
            _ => {}
        }
    }
    json!(value)
}

/// Sisipkan satu parameter ke pohon bersarang menurut jalurnya.
fn insert_leaf(root: &mut Map<String, Value>, path: &str, leaf: Value) {
    let mut cur = root;
    let segs: Vec<&str> = path.split('.').filter(|s| !s.is_empty()).collect();
    for (i, seg) in segs.iter().enumerate() {
        if i + 1 == segs.len() {
            cur.insert((*seg).to_string(), leaf);
            return;
        }
        let entry = cur.entry((*seg).to_string()).or_insert_with(|| json!({}));
        if !entry.is_object() {
            *entry = json!({});
        }
        cur = entry.as_object_mut().unwrap();
    }
}

const VIRTUAL_RX: &str = "VirtualParameters.RXPower";

/// RX Power (dBm) dari parameter optik vendor mana pun yang pernah dilaporkan ONT.
async fn virtual_rx_power(st: &AppState, device_id: i64) -> Option<f64> {
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT path, value FROM device_parameters WHERE device_id = ? AND path LIKE '%RXPower' ORDER BY path",
    )
    .bind(device_id)
    .fetch_all(&st.db)
    .await
    .ok()?;
    rows.iter()
        .filter(|(p, _)| p.contains("WANDevice") || p.contains("Optical") || p.contains("PON"))
        .find_map(|(_, v)| optical::to_dbm(v.trim()))
        .map(|(dbm, _)| (dbm * 100.0).round() / 100.0)
}

async fn device_json(st: &AppState, d: &Device, projection: &[String]) -> Value {
    let mut obj = Map::new();
    obj.insert("_id".into(), json!(genie_id(d)));
    obj.insert(
        "_deviceId".into(),
        json!({"_Manufacturer": d.manufacturer, "_OUI": d.oui, "_ProductClass": d.product_class, "_SerialNumber": d.serial_number}),
    );
    if let Some(t) = d.last_inform_at.as_deref().and_then(iso) {
        obj.insert("_lastInform".into(), json!(t));
    }

    let real: Vec<&String> = projection
        .iter()
        .filter(|p| !p.starts_with('_') && p.as_str() != VIRTUAL_RX && !p.starts_with("VirtualParameters."))
        .collect();
    if !real.is_empty() {
        let mut sql = String::from("SELECT path, value, value_type, writable FROM device_parameters WHERE device_id = ? AND (");
        sql.push_str(&real.iter().map(|_| "path = ? OR path LIKE ? ESCAPE '\\'").collect::<Vec<_>>().join(" OR "));
        sql.push(')');
        let mut q = sqlx::query_as::<_, (String, String, String, Option<i64>)>(&sql).bind(d.id);
        for p in &real {
            let esc = p.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
            q = q.bind((*p).clone()).bind(format!("{esc}.%"));
        }
        for (path, value, ty, writable) in q.fetch_all(&st.db).await.unwrap_or_default() {
            let mut leaf = json!({"_value": typed_value(&value, &ty), "_type": ty});
            if let Some(w) = writable {
                leaf["_writable"] = json!(w != 0);
            }
            insert_leaf(&mut obj, &path, leaf);
        }
    }
    if projection.iter().any(|p| p == VIRTUAL_RX) {
        if let Some(dbm) = virtual_rx_power(st, d.id).await {
            insert_leaf(&mut obj, VIRTUAL_RX, json!({"_value": dbm, "_type": "xsd:string"}));
        }
    }
    Value::Object(obj)
}

/// Terjemahkan `query` (JSON ala Mongo, hanya kesamaan) menjadi daftar syarat.
fn parse_query(raw: Option<&str>) -> Result<Vec<(String, String)>, String> {
    let Some(raw) = raw.filter(|s| !s.trim().is_empty()) else { return Ok(vec![]) };
    let v: Value = serde_json::from_str(raw).map_err(|e| format!("query bukan JSON: {e}"))?;
    let o = v.as_object().ok_or("query harus objek JSON")?;
    let mut out = vec![];
    for (k, val) in o {
        match k.as_str() {
            "_id" | "_deviceId._SerialNumber" | "_deviceId._OUI" | "_deviceId._ProductClass" | "_deviceId._Manufacturer" => {
                let s = val.as_str().ok_or_else(|| format!("nilai {k} harus string"))?;
                out.push((k.clone(), s.to_string()));
            }
            _ => return Err(format!("filter '{k}' tidak didukung (yang didukung: _id, _deviceId._SerialNumber/_OUI/_ProductClass/_Manufacturer)")),
        }
    }
    Ok(out)
}

fn matches(d: &Device, conds: &[(String, String)]) -> bool {
    conds.iter().all(|(k, v)| match k.as_str() {
        "_id" => id_matches(d, v),
        "_deviceId._SerialNumber" => &d.serial_number == v,
        "_deviceId._OUI" => &d.oui == v,
        "_deviceId._ProductClass" => &d.product_class == v,
        "_deviceId._Manufacturer" => &d.manufacturer == v,
        _ => false,
    })
}

async fn list_devices(State(st): State<AppState>, Query(q): Query<HashMap<String, String>>) -> Response {
    let conds = match parse_query(q.get("query").map(String::as_str)) {
        Ok(c) => c,
        Err(e) => return err(StatusCode::BAD_REQUEST, e),
    };
    let projection: Vec<String> = q
        .get("projection")
        .map(|p| p.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect())
        .unwrap_or_default();
    let desc = q
        .get("sort")
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .and_then(|v| v.get("_id").and_then(Value::as_i64))
        .map(|n| n < 0)
        .unwrap_or(false);
    let skip: usize = q.get("skip").and_then(|s| s.parse().ok()).unwrap_or(0);
    let limit: usize = q.get("limit").and_then(|s| s.parse().ok()).unwrap_or(usize::MAX);

    let all = match sqlx::query_as::<_, Device>("SELECT * FROM devices").fetch_all(&st.db).await {
        Ok(v) => v,
        Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    let mut hits: Vec<(String, Device)> = all.into_iter().filter(|d| matches(d, &conds)).map(|d| (genie_id(&d), d)).collect();
    hits.sort_by(|a, b| a.0.cmp(&b.0));
    if desc {
        hits.reverse();
    }
    let total = hits.len();
    let mut out = Vec::new();
    for (_, d) in hits.into_iter().skip(skip).take(limit) {
        out.push(device_json(&st, &d, &projection).await);
    }
    let mut h = HeaderMap::new();
    h.insert("X-Total-Count", total.to_string().parse().unwrap());
    (StatusCode::OK, h, Json(out)).into_response()
}

fn as_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

async fn post_task(
    State(st): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
    Json(body): Json<Value>,
) -> Response {
    let devices = sqlx::query_as::<_, Device>("SELECT * FROM devices").fetch_all(&st.db).await.unwrap_or_default();
    let Some(device) = devices.into_iter().find(|d| id_matches(d, &id)) else {
        return err(StatusCode::NOT_FOUND, "Perangkat tidak ditemukan");
    };

    let name = body.get("name").and_then(Value::as_str).unwrap_or("");
    let created = match name {
        "setParameterValues" => {
            let Some(arr) = body.get("parameterValues").and_then(Value::as_array).filter(|a| !a.is_empty()) else {
                return err(StatusCode::BAD_REQUEST, "parameterValues wajib berupa array [[path, nilai, tipe], ...]");
            };
            let mut values = Vec::new();
            for item in arr {
                let Some(t) = item.as_array().filter(|t| t.len() >= 2) else {
                    return err(StatusCode::BAD_REQUEST, "setiap parameterValues harus [path, nilai, tipe?]");
                };
                let Some(path) = t[0].as_str().filter(|p| !p.is_empty()) else {
                    return err(StatusCode::BAD_REQUEST, "path parameter harus string");
                };
                values.push(SpvValue {
                    name: path.to_string(),
                    value: as_text(&t[1]),
                    value_type: t.get(2).and_then(Value::as_str).map(str::to_string),
                });
            }
            provision::set_values_task(&st.db, &device, values).await
        }
        "refreshObject" | "getParameterValues" => provision::refresh_task(&st.db, &device).await,
        "reboot" => provision::create_task(&st.db, device.id, "Reboot", json!({})).await,
        other => return err(StatusCode::BAD_REQUEST, format!("task '{other}' tidak didukung")),
    };
    let task_id = match created {
        Ok(t) => t,
        Err(e) => return err(StatusCode::BAD_REQUEST, e),
    };

    // Tanpa connection_request: diantrekan sampai ONT inform berikutnya (seperti GenieACS).
    if !q.contains_key("connection_request") {
        return (StatusCode::ACCEPTED, Json(json!({"_id": task_id.to_string(), "name": name, "status": "queued"}))).into_response();
    }
    let cr = crate::cwmp::summon(&st, &device).await;
    if !cr.ok {
        return (StatusCode::ACCEPTED, Json(json!({"_id": task_id.to_string(), "name": name, "status": "queued", "connection_request": cr.message}))).into_response();
    }
    let wait = Duration::from_millis(q.get("timeout").and_then(|s| s.parse().ok()).unwrap_or(3000u64).min(30_000));
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        if let Ok(Some(t)) = db::task_by_id(&st.db, task_id).await {
            match t.status.as_str() {
                "completed" => return Json(json!({"_id": task_id.to_string(), "name": name, "status": "completed"})).into_response(),
                "failed" => {
                    let msg = format!("Task gagal: {} {}", t.fault_code.unwrap_or_default(), t.fault_string.unwrap_or_default());
                    return err(StatusCode::BAD_GATEWAY, msg);
                }
                _ => {}
            }
        }
        if tokio::time::Instant::now() >= deadline {
            return (StatusCode::ACCEPTED, Json(json!({"_id": task_id.to_string(), "name": name, "status": "queued"}))).into_response();
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn id_format_and_encoding() {
        assert_eq!(uri_component("a b/c"), "a%20b%2Fc");
        assert_eq!(uri_component("F477-V2"), "F477-V2");
    }

    #[test]
    fn tree_and_types() {
        let mut m = Map::new();
        insert_leaf(&mut m, "A.B.1.C", json!({"_value": 1}));
        insert_leaf(&mut m, "A.B.1.D", json!({"_value": 2}));
        assert_eq!(m["A"]["B"]["1"]["D"]["_value"], 2);
        assert_eq!(typed_value("7", "xsd:unsignedInt"), json!(7));
        assert_eq!(typed_value("1", "xsd:boolean"), json!(true));
        assert_eq!(typed_value("x", "xsd:string"), json!("x"));
    }

    #[test]
    fn unsupported_query_is_rejected() {
        assert!(parse_query(Some(r#"{"foo":"x"}"#)).is_err());
        assert_eq!(parse_query(Some(r#"{"_id":"a-b-c"}"#)).unwrap().len(), 1);
        assert!(parse_query(None).unwrap().is_empty());
    }
}
