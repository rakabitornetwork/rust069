//! Test API NBI kompatibel GenieACS.

use acs::{config::Config, models::ParamValue, state::AppState};
use axum::{
    body::{to_bytes, Body},
    http::{header, Request, StatusCode},
    Router,
};
use serde_json::{json, Value};
use tower::ServiceExt;

const AUTH: &str = "Basic bmJpOm5iaXBhc3M="; // nbi:nbipass

async fn setup() -> (AppState, Router) {
    let mut cfg = Config::for_test();
    cfg.files_dir = std::env::temp_dir().join(format!("acs-nbi-test-{}", acs::auth::random_hex(4)));
    let st = acs::build_state(cfg).await.unwrap();
    let app = acs::nbi::router(st.clone());
    (st, app)
}

async fn call(app: &Router, method: &str, uri: &str, auth: Option<&str>, body: Option<Value>) -> (StatusCode, Value) {
    let mut b = Request::builder().method(method).uri(uri);
    if let Some(a) = auth {
        b = b.header(header::AUTHORIZATION, a);
    }
    let body = match body {
        Some(v) => {
            b = b.header(header::CONTENT_TYPE, "application/json");
            Body::from(v.to_string())
        }
        None => Body::empty(),
    };
    let resp = app.clone().oneshot(b.body(body).unwrap()).await.unwrap();
    let status = resp.status();
    let text = String::from_utf8_lossy(&to_bytes(resp.into_body(), usize::MAX).await.unwrap()).into_owned();
    (status, serde_json::from_str(&text).unwrap_or(Value::String(text)))
}

async fn seed(st: &AppState, serial: &str, oui: &str, pc: &str) -> i64 {
    let (id, _) = acs::db::upsert_device_from_inform(&st.db, serial, oui, pc, "ZTE", "V1", "H1", "10.0.0.2", "", "InternetGatewayDevice", "1 BOOT")
        .await
        .unwrap();
    id
}

fn pv(name: &str, value: &str, ty: &str) -> ParamValue {
    ParamValue { name: name.into(), value: value.into(), value_type: ty.into() }
}

