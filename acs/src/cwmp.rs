//! Endpoint CWMP (port 7547): state machine sesi TR-069.
//!
//! Alur: `Inform` -> `InformResponse` (+cookie) -> POST kosong -> RPC dari antrean task ->
//! balasan/Fault CPE -> RPC berikutnya ... -> `204 No Content` bila antrean habis.

use std::{net::SocketAddr, time::Instant};

use axum::{
    body::{to_bytes, Body},
    extract::{ConnectInfo, DefaultBodyLimit, Path, Request, State},
    http::{header, request::Parts, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Router,
};
use axum_extra::extract::cookie::CookieJar;
use serde_json::json;
use tokio_util::io::ReaderStream;

use crate::{
    auth,
    config::CwmpAuthMode,
    db,
    models::{CommandKeyPayload, Device, DownloadPayload, FirmwareFile, GpnPayload, GpvPayload, ParamValue, SpvPayload},
    provision,
    soap::{self, CpeMessage},
    state::{AppState, CwmpSession},
};

pub const SESSION_COOKIE: &str = "ACS_SID";
const MAX_BODY: usize = 32 * 1024 * 1024;
const MAX_RPC_PER_SESSION: u32 = 1000;
const GPV_CHUNK: usize = 100;

pub fn router(st: AppState) -> Router {
    Router::new()
        .route("/", post(handle))
        .route("/acs", post(handle))
        .route("/cwmp", post(handle))
        .route("/files/{filename}", get(serve_file))
        .layer(DefaultBodyLimit::max(MAX_BODY))
        .with_state(st)
}

fn remote_ip(parts: &Parts) -> String {
    parts
        .extensions
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0.ip().to_string())
        .unwrap_or_else(|| "unknown".into())
}

fn xml_response(xml: String, cookie: Option<&str>) -> Response {
    let mut resp = (StatusCode::OK, xml).into_response();
    let h = resp.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/xml; charset=\"utf-8\""));
    if let Some(sid) = cookie {
        if let Ok(v) = HeaderValue::from_str(&format!("{SESSION_COOKIE}={sid}; Path=/; HttpOnly")) {
            h.insert(header::SET_COOKIE, v);
        }
    }
    resp
}

fn no_content() -> Response {
    let mut resp = StatusCode::NO_CONTENT.into_response();
    resp.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_static("ACS_SID=; Path=/; Max-Age=0"),
    );
    resp
}

// ---------------------------------------------------------------- auth CPE

fn unauthorized(st: &AppState, stale: bool) -> Response {
    let challenge = match st.cfg.cwmp_auth {
        CwmpAuthMode::Digest => {
            let nonce = auth::random_hex(16);
            st.nonces.lock().unwrap().insert(nonce.clone(), Instant::now());
            format!(
                r#"Digest realm="ACS", qop="auth", nonce="{nonce}", opaque="{}", algorithm=MD5{}"#,
                auth::md5_hex("acs-opaque"),
                if stale { ", stale=TRUE" } else { "" }
            )
        }
        _ => r#"Basic realm="ACS""#.to_string(),
    };
    let mut resp = StatusCode::UNAUTHORIZED.into_response();
    if let Ok(v) = HeaderValue::from_str(&challenge) {
        resp.headers_mut().insert(header::WWW_AUTHENTICATE, v);
    }
    resp
}

