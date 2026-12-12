//! Simulator CPE: menguji siklus sesi CWMP penuh terhadap router ACS (tanpa jaringan).

use acs::{
    auth,
    config::{Config, CwmpAuthMode},
    provision,
    state::AppState,
};
use axum::{
    body::{to_bytes, Body},
    http::{header, Request, StatusCode},
    Router,
};
use serde_json::json;
use tower::ServiceExt;

const NS: &str = "urn:dslforum-org:cwmp-1-0";

struct Reply {
    status: StatusCode,
    body: String,
    set_cookie: Option<String>,
    www_auth: Option<String>,
}

/// CPE tiruan: menyimpan cookie sesi seperti CPE sungguhan.
struct Cpe {
    app: Router,
    cookie: Option<String>,
    send_cookie: bool,
    auth_header: Option<String>,
    serial: String,
}

impl Cpe {
    fn new(st: &AppState, serial: &str) -> Self {
        Cpe { app: acs::cwmp_app(st.clone()), cookie: None, send_cookie: true, auth_header: None, serial: serial.into() }
    }

    async fn post(&mut self, body: &str) -> Reply {
        let mut req = Request::builder().method("POST").uri("/acs");
        if !body.is_empty() {
            req = req.header(header::CONTENT_TYPE, "text/xml; charset=utf-8");
        }
        if let (true, Some(c)) = (self.send_cookie, &self.cookie) {
            req = req.header(header::COOKIE, c.clone());
        }
        if let Some(a) = &self.auth_header {
            req = req.header(header::AUTHORIZATION, a.clone());
        }
        let resp = self.app.clone().oneshot(req.body(Body::from(body.to_string())).unwrap()).await.unwrap();
        let status = resp.status();
        let set_cookie = resp.headers().get(header::SET_COOKIE).map(|v| v.to_str().unwrap().to_string());
        let www_auth = resp.headers().get(header::WWW_AUTHENTICATE).map(|v| v.to_str().unwrap().to_string());
        if let Some(sc) = &set_cookie {
            let pair = sc.split(';').next().unwrap().to_string();
            if pair.ends_with('=') {
                self.cookie = None;
            } else {
                self.cookie = Some(pair);
            }
        }
        let body = String::from_utf8(to_bytes(resp.into_body(), usize::MAX).await.unwrap().to_vec()).unwrap();
        Reply { status, body, set_cookie, www_auth }
    }

    fn inform_xml(&self, events: &[&str]) -> String {
        let ev: String = events
            .iter()
            .map(|e| format!("<EventStruct><EventCode>{e}</EventCode><CommandKey></CommandKey></EventStruct>"))
            .collect();
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<SOAP-ENV:Envelope xmlns:SOAP-ENV="http://schemas.xmlsoap.org/soap/envelope/" xmlns:SOAP-ENC="http://schemas.xmlsoap.org/soap/encoding/" xmlns:xsd="http://www.w3.org/2001/XMLSchema" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance" xmlns:cwmp="{NS}">
<SOAP-ENV:Header><cwmp:ID SOAP-ENV:mustUnderstand="1">cpe-1</cwmp:ID></SOAP-ENV:Header>
<SOAP-ENV:Body><cwmp:Inform>
<DeviceId><Manufacturer>ZTE</Manufacturer><OUI>D0608C</OUI><ProductClass>F660</ProductClass><SerialNumber>{sn}</SerialNumber></DeviceId>
<Event SOAP-ENC:arrayType="cwmp:EventStruct[{n}]">{ev}</Event>
<MaxEnvelopes>1</MaxEnvelopes><CurrentTime>2026-12-12T10:00:00+07:00</CurrentTime><RetryCount>0</RetryCount>
<ParameterList SOAP-ENC:arrayType="cwmp:ParameterValueStruct[4]">
<ParameterValueStruct><Name>InternetGatewayDevice.DeviceInfo.SoftwareVersion</Name><Value xsi:type="xsd:string">V6.0.10P2</Value></ParameterValueStruct>
<ParameterValueStruct><Name>InternetGatewayDevice.DeviceInfo.HardwareVersion</Name><Value xsi:type="xsd:string">V3.0</Value></ParameterValueStruct>
<ParameterValueStruct><Name>InternetGatewayDevice.ManagementServer.ConnectionRequestURL</Name><Value xsi:type="xsd:string">http://100.64.1.20:58000/cwmp</Value></ParameterValueStruct>
<ParameterValueStruct><Name>InternetGatewayDevice.WANDevice.1.WANConnectionDevice.1.WANPPPConnection.1.ExternalIPAddress</Name><Value xsi:type="xsd:string">100.64.1.20</Value></ParameterValueStruct>
</ParameterList></cwmp:Inform></SOAP-ENV:Body></SOAP-ENV:Envelope>"#,
            sn = self.serial,
            n = events.len()
        )
    }
}

