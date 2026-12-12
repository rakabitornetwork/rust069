//! Model data (baris tabel SQLite) dan payload task RPC.

use serde::{Deserialize, Serialize};
use sqlx::FromRow;

#[derive(Debug, Clone, Serialize, FromRow)]
pub struct Device {
    pub id: i64,
    pub serial_number: String,
    pub oui: String,
    pub product_class: String,
    pub manufacturer: String,
    pub software_version: String,
    pub hardware_version: String,
    pub ip_address: String,
    pub connection_request_url: String,
    pub connection_request_username: String,
    #[serde(skip_serializing)]
    pub connection_request_password: String,
    pub data_model_root: String,
    pub tags: String,
    pub last_events: String,
    pub last_inform_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, FromRow)]
pub struct DeviceParameter {
    pub id: i64,
    pub device_id: i64,
    pub path: String,
    pub value: String,
    pub value_type: String,
    pub writable: Option<i64>,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, FromRow)]
pub struct DeviceTask {
    pub id: i64,
    pub device_id: i64,
    pub rpc_method: String,
    pub payload_json: String,
    pub status: String,
    pub fault_code: Option<String>,
    pub fault_string: Option<String>,
    pub created_at: String,
    pub executed_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct ProvisionPreset {
    #[serde(default)]
    pub id: i64,
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub trigger_event: String,
    #[serde(default)]
    pub match_product_class: String,
    pub actions_json: String,
    #[serde(default = "default_true")]
    pub is_active: bool,
    #[serde(default)]
    pub created_at: String,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, FromRow)]
pub struct FirmwareFile {
    pub id: i64,
    pub filename: String,
    pub file_type: String,
    pub product_class: String,
    pub version: String,
    pub file_size: i64,
    pub uploaded_at: String,
}

#[derive(Debug, Clone, Serialize, FromRow)]
pub struct CwmpLog {
    pub id: i64,
    pub serial_number: String,
    pub direction: String,
    pub rpc_name: String,
    pub raw_xml: String,
    pub created_at: String,
}

/// Satu parameter (nama, nilai, tipe xsd).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParamValue {
    pub name: String,
    pub value: String,
    #[serde(default)]
    pub value_type: String,
}

// ---------------------------------------------------------------- payload task

pub const RPC_METHODS: &[&str] = &[
    "GetParameterValues",
    "SetParameterValues",
    "GetParameterNames",
    "Reboot",
    "FactoryReset",
    "Download",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GpvPayload {
    pub names: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpvValue {
    pub name: String,
    pub value: String,
    #[serde(default, alias = "type")]
    pub value_type: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpvPayload {
    pub values: Vec<SpvValue>,
    #[serde(default)]
    pub parameter_key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GpnPayload {
    pub path: String,
    #[serde(default)]
    pub next_level: bool,
    /// Setelah nama didapat, otomatis antrekan GetParameterValues untuk semua leaf.
    #[serde(default)]
    pub then_get_values: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CommandKeyPayload {
    #[serde(default)]
    pub command_key: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DownloadPayload {
    pub file_type: String,
    pub url: String,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub password: String,
    #[serde(default)]
    pub file_size: u64,
    #[serde(default)]
    pub target_filename: String,
    #[serde(default)]
    pub delay_seconds: u32,
    #[serde(default)]
    pub command_key: Option<String>,
}

/// Validasi payload JSON sesuai metode RPC.
pub fn validate_task_payload(method: &str, payload: &serde_json::Value) -> Result<(), String> {
    let v = payload.clone();
    let res = match method {
        "GetParameterValues" => serde_json::from_value::<GpvPayload>(v).map(|p| {
            if p.names.is_empty() {
                Err("names tidak boleh kosong".to_string())
            } else {
                Ok(())
            }
        }),
        "SetParameterValues" => serde_json::from_value::<SpvPayload>(v).map(|p| {
            if p.values.is_empty() {
                Err("values tidak boleh kosong".to_string())
            } else {
                Ok(())
            }
        }),
        "GetParameterNames" => serde_json::from_value::<GpnPayload>(v).map(|_| Ok(())),
        "Reboot" | "FactoryReset" => serde_json::from_value::<CommandKeyPayload>(v).map(|_| Ok(())),
        "Download" => serde_json::from_value::<DownloadPayload>(v).map(|p| {
            if p.url.is_empty() {
                Err("url tidak boleh kosong".to_string())
            } else {
                Ok(())
            }
        }),
        other => return Err(format!("metode RPC tidak didukung: {other}")),
    };
    match res {
        Ok(inner) => inner,
        Err(e) => Err(format!("payload {method} tidak valid: {e}")),
    }
}
