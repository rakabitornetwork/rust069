//! REST API internal untuk dashboard (`/api/*`, wajib login admin).

use axum::{
    extract::{DefaultBodyLimit, Multipart, Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{delete, get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{FromRow, QueryBuilder, Sqlite};
use tokio::io::AsyncWriteExt;

use crate::{
    conn_req::ConnReqResult,
    cwmp::{safe_filename, summon},
    db,
    models::{CwmpLog, Device, DeviceParameter, DeviceTask, FirmwareFile, ProvisionPreset, SpvValue, RPC_METHODS},
    provision,
    state::AppState,
};

pub fn routes(max_upload: usize) -> Router<AppState> {
    Router::new()
        .route("/api/stats", get(stats))
        .route("/api/devices", get(list_devices))
        .route("/api/devices/{id}", get(get_device).put(update_device).delete(delete_device))
        .route("/api/devices/{id}/parameters", get(list_params))
        .route("/api/devices/{id}/tasks", get(list_device_tasks).post(create_task))
        .route("/api/devices/{id}/logs", get(list_logs))
        .route("/api/devices/{id}/summon", post(summon_device))
        .route("/api/devices/{id}/reboot", post(reboot))
        .route("/api/devices/{id}/factory-reset", post(factory_reset))
        .route("/api/devices/{id}/refresh", post(refresh))
        .route("/api/devices/{id}/hosts", get(list_hosts).post(refresh_hosts))
        .route("/api/devices/{id}/wifi", post(wifi))
        .route("/api/devices/{id}/pppoe", post(pppoe))
        .route("/api/devices/{id}/set", post(set_params))
        .route("/api/devices/{id}/get", post(get_params))
        .route("/api/devices/{id}/download", post(download))
        .route("/api/tasks", get(list_tasks))
        .route("/api/tasks/{id}", delete(delete_task))
        .route("/api/tasks/{id}/retry", post(retry_task))
        .route("/api/logs/{id}", get(get_log))
        .route("/api/presets", get(list_presets).post(create_preset))
        .route("/api/presets/{id}", axum::routing::put(update_preset).delete(delete_preset))
        .route("/api/presets/{id}/run", post(run_preset))
        .route("/api/files", get(list_files))
        .route("/api/files", post(upload_file).layer(DefaultBodyLimit::max(max_upload)))
        .route("/api/files/{id}", delete(delete_file))
}

// ---------------------------------------------------------------- error

pub struct ApiError(StatusCode, String);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}

impl From<sqlx::Error> for ApiError {
    fn from(e: sqlx::Error) -> Self {
        tracing::error!("database: {e}");
        ApiError(StatusCode::INTERNAL_SERVER_ERROR, format!("database error: {e}"))
    }
}

fn bad(msg: impl Into<String>) -> ApiError {
    ApiError(StatusCode::BAD_REQUEST, msg.into())
}

fn not_found(what: &str) -> ApiError {
    ApiError(StatusCode::NOT_FOUND, format!("{what} tidak ditemukan"))
}

type ApiResult<T = Json<Value>> = Result<T, ApiError>;

async fn load_device(st: &AppState, id: i64) -> Result<Device, ApiError> {
    db::device_by_id(&st.db, id).await?.ok_or_else(|| not_found("perangkat"))
}

fn online_expr(st: &AppState) -> String {
    format!(
        "(last_inform_at IS NOT NULL AND last_inform_at >= datetime('now', '-{} seconds'))",
        st.cfg.online_threshold_secs.max(1)
    )
}

// ---------------------------------------------------------------- stats

#[derive(Serialize, FromRow)]
struct ModelStat {
    product_class: String,
    manufacturer: String,
    total: i64,
    online: i64,
}

async fn stats(State(st): State<AppState>) -> ApiResult {
    let on = online_expr(&st);
    let (total, online): (i64, i64) =
        sqlx::query_as(&format!("SELECT COUNT(*), COALESCE(SUM({on}), 0) FROM devices"))
            .fetch_one(&st.db)
            .await?;
    let (pending, sent, failed, completed): (i64, i64, i64, i64) = sqlx::query_as(
        "SELECT COALESCE(SUM(status='pending'),0), COALESCE(SUM(status='sent'),0), \
         COALESCE(SUM(status='failed' AND created_at >= datetime('now','-1 day')),0), \
         COALESCE(SUM(status='completed' AND created_at >= datetime('now','-1 day')),0) FROM device_tasks",
    )
    .fetch_one(&st.db)
    .await?;
    let by_model: Vec<ModelStat> = sqlx::query_as(&format!(
        "SELECT product_class, MAX(manufacturer) AS manufacturer, COUNT(*) AS total, COALESCE(SUM({on}),0) AS online \
         FROM devices GROUP BY product_class ORDER BY total DESC LIMIT 20"
    ))
    .fetch_all(&st.db)
    .await?;
    let recent: Vec<DeviceRow> = sqlx::query_as(&format!(
        "SELECT *, {on} AS online FROM devices ORDER BY last_inform_at DESC LIMIT 8"
    ))
    .fetch_all(&st.db)
    .await?;
    let failed_tasks: Vec<TaskRow> = sqlx::query_as(
        "SELECT t.*, d.serial_number FROM device_tasks t JOIN devices d ON d.id = t.device_id \
         WHERE t.status = 'failed' ORDER BY t.id DESC LIMIT 8",
    )
    .fetch_all(&st.db)
    .await?;
    let sessions = st.cwmp.lock().unwrap().by_id.len();
    Ok(Json(json!({
        "devices": { "total": total, "online": online, "offline": total - online },
        "tasks": { "pending": pending, "sent": sent, "failed_24h": failed, "completed_24h": completed },
        "active_sessions": sessions,
        "by_model": by_model,
        "recent_devices": recent,
        "failed_tasks": failed_tasks,
        "online_threshold_secs": st.cfg.online_threshold_secs,
    })))
}

// ---------------------------------------------------------------- devices

#[derive(Serialize, FromRow)]
struct DeviceRow {
    #[sqlx(flatten)]
    #[serde(flatten)]
    device: Device,
    online: bool,
}

#[derive(Deserialize)]
struct DeviceQuery {
    #[serde(default)]
    q: String,
    #[serde(default)]
    status: String,
    #[serde(default)]
    model: String,
    #[serde(default)]
    page: Option<i64>,
    #[serde(default)]
    per_page: Option<i64>,
}

async fn list_devices(State(st): State<AppState>, Query(q): Query<DeviceQuery>) -> ApiResult {
    let on = online_expr(&st);
    let per_page = q.per_page.unwrap_or(50).clamp(1, 500);
    let page = q.page.unwrap_or(1).max(1);

    let build = |select: &str| {
        let mut qb: QueryBuilder<Sqlite> = QueryBuilder::new(format!("SELECT {select} FROM devices WHERE 1=1"));
        let term = q.q.trim();
        if !term.is_empty() {
            let like = format!("%{term}%");
            qb.push(" AND (serial_number LIKE ")
                .push_bind(like.clone())
                .push(" OR ip_address LIKE ")
                .push_bind(like.clone())
                .push(" OR product_class LIKE ")
                .push_bind(like.clone())
                .push(" OR manufacturer LIKE ")
                .push_bind(like.clone())
                .push(" OR oui LIKE ")
                .push_bind(like.clone())
                .push(" OR software_version LIKE ")
                .push_bind(like.clone())
                .push(" OR tags LIKE ")
                .push_bind(like)
                .push(")");
        }
        match q.status.as_str() {
            "online" => {
                qb.push(format!(" AND {on}"));
            }
            "offline" => {
                qb.push(format!(" AND NOT {on}"));
            }
            _ => {}
        }
        if !q.model.is_empty() {
            qb.push(" AND product_class = ").push_bind(q.model.clone());
        }
        qb
    };

    let total: i64 = build("COUNT(*)").build_query_scalar().fetch_one(&st.db).await?;
    let mut qb = build(&format!("*, {on} AS online"));
    qb.push(" ORDER BY last_inform_at DESC LIMIT ")
        .push_bind(per_page)
        .push(" OFFSET ")
        .push_bind((page - 1) * per_page);
    let items: Vec<DeviceRow> = qb.build_query_as().fetch_all(&st.db).await?;
    Ok(Json(json!({ "total": total, "page": page, "per_page": per_page, "items": items })))
}

async fn get_device(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult {
    let on = online_expr(&st);
    let row: DeviceRow = sqlx::query_as(&format!("SELECT *, {on} AS online FROM devices WHERE id = ?"))
        .bind(id)
        .fetch_optional(&st.db)
        .await?
        .ok_or_else(|| not_found("perangkat"))?;
    // Ringkasan parameter penting untuk panel info.
    let root = row.device.data_model_root.clone();
    let pick = |suffixes: &[&str]| {
        suffixes.iter().map(|s| format!("{root}.{s}")).collect::<Vec<_>>()
    };
    let wanted: Vec<(&str, Vec<String>)> = vec![
        ("uptime", pick(&["DeviceInfo.UpTime"])),
        ("model_name", pick(&["DeviceInfo.ModelName"])),
        ("periodic_interval", pick(&["ManagementServer.PeriodicInformInterval"])),
        (
            "ssid",
            pick(&["LANDevice.1.WLANConfiguration.1.SSID", "WiFi.SSID.1.SSID"]),
        ),
    ];
    let mut summary = serde_json::Map::new();
    for (key, paths) in wanted {
        for p in paths {
            if let Some((v, _)) = db::parameter_value(&st.db, id, &p).await? {
                summary.insert(key.into(), json!(v));
                break;
            }
        }
    }
    // MAC & optical power (nama path beragam antar vendor -> cari pola).
    for (key, pattern) in [
        ("mac_address", "%WAN%MACAddress"),
        ("rx_power", "%RXPower"),
        ("tx_power", "%TXPower"),
    ] {
        let v: Option<String> = sqlx::query_scalar(
            "SELECT value FROM device_parameters WHERE device_id = ? AND path LIKE ? AND value <> '' ORDER BY path LIMIT 1",
        )
        .bind(id)
        .bind(pattern)
        .fetch_optional(&st.db)
        .await?;
        if let Some(v) = v {
            // Daya optik: sertakan juga hasil konversi ke dBm (nilai mentah tetap dikirim).
            if key == "rx_power" || key == "tx_power" {
                if let Some((dbm, basis)) = crate::optical::to_dbm(&v) {
                    summary.insert(format!("{}_dbm", &key[..2]), json!(dbm));
                    summary.insert(format!("{}_unit", &key[..2]), json!(basis.label()));
                }
            }
            summary.insert(key.into(), json!(v));
        }
    }
    // PPPoE: username bisa dibaca; password TR-069 bersifat tulis-saja (ONT selalu membalas kosong).
    if let Some((path, user)) = db::pppoe_username_param(&st.db, id, &root).await? {
        summary.insert("pppoe_known".into(), json!(true));
        summary.insert("pppoe_path".into(), json!(path));
        if !user.is_empty() {
            summary.insert("pppoe_username".into(), json!(user));
        }
    }
    let param_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM device_parameters WHERE device_id = ?")
        .bind(id)
        .fetch_one(&st.db)
        .await?;
    let in_session = st.cwmp.lock().unwrap().by_id.values().any(|s| s.device_id == id);
    Ok(Json(json!({
        "device": row,
        "summary": summary,
        "param_count": param_count,
        "has_cr_password": !row.device.connection_request_password.is_empty(),
        "in_session": in_session,
    })))
}

#[derive(Deserialize)]
struct DeviceUpdate {
    tags: Option<Value>,
    connection_request_username: Option<String>,
    connection_request_password: Option<String>,
}

async fn update_device(State(st): State<AppState>, Path(id): Path<i64>, Json(u): Json<DeviceUpdate>) -> ApiResult {
    load_device(&st, id).await?;
    if let Some(tags) = u.tags {
        let list: Vec<String> = match tags {
            Value::Array(a) => a.into_iter().filter_map(|v| v.as_str().map(|s| s.trim().to_string())).collect(),
            Value::String(s) => s.split(',').map(|x| x.trim().to_string()).collect(),
            _ => return Err(bad("tags harus array atau string dipisah koma")),
        };
        let list: Vec<String> = list.into_iter().filter(|s| !s.is_empty()).collect();
        sqlx::query("UPDATE devices SET tags = ?, updated_at = ? WHERE id = ?")
            .bind(serde_json::to_string(&list).unwrap())
            .bind(db::now())
            .bind(id)
            .execute(&st.db)
            .await?;
    }
    if let Some(u) = u.connection_request_username {
        sqlx::query("UPDATE devices SET connection_request_username = ? WHERE id = ?")
            .bind(u)
            .bind(id)
            .execute(&st.db)
            .await?;
    }
    if let Some(p) = u.connection_request_password {
        sqlx::query("UPDATE devices SET connection_request_password = ? WHERE id = ?")
            .bind(p)
            .bind(id)
            .execute(&st.db)
            .await?;
    }
    Ok(Json(json!({ "ok": true })))
}

async fn delete_device(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult {
    let d = load_device(&st, id).await?;
    sqlx::query("DELETE FROM devices WHERE id = ?").bind(id).execute(&st.db).await?;
    sqlx::query("DELETE FROM cwmp_logs WHERE serial_number = ?")
        .bind(&d.serial_number)
        .execute(&st.db)
        .await?;
    Ok(Json(json!({ "ok": true })))
}

// ---------------------------------------------------------------- parameters

#[derive(Deserialize)]
struct ParamQuery {
    #[serde(default)]
    q: String,
    #[serde(default)]
    limit: Option<i64>,
}

async fn list_params(State(st): State<AppState>, Path(id): Path<i64>, Query(q): Query<ParamQuery>) -> ApiResult {
    let limit = q.limit.unwrap_or(1000).clamp(1, 20000);
    let like = format!("%{}%", q.q.trim());
    let total: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM device_parameters WHERE device_id = ? AND (path LIKE ? OR value LIKE ?)",
    )
    .bind(id)
    .bind(&like)
    .bind(&like)
    .fetch_one(&st.db)
    .await?;
    let items: Vec<DeviceParameter> = sqlx::query_as(
        "SELECT * FROM device_parameters WHERE device_id = ? AND (path LIKE ? OR value LIKE ?) ORDER BY path LIMIT ?",
    )
    .bind(id)
    .bind(&like)
    .bind(&like)
    .bind(limit)
    .fetch_all(&st.db)
    .await?;
    Ok(Json(json!({ "total": total, "items": items })))
}

// ---------------------------------------------------------------- tasks

#[derive(Serialize, FromRow)]
struct TaskRow {
    #[sqlx(flatten)]
    #[serde(flatten)]
    task: DeviceTask,
    serial_number: String,
}

async fn list_device_tasks(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult {
    let items: Vec<DeviceTask> =
        sqlx::query_as("SELECT * FROM device_tasks WHERE device_id = ? ORDER BY id DESC LIMIT 200")
            .bind(id)
            .fetch_all(&st.db)
            .await?;
    Ok(Json(json!({ "items": items })))
}

#[derive(Deserialize)]
struct TaskListQuery {
    #[serde(default)]
    status: String,
}

async fn list_tasks(State(st): State<AppState>, Query(q): Query<TaskListQuery>) -> ApiResult {
    let mut qb: QueryBuilder<Sqlite> = QueryBuilder::new(
        "SELECT t.*, d.serial_number FROM device_tasks t JOIN devices d ON d.id = t.device_id WHERE 1=1",
    );
    if !q.status.is_empty() {
        qb.push(" AND t.status = ").push_bind(q.status);
    }
    qb.push(" ORDER BY t.id DESC LIMIT 300");
    let items: Vec<TaskRow> = qb.build_query_as().fetch_all(&st.db).await?;
    Ok(Json(json!({ "items": items })))
}

#[derive(Deserialize)]
struct NewTask {
    rpc_method: String,
    #[serde(default = "empty_obj")]
    payload: Value,
    #[serde(default)]
    summon: bool,
}

fn empty_obj() -> Value {
    json!({})
}

/// Hasil antrean task + (opsional) hasil Connection Request.
async fn queued(st: &AppState, device: &Device, ids: Vec<i64>, do_summon: bool) -> ApiResult {
    let cr: Option<ConnReqResult> = if do_summon { Some(summon(st, device).await) } else { None };
    Ok(Json(json!({ "ok": true, "task_ids": ids, "summon": cr })))
}

async fn create_task(State(st): State<AppState>, Path(id): Path<i64>, Json(t): Json<NewTask>) -> ApiResult {
    let d = load_device(&st, id).await?;
    if !RPC_METHODS.contains(&t.rpc_method.as_str()) {
        return Err(bad(format!("rpc_method harus salah satu dari {RPC_METHODS:?}")));
    }
    let tid = provision::create_task(&st.db, id, &t.rpc_method, t.payload).await.map_err(bad)?;
    queued(&st, &d, vec![tid], t.summon).await
}

async fn delete_task(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult {
    let r = sqlx::query("DELETE FROM device_tasks WHERE id = ? AND status <> 'sent'")
        .bind(id)
        .execute(&st.db)
        .await?;
    if r.rows_affected() == 0 {
        return Err(bad("task tidak ditemukan atau sedang dikirim"));
    }
    Ok(Json(json!({ "ok": true })))
}

async fn retry_task(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult {
    let r = sqlx::query(
        "UPDATE device_tasks SET status = 'pending', fault_code = NULL, fault_string = NULL, executed_at = NULL \
         WHERE id = ? AND status IN ('failed','completed')",
    )
    .bind(id)
    .execute(&st.db)
    .await?;
    if r.rows_affected() == 0 {
        return Err(bad("hanya task failed/completed yang bisa diulang"));
    }
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize, Default)]
struct SummonOpt {
    #[serde(default = "yes")]
    summon: bool,
}

fn yes() -> bool {
    true
}

async fn summon_device(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult {
    let d = load_device(&st, id).await?;
    let r = summon(&st, &d).await;
    Ok(Json(json!({ "ok": r.ok, "summon": r })))
}

async fn reboot(State(st): State<AppState>, Path(id): Path<i64>, body: Option<Json<SummonOpt>>) -> ApiResult {
    let d = load_device(&st, id).await?;
    let tid = provision::create_task(&st.db, id, "Reboot", json!({})).await.map_err(bad)?;
    queued(&st, &d, vec![tid], body.map(|b| b.summon).unwrap_or(true)).await
}

async fn factory_reset(State(st): State<AppState>, Path(id): Path<i64>, body: Option<Json<SummonOpt>>) -> ApiResult {
    let d = load_device(&st, id).await?;
    let tid = provision::create_task(&st.db, id, "FactoryReset", json!({})).await.map_err(bad)?;
    queued(&st, &d, vec![tid], body.map(|b| b.summon).unwrap_or(true)).await
}

async fn refresh(State(st): State<AppState>, Path(id): Path<i64>, body: Option<Json<SummonOpt>>) -> ApiResult {
    let d = load_device(&st, id).await?;
    let tid = provision::refresh_task(&st.db, &d).await.map_err(bad)?;
    queued(&st, &d, vec![tid], body.map(|b| b.summon).unwrap_or(true)).await
}

#[derive(Deserialize)]
struct WifiReq {
    #[serde(default = "one")]
    index: u32,
    ssid: Option<String>,
    password: Option<String>,
    #[serde(default = "yes")]
    summon: bool,
}

fn one() -> u32 {
    1
}

async fn wifi(State(st): State<AppState>, Path(id): Path<i64>, Json(r): Json<WifiReq>) -> ApiResult {
    let d = load_device(&st, id).await?;
    if let Some(p) = r.password.as_deref().filter(|p| !p.is_empty()) {
        if p.len() < 8 || p.len() > 63 {
            return Err(bad("password Wi-Fi WPA harus 8-63 karakter"));
        }
    }
    if let Some(s) = r.ssid.as_deref() {
        if s.len() > 32 {
            return Err(bad("SSID maksimal 32 byte"));
        }
    }
    let values = provision::wifi_values(&st.db, &d, r.index.clamp(1, 16), r.ssid.as_deref(), r.password.as_deref()).await;
    let tid = provision::set_values_task(&st.db, &d, values).await.map_err(bad)?;
    queued(&st, &d, vec![tid], r.summon).await
}

#[derive(Deserialize)]
struct PppoeReq {
    username: Option<String>,
    password: Option<String>,
    #[serde(default = "yes")]
    summon: bool,
}

async fn pppoe(State(st): State<AppState>, Path(id): Path<i64>, Json(r): Json<PppoeReq>) -> ApiResult {
    let d = load_device(&st, id).await?;
    let values = provision::pppoe_values(&st.db, &d, r.username.as_deref(), r.password.as_deref()).await;
    let tid = provision::set_values_task(&st.db, &d, values).await.map_err(bad)?;
    queued(&st, &d, vec![tid], r.summon).await
}

#[derive(Deserialize)]
struct SetReq {
    values: Vec<SpvValue>,
    #[serde(default = "yes")]
    summon: bool,
}

async fn set_params(State(st): State<AppState>, Path(id): Path<i64>, Json(r): Json<SetReq>) -> ApiResult {
    let d = load_device(&st, id).await?;
    let values: Vec<SpvValue> = r
        .values
        .into_iter()
        .map(|mut v| {
            v.name = provision::expand_root(v.name.trim(), &d.data_model_root);
            v
        })
        .filter(|v| !v.name.is_empty())
        .collect();
    let tid = provision::set_values_task(&st.db, &d, values).await.map_err(bad)?;
    queued(&st, &d, vec![tid], r.summon).await
}

#[derive(Deserialize)]
struct GetReq {
    names: Vec<String>,
    #[serde(default = "yes")]
    summon: bool,
}

async fn get_params(State(st): State<AppState>, Path(id): Path<i64>, Json(r): Json<GetReq>) -> ApiResult {
    let d = load_device(&st, id).await?;
    let names: Vec<String> = r
        .names
        .iter()
        .map(|n| provision::expand_root(n.trim(), &d.data_model_root))
        .filter(|n| !n.is_empty())
        .collect();
    let tid = provision::create_task(&st.db, id, "GetParameterValues", json!({ "names": names }))
        .await
        .map_err(bad)?;
    queued(&st, &d, vec![tid], r.summon).await
}

#[derive(Deserialize)]
struct DownloadReq {
    file_id: i64,
    #[serde(default = "yes")]
    summon: bool,
}

async fn download(State(st): State<AppState>, Path(id): Path<i64>, Json(r): Json<DownloadReq>) -> ApiResult {
    let d = load_device(&st, id).await?;
    let f: FirmwareFile = sqlx::query_as("SELECT * FROM firmware_files WHERE id = ?")
        .bind(r.file_id)
        .fetch_optional(&st.db)
        .await?
        .ok_or_else(|| not_found("file"))?;
    let tid = provision::download_task(&st, &d, &f).await.map_err(bad)?;
    queued(&st, &d, vec![tid], r.summon).await
}

// ---------------------------------------------------------------- logs

#[derive(Serialize, FromRow)]
struct LogMeta {
    id: i64,
    direction: String,
    rpc_name: String,
    size: i64,
    created_at: String,
}

#[derive(Deserialize)]
struct LogQuery {
    #[serde(default)]
    after: Option<i64>,
    #[serde(default)]
    limit: Option<i64>,
}

async fn list_logs(State(st): State<AppState>, Path(id): Path<i64>, Query(q): Query<LogQuery>) -> ApiResult {
    let d = load_device(&st, id).await?;
    let items: Vec<LogMeta> = sqlx::query_as(
        "SELECT id, direction, rpc_name, LENGTH(raw_xml) AS size, created_at FROM cwmp_logs \
         WHERE serial_number = ? AND id > ? ORDER BY id DESC LIMIT ?",
    )
    .bind(&d.serial_number)
    .bind(q.after.unwrap_or(0))
    .bind(q.limit.unwrap_or(200).clamp(1, 1000))
    .fetch_all(&st.db)
    .await?;
    Ok(Json(json!({ "items": items })))
}

async fn get_log(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult {
    let log: CwmpLog = sqlx::query_as("SELECT * FROM cwmp_logs WHERE id = ?")
        .bind(id)
        .fetch_optional(&st.db)
        .await?
        .ok_or_else(|| not_found("log"))?;
    Ok(Json(json!(log)))
}

// ---------------------------------------------------------------- presets

async fn list_presets(State(st): State<AppState>) -> ApiResult {
    let items: Vec<ProvisionPreset> = sqlx::query_as("SELECT * FROM provision_presets ORDER BY id")
        .fetch_all(&st.db)
        .await?;
    Ok(Json(json!({ "items": items })))
}

fn validate_preset(p: &ProvisionPreset) -> Result<(), ApiError> {
    if p.name.trim().is_empty() {
        return Err(bad("nama preset wajib diisi"));
    }
    if p.trigger_event.trim().is_empty() {
        return Err(bad("trigger_event wajib diisi"));
    }
    provision::parse_actions(&p.actions_json).map_err(bad)?;
    Ok(())
}

async fn create_preset(State(st): State<AppState>, Json(p): Json<ProvisionPreset>) -> ApiResult {
    validate_preset(&p)?;
    let id = sqlx::query(
        "INSERT INTO provision_presets (name, description, trigger_event, match_product_class, actions_json, is_active, created_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(p.name.trim())
    .bind(&p.description)
    .bind(p.trigger_event.trim())
    .bind(p.match_product_class.trim())
    .bind(&p.actions_json)
    .bind(p.is_active)
    .bind(db::now())
    .execute(&st.db)
    .await?
    .last_insert_rowid();
    Ok(Json(json!({ "ok": true, "id": id })))
}

async fn update_preset(State(st): State<AppState>, Path(id): Path<i64>, Json(p): Json<ProvisionPreset>) -> ApiResult {
    validate_preset(&p)?;
    let r = sqlx::query(
        "UPDATE provision_presets SET name = ?, description = ?, trigger_event = ?, match_product_class = ?, \
         actions_json = ?, is_active = ? WHERE id = ?",
    )
    .bind(p.name.trim())
    .bind(&p.description)
    .bind(p.trigger_event.trim())
    .bind(p.match_product_class.trim())
    .bind(&p.actions_json)
    .bind(p.is_active)
    .bind(id)
    .execute(&st.db)
    .await?;
    if r.rows_affected() == 0 {
        return Err(not_found("preset"));
    }
    Ok(Json(json!({ "ok": true })))
}

async fn delete_preset(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult {
    sqlx::query("DELETE FROM provision_presets WHERE id = ?").bind(id).execute(&st.db).await?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize, Default)]
struct RunPresetReq {
    device_id: Option<i64>,
    #[serde(default)]
    summon: bool,
}

/// Jalankan preset secara manual: ke satu perangkat, atau ke semua perangkat yang cocok product class-nya.
async fn run_preset(State(st): State<AppState>, Path(id): Path<i64>, body: Option<Json<RunPresetReq>>) -> ApiResult {
    let req = body.map(|b| b.0).unwrap_or_default();
    let p: ProvisionPreset = sqlx::query_as("SELECT * FROM provision_presets WHERE id = ?")
        .bind(id)
        .fetch_optional(&st.db)
        .await?
        .ok_or_else(|| not_found("preset"))?;
    let actions = provision::parse_actions(&p.actions_json).map_err(bad)?;
    let devices: Vec<Device> = match req.device_id {
        Some(did) => vec![load_device(&st, did).await?],
        None => sqlx::query_as("SELECT * FROM devices").fetch_all(&st.db).await?,
    };
    let mut applied = 0usize;
    let mut tasks = 0usize;
    let mut errors: Vec<String> = Vec::new();
    for d in devices.iter().filter(|d| provision::product_class_matches(&p.match_product_class, &d.product_class)) {
        match provision::apply_actions(&st, d, &actions).await {
            Ok(ids) => {
                applied += 1;
                tasks += ids.len();
                if req.summon {
                    let _ = summon(&st, d).await;
                }
            }
            Err(e) => errors.push(format!("{}: {e}", d.serial_number)),
        }
    }
    Ok(Json(json!({ "ok": errors.is_empty(), "devices": applied, "tasks": tasks, "errors": errors })))
}

// ---------------------------------------------------------------- files

async fn list_files(State(st): State<AppState>) -> ApiResult {
    let items: Vec<FirmwareFile> = sqlx::query_as("SELECT * FROM firmware_files ORDER BY id DESC")
        .fetch_all(&st.db)
        .await?;
    let base = format!("{}/files/", st.cfg.acs_public_url);
    Ok(Json(json!({ "items": items, "base_url": base })))
}

fn sanitize_filename(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let s: String = base
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' })
        .collect();
    s.trim_start_matches('.').chars().take(200).collect()
}

const FILE_TYPES: &[&str] = &["1 Firmware Upgrade Image", "2 Web Content", "3 Vendor Configuration File", "4 Tone File", "5 Ringer File"];

async fn upload_file(State(st): State<AppState>, mut mp: Multipart) -> ApiResult {
    let mut file_type = "1 Firmware Upgrade Image".to_string();
    let mut product_class = String::new();
    let mut version = String::new();
    let mut saved: Option<(String, u64)> = None;
    let tmp_path = st.cfg.files_dir.join(format!(".upload-{}", crate::auth::random_hex(8)));

    let result: Result<(), ApiError> = async {
        while let Some(mut field) = mp.next_field().await.map_err(|e| bad(format!("multipart: {e}")))? {
            let name = field.name().unwrap_or("").to_string();
            match name.as_str() {
                "file" => {
                    let fname = sanitize_filename(field.file_name().unwrap_or(""));
                    if !safe_filename(&fname) {
                        return Err(bad("nama file tidak valid"));
                    }
                    let mut out = tokio::fs::File::create(&tmp_path)
                        .await
                        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, format!("tulis file: {e}")))?;
                    let mut size: u64 = 0;
                    while let Some(chunk) = field.chunk().await.map_err(|e| bad(format!("upload terputus: {e}")))? {
                        size += chunk.len() as u64;
                        out.write_all(&chunk)
                            .await
                            .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, format!("tulis file: {e}")))?;
                    }
                    out.flush().await.ok();
                    saved = Some((fname, size));
                }
                "file_type" => file_type = field.text().await.unwrap_or_default(),
                "product_class" => product_class = field.text().await.unwrap_or_default().trim().to_string(),
                "version" => version = field.text().await.unwrap_or_default().trim().to_string(),
                _ => {}
            }
        }
        Ok(())
    }
    .await;
    if let Err(e) = result {
        let _ = tokio::fs::remove_file(&tmp_path).await;
        return Err(e);
    }
    let Some((fname, size)) = saved else {
        return Err(bad("field 'file' tidak ada"));
    };
    if !FILE_TYPES.contains(&file_type.as_str()) {
        let _ = tokio::fs::remove_file(&tmp_path).await;
        return Err(bad(format!("file_type harus salah satu dari {FILE_TYPES:?}")));
    }
    let exists: Option<i64> = sqlx::query_scalar("SELECT id FROM firmware_files WHERE filename = ?")
        .bind(&fname)
        .fetch_optional(&st.db)
        .await?;
    if exists.is_some() {
        let _ = tokio::fs::remove_file(&tmp_path).await;
        return Err(ApiError(StatusCode::CONFLICT, format!("file {fname} sudah ada; hapus dulu atau ganti nama")));
    }
    let dest = st.cfg.files_dir.join(&fname);
    tokio::fs::rename(&tmp_path, &dest)
        .await
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, format!("simpan file: {e}")))?;
    let id = sqlx::query(
        "INSERT INTO firmware_files (filename, file_type, product_class, version, file_size, uploaded_at) VALUES (?, ?, ?, ?, ?, ?)",
    )
    .bind(&fname)
    .bind(&file_type)
    .bind(&product_class)
    .bind(&version)
    .bind(size as i64)
    .bind(db::now())
    .execute(&st.db)
    .await?
    .last_insert_rowid();
    tracing::info!("file diunggah: {fname} ({size} byte)");
    Ok(Json(json!({ "ok": true, "id": id, "filename": fname, "file_size": size })))
}

async fn delete_file(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult {
    let f: FirmwareFile = sqlx::query_as("SELECT * FROM firmware_files WHERE id = ?")
        .bind(id)
        .fetch_optional(&st.db)
        .await?
        .ok_or_else(|| not_found("file"))?;
    sqlx::query("DELETE FROM firmware_files WHERE id = ?").bind(id).execute(&st.db).await?;
    if safe_filename(&f.filename) {
        let _ = tokio::fs::remove_file(st.cfg.files_dir.join(&f.filename)).await;
    }
    Ok(Json(json!({ "ok": true })))
}

// ---------------------------------------------------------------- perangkat terhubung (LAN hosts)

/// Ambil indeks numerik dan nama field dari path `...<marker>.<n>.<field>`.
fn split_indexed<'a>(path: &'a str, marker: &str) -> Option<(u32, &'a str)> {
    let rest = &path[path.find(marker)? + marker.len()..];
    let (idx, field) = rest.split_once('.')?;
    Some((idx.parse().ok()?, field))
}

/// Daftar perangkat yang terhubung ke ONU, dibaca dari parameter tersimpan
/// (`Hosts.Host.{i}.*`, TR-098 maupun TR-181) dan dilengkapi info Wi-Fi (AssociatedDevice).
async fn list_hosts(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult {
    use std::collections::{BTreeMap, HashMap};
    load_device(&st, id).await?;

    let rows: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT path, value, updated_at FROM device_parameters WHERE device_id = ? AND path LIKE '%.Hosts.Host.%' ORDER BY path",
    )
    .bind(id)
    .fetch_all(&st.db)
    .await?;

    let mut hosts: BTreeMap<u32, HashMap<String, String>> = BTreeMap::new();
    let mut last_update = String::new();
    for (path, value, upd) in rows {
        if let Some((i, field)) = split_indexed(&path, ".Hosts.Host.") {
            if !field.contains('.') {
                hosts.entry(i).or_default().insert(field.to_string(), value);
                if upd > last_update {
                    last_update = upd;
                }
            }
        }
    }

    // MAC klien Wi-Fi -> (indeks WLAN/AP, sinyal dBm bila ada)
    let wifi_rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT path, value FROM device_parameters WHERE device_id = ? AND path LIKE '%.AssociatedDevice.%' ORDER BY path",
    )
    .bind(id)
    .fetch_all(&st.db)
    .await?;
    let mut assoc: BTreeMap<(String, u32), HashMap<String, String>> = BTreeMap::new();
    for (path, value) in wifi_rows {
        if let Some((i, field)) = split_indexed(&path, ".AssociatedDevice.") {
            let ap = path[..path.find(".AssociatedDevice.").unwrap_or(0)].to_string();
            if !field.contains('.') {
                assoc.entry((ap, i)).or_default().insert(field.to_string(), value);
            }
        }
    }
    let mut wifi_by_mac: HashMap<String, (String, Option<String>)> = HashMap::new();
    for ((ap, _), f) in &assoc {
        let mac = f
            .get("AssociatedDeviceMACAddress")
            .or_else(|| f.get("MACAddress"))
            .map(|m| m.to_ascii_uppercase());
        if let Some(mac) = mac {
            let sig = f
                .get("SignalStrength")
                .or_else(|| f.get("X_HW_RSSI"))
                .cloned()
                .filter(|v| !v.is_empty());
            let label = ap.rsplit('.').next().map(|n| format!("WLAN {n}")).unwrap_or_else(|| ap.clone());
            wifi_by_mac.insert(mac, (label, sig));
        }
    }

    let truthy = |v: Option<&String>| matches!(v.map(|s| s.to_ascii_lowercase()).as_deref(), Some("1") | Some("true"));
    let mut items = Vec::new();
    for (i, f) in &hosts {
        let get = |k: &str| f.get(k).cloned().unwrap_or_default();
        let mac = get("PhysAddress").to_ascii_uppercase();
        let iface = [get("InterfaceType"), get("Layer1Interface"), get("X_HW_AccessType")]
            .into_iter()
            .find(|v| !v.is_empty())
            .unwrap_or_default();
        let wifi = wifi_by_mac.get(&mac);
        let conn = if wifi.is_some() || iface.to_ascii_lowercase().contains("802.11") || iface.to_ascii_lowercase().contains("wlan") || iface.to_ascii_lowercase().contains("wifi") {
            "Wi-Fi"
        } else if iface.is_empty() {
            "—"
        } else {
            "LAN"
        };
        items.push(json!({
            "index": i,
            "mac": mac,
            "ip": get("IPAddress"),
            "hostname": get("HostName"),
            "active": f.get("Active").map(|_| truthy(f.get("Active"))),
            "connection": conn,
            "interface": iface,
            "wlan": wifi.map(|w| w.0.clone()),
            "signal": wifi.and_then(|w| w.1.clone()),
            "address_source": get("AddressSource"),
            "lease_remaining": get("LeaseTimeRemaining"),
        }));
    }
    let active = items.iter().filter(|h| h["active"] == json!(true)).count();
    let wifi_n = items.iter().filter(|h| h["connection"] == "Wi-Fi").count();
    // Beberapa vendor tidak mengisi Active -> jumlah aktif = total.
    let has_active = items.iter().any(|h| !h["active"].is_null());
    Ok(Json(json!({
        "total": items.len(),
        "active": if has_active { active } else { items.len() },
        "wifi": wifi_n,
        "lan": items.iter().filter(|h| h["connection"] == "LAN").count(),
        "updated_at": if last_update.is_empty() { Value::Null } else { json!(last_update) },
        "items": items,
    })))
}

/// Minta ONU mengirim ulang tabel host + klien Wi-Fi (GetParameterValues pada subtree).
async fn refresh_hosts(State(st): State<AppState>, Path(id): Path<i64>, body: Option<Json<SummonOpt>>) -> ApiResult {
    let d = load_device(&st, id).await?;
    let root = &d.data_model_root;
    let names = if root == "Device" {
        vec![format!("{root}.Hosts."), format!("{root}.WiFi.AccessPoint.")]
    } else {
        vec![format!("{root}.LANDevice.1.Hosts."), format!("{root}.LANDevice.1.WLANConfiguration.")]
    };
    let tid = provision::create_task(&st.db, d.id, "GetParameterValues", json!({ "names": names })).await.map_err(bad)?;
    queued(&st, &d, vec![tid], body.map(|b| b.summon).unwrap_or(true)).await
}