fn envelope(id: &str, body: &str) -> String {
    format!(
        r#"<soapenv:Envelope xmlns:soapenv="http://schemas.xmlsoap.org/soap/envelope/" xmlns:cwmp="{NS}" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance"><soapenv:Header><cwmp:ID soapenv:mustUnderstand="1">{id}</cwmp:ID></soapenv:Header><soapenv:Body>{body}</soapenv:Body></soapenv:Envelope>"#
    )
}

fn soap_id(xml: &str) -> String {
    let start = xml.find("mustUnderstand=\"1\">").unwrap() + 19;
    let end = xml[start..].find('<').unwrap() + start;
    xml[start..end].to_string()
}

async fn state_with(cfg: Config) -> AppState {
    acs::build_state(cfg).await.unwrap()
}

async fn state() -> AppState {
    state_with(Config::for_test()).await
}

async fn device_id(st: &AppState, serial: &str) -> i64 {
    sqlx::query_scalar("SELECT id FROM devices WHERE serial_number = ?").bind(serial).fetch_one(&st.db).await.unwrap()
}

async fn task_status(st: &AppState, id: i64) -> (String, Option<String>, Option<String>) {
    sqlx::query_as("SELECT status, fault_code, fault_string FROM device_tasks WHERE id = ?")
        .bind(id)
        .fetch_one(&st.db)
        .await
        .unwrap()
}

async fn param(st: &AppState, dev: i64, path: &str) -> Option<String> {
    sqlx::query_scalar("SELECT value FROM device_parameters WHERE device_id = ? AND path = ?")
        .bind(dev)
        .bind(path)
        .fetch_optional(&st.db)
        .await
        .unwrap()
}

#[tokio::test]
async fn full_session_inform_gpv_spv_close() {
    let st = state().await;
    let mut cpe = Cpe::new(&st, "ZTEGC0000001");

    // Tahap 1: Inform -> InformResponse + cookie
    let r = cpe.post(&cpe.inform_xml(&["0 BOOTSTRAP", "1 BOOT"])).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.body.contains("InformResponse"));
    assert!(r.body.contains("<MaxEnvelopes>1</MaxEnvelopes>"));
    assert!(r.body.contains(">cpe-1</cwmp:ID>"), "ID header harus di-echo");
    assert!(r.set_cookie.unwrap().starts_with("ACS_SID="));

    let dev = device_id(&st, "ZTEGC0000001").await;
    let d = acs::db::device_by_id(&st.db, dev).await.unwrap().unwrap();
    assert_eq!(d.product_class, "F660");
    assert_eq!(d.ip_address, "100.64.1.20");
    assert_eq!(d.connection_request_url, "http://100.64.1.20:58000/cwmp");
    assert_eq!(d.software_version, "V6.0.10P2");
    assert_eq!(d.data_model_root, "InternetGatewayDevice");
    assert!(d.last_events.contains("0 BOOTSTRAP"));

    // Admin mengantrekan dua task saat sesi berjalan.
    let ssid = "InternetGatewayDevice.LANDevice.1.WLANConfiguration.1.SSID";
    let t1 = provision::create_task(&st.db, dev, "GetParameterValues", json!({ "names": [ssid] })).await.unwrap();
    let t2 = provision::create_task(
        &st.db,
        dev,
        "SetParameterValues",
        json!({ "values": [{ "name": ssid, "value": "Rumah & Kantor", "value_type": "xsd:string" }] }),
    )
    .await
    .unwrap();
    // Task identik tidak diduplikasi.
    let dup = provision::create_task(&st.db, dev, "GetParameterValues", json!({ "names": [ssid] })).await.unwrap();
    assert_eq!(dup, t1);

    // Tahap 2: POST kosong -> GetParameterValues
    let r = cpe.post("").await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.body.contains("<cwmp:GetParameterValues>"));
    assert!(r.body.contains(ssid));
    assert_eq!(soap_id(&r.body), t1.to_string());
    assert_eq!(task_status(&st, t1).await.0, "sent");

    // Tahap 3: balasan GPV -> disimpan, lalu ACS mengirim SetParameterValues
    let gpv = envelope(
        &t1.to_string(),
        &format!(r#"<cwmp:GetParameterValuesResponse><ParameterList><ParameterValueStruct><Name>{ssid}</Name><Value xsi:type="xsd:string">ZTE-old</Value></ParameterValueStruct></ParameterList></cwmp:GetParameterValuesResponse>"#),
    );
    let r = cpe.post(&gpv).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.body.contains("<cwmp:SetParameterValues>"));
    assert!(r.body.contains("Rumah &amp; Kantor"));
    assert!(r.body.contains(&format!("<ParameterKey>task-{t2}</ParameterKey>")));
    assert_eq!(task_status(&st, t1).await.0, "completed");
    assert_eq!(param(&st, dev, ssid).await.as_deref(), Some("ZTE-old"));

    // Balasan SPV -> antrean habis -> Tahap 4: 204 No Content
    let r = cpe.post(&envelope(&t2.to_string(), "<cwmp:SetParameterValuesResponse><Status>0</Status></cwmp:SetParameterValuesResponse>")).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert!(r.body.is_empty());
    assert_eq!(task_status(&st, t2).await.0, "completed");
    assert_eq!(param(&st, dev, ssid).await.as_deref(), Some("Rumah & Kantor"));
    assert!(st.cwmp.lock().unwrap().by_id.is_empty(), "sesi harus ditutup");

    // Log IN/OUT tercatat
    let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM cwmp_logs WHERE serial_number = 'ZTEGC0000001'")
        .fetch_one(&st.db)
        .await
        .unwrap();
    assert!(n >= 8, "log tercatat: {n}");
}