/// Verifikasi header Authorization dari CPE. `Err(stale)` jika gagal.
fn verify_cpe_auth(st: &AppState, parts: &Parts) -> Result<(), bool> {
    let cfg = &st.cfg;
    let Some(h) = parts.headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()) else {
        return Err(false);
    };
    let (scheme, rest) = auth::split_scheme(h);
    match (cfg.cwmp_auth, scheme.as_str()) {
        (CwmpAuthMode::None, _) => Ok(()),
        (CwmpAuthMode::Basic, "basic") => match auth::decode_basic(rest) {
            Some((u, p)) if auth::ct_eq(&u, &cfg.cwmp_username) && auth::ct_eq(&p, &cfg.cwmp_password) => Ok(()),
            _ => Err(false),
        },
        (CwmpAuthMode::Digest, "digest") => {
            let p = auth::parse_auth_params(rest);
            let get = |k: &str| p.get(k).map(String::as_str).unwrap_or("");
            if !auth::ct_eq(get("username"), &cfg.cwmp_username) {
                return Err(false);
            }
            let nonce = get("nonce");
            let known = st.nonces.lock().unwrap().get(nonce).map(|t| t.elapsed() < crate::state::NONCE_TTL);
            match known {
                Some(true) => {}
                _ => return Err(true), // nonce tidak dikenal / kedaluwarsa => stale
            }
            let qop = p.get("qop").map(String::as_str);
            let expected = auth::digest_response(
                &cfg.cwmp_username,
                get("realm"),
                &cfg.cwmp_password,
                parts.method.as_str(),
                get("uri"),
                nonce,
                qop,
                get("nc"),
                get("cnonce"),
            );
            if get("realm") == "ACS" && auth::ct_eq(&expected, &get("response").to_ascii_lowercase()) {
                Ok(())
            } else {
                Err(false)
            }
        }
        _ => Err(false),
    }
}

// ---------------------------------------------------------------- session store

fn lookup_session(st: &AppState, cookie_sid: Option<&str>, ip: &str) -> Option<(String, CwmpSession, bool)> {
    let timeout = std::time::Duration::from_secs(st.cfg.cwmp_session_timeout_secs);
    let s = st.cwmp.lock().unwrap();
    if let Some(sid) = cookie_sid {
        if let Some(sess) = s.by_id.get(sid).filter(|x| x.last_seen.elapsed() < timeout) {
            return Some((sid.to_string(), sess.clone(), true));
        }
    }
    // Fallback: CPE yang tidak mengembalikan cookie.
    let sid = s.by_ip.get(ip)?;
    let sess = s.by_id.get(sid).filter(|x| x.last_seen.elapsed() < timeout)?;
    Some((sid.clone(), sess.clone(), false))
}

fn save_session(st: &AppState, sid: &str, sess: CwmpSession) {
    let mut s = st.cwmp.lock().unwrap();
    s.by_ip.insert(sess.ip.clone(), sid.to_string());
    s.by_id.insert(sid.to_string(), sess);
}

fn end_session(st: &AppState, sid: &str) {
    let mut s = st.cwmp.lock().unwrap();
    if let Some(sess) = s.by_id.remove(sid) {
        if s.by_ip.get(&sess.ip).map(|x| x == sid).unwrap_or(false) {
            s.by_ip.remove(&sess.ip);
        }
    }
}

// ---------------------------------------------------------------- handler utama

