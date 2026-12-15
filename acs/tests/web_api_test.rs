//! Test REST API & halaman dashboard admin.

use std::net::SocketAddr;

use acs::{config::Config, state::AppState};
use axum::{
    body::{to_bytes, Body},
    extract::connect_info::MockConnectInfo,
    http::{header, Request, StatusCode},
    Router,
};
use serde_json::{json, Value};
use tower::ServiceExt;

async fn setup() -> (AppState, Router) {
    let mut cfg = Config::for_test();
    cfg.files_dir = std::env::temp_dir().join(format!("acs-web-test-{}", acs::auth::random_hex(4)));
    let st = acs::build_state(cfg).await.unwrap();
    let app = acs::admin_app(st.clone()).layer(MockConnectInfo(SocketAddr::from(([127, 0, 0, 1], 5555))));
    (st, app)
}

async fn send(app: &Router, req: Request<Body>) -> (StatusCode, axum::http::HeaderMap, String) {
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let body = String::from_utf8_lossy(&to_bytes(resp.into_body(), usize::MAX).await.unwrap()).into_owned();
    (status, headers, body)
}

async fn login(app: &Router) -> String {
    let req = Request::post("/login")
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from("username=admin&password=admin"))
        .unwrap();
    let (status, headers, _) = send(app, req).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let c = headers.get(header::SET_COOKIE).unwrap().to_str().unwrap();
    assert!(c.contains("HttpOnly") && c.contains("SameSite=Strict"));
    c.split(';').next().unwrap().to_string()
}

async fn api(app: &Router, cookie: &str, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let mut b = Request::builder().method(method).uri(uri).header(header::COOKIE, cookie).header("x-acs-csrf", "1");
    let body = match body {
        Some(v) => {
            b = b.header(header::CONTENT_TYPE, "application/json");
            Body::from(v.to_string())
        }
        None => Body::empty(),
    };
    let (status, _, text) = send(app, b.body(body).unwrap()).await;
    (status, serde_json::from_str(&text).unwrap_or(Value::Null))
}

async fn seed_device(st: &AppState, serial: &str, root: &str) -> i64 {
    let (id, _) = acs::db::upsert_device_from_inform(
        &st.db, serial, "D0608C", "F660", "ZTE", "V1", "H1", "10.0.0.2", "", root, "1 BOOT",
    )
    .await
    .unwrap();
    id
}

#[tokio::test]
async fn login_required_and_bad_password_rejected() {
    let (_st, app) = setup().await;
    let (s, h, _) = send(&app, Request::get("/").body(Body::empty()).unwrap()).await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    assert_eq!(h.get(header::LOCATION).unwrap(), "/login");
    let (s, _, _) = send(&app, Request::get("/api/stats").body(Body::empty()).unwrap()).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);

    let req = Request::post("/login")
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from("username=admin&password=salah"))
        .unwrap();
    let (s, _, body) = send(&app, req).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    assert!(body.contains("salah"));

    let (s, _, body) = send(&app, Request::get("/login").body(Body::empty()).unwrap()).await;
    assert_eq!(s, StatusCode::OK);
    assert!(body.contains("<form"));
}