#[tokio::test]
async fn auth_is_required() {
    let (_st, app) = setup().await;
    assert_eq!(call(&app, "GET", "/devices", None, None).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(call(&app, "GET", "/devices", Some("Basic bmJpOnNhbGFo"), None).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(call(&app, "GET", "/devices", Some(AUTH), None).await.0, StatusCode::OK);
}

#[tokio::test]
async fn list_projection_virtual_rx_and_hosts() {
    let (st, app) = setup().await;
    let id = seed(&st, "SN123", "000AC2", "HG 6145").await;
    acs::db::upsert_parameters(
        &st.db,
        id,
        &[
            pv("InternetGatewayDevice.WANDevice.1.X_ZTE-COM_WANPONInterfaceConfig.RXPower", "33", "xsd:int"),
            pv("InternetGatewayDevice.LANDevice.1.WLANConfiguration.1.SSID", "Rumah", "xsd:string"),
            pv("InternetGatewayDevice.LANDevice.1.Hosts.Host.1.HostName", "hp", "xsd:string"),
            pv("InternetGatewayDevice.LANDevice.1.Hosts.Host.1.Active", "1", "xsd:boolean"),
            pv("InternetGatewayDevice.LANDevice.1.Hosts.Host.2.HostName", "tv", "xsd:string"),
        ],
    )
    .await
    .unwrap();
    seed(&st, "SN000", "001141", "F477").await;

    let proj = "_id,_deviceId,_lastInform,VirtualParameters.RXPower,InternetGatewayDevice.LANDevice.1.WLANConfiguration.1.SSID,InternetGatewayDevice.LANDevice.1.Hosts.Host";
    let uri = format!("/devices?projection={proj}&sort=%7B%22_id%22%3A1%7D&limit=200&skip=0");
    let (s, v) = call(&app, "GET", &uri, Some(AUTH), None).await;
    assert_eq!(s, StatusCode::OK);
    let arr = v.as_array().unwrap();
    assert_eq!(arr.len(), 2);
    assert_eq!(arr[0]["_id"], "000AC2-HG%206145-SN123"); // terurut, dan di-encode seperti GenieACS
    assert_eq!(arr[1]["_id"], "001141-F477-SN000");
    let d = &arr[0];
    assert_eq!(d["_deviceId"]["_SerialNumber"], "SN123");
    assert_eq!(d["InternetGatewayDevice"]["LANDevice"]["1"]["WLANConfiguration"]["1"]["SSID"]["_value"], "Rumah");
    let rx = d["VirtualParameters"]["RXPower"]["_value"].as_f64().unwrap();
    assert!((rx - (-24.81)).abs() < 0.01, "rx={rx}");
    let hosts = &d["InternetGatewayDevice"]["LANDevice"]["1"]["Hosts"]["Host"];
    assert_eq!(hosts["1"]["Active"]["_value"], true);
    assert_eq!(hosts["2"]["HostName"]["_value"], "tv");
    // perangkat tanpa data optik: tidak ada VirtualParameters
    assert!(arr[1].get("VirtualParameters").is_none());
}

#[tokio::test]
async fn query_by_serial_and_id_and_unsupported() {
    let (st, app) = setup().await;
    seed(&st, "SN1", "AAA", "P1").await;
    seed(&st, "SN2", "BBB", "P2").await;
    let q = |s: &str| format!("/devices?query={}", s.replace('{', "%7B").replace('}', "%7D").replace('"', "%22").replace(':', "%3A"));

    let (_, v) = call(&app, "GET", &q(r#"{"_deviceId._SerialNumber":"SN2"}"#), Some(AUTH), None).await;
    assert_eq!(v.as_array().unwrap().len(), 1);
    assert_eq!(v[0]["_id"], "BBB-P2-SN2");
    let (_, v) = call(&app, "GET", &q(r#"{"_id":"AAA-P1-SN1"}"#), Some(AUTH), None).await;
    assert_eq!(v[0]["_deviceId"]["_SerialNumber"], "SN1");
    let (_, v) = call(&app, "GET", &q(r#"{"_deviceId._SerialNumber":"nope"}"#), Some(AUTH), None).await;
    assert!(v.as_array().unwrap().is_empty());
    let (s, _) = call(&app, "GET", &q(r#"{"Foo":"x"}"#), Some(AUTH), None).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn set_parameter_values_task() {
    let (st, app) = setup().await;
    let id = seed(&st, "SN9", "OUI", "PC").await;
    let body = json!({"name":"setParameterValues","parameterValues":[["InternetGatewayDevice.LANDevice.1.WLANConfiguration.1.SSID","Baru","xsd:string"]]});

    // tanpa connection_request -> diantrekan (202)
    let (s, _) = call(&app, "POST", "/devices/OUI-PC-SN9/tasks", Some(AUTH), Some(body.clone())).await;
    assert_eq!(s, StatusCode::ACCEPTED);
    // ConnectionRequestURL belum diketahui -> tetap diantrekan (202), bukan error
    let (s, _) = call(&app, "POST", "/devices/OUI-PC-SN9/tasks?connection_request&timeout=300", Some(AUTH), Some(body)).await;
    assert_eq!(s, StatusCode::ACCEPTED);
    let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM device_tasks WHERE device_id = ? AND rpc_method = 'SetParameterValues' AND status = 'pending'")
        .bind(id)
        .fetch_one(&st.db)
        .await
        .unwrap();
    assert_eq!(n, 1, "task identik yang masih pending digabung, tidak menumpuk");

    let (s, _) = call(&app, "POST", "/devices/OUI-PC-NOPE/tasks", Some(AUTH), Some(json!({"name":"reboot"}))).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = call(&app, "POST", "/devices/OUI-PC-SN9/tasks", Some(AUTH), Some(json!({"name":"setParameterValues","parameterValues":[]}))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, _) = call(&app, "POST", "/devices/OUI-PC-SN9/tasks", Some(AUTH), Some(json!({"name":"hapus"}))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
}