#[tokio::test]
async fn fault_marks_task_failed_and_session_continues() {
    let st = state().await;
    let mut cpe = Cpe::new(&st, "HWTC0000002");
    cpe.post(&cpe.inform_xml(&["2 PERIODIC"])).await;
    let dev = device_id(&st, "HWTC0000002").await;
    let bad = provision::create_task(
        &st.db,
        dev,
        "SetParameterValues",
        json!({ "values": [{ "name": "InternetGatewayDevice.X.Bogus", "value": "1" }] }),
    )
    .await
    .unwrap();
    let reboot = provision::create_task(&st.db, dev, "Reboot", json!({})).await.unwrap();

    let r = cpe.post("").await;
    assert!(r.body.contains("SetParameterValues"));
    let fault = envelope(
        &bad.to_string(),
        r#"<soapenv:Fault><faultcode>Client</faultcode><faultstring>CWMP fault</faultstring><detail><cwmp:Fault><FaultCode>9003</FaultCode><FaultString>Invalid arguments</FaultString><SetParameterValuesFault><ParameterName>InternetGatewayDevice.X.Bogus</ParameterName><FaultCode>9005</FaultCode><FaultString>Invalid parameter name</FaultString></SetParameterValuesFault></cwmp:Fault></detail></soapenv:Fault>"#,
    );
    let r = cpe.post(&fault).await;
    assert!(r.body.contains("<cwmp:Reboot><CommandKey>task-"), "setelah fault, task berikutnya tetap dikirim");
    let (status, code, msg) = task_status(&st, bad).await;
    assert_eq!(status, "failed");
    assert_eq!(code.as_deref(), Some("9003"));
    assert!(msg.unwrap().contains("9005"));

    let r = cpe.post(&envelope(&reboot.to_string(), "<cwmp:RebootResponse/>")).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert_eq!(task_status(&st, reboot).await.0, "completed");
}