async fn handle(State(st): State<AppState>, req: Request) -> Response {
    let (parts, body) = req.into_parts();
    let ip = remote_ip(&parts);
    let bytes = match to_bytes(body, MAX_BODY).await {
        Ok(b) => b,
        Err(_) => return StatusCode::PAYLOAD_TOO_LARGE.into_response(),
    };
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let jar = CookieJar::from_headers(&parts.headers);
    let cookie_sid = jar.get(SESSION_COOKIE).map(|c| c.value().to_string()).filter(|v| !v.is_empty());
    let session = lookup_session(&st, cookie_sid.as_deref(), &ip);

    // Autentikasi: wajib bila belum ada sesi terautentikasi via cookie.
    let via_cookie = session.as_ref().map(|s| s.2).unwrap_or(false);
    if st.cfg.cwmp_auth != CwmpAuthMode::None && !via_cookie {
        if let Err(stale) = verify_cpe_auth(&st, &parts) {
            tracing::debug!("auth CPE {ip} ditolak");
            return unauthorized(&st, stale);
        }
    }

    // POST kosong
    if text.trim().is_empty() {
        let Some((sid, sess, _)) = session else {
            tracing::debug!("POST kosong tanpa sesi dari {ip}");
            return no_content();
        };
        db::log_cwmp(&st.db, &sess.serial, "IN", "(empty)", "").await;
        return next_rpc(&st, &sid, sess).await;
    }

    let env = match soap::parse(&text) {
        Ok(e) => e,
        Err(e) => {
            let serial = session.as_ref().map(|s| s.1.serial.clone()).unwrap_or_else(|| format!("ip:{ip}"));
            db::log_cwmp(&st.db, &serial, "IN", "ParseError", &text).await;
            tracing::warn!("XML CWMP tidak valid dari {ip}: {e}");
            if let Some((sid, _, _)) = session {
                end_session(&st, &sid);
            }
            return (StatusCode::BAD_REQUEST, format!("XML tidak valid: {e}")).into_response();
        }
    };
    let req_id = env.id.clone().unwrap_or_else(|| "1".into());

    if let CpeMessage::Inform(inf) = env.message {
        return handle_inform(&st, &ip, &text, &req_id, &env.cwmp_ns, inf, session.map(|s| s.0)).await;
    }

    let Some((sid, mut sess, _)) = session else {
        db::log_cwmp(&st.db, &format!("ip:{ip}"), "IN", &env.rpc_name, &text).await;
        tracing::warn!("pesan {} tanpa sesi dari {ip}; diabaikan", env.rpc_name);
        return no_content();
    };
    db::log_cwmp(&st.db, &sess.serial, "IN", &env.rpc_name, &text).await;
    sess.last_seen = Instant::now();

    match env.message {
        CpeMessage::Inform(_) => unreachable!(),
        CpeMessage::Empty => next_rpc(&st, &sid, sess).await,
        CpeMessage::GetRPCMethods => {
            save_session(&st, &sid, sess.clone());
            let xml = soap::get_rpc_methods_response(&req_id, &sess.cwmp_ns);
            db::log_cwmp(&st.db, &sess.serial, "OUT", "GetRPCMethodsResponse", &xml).await;
            xml_response(xml, None)
        }
        CpeMessage::TransferComplete(tc) => {
            if let Some(id) = tc.command_key.strip_prefix("task-").and_then(|s| s.parse::<i64>().ok()) {
                if !tc.fault_code.is_empty() && tc.fault_code != "0" {
                    let _ = db::fail_task(&st.db, id, &tc.fault_code, &format!("TransferComplete: {}", tc.fault_string)).await;
                }
            }
            save_session(&st, &sid, sess.clone());
            let xml = if env.rpc_name == "AutonomousTransferComplete" {
                soap::autonomous_transfer_complete_response(&req_id, &sess.cwmp_ns)
            } else {
                soap::transfer_complete_response(&req_id, &sess.cwmp_ns)
            };
            db::log_cwmp(&st.db, &sess.serial, "OUT", &soap::rpc_name_of(&xml), &xml).await;
            xml_response(xml, None)
        }
        msg => {
            handle_task_result(&st, &mut sess, msg).await;
            next_rpc(&st, &sid, sess).await
        }
    }
}