#[tokio::test]
async fn pages_render_and_csrf_enforced() {
    let (st, app) = setup().await;
    let cookie = login(&app).await;
    let id = seed_device(&st, "SN-PAGE", "InternetGatewayDevice").await;
    for path in ["/", "/devices", &format!("/devices/{id}"), "/presets", "/files"] {
        let (s, h, body) = send(&app, Request::get(path).header(header::COOKIE, &cookie).body(Body::empty()).unwrap()).await;
        assert_eq!(s, StatusCode::OK, "halaman {path}");
        assert!(body.contains("alpinejs") && body.contains("tailwindcss"), "{path}");
        assert_eq!(h.get("x-frame-options").unwrap(), "DENY");
    }
    let (s, _, _) = send(&app, Request::get("/devices/99999").header(header::COOKIE, &cookie).body(Body::empty()).unwrap()).await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    // POST API tanpa header CSRF ditolak
    let req = Request::post(format!("/api/devices/{id}/reboot"))
        .header(header::COOKIE, &cookie)
        .body(Body::empty())
        .unwrap();
    assert_eq!(send(&app, req).await.0, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn devices_stats_and_quick_actions() {
    let (st, app) = setup().await;
    let cookie = login(&app).await;
    let igd = seed_device(&st, "ZTE-IGD", "InternetGatewayDevice").await;
    let tr181 = seed_device(&st, "HW-181", "Device").await;

    let (s, v) = api(&app, &cookie, "GET", "/api/stats", None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["devices"]["total"], 2);
    assert_eq!(v["devices"]["online"], 2);
    assert_eq!(v["by_model"][0]["product_class"], "F660");

    let (_, v) = api(&app, &cookie, "GET", "/api/devices?q=HW-&status=online", None).await;
    assert_eq!(v["total"], 1);
    assert_eq!(v["items"][0]["serial_number"], "HW-181");
    assert_eq!(v["items"][0]["online"], true);
    let (_, v) = api(&app, &cookie, "GET", "/api/devices?status=offline", None).await;
    assert_eq!(v["total"], 0);

    // Daya optik: nilai mentah 0,1 µW dikonversi ke dBm di ringkasan perangkat
    let opt = |n: &str, v: &str| acs::models::ParamValue { name: n.into(), value: v.into(), value_type: "xsd:unsignedInt".into() };
    acs::db::upsert_parameters(
        &st.db,
        igd,
        &[
            opt("InternetGatewayDevice.WANDevice.1.X_CU_WANEPONInterfaceConfig.OpticalTransceiver.RXPower", "33"),
            opt("InternetGatewayDevice.WANDevice.1.X_CU_WANEPONInterfaceConfig.OpticalTransceiver.TXPower", "15665"),
        ],
    )
    .await
    .unwrap();
    let (s, v) = api(&app, &cookie, "GET", &format!("/api/devices/{igd}"), None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["summary"]["rx_power"], "33");
    assert_eq!(v["summary"]["rx_dbm"], -24.81);
    assert_eq!(v["summary"]["rx_unit"], "0,1 µW");
    assert!((v["summary"]["tx_dbm"].as_f64().unwrap() - 1.95).abs() < 0.01);

    // Wi-Fi TR-098: path PreSharedKey yang ada di perangkat dipakai
    acs::db::upsert_parameters(
        &st.db,
        igd,
        &[acs::models::ParamValue {
            name: "InternetGatewayDevice.LANDevice.1.WLANConfiguration.1.KeyPassphrase".into(),
            value: "".into(),
            value_type: "xsd:string".into(),
        }],
    )
    .await
    .unwrap();
    let (s, v) = api(&app, &cookie, "POST", &format!("/api/devices/{igd}/wifi"), Some(json!({"ssid":"Baru","password":"rahasia123","summon":false}))).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let tid = v["task_ids"][0].as_i64().unwrap();
    let payload: String = sqlx::query_scalar("SELECT payload_json FROM device_tasks WHERE id = ?").bind(tid).fetch_one(&st.db).await.unwrap();
    assert!(payload.contains("InternetGatewayDevice.LANDevice.1.WLANConfiguration.1.SSID"));
    assert!(payload.contains("InternetGatewayDevice.LANDevice.1.WLANConfiguration.1.KeyPassphrase"));

    // Wi-Fi TR-181
    let (_, v) = api(&app, &cookie, "POST", &format!("/api/devices/{tr181}/wifi"), Some(json!({"ssid":"X","summon":false}))).await;
    let tid = v["task_ids"][0].as_i64().unwrap();
    let payload: String = sqlx::query_scalar("SELECT payload_json FROM device_tasks WHERE id = ?").bind(tid).fetch_one(&st.db).await.unwrap();
    assert!(payload.contains("Device.WiFi.SSID.1.SSID"));

    // Password Wi-Fi terlalu pendek ditolak
    let (s, _) = api(&app, &cookie, "POST", &format!("/api/devices/{igd}/wifi"), Some(json!({"password":"123","summon":false}))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);

    // PPPoE
    let (_, v) = api(&app, &cookie, "POST", &format!("/api/devices/{igd}/pppoe"), Some(json!({"username":"user@isp","password":"pw","summon":false}))).await;
    let tid = v["task_ids"][0].as_i64().unwrap();
    let payload: String = sqlx::query_scalar("SELECT payload_json FROM device_tasks WHERE id = ?").bind(tid).fetch_one(&st.db).await.unwrap();
    assert!(payload.contains("WANPPPConnection.1.Username"));

    // Summon tanpa ConnectionRequestURL -> gagal dengan pesan jelas (bukan error server)
    let (s, v) = api(&app, &cookie, "POST", &format!("/api/devices/{igd}/summon"), None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["ok"], false);

    // Task kustom invalid ditolak, valid diterima; retry & delete
    let (s, _) = api(&app, &cookie, "POST", &format!("/api/devices/{igd}/tasks"), Some(json!({"rpc_method":"GetParameterValues","payload":{"names":[]}}))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, v) = api(&app, &cookie, "POST", &format!("/api/devices/{igd}/tasks"), Some(json!({"rpc_method":"GetParameterNames","payload":{"path":"InternetGatewayDevice.","next_level":true}}))).await;
    assert_eq!(s, StatusCode::OK);
    let tid = v["task_ids"][0].as_i64().unwrap();
    let (s, _) = api(&app, &cookie, "DELETE", &format!("/api/tasks/{tid}"), None).await;
    assert_eq!(s, StatusCode::OK);

    let (_, v) = api(&app, &cookie, "GET", &format!("/api/devices/{igd}/tasks"), None).await;
    assert_eq!(v["items"].as_array().unwrap().len(), 2);

    // Detail perangkat + update tag
    let (s, _) = api(&app, &cookie, "PUT", &format!("/api/devices/{igd}"), Some(json!({"tags":"vip, olt-1"}))).await;
    assert_eq!(s, StatusCode::OK);
    let (_, v) = api(&app, &cookie, "GET", &format!("/api/devices/{igd}"), None).await;
    assert_eq!(v["device"]["tags"], "[\"vip\",\"olt-1\"]");
    assert!(v["device"].get("connection_request_password").is_none(), "password tidak boleh bocor");

    // Hapus perangkat
    let (s, _) = api(&app, &cookie, "DELETE", &format!("/api/devices/{tr181}"), None).await;
    assert_eq!(s, StatusCode::OK);
}

#[tokio::test]
async fn presets_crud_and_manual_run() {
    let (st, app) = setup().await;
    let cookie = login(&app).await;
    let dev = seed_device(&st, "SN-PRESET", "Device").await;
    let (s, _) = api(&app, &cookie, "POST", "/api/presets", Some(json!({"name":"x","trigger_event":"MANUAL","actions_json":"not json"}))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, v) = api(
        &app,
        &cookie,
        "POST",
        "/api/presets",
        Some(json!({"name":"Interval","trigger_event":"MANUAL","match_product_class":"F6*","actions_json":"[{\"type\":\"set\",\"name\":\"{root}.ManagementServer.PeriodicInformInterval\",\"value\":\"600\",\"value_type\":\"xsd:unsignedInt\"},{\"type\":\"reboot\"}]"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let pid = v["id"].as_i64().unwrap();
    let (_, v) = api(&app, &cookie, "POST", &format!("/api/presets/{pid}/run"), Some(json!({}))).await;
    assert_eq!(v["devices"], 1);
    assert_eq!(v["tasks"], 2);
    let payload: String = sqlx::query_scalar("SELECT payload_json FROM device_tasks WHERE device_id = ? AND rpc_method = 'SetParameterValues'")
        .bind(dev)
        .fetch_one(&st.db)
        .await
        .unwrap();
    assert!(payload.contains("Device.ManagementServer.PeriodicInformInterval"));
    let (_, v) = api(&app, &cookie, "GET", "/api/presets", None).await;
    assert_eq!(v["items"].as_array().unwrap().len(), 2); // + contoh bawaan
    let (s, _) = api(&app, &cookie, "DELETE", &format!("/api/presets/{pid}"), None).await;
    assert_eq!(s, StatusCode::OK);
}

#[tokio::test]
async fn file_upload_serve_and_download_task() {
    let (st, app) = setup().await;
    let cookie = login(&app).await;
    let dev = seed_device(&st, "SN-FW", "InternetGatewayDevice").await;
    let boundary = "XBOUNDARYX";
    let body = format!(
        "--{b}\r\nContent-Disposition: form-data; name=\"file_type\"\r\n\r\n1 Firmware Upgrade Image\r\n--{b}\r\nContent-Disposition: form-data; name=\"version\"\r\n\r\n2.0\r\n--{b}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"../evil name.bin\"\r\nContent-Type: application/octet-stream\r\n\r\nFIRMWAREDATA\r\n--{b}--\r\n",
        b = boundary
    );
    let req = Request::post("/api/files")
        .header(header::COOKIE, &cookie)
        .header("x-acs-csrf", "1")
        .header(header::CONTENT_TYPE, format!("multipart/form-data; boundary={boundary}"))
        .body(Body::from(body))
        .unwrap();
    let (s, _, text) = send(&app, req).await;
    assert_eq!(s, StatusCode::OK, "{text}");
    let v: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v["filename"], "evil_name.bin");
    assert_eq!(v["file_size"], 12);
    let fid = v["id"].as_i64().unwrap();

    // CPE mengunduh lewat port CWMP
    let cwmp = acs::cwmp_app(st.clone());
    let resp = cwmp.clone().oneshot(Request::get("/files/evil_name.bin").body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(to_bytes(resp.into_body(), usize::MAX).await.unwrap().as_ref(), b"FIRMWAREDATA");
    let resp = cwmp.clone().oneshot(Request::get("/files/..%2F.env").body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);

    let (s, v) = api(&app, &cookie, "POST", &format!("/api/devices/{dev}/download"), Some(json!({"file_id": fid, "summon": false}))).await;
    assert_eq!(s, StatusCode::OK);
    let tid = v["task_ids"][0].as_i64().unwrap();
    let payload: String = sqlx::query_scalar("SELECT payload_json FROM device_tasks WHERE id = ?").bind(tid).fetch_one(&st.db).await.unwrap();
    assert!(payload.contains("http://127.0.0.1:7547/files/evil_name.bin"));

    let (s, _) = api(&app, &cookie, "DELETE", &format!("/api/files/{fid}"), None).await;
    assert_eq!(s, StatusCode::OK);
    assert!(!st.cfg.files_dir.join("evil_name.bin").exists());
    let _ = std::fs::remove_dir_all(&st.cfg.files_dir);
}

#[tokio::test]
async fn change_admin_password_from_panel() {
    let (st, app) = setup().await;
    let cookie = login(&app).await;
    let other = login(&app).await; // sesi di browser lain

    let (_, v) = api(&app, &cookie, "GET", "/api/account", None).await;
    assert_eq!(v["password_source"], "env");
    let (s, _, _) = send(&app, Request::get("/account").header(header::COOKIE, &cookie).body(Body::empty()).unwrap()).await;
    assert_eq!(s, StatusCode::OK);

    let pw = |cur: &str, new: &str, conf: &str| json!({"current_password": cur, "new_password": new, "confirm_password": conf});
    // password lama salah / konfirmasi beda / terlalu pendek
    assert_eq!(api(&app, &cookie, "POST", "/api/account/password", Some(pw("salah", "PasswordBaru123", "PasswordBaru123"))).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(api(&app, &cookie, "POST", "/api/account/password", Some(pw("admin", "PasswordBaru123", "PasswordBaru124"))).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(api(&app, &cookie, "POST", "/api/account/password", Some(pw("admin", "pendek", "pendek"))).await.0, StatusCode::BAD_REQUEST);

    let (s, v) = api(&app, &cookie, "POST", "/api/account/password", Some(pw("admin", "PasswordBaru123", "PasswordBaru123"))).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["other_sessions_ended"], 1);

    // sesi ini tetap aktif, sesi lain keluar
    assert_eq!(api(&app, &cookie, "GET", "/api/account", None).await.1["password_source"], "database");
    assert_eq!(api(&app, &other, "GET", "/api/stats", None).await.0, StatusCode::UNAUTHORIZED);

    // hash tersimpan, bukan plaintext
    let (hash, _) = acs::db::get_setting(&st.db, acs::db::ADMIN_PASSWORD_HASH_KEY).await.unwrap().unwrap();
    assert!(hash.starts_with("$argon2id$") && !hash.contains("PasswordBaru123"));

    // password lama (.env) ditolak, password baru diterima
    let form = |p: &str| {
        Request::post("/login")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from(format!("username=admin&password={p}")))
            .unwrap()
    };
    assert_eq!(send(&app, form("admin")).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(send(&app, form("PasswordBaru123")).await.0, StatusCode::SEE_OTHER);

    // reset (setara --reset-admin-password) -> kembali ke ADMIN_PASS
    assert!(acs::db::delete_setting(&st.db, acs::db::ADMIN_PASSWORD_HASH_KEY).await.unwrap());
    assert_eq!(send(&app, form("admin")).await.0, StatusCode::SEE_OTHER);
}

#[tokio::test]
async fn pppoe_username_in_summary_and_used_for_set() {
    let (st, app) = setup().await;
    let cookie = login(&app).await;
    let id = seed_device(&st, "PPP1", "InternetGatewayDevice").await;

    // Belum ada parameter PPP -> tidak diketahui.
    let (_, v) = api(&app, &cookie, "GET", &format!("/api/devices/{id}"), None).await;
    assert!(v["summary"].get("pppoe_known").is_none());

    let p = |n: &str, val: &str| acs::models::ParamValue { name: n.into(), value: val.into(), value_type: "xsd:string".into() };
    let w = "InternetGatewayDevice.WANDevice.1.WANConnectionDevice";
    acs::db::upsert_parameters(
        &st.db,
        id,
        &[
            p(&format!("{w}.1.WANPPPConnection.1.Username"), ""), // mis. WAN manajemen, kosong
            p(&format!("{w}.2.WANPPPConnection.1.Username"), "pelanggan01"),
            p(&format!("{w}.2.WANPPPConnection.1.Password"), ""), // tulis-saja: selalu kosong
            p("InternetGatewayDevice.X_CU_Function.PPPOE_EMULATOR.Username", "abaikan"),
        ],
    )
    .await
    .unwrap();

    let (_, v) = api(&app, &cookie, "GET", &format!("/api/devices/{id}"), None).await;
    assert_eq!(v["summary"]["pppoe_username"], "pelanggan01");
    assert_eq!(v["summary"]["pppoe_known"], true);
    assert!(v["summary"]["pppoe_path"].as_str().unwrap().contains("WANConnectionDevice.2."));

    // Mengganti password harus menulis ke koneksi yang sama (bukan koneksi kosong nomor 1).
    let (s, _) = api(&app, &cookie, "POST", &format!("/api/devices/{id}/pppoe"), Some(json!({"password": "rahasia123"}))).await;
    assert_eq!(s, StatusCode::OK);
    let payload: String = sqlx::query_scalar("SELECT payload_json FROM device_tasks WHERE device_id = ? ORDER BY id DESC LIMIT 1")
        .bind(id)
        .fetch_one(&st.db)
        .await
        .unwrap();
    assert!(payload.contains("WANConnectionDevice.2.WANPPPConnection.1.Password"), "{payload}");
}

#[tokio::test]
async fn connected_hosts_listing_tr098_and_tr181() {
    let (st, app) = setup().await;
    let cookie = login(&app).await;
    let p = |n: &str, val: &str| acs::models::ParamValue { name: n.into(), value: val.into(), value_type: "xsd:string".into() };

    // --- TR-098: 3 host (1 Wi-Fi aktif dgn sinyal, 1 LAN aktif, 1 tidak aktif)
    let id = seed_device(&st, "HOST98", "InternetGatewayDevice").await;
    let h = "InternetGatewayDevice.LANDevice.1.Hosts.Host";
    let ap = "InternetGatewayDevice.LANDevice.1.WLANConfiguration.1.AssociatedDevice.1";
    acs::db::upsert_parameters(&st.db, id, &[
        p(&format!("{h}.1.PhysAddress"), "aa:bb:cc:00:00:01"), p(&format!("{h}.1.IPAddress"), "192.168.1.10"),
        p(&format!("{h}.1.HostName"), "hp-andi"), p(&format!("{h}.1.Active"), "1"), p(&format!("{h}.1.InterfaceType"), "802.11"),
        p(&format!("{h}.2.PhysAddress"), "AA:BB:CC:00:00:02"), p(&format!("{h}.2.IPAddress"), "192.168.1.11"),
        p(&format!("{h}.2.Active"), "true"), p(&format!("{h}.2.InterfaceType"), "Ethernet"),
        p(&format!("{h}.3.PhysAddress"), "AA:BB:CC:00:00:03"), p(&format!("{h}.3.Active"), "0"),
        p(&format!("{h}.3.InterfaceType"), "Ethernet"),
        p(&format!("{ap}.AssociatedDeviceMACAddress"), "AA:BB:CC:00:00:01"), p(&format!("{ap}.SignalStrength"), "-55"),
    ]).await.unwrap();

    let (s, v) = api(&app, &cookie, "GET", &format!("/api/devices/{id}/hosts"), None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!((v["total"].as_i64(), v["active"].as_i64(), v["wifi"].as_i64(), v["lan"].as_i64()), (Some(3), Some(2), Some(1), Some(2)));
    let first = &v["items"][0];
    assert_eq!(first["mac"], "AA:BB:CC:00:00:01");
    assert_eq!(first["connection"], "Wi-Fi");
    assert_eq!(first["signal"], "-55");
    assert_eq!(first["wlan"], "WLAN 1");
    assert_eq!(first["hostname"], "hp-andi");
    assert_eq!(v["items"][2]["active"], false);

    // --- TR-181
    let id2 = seed_device(&st, "HOST181", "Device").await;
    acs::db::upsert_parameters(&st.db, id2, &[
        p("Device.Hosts.Host.1.PhysAddress", "11:22:33:44:55:66"), p("Device.Hosts.Host.1.IPAddress", "10.0.0.5"),
        p("Device.Hosts.Host.1.Active", "true"), p("Device.Hosts.Host.1.Layer1Interface", "Device.Ethernet.Interface.1"),
    ]).await.unwrap();
    let (_, v) = api(&app, &cookie, "GET", &format!("/api/devices/{id2}/hosts"), None).await;
    assert_eq!((v["total"].as_i64(), v["active"].as_i64(), v["lan"].as_i64()), (Some(1), Some(1), Some(1)));

    // --- Perangkat tanpa data -> kosong, bukan error
    let id3 = seed_device(&st, "HOSTNONE", "Device").await;
    let (s, v) = api(&app, &cookie, "GET", &format!("/api/devices/{id3}/hosts"), None).await;
    assert_eq!((s, v["total"].as_i64()), (StatusCode::OK, Some(0)));

    // --- POST mengantrekan GetParameterValues untuk subtree Hosts
    let (s, _) = api(&app, &cookie, "POST", &format!("/api/devices/{id}/hosts"), Some(json!({ "summon": false }))).await;
    assert_eq!(s, StatusCode::OK);
    let (_, t) = api(&app, &cookie, "GET", &format!("/api/devices/{id}/tasks"), None).await;
    let task = &t["items"][0];
    assert_eq!(task["rpc_method"], "GetParameterValues");
    assert!(task["payload_json"].as_str().unwrap().contains("LANDevice.1.Hosts."));

    // --- Tanpa login ditolak
    let (s, _, _) = send(&app, Request::get(format!("/api/devices/{id}/hosts")).body(Body::empty()).unwrap()).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
}