#[tokio::test]
async fn gpn_discovery_queues_gpv_for_leaves() {
    let st = state().await;
    let mut cpe = Cpe::new(&st, "FHTT0000003");
    cpe.post(&cpe.inform_xml(&["1 BOOT"])).await;
    let dev = device_id(&st, "FHTT0000003").await;
    let d = acs::db::device_by_id(&st.db, dev).await.unwrap().unwrap();
    let gpn = provision::refresh_task(&st.db, &d).await.unwrap();

    let r = cpe.post("").await;
    assert!(r.body.contains("<ParameterPath>InternetGatewayDevice.</ParameterPath><NextLevel>false</NextLevel>"));
    let resp = envelope(
        &gpn.to_string(),
        r#"<cwmp:GetParameterNamesResponse><ParameterList>
<ParameterInfoStruct><Name>InternetGatewayDevice.DeviceInfo.</Name><Writable>0</Writable></ParameterInfoStruct>
<ParameterInfoStruct><Name>InternetGatewayDevice.DeviceInfo.UpTime</Name><Writable>0</Writable></ParameterInfoStruct>
<ParameterInfoStruct><Name>InternetGatewayDevice.ManagementServer.PeriodicInformInterval</Name><Writable>1</Writable></ParameterInfoStruct>
</ParameterList></cwmp:GetParameterNamesResponse>"#,
    );
    let r = cpe.post(&resp).await;
    assert_eq!(task_status(&st, gpn).await.0, "completed");
    // GPV lanjutan otomatis untuk 2 leaf (objek "DeviceInfo." dilewati)
    assert!(r.body.contains("<cwmp:GetParameterValues>"));
    assert!(r.body.contains("xsd:string[2]"));
    assert!(r.body.contains("InternetGatewayDevice.DeviceInfo.UpTime"));
    let writable: Option<i64> = sqlx::query_scalar(
        "SELECT writable FROM device_parameters WHERE device_id = ? AND path = 'InternetGatewayDevice.ManagementServer.PeriodicInformInterval'",
    )
    .bind(dev)
    .fetch_one(&st.db)
    .await
    .unwrap();
    assert_eq!(writable, Some(1));
    let id = soap_id(&r.body);
    let r = cpe
        .post(&envelope(
            &id,
            r#"<cwmp:GetParameterValuesResponse><ParameterList><ParameterValueStruct><Name>InternetGatewayDevice.DeviceInfo.UpTime</Name><Value xsi:type="xsd:unsignedInt">3600</Value></ParameterValueStruct><ParameterValueStruct><Name>InternetGatewayDevice.ManagementServer.PeriodicInformInterval</Name><Value xsi:type="xsd:unsignedInt">300</Value></ParameterValueStruct></ParameterList></cwmp:GetParameterValuesResponse>"#,
        ))
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert_eq!(param(&st, dev, "InternetGatewayDevice.DeviceInfo.UpTime").await.as_deref(), Some("3600"));
}