async fn handle_inform(
    st: &AppState,
    ip: &str,
    raw: &str,
    req_id: &str,
    cwmp_ns: &str,
    inf: soap::Inform,
    old_sid: Option<String>,
) -> Response {
    let serial = inf.device_id.serial_number.clone();
    db::log_cwmp(&st.db, &serial, "IN", "Inform", raw).await;
    if let Some(old) = old_sid {
        end_session(st, &old);
    }

    let root = inf.data_model_root();
    let cr_url = inf.param_ending(".ManagementServer.ConnectionRequestURL").unwrap_or("").to_string();
    let wan_ip = inf
        .params
        .iter()
        .filter(|p| {
            p.name.ends_with(".ExternalIPAddress")
                || (p.name.starts_with("Device.IP.Interface.") && p.name.ends_with(".IPAddress"))
        })
        .map(|p| p.value.trim())
        .find(|v| !v.is_empty() && *v != "0.0.0.0" && !v.starts_with("127."))
        .map(str::to_string)
        .or_else(|| url::Url::parse(&cr_url).ok().and_then(|u| u.host_str().map(str::to_string)))
        .unwrap_or_else(|| ip.to_string());
    let events: Vec<String> = inf.events.iter().map(|e| e.code.clone()).collect();

    let res = db::upsert_device_from_inform(
        &st.db,
        &serial,
        &inf.device_id.oui,
        &inf.device_id.product_class,
        &inf.device_id.manufacturer,
        inf.param_ending(".DeviceInfo.SoftwareVersion").unwrap_or(""),
        inf.param_ending(".DeviceInfo.HardwareVersion").unwrap_or(""),
        &wan_ip,
        &cr_url,
        root,
        &events.join(", "),
    )
    .await;
    let (device_id, is_new) = match res {
        Ok(v) => v,
        Err(e) => {
            tracing::error!("gagal menyimpan device {serial}: {e}");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };
    if let Err(e) = db::upsert_parameters(&st.db, device_id, &inf.params).await {
        tracing::warn!("gagal menyimpan parameter Inform {serial}: {e}");
    }
    if let Ok(n) = db::fail_stale_sent_tasks(&st.db, device_id).await {
        if n > 0 {
            tracing::warn!("{serial}: {n} task 'sent' dari sesi sebelumnya ditandai gagal");
        }
    }
    tracing::info!("Inform {serial} [{}] dari {ip}{}", events.join(", "), if is_new { " (perangkat baru)" } else { "" });

    if let Ok(Some(device)) = db::device_by_id(&st.db, device_id).await {
        if st.cfg.auto_refresh_on_bootstrap && (is_new || inf.has_event("0 BOOTSTRAP")) {
            if let Err(e) = provision::refresh_task(&st.db, &device).await {
                tracing::warn!("gagal membuat task refresh {serial}: {e}");
            }
        }
        provision::run_presets_for_events(st, &device, &events).await;
    }

    let sid = auth::random_hex(16);
    save_session(
        st,
        &sid,
        CwmpSession {
            device_id,
            serial: serial.clone(),
            cwmp_ns: cwmp_ns.to_string(),
            ip: ip.to_string(),
            current_task: None,
            last_seen: Instant::now(),
            rpc_count: 0,
        },
    );
    let xml = soap::inform_response(req_id, cwmp_ns);
    db::log_cwmp(&st.db, &serial, "OUT", "InformResponse", &xml).await;
    xml_response(xml, Some(&sid))
}

/// Kirim RPC berikutnya dari antrean, atau tutup sesi dengan 204.
async fn next_rpc(st: &AppState, sid: &str, mut sess: CwmpSession) -> Response {
    sess.last_seen = Instant::now();
    if sess.current_task.is_some() {
        // CPE mengirim POST kosong padahal RPC sebelumnya belum dibalas.
        if let Some(id) = sess.current_task.take() {
            let _ = db::fail_task(&st.db, id, "ACS", "CPE tidak membalas RPC (POST kosong diterima)").await;
        }
    }
    loop {
        if sess.rpc_count >= MAX_RPC_PER_SESSION {
            tracing::warn!("{}: batas RPC per sesi tercapai", sess.serial);
            break;
        }
        let task = match db::next_pending_task(&st.db, sess.device_id).await {
            Ok(Some(t)) => t,
            Ok(None) => break,
            Err(e) => {
                tracing::error!("gagal membaca task: {e}");
                break;
            }
        };
        match build_rpc(&task.rpc_method, &task.payload_json, task.id, &sess.cwmp_ns) {
            Ok(xml) => {
                if let Err(e) = db::mark_task_sent(&st.db, task.id).await {
                    tracing::error!("gagal update task {}: {e}", task.id);
                    break;
                }
                sess.current_task = Some(task.id);
                sess.rpc_count += 1;
                db::log_cwmp(&st.db, &sess.serial, "OUT", &task.rpc_method, &xml).await;
                save_session(st, sid, sess);
                return xml_response(xml, None);
            }
            Err(e) => {
                let _ = db::fail_task(&st.db, task.id, "ACS", &e).await;
            }
        }
    }
    db::log_cwmp(&st.db, &sess.serial, "OUT", "204 No Content", "").await;
    end_session(st, sid);
    no_content()
}

/// Bangun SOAP RPC dari task. ID SOAP = id task.
pub fn build_rpc(method: &str, payload: &str, task_id: i64, ns: &str) -> Result<String, String> {
    let id = task_id.to_string();
    let default_key = format!("task-{task_id}");
    let bad = |e: serde_json::Error| format!("payload {method} tidak valid: {e}");
    Ok(match method {
        "GetParameterValues" => {
            let p: GpvPayload = serde_json::from_str(payload).map_err(bad)?;
            soap::get_parameter_values(&id, ns, &p.names)
        }
        "SetParameterValues" => {
            let p: SpvPayload = serde_json::from_str(payload).map_err(bad)?;
            let values: Vec<ParamValue> = p
                .values
                .into_iter()
                .map(|v| ParamValue {
                    name: v.name,
                    value: v.value,
                    value_type: v.value_type.unwrap_or_else(|| "xsd:string".into()),
                })
                .collect();
            let key = if p.parameter_key.is_empty() { default_key } else { p.parameter_key };
            soap::set_parameter_values(&id, ns, &values, &key)
        }
        "GetParameterNames" => {
            let p: GpnPayload = serde_json::from_str(payload).map_err(bad)?;
            soap::get_parameter_names(&id, ns, &p.path, p.next_level)
        }
        "Reboot" => {
            let p: CommandKeyPayload = serde_json::from_str(payload).map_err(bad)?;
            soap::reboot(&id, ns, &p.command_key.unwrap_or(default_key))
        }
        "FactoryReset" => soap::factory_reset(&id, ns),
        "Download" => {
            let p: DownloadPayload = serde_json::from_str(payload).map_err(bad)?;
            soap::download(
                &id,
                ns,
                &p.command_key.unwrap_or(default_key),
                &p.file_type,
                &p.url,
                &p.username,
                &p.password,
                p.file_size,
                &p.target_filename,
                p.delay_seconds,
            )
        }
        other => return Err(format!("metode RPC tidak didukung: {other}")),
    })
}

/// Proses balasan CPE untuk task yang sedang berjalan.
async fn handle_task_result(st: &AppState, sess: &mut CwmpSession, msg: CpeMessage) {
    let Some(task_id) = sess.current_task.take() else {
        tracing::warn!("{}: balasan diterima tanpa task aktif", sess.serial);
        return;
    };
    let task = match db::task_by_id(&st.db, task_id).await {
        Ok(Some(t)) => t,
        _ => return,
    };
    let pool = &st.db;
    let result: Result<(), (String, String)> = match (task.rpc_method.as_str(), msg) {
        (_, CpeMessage::Fault(f)) => Err((f.code.clone(), f.describe())),
        ("GetParameterValues", CpeMessage::GetParameterValuesResponse(values)) => {
            db::upsert_parameters(pool, sess.device_id, &values).await.map_err(|e| ("ACS".into(), e.to_string()))
        }
        ("GetParameterNames", CpeMessage::GetParameterNamesResponse(names)) => {
            let pairs: Vec<(String, bool)> = names.iter().map(|n| (n.name.clone(), n.writable)).collect();
            let r = db::upsert_parameter_names(pool, sess.device_id, &pairs).await;
            let then_get = serde_json::from_str::<GpnPayload>(&task.payload_json)
                .map(|p| p.then_get_values)
                .unwrap_or(false);
            if then_get {
                let leaves: Vec<String> = names.into_iter().map(|n| n.name).filter(|n| !n.ends_with('.')).collect();
                for chunk in leaves.chunks(GPV_CHUNK) {
                    if let Err(e) =
                        provision::create_task(pool, sess.device_id, "GetParameterValues", json!({ "names": chunk })).await
                    {
                        tracing::warn!("gagal membuat task GPV lanjutan: {e}");
                    }
                }
            }
            r.map_err(|e| ("ACS".into(), e.to_string()))
        }
        ("SetParameterValues", CpeMessage::SetParameterValuesResponse { .. }) => {
            if let Ok(p) = serde_json::from_str::<SpvPayload>(&task.payload_json) {
                let values: Vec<ParamValue> = p
                    .values
                    .iter()
                    .map(|v| ParamValue {
                        name: v.name.clone(),
                        value: v.value.clone(),
                        value_type: v.value_type.clone().unwrap_or_else(|| "xsd:string".into()),
                    })
                    .collect();
                let _ = db::upsert_parameters(pool, sess.device_id, &values).await;
                // Simpan kredensial Connection Request bila ikut di-set.
                for v in &p.values {
                    let col = if v.name.ends_with(".ManagementServer.ConnectionRequestUsername") {
                        "connection_request_username"
                    } else if v.name.ends_with(".ManagementServer.ConnectionRequestPassword") {
                        "connection_request_password"
                    } else {
                        continue;
                    };
                    let _ = sqlx::query(&format!("UPDATE devices SET {col} = ? WHERE id = ?"))
                        .bind(&v.value)
                        .bind(sess.device_id)
                        .execute(pool)
                        .await;
                }
            }
            Ok(())
        }
        ("Reboot", CpeMessage::RebootResponse) => Ok(()),
        ("FactoryReset", CpeMessage::FactoryResetResponse) => Ok(()),
        ("Download", CpeMessage::DownloadResponse { .. }) => Ok(()),
        (method, other) => Err((
            "ACS".into(),
            format!("balasan tidak sesuai untuk {method}: {}", rpc_label(&other)),
        )),
    };
    let r = match result {
        Ok(()) => db::complete_task(pool, task_id).await,
        Err((code, msg)) => db::fail_task(pool, task_id, &code, &msg).await,
    };
    if let Err(e) = r {
        tracing::error!("gagal update status task {task_id}: {e}");
    }
}

fn rpc_label(m: &CpeMessage) -> String {
    match m {
        CpeMessage::Other(n) => n.clone(),
        other => format!("{other:?}").split([' ', '(', '{']).next().unwrap_or("").to_string(),
    }
}

// ---------------------------------------------------------------- file server

pub fn safe_filename(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 200
        && !name.starts_with('.')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
}

async fn serve_file(State(st): State<AppState>, Path(filename): Path<String>) -> Response {
    if !safe_filename(&filename) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let rec = sqlx::query_as::<_, FirmwareFile>("SELECT * FROM firmware_files WHERE filename = ?")
        .bind(&filename)
        .fetch_optional(&st.db)
        .await;
    if !matches!(rec, Ok(Some(_))) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let path = st.cfg.files_dir.join(&filename);
    let file = match tokio::fs::File::open(&path).await {
        Ok(f) => f,
        Err(_) => return StatusCode::NOT_FOUND.into_response(),
    };
    let len = file.metadata().await.map(|m| m.len()).unwrap_or(0);
    tracing::info!("melayani file {filename} ({len} byte)");
    let mut resp = Response::new(Body::from_stream(ReaderStream::new(file)));
    let h = resp.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/octet-stream"));
    h.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
    if let Ok(v) = HeaderValue::from_str(&format!("attachment; filename=\"{filename}\"")) {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
    resp
}

/// Kirim Connection Request ke perangkat memakai kredensial perangkat atau default .env.
pub async fn summon(st: &AppState, device: &Device) -> crate::conn_req::ConnReqResult {
    let (user, pass) = if device.connection_request_username.is_empty() {
        (st.cfg.cr_username.clone(), st.cfg.cr_password.clone())
    } else {
        (device.connection_request_username.clone(), device.connection_request_password.clone())
    };
    crate::conn_req::send(&st.http, &device.connection_request_url, &user, &pass).await
}
