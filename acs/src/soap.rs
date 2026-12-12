//! Parser & builder SOAP/CWMP.
//!
//! Parser mencocokkan elemen berdasarkan *local name* (tanpa prefix) sehingga toleran terhadap
//! variasi prefix vendor (`cwmp:`, `soap-env:`, `SOAP-ENV:`, `soapenv:`, dll.). Jika dokumen
//! memakai prefix yang tidak dideklarasikan (bug umum di firmware ONT murah), parser melakukan
//! fallback dengan membuang semua prefix namespace lalu mem-parse ulang.

use roxmltree::{Document, Node, ParsingOptions};
use serde::Serialize;

pub use crate::models::ParamValue;

pub const DEFAULT_CWMP_NS: &str = "urn:dslforum-org:cwmp-1-0";

#[derive(Debug, Clone, Default, Serialize)]
pub struct DeviceIdStruct {
    pub manufacturer: String,
    pub oui: String,
    pub product_class: String,
    pub serial_number: String,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct EventStruct {
    pub code: String,
    pub command_key: String,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Inform {
    pub device_id: DeviceIdStruct,
    pub events: Vec<EventStruct>,
    pub max_envelopes: u32,
    pub current_time: String,
    pub retry_count: u32,
    pub params: Vec<ParamValue>,
}

impl Inform {
    pub fn has_event(&self, code: &str) -> bool {
        self.events.iter().any(|e| e.code.eq_ignore_ascii_case(code))
    }

    /// Cari nilai parameter Inform yang path-nya diakhiri `suffix`.
    pub fn param_ending(&self, suffix: &str) -> Option<&str> {
        self.params
            .iter()
            .find(|p| p.name.ends_with(suffix) && !p.value.trim().is_empty())
            .map(|p| p.value.trim())
    }

    /// `InternetGatewayDevice` (TR-098) atau `Device` (TR-181).
    pub fn data_model_root(&self) -> &'static str {
        if self.params.iter().any(|p| p.name.starts_with("InternetGatewayDevice.")) {
            "InternetGatewayDevice"
        } else if self.params.iter().any(|p| p.name.starts_with("Device.")) {
            "Device"
        } else {
            "InternetGatewayDevice"
        }
    }
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ParamInfo {
    pub name: String,
    pub writable: bool,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct ParamFault {
    pub name: String,
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct CwmpFault {
    pub code: String,
    pub message: String,
    pub param_faults: Vec<ParamFault>,
}

impl CwmpFault {
    pub fn describe(&self) -> String {
        let mut s = self.message.clone();
        for pf in &self.param_faults {
            s.push_str(&format!("\n{} -> {} {}", pf.name, pf.code, pf.message));
        }
        s
    }
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct TransferComplete {
    pub command_key: String,
    pub fault_code: String,
    pub fault_string: String,
    pub start_time: String,
    pub complete_time: String,
}

#[derive(Debug, Clone, Serialize)]
pub enum CpeMessage {
    Inform(Inform),
    GetParameterValuesResponse(Vec<ParamValue>),
    GetParameterNamesResponse(Vec<ParamInfo>),
    SetParameterValuesResponse { status: i32 },
    RebootResponse,
    FactoryResetResponse,
    DownloadResponse { status: i32 },
    TransferComplete(TransferComplete),
    GetRPCMethods,
    Fault(CwmpFault),
    /// Body SOAP tanpa elemen RPC (beberapa CPE mengirim envelope kosong alih-alih POST kosong).
    Empty,
    Other(String),
}

#[derive(Debug, Clone, Serialize)]
pub struct Envelope {
    pub id: Option<String>,
    pub cwmp_ns: String,
    pub rpc_name: String,
    pub message: CpeMessage,
}

// ------------------------------------------------------------------ helpers

fn local<'a>(n: &Node<'a, '_>) -> &'a str {
    n.tag_name().name()
}

fn is(n: &Node, name: &str) -> bool {
    n.is_element() && local(n).eq_ignore_ascii_case(name)
}

fn child<'a, 'i>(n: Node<'a, 'i>, name: &str) -> Option<Node<'a, 'i>> {
    n.children().find(|c| is(c, name))
}

fn desc<'a, 'i>(n: Node<'a, 'i>, name: &str) -> Option<Node<'a, 'i>> {
    n.descendants().skip(1).find(|c| is(c, name))
}

fn desc_all<'a, 'i>(n: Node<'a, 'i>, name: &'a str) -> impl Iterator<Item = Node<'a, 'i>> + 'a {
    n.descendants().skip(1).filter(move |c| is(c, name))
}

/// Gabungan seluruh teks (termasuk CDATA) di dalam node, tanpa trim.
fn raw_text(n: Node) -> String {
    n.descendants()
        .filter(|d| d.is_text())
        .filter_map(|d| d.text())
        .collect()
}

fn text(n: Option<Node>) -> String {
    n.map(|n| raw_text(n).trim().to_string()).unwrap_or_default()
}

fn child_text(n: Node, name: &str) -> String {
    text(child(n, name).or_else(|| desc(n, name)))
}

/// Normalisasi tipe xsi:type: `string` / `xs:string` / `xsd:string` => `xsd:string`.
pub fn normalize_type(t: &str) -> String {
    let t = t.trim();
    if t.is_empty() {
        return "xsd:string".into();
    }
    let local = t.rsplit(':').next().unwrap_or(t);
    format!("xsd:{local}")
}

fn parse_bool(s: &str) -> bool {
    matches!(s.trim().to_ascii_lowercase().as_str(), "1" | "true")
}

fn parse_param_values(list: Node) -> Vec<ParamValue> {
    desc_all(list, "ParameterValueStruct")
        .map(|pvs| {
            let name = child_text(pvs, "Name");
            let (value, value_type) = match child(pvs, "Value") {
                Some(v) => {
                    let ty = v
                        .attributes()
                        .find(|a| a.name().eq_ignore_ascii_case("type"))
                        .map(|a| normalize_type(a.value()))
                        .unwrap_or_else(|| "xsd:string".into());
                    (raw_text(v), ty)
                }
                None => (String::new(), "xsd:string".into()),
            };
            ParamValue { name, value, value_type }
        })
        .filter(|p| !p.name.is_empty())
        .collect()
}

fn parse_fault(node: Node) -> CwmpFault {
    // SOAP Fault: <faultcode>, <faultstring>, <detail><cwmp:Fault>...</cwmp:Fault></detail>
    let inner = node
        .descendants()
        .skip(1)
        .find(|c| is(c, "Fault"))
        .or_else(|| desc(node, "detail"));
    let mut fault = CwmpFault::default();
    if let Some(inner) = inner {
        fault.code = child_text(inner, "FaultCode");
        fault.message = child_text(inner, "FaultString");
        for spf in desc_all(inner, "SetParameterValuesFault") {
            fault.param_faults.push(ParamFault {
                name: child_text(spf, "ParameterName"),
                code: child_text(spf, "FaultCode"),
                message: child_text(spf, "FaultString"),
            });
        }
    }
    if fault.code.is_empty() {
        fault.code = text(child(node, "faultcode"));
    }
    if fault.message.is_empty() {
        fault.message = text(child(node, "faultstring"));
    }
    fault
}

fn detect_cwmp_ns(doc: &Document) -> String {
    for n in doc.descendants().filter(|n| n.is_element()) {
        if let Some(ns) = n.tag_name().namespace() {
            if ns.starts_with("urn:dslforum-org:cwmp-") {
                return ns.to_string();
            }
        }
        for ns in n.namespaces() {
            if ns.uri().starts_with("urn:dslforum-org:cwmp-") {
                return ns.uri().to_string();
            }
        }
    }
    DEFAULT_CWMP_NS.to_string()
}

/// Bersihkan BOM dan sampah sebelum karakter `<` pertama.
fn clean(xml: &str) -> &str {
    let xml = xml.trim_start_matches('\u{feff}');
    match xml.find('<') {
        Some(i) => xml[i..].trim_end_matches('\0').trim_end(),
        None => "",
    }
}

/// Buang semua prefix namespace dari nama elemen/atribut dan hapus deklarasi `xmlns`.
/// Dipakai sebagai fallback bila dokumen memakai prefix yang tidak dideklarasikan.
pub fn strip_prefixes(xml: &str) -> String {
    let b = xml.as_bytes();
    let mut out = String::with_capacity(xml.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'<' {
            let next = xml[i..].find('<').map(|p| i + p).unwrap_or(b.len());
            out.push_str(&xml[i..next]);
            i = next;
            continue;
        }
        let rest = &xml[i..];
        let special = [("<!--", "-->"), ("<![CDATA[", "]]>"), ("<?", "?>"), ("<!", ">")];
        if let Some((_, end)) = special.iter().find(|(s, _)| rest.starts_with(s)) {
            let e = rest.find(end).map(|p| p + end.len()).unwrap_or(rest.len());
            out.push_str(&rest[..e]);
            i += e;
            continue;
        }
        // Tag biasa: cari '>' penutup di luar tanda kutip.
        let mut j = 1;
        let mut quote: Option<u8> = None;
        let rb = rest.as_bytes();
        while j < rb.len() {
            match (quote, rb[j]) {
                (None, b'"') | (None, b'\'') => quote = Some(rb[j]),
                (Some(q), c) if c == q => quote = None,
                (None, b'>') => break,
                _ => {}
            }
            j += 1;
        }
        let end = (j + 1).min(rest.len());
        out.push_str(&rewrite_tag(&rest[..end]));
        i += end;
    }
    out
}

fn rewrite_tag(tag: &str) -> String {
    let inner = tag.trim_start_matches('<').trim_end_matches('>');
    let (closing, inner) = match inner.strip_prefix('/') {
        Some(r) => (true, r),
        None => (false, inner),
    };
    let (inner, self_close) = match inner.trim_end().strip_suffix('/') {
        Some(r) => (r, true),
        None => (inner, false),
    };
    let strip = |n: &str| n.rsplit(':').next().unwrap_or(n).to_string();
    let name_end = inner
        .find(|c: char| c.is_whitespace())
        .unwrap_or(inner.len());
    let mut out = String::from("<");
    if closing {
        out.push('/');
    }
    out.push_str(&strip(&inner[..name_end]));

    let mut seen: Vec<String> = Vec::new();
    let mut rest = inner[name_end..].trim_start();
    while !rest.is_empty() {
        let eq = match rest.find('=') {
            Some(e) => e,
            None => break,
        };
        let name = rest[..eq].trim();
        let after = rest[eq + 1..].trim_start();
        let q = match after.chars().next() {
            Some(c @ ('"' | '\'')) => c,
            _ => break,
        };
        let close = match after[1..].find(q) {
            Some(c) => c + 1,
            None => break,
        };
        let value = &after[..=close];
        rest = after[close + 1..].trim_start();
        if name == "xmlns" || name.starts_with("xmlns:") {
            continue;
        }
        let local = strip(name);
        if seen.contains(&local) {
            continue;
        }
        out.push(' ');
        out.push_str(&local);
        out.push('=');
        out.push_str(value);
        seen.push(local);
    }
    if self_close {
        out.push('/');
    }
    out.push('>');
    out
}

// ------------------------------------------------------------------ parse

pub fn parse(xml: &str) -> Result<Envelope, String> {
    let cleaned = clean(xml);
    if cleaned.is_empty() {
        return Err("dokumen kosong".into());
    }
    let opts = ParsingOptions { allow_dtd: false, ..Default::default() };
    match Document::parse_with_options(cleaned, opts) {
        Ok(doc) => from_doc(&doc),
        Err(first) => {
            let stripped = strip_prefixes(cleaned);
            let doc = Document::parse_with_options(&stripped, ParsingOptions { allow_dtd: false, ..Default::default() })
                .map_err(|e| format!("XML tidak valid: {first}; fallback: {e}"))?;
            let mut env = from_doc(&doc)?;
            // Namespace hilang saat strip; coba temukan dari teks asli.
            if let Some(pos) = cleaned.find("urn:dslforum-org:cwmp-") {
                let tail = &cleaned[pos..];
                let end = tail.find(['"', '\'']).unwrap_or(tail.len());
                env.cwmp_ns = tail[..end].to_string();
            }
            Ok(env)
        }
    }
}

fn from_doc(doc: &Document) -> Result<Envelope, String> {
    let root = doc.root_element();
    if !is(&root, "Envelope") {
        return Err(format!("elemen root bukan Envelope: {}", local(&root)));
    }
    let cwmp_ns = detect_cwmp_ns(doc);
    let id = child(root, "Header")
        .and_then(|h| child(h, "ID"))
        .map(|n| raw_text(n).trim().to_string());
    let body = child(root, "Body").ok_or("Envelope tanpa Body")?;
    let Some(rpc) = body.children().find(|c| c.is_element()) else {
        return Ok(Envelope { id, cwmp_ns, rpc_name: "Empty".into(), message: CpeMessage::Empty });
    };
    let name = local(&rpc).to_string();
    let message = match name.as_str() {
        "Inform" => {
            let mut inf = Inform::default();
            if let Some(d) = child(rpc, "DeviceId").or_else(|| desc(rpc, "DeviceId")) {
                inf.device_id = DeviceIdStruct {
                    manufacturer: child_text(d, "Manufacturer"),
                    oui: child_text(d, "OUI"),
                    product_class: child_text(d, "ProductClass"),
                    serial_number: child_text(d, "SerialNumber"),
                };
            }
            if let Some(ev) = child(rpc, "Event") {
                inf.events = desc_all(ev, "EventStruct")
                    .map(|e| EventStruct {
                        code: child_text(e, "EventCode"),
                        command_key: child_text(e, "CommandKey"),
                    })
                    .filter(|e| !e.code.is_empty())
                    .collect();
            }
            inf.max_envelopes = child_text(rpc, "MaxEnvelopes").parse().unwrap_or(1);
            inf.current_time = child_text(rpc, "CurrentTime");
            inf.retry_count = child_text(rpc, "RetryCount").parse().unwrap_or(0);
            if let Some(pl) = child(rpc, "ParameterList") {
                inf.params = parse_param_values(pl);
            }
            if inf.device_id.serial_number.is_empty() {
                return Err("Inform tanpa DeviceId/SerialNumber".into());
            }
            CpeMessage::Inform(inf)
        }
        "GetParameterValuesResponse" => CpeMessage::GetParameterValuesResponse(parse_param_values(rpc)),
        "GetParameterNamesResponse" => CpeMessage::GetParameterNamesResponse(
            desc_all(rpc, "ParameterInfoStruct")
                .map(|p| ParamInfo {
                    name: child_text(p, "Name"),
                    writable: parse_bool(&child_text(p, "Writable")),
                })
                .filter(|p| !p.name.is_empty())
                .collect(),
        ),
        "SetParameterValuesResponse" => CpeMessage::SetParameterValuesResponse {
            status: child_text(rpc, "Status").parse().unwrap_or(0),
        },
        "RebootResponse" => CpeMessage::RebootResponse,
        "FactoryResetResponse" => CpeMessage::FactoryResetResponse,
        "DownloadResponse" => CpeMessage::DownloadResponse {
            status: child_text(rpc, "Status").parse().unwrap_or(0),
        },
        "TransferComplete" | "AutonomousTransferComplete" => {
            let fs = desc(rpc, "FaultStruct");
            CpeMessage::TransferComplete(TransferComplete {
                command_key: child_text(rpc, "CommandKey"),
                fault_code: fs.map(|f| child_text(f, "FaultCode")).unwrap_or_default(),
                fault_string: fs.map(|f| child_text(f, "FaultString")).unwrap_or_default(),
                start_time: child_text(rpc, "StartTime"),
                complete_time: child_text(rpc, "CompleteTime"),
            })
        }
        "GetRPCMethods" => CpeMessage::GetRPCMethods,
        "Fault" => CpeMessage::Fault(parse_fault(rpc)),
        _ => CpeMessage::Other(name.clone()),
    };
    Ok(Envelope { id, cwmp_ns, rpc_name: name, message })
}

// ------------------------------------------------------------------ builder

pub fn escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&apos;"),
            c => o.push(c),
        }
    }
    o
}

pub fn envelope(id: &str, cwmp_ns: &str, body: &str) -> String {
    format!(
        concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            "\n",
            r#"<soap-env:Envelope xmlns:soap-env="http://schemas.xmlsoap.org/soap/envelope/" "#,
            r#"xmlns:soap-enc="http://schemas.xmlsoap.org/soap/encoding/" "#,
            r#"xmlns:xsd="http://www.w3.org/2001/XMLSchema" "#,
            r#"xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance" xmlns:cwmp="{ns}">"#,
            "\n",
            r#"<soap-env:Header><cwmp:ID soap-env:mustUnderstand="1">{id}</cwmp:ID></soap-env:Header>"#,
            "\n<soap-env:Body>\n{body}\n</soap-env:Body>\n</soap-env:Envelope>"
        ),
        ns = escape(cwmp_ns),
        id = escape(id),
        body = body
    )
}

pub fn inform_response(id: &str, ns: &str) -> String {
    envelope(id, ns, "<cwmp:InformResponse><MaxEnvelopes>1</MaxEnvelopes></cwmp:InformResponse>")
}

pub fn transfer_complete_response(id: &str, ns: &str) -> String {
    envelope(id, ns, "<cwmp:TransferCompleteResponse/>")
}

pub fn autonomous_transfer_complete_response(id: &str, ns: &str) -> String {
    envelope(id, ns, "<cwmp:AutonomousTransferCompleteResponse/>")
}

pub fn get_rpc_methods_response(id: &str, ns: &str) -> String {
    let methods = ["Inform", "GetRPCMethods", "TransferComplete", "AutonomousTransferComplete"];
    let items: String = methods.iter().map(|m| format!("<string>{m}</string>")).collect();
    envelope(
        id,
        ns,
        &format!(
            r#"<cwmp:GetRPCMethodsResponse><MethodList soap-enc:arrayType="xsd:string[{}]">{items}</MethodList></cwmp:GetRPCMethodsResponse>"#,
            methods.len()
        ),
    )
}

pub fn get_parameter_values(id: &str, ns: &str, names: &[String]) -> String {
    let items: String = names.iter().map(|n| format!("<string>{}</string>", escape(n))).collect();
    envelope(
        id,
        ns,
        &format!(
            r#"<cwmp:GetParameterValues><ParameterNames soap-enc:arrayType="xsd:string[{}]">{items}</ParameterNames></cwmp:GetParameterValues>"#,
            names.len()
        ),
    )
}

pub fn set_parameter_values(id: &str, ns: &str, values: &[ParamValue], parameter_key: &str) -> String {
    let items: String = values
        .iter()
        .map(|p| {
            format!(
                r#"<ParameterValueStruct><Name>{}</Name><Value xsi:type="{}">{}</Value></ParameterValueStruct>"#,
                escape(&p.name),
                escape(&normalize_type(&p.value_type)),
                escape(&p.value)
            )
        })
        .collect();
    envelope(
        id,
        ns,
        &format!(
            r#"<cwmp:SetParameterValues><ParameterList soap-enc:arrayType="cwmp:ParameterValueStruct[{}]">{items}</ParameterList><ParameterKey>{}</ParameterKey></cwmp:SetParameterValues>"#,
            values.len(),
            escape(parameter_key)
        ),
    )
}

pub fn get_parameter_names(id: &str, ns: &str, path: &str, next_level: bool) -> String {
    envelope(
        id,
        ns,
        &format!(
            "<cwmp:GetParameterNames><ParameterPath>{}</ParameterPath><NextLevel>{}</NextLevel></cwmp:GetParameterNames>",
            escape(path),
            if next_level { "true" } else { "false" }
        ),
    )
}

pub fn reboot(id: &str, ns: &str, command_key: &str) -> String {
    envelope(id, ns, &format!("<cwmp:Reboot><CommandKey>{}</CommandKey></cwmp:Reboot>", escape(command_key)))
}

pub fn factory_reset(id: &str, ns: &str) -> String {
    envelope(id, ns, "<cwmp:FactoryReset/>")
}

#[allow(clippy::too_many_arguments)]
pub fn download(
    id: &str,
    ns: &str,
    command_key: &str,
    file_type: &str,
    url: &str,
    username: &str,
    password: &str,
    file_size: u64,
    target_filename: &str,
    delay_seconds: u32,
) -> String {
    envelope(
        id,
        ns,
        &format!(
            concat!(
                "<cwmp:Download><CommandKey>{}</CommandKey><FileType>{}</FileType><URL>{}</URL>",
                "<Username>{}</Username><Password>{}</Password><FileSize>{}</FileSize>",
                "<TargetFileName>{}</TargetFileName><DelaySeconds>{}</DelaySeconds>",
                "<SuccessURL></SuccessURL><FailureURL></FailureURL></cwmp:Download>"
            ),
            escape(command_key),
            escape(file_type),
            escape(url),
            escape(username),
            escape(password),
            file_size,
            escape(target_filename),
            delay_seconds
        ),
    )
}

/// Ekstrak nama RPC dari XML yang dibangun ACS (untuk keperluan log).
pub fn rpc_name_of(xml: &str) -> String {
    xml.find("<soap-env:Body>")
        .and_then(|p| {
            let rest = &xml[p + 15..];
            let start = rest.find("<cwmp:")? + 6;
            let rest = &rest[start..];
            let end = rest.find(|c: char| c == '>' || c == '/' || c.is_whitespace())?;
            Some(rest[..end].to_string())
        })
        .unwrap_or_default()
}

// ------------------------------------------------------------------ tests

#[cfg(test)]
mod tests {
    use super::*;

    const ZTE_INFORM: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<SOAP-ENV:Envelope xmlns:SOAP-ENV="http://schemas.xmlsoap.org/soap/envelope/" xmlns:SOAP-ENC="http://schemas.xmlsoap.org/soap/encoding/" xmlns:xsd="http://www.w3.org/2001/XMLSchema" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance" xmlns:cwmp="urn:dslforum-org:cwmp-1-0">
<SOAP-ENV:Header><cwmp:ID SOAP-ENV:mustUnderstand="1">123456</cwmp:ID></SOAP-ENV:Header>
<SOAP-ENV:Body><cwmp:Inform>
<DeviceId><Manufacturer>ZTE</Manufacturer><OUI>D0608C</OUI><ProductClass>F660</ProductClass><SerialNumber>ZTEGC1234567</SerialNumber></DeviceId>
<Event SOAP-ENC:arrayType="cwmp:EventStruct[2]"><EventStruct><EventCode>0 BOOTSTRAP</EventCode><CommandKey></CommandKey></EventStruct><EventStruct><EventCode>1 BOOT</EventCode><CommandKey/></EventStruct></Event>
<MaxEnvelopes>1</MaxEnvelopes><CurrentTime>2026-01-01T00:00:00</CurrentTime><RetryCount>0</RetryCount>
<ParameterList SOAP-ENC:arrayType="cwmp:ParameterValueStruct[3]">
<ParameterValueStruct><Name>InternetGatewayDevice.DeviceInfo.SoftwareVersion</Name><Value xsi:type="xsd:string">V6.0.10</Value></ParameterValueStruct>
<ParameterValueStruct><Name>InternetGatewayDevice.ManagementServer.ConnectionRequestURL</Name><Value xsi:type="xsd:string">http://10.0.0.5:58000/cr</Value></ParameterValueStruct>
<ParameterValueStruct><Name>InternetGatewayDevice.ManagementServer.PeriodicInformInterval</Name><Value xsi:type="xsd:unsignedInt">300</Value></ParameterValueStruct>
</ParameterList></cwmp:Inform></SOAP-ENV:Body></SOAP-ENV:Envelope>"#;

    #[test]
    fn parse_zte_inform() {
        let env = parse(ZTE_INFORM).unwrap();
        assert_eq!(env.id.as_deref(), Some("123456"));
        assert_eq!(env.cwmp_ns, "urn:dslforum-org:cwmp-1-0");
        let CpeMessage::Inform(inf) = env.message else { panic!("bukan Inform") };
        assert_eq!(inf.device_id.serial_number, "ZTEGC1234567");
        assert_eq!(inf.device_id.oui, "D0608C");
        assert!(inf.has_event("0 BOOTSTRAP"));
        assert!(inf.has_event("1 BOOT"));
        assert_eq!(inf.params.len(), 3);
        assert_eq!(inf.params[2].value_type, "xsd:unsignedInt");
        assert_eq!(inf.data_model_root(), "InternetGatewayDevice");
        assert_eq!(inf.param_ending(".ConnectionRequestURL"), Some("http://10.0.0.5:58000/cr"));
    }

    #[test]
    fn parse_undeclared_prefix_and_bom() {
        // Prefix soapenv/cwmp tidak dideklarasikan, ada BOM dan sampah di awal, namespace cwmp-1-2.
        let xml = "\u{feff}\r\n<soapenv:Envelope xmlns:x=\"urn:dslforum-org:cwmp-1-2\"><soapenv:Body><cwmp:Inform><DeviceId><Manufacturer>Huawei</Manufacturer><OUI>00E0FC</OUI><ProductClass>HG8245H</ProductClass><SerialNumber>48575443ABCDEF01</SerialNumber></DeviceId><Event><EventStruct><EventCode>2 PERIODIC</EventCode></EventStruct></Event><ParameterList><ParameterValueStruct><Name>Device.DeviceInfo.SoftwareVersion</Name><Value xsi:type=\"string\">V3R017</Value></ParameterValueStruct></ParameterList></cwmp:Inform></soapenv:Body></soapenv:Envelope>";
        let env = parse(xml).unwrap();
        assert_eq!(env.cwmp_ns, "urn:dslforum-org:cwmp-1-2");
        let CpeMessage::Inform(inf) = env.message else { panic!() };
        assert_eq!(inf.device_id.serial_number, "48575443ABCDEF01");
        assert_eq!(inf.params[0].value_type, "xsd:string");
        assert_eq!(inf.data_model_root(), "Device");
    }

    #[test]
    fn parse_fault_with_spv_details() {
        let xml = r#"<soap:Envelope xmlns:soap="http://schemas.xmlsoap.org/soap/envelope/" xmlns:cwmp="urn:dslforum-org:cwmp-1-0"><soap:Body><soap:Fault><faultcode>Client</faultcode><faultstring>CWMP fault</faultstring><detail><cwmp:Fault><FaultCode>9003</FaultCode><FaultString>Invalid arguments</FaultString><SetParameterValuesFault><ParameterName>X.Y</ParameterName><FaultCode>9007</FaultCode><FaultString>Invalid value</FaultString></SetParameterValuesFault></cwmp:Fault></detail></soap:Fault></soap:Body></soap:Envelope>"#;
        let env = parse(xml).unwrap();
        let CpeMessage::Fault(f) = env.message else { panic!() };
        assert_eq!(f.code, "9003");
        assert_eq!(f.message, "Invalid arguments");
        assert_eq!(f.param_faults[0].code, "9007");
    }

    #[test]
    fn parse_gpv_and_gpn_responses() {
        let gpv = r#"<s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/" xmlns:c="urn:dslforum-org:cwmp-1-1" xmlns:i="http://www.w3.org/2001/XMLSchema-instance"><s:Body><c:GetParameterValuesResponse><ParameterList><ParameterValueStruct><Name>A.SSID</Name><Value i:type="xsd:string"> My &amp; WiFi </Value></ParameterValueStruct><ParameterValueStruct><Name>A.Enable</Name><Value><![CDATA[1]]></Value></ParameterValueStruct></ParameterList></c:GetParameterValuesResponse></s:Body></s:Envelope>"#;
        let env = parse(gpv).unwrap();
        assert_eq!(env.cwmp_ns, "urn:dslforum-org:cwmp-1-1");
        let CpeMessage::GetParameterValuesResponse(v) = env.message else { panic!() };
        assert_eq!(v[0].value, " My & WiFi ");
        assert_eq!(v[1].value, "1");

        let gpn = r#"<Envelope><Body><GetParameterNamesResponse><ParameterList><ParameterInfoStruct><Name>Device.WiFi.</Name><Writable>0</Writable></ParameterInfoStruct><ParameterInfoStruct><Name>Device.WiFi.SSID.1.SSID</Name><Writable>true</Writable></ParameterInfoStruct></ParameterList></GetParameterNamesResponse></Body></Envelope>"#;
        let CpeMessage::GetParameterNamesResponse(n) = parse(gpn).unwrap().message else { panic!() };
        assert_eq!(n.len(), 2);
        assert!(n[1].writable);
    }

    #[test]
    fn empty_body_and_builder_roundtrip() {
        let env = parse(r#"<e:Envelope xmlns:e="http://schemas.xmlsoap.org/soap/envelope/"><e:Body/></e:Envelope>"#).unwrap();
        assert!(matches!(env.message, CpeMessage::Empty));

        let xml = set_parameter_values(
            "7",
            DEFAULT_CWMP_NS,
            &[ParamValue { name: "X.SSID".into(), value: "a<b&c".into(), value_type: "string".into() }],
            "k",
        );
        assert!(xml.contains(r#"xsi:type="xsd:string">a&lt;b&amp;c</Value>"#));
        assert_eq!(rpc_name_of(&xml), "SetParameterValues");
        // XML buatan ACS harus bisa di-parse ulang.
        roxmltree::Document::parse(&xml).unwrap();
        roxmltree::Document::parse(&get_rpc_methods_response("1", DEFAULT_CWMP_NS)).unwrap();
    }

    #[test]
    fn strip_prefixes_works() {
        let s = strip_prefixes(r#"<a:B xmlns:a="u" a:x="1" y='2'><c:D/><!-- k:v --></a:B>"#);
        assert_eq!(s, r#"<B x="1" y='2'><D/><!-- k:v --></B>"#);
    }
}