#[tokio::test]
async fn empty_post_without_tasks_closes_and_cookieless_cpe_works() {
    let st = state().await;
    let mut cpe = Cpe::new(&st, "TPLINK0000004");
    cpe.send_cookie = false; // CPE yang mengabaikan cookie -> fallback berdasarkan IP
    cpe.post(&cpe.inform_xml(&["6 CONNECTION REQUEST"])).await;
    let dev = device_id(&st, "TPLINK0000004").await;
    let t = provision::create_task(&st.db, dev, "FactoryReset", json!({})).await.unwrap();
    let r = cpe.post("").await;
    assert!(r.body.contains("<cwmp:FactoryReset/>"));
    let r = cpe.post(&envelope(&t.to_string(), "<cwmp:FactoryResetResponse/>")).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert_eq!(task_status(&st, t).await.0, "completed");

    // Sesi baru tanpa task: Inform -> POST kosong -> 204
    let mut cpe2 = Cpe::new(&st, "TPLINK0000004");
    cpe2.post(&cpe2.inform_xml(&["2 PERIODIC"])).await;
    let r = cpe2.post("").await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);

    // POST kosong tanpa sesi sama sekali -> 204
    let mut stranger = Cpe::new(&st, "X");
    assert_eq!(stranger.post("").await.status, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn stale_sent_task_failed_on_new_inform_and_presets_applied() {
    let st = state().await;
    sqlx::query(
        r#"INSERT INTO provision_presets (name, trigger_event, match_product_class, actions_json, is_active)
           VALUES ('boot', '0 BOOTSTRAP', 'F6*', '[{"type":"set","name":"{root}.ManagementServer.PeriodicInformInterval","value":"300","value_type":"xsd:unsignedInt"},{"type":"get","names":["{root}.DeviceInfo."]}]', 1)"#,
    )
    .execute(&st.db)
    .await
    .unwrap();

    let mut cpe = Cpe::new(&st, "ZTEGC0000005");
    cpe.post(&cpe.inform_xml(&["0 BOOTSTRAP"])).await;
    let dev = device_id(&st, "ZTEGC0000005").await;

    let r = cpe.post("").await;
    assert!(r.body.contains("InternetGatewayDevice.ManagementServer.PeriodicInformInterval"));
    assert!(r.body.contains(r#"xsi:type="xsd:unsignedInt">300<"#));
    let spv_id: i64 = soap_id(&r.body).parse().unwrap();

    // CPE "putus" sebelum membalas, lalu Inform ulang -> task sent ditandai gagal.
    let mut cpe = Cpe::new(&st, "ZTEGC0000005");
    cpe.post(&cpe.inform_xml(&["2 PERIODIC"])).await;
    let (status, code, _) = task_status(&st, spv_id).await;
    assert_eq!(status, "failed");
    assert_eq!(code.as_deref(), Some("ACS"));

    // Preset tidak terpicu oleh 2 PERIODIC; sisa task GPV preset tetap dikirim.
    let r = cpe.post("").await;
    assert!(r.body.contains("<string>InternetGatewayDevice.DeviceInfo.</string>"));
    let pending: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM device_tasks WHERE device_id = ? AND rpc_method = 'SetParameterValues'")
        .bind(dev)
        .fetch_one(&st.db)
        .await
        .unwrap();
    assert_eq!(pending, 1);
}

#[tokio::test]
async fn download_and_transfer_complete() {
    let st = state().await;
    let mut cpe = Cpe::new(&st, "ZTEGC0000006");
    cpe.post(&cpe.inform_xml(&["1 BOOT"])).await;
    let dev = device_id(&st, "ZTEGC0000006").await;
    let t = provision::create_task(
        &st.db,
        dev,
        "Download",
        json!({ "file_type": "1 Firmware Upgrade Image", "url": "http://127.0.0.1:7547/files/fw.bin", "file_size": 1234 }),
    )
    .await
    .unwrap();
    let r = cpe.post("").await;
    assert!(r.body.contains("<FileType>1 Firmware Upgrade Image</FileType>"));
    assert!(r.body.contains("<URL>http://127.0.0.1:7547/files/fw.bin</URL>"));
    assert!(r.body.contains("<FileSize>1234</FileSize>"));
    let r = cpe.post(&envelope(&t.to_string(), "<cwmp:DownloadResponse><Status>1</Status><StartTime>0001-01-01T00:00:00Z</StartTime><CompleteTime>0001-01-01T00:00:00Z</CompleteTime></cwmp:DownloadResponse>")).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert_eq!(task_status(&st, t).await.0, "completed");

    // Setelah reboot, CPE melapor TransferComplete gagal.
    let mut cpe = Cpe::new(&st, "ZTEGC0000006");
    cpe.post(&cpe.inform_xml(&["7 TRANSFER COMPLETE", "M Download"])).await;
    let r = cpe
        .post(&envelope(
            "tc-1",
            &format!("<cwmp:TransferComplete><CommandKey>task-{t}</CommandKey><FaultStruct><FaultCode>9010</FaultCode><FaultString>Download failure</FaultString></FaultStruct><StartTime>2026-12-12T00:00:00Z</StartTime><CompleteTime>2026-12-12T00:01:00Z</CompleteTime></cwmp:TransferComplete>"),
        ))
        .await;
    assert!(r.body.contains("TransferCompleteResponse"));
    let (status, code, _) = task_status(&st, t).await;
    assert_eq!(status, "failed");
    assert_eq!(code.as_deref(), Some("9010"));
    assert_eq!(cpe.post("").await.status, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn digest_and_basic_auth() {
    // Digest
    let mut cfg = Config::for_test();
    cfg.cwmp_auth = CwmpAuthMode::Digest;
    cfg.cwmp_username = "acs".into();
    cfg.cwmp_password = "rahasia".into();
    let st = state_with(cfg.clone()).await;
    let mut cpe = Cpe::new(&st, "DIGEST0001");
    let inform = cpe.inform_xml(&["1 BOOT"]);
    let r = cpe.post(&inform).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    let challenge = r.www_auth.unwrap();
    assert!(challenge.starts_with("Digest "));

    // Password salah ditolak
    let (_, rest) = auth::split_scheme(&challenge);
    cpe.auth_header = auth::digest_client_header(rest, "acs", "salah", "POST", "/acs");
    assert_eq!(cpe.post(&inform).await.status, StatusCode::UNAUTHORIZED);

    cpe.auth_header = auth::digest_client_header(rest, "acs", "rahasia", "POST", "/acs");
    let r = cpe.post(&inform).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.body.contains("InformResponse"));
    // Request lanjutan dalam sesi cukup dengan cookie.
    cpe.auth_header = None;
    assert_eq!(cpe.post("").await.status, StatusCode::NO_CONTENT);

    // Basic
    let mut cfg_b = cfg;
    cfg_b.cwmp_auth = CwmpAuthMode::Basic;
    let st = state_with(cfg_b).await;
    let mut cpe = Cpe::new(&st, "BASIC0001");
    let inform = cpe.inform_xml(&["1 BOOT"]);
    let r = cpe.post(&inform).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    assert!(r.www_auth.unwrap().starts_with("Basic"));
    cpe.auth_header = Some(auth::basic_header("acs", "rahasia"));
    assert_eq!(cpe.post(&inform).await.status, StatusCode::OK);
}

#[tokio::test]
async fn invalid_xml_returns_400() {
    let st = state().await;
    let mut cpe = Cpe::new(&st, "BAD");
    let r = cpe.post("<not-closed").await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
}
