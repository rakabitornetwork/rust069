//! Connection Request (ACS -> CPE): HTTP GET ke `ConnectionRequestURL` dengan Basic/Digest auth.

use reqwest::{header, StatusCode};

use crate::auth;

#[derive(Debug, Clone, serde::Serialize)]
pub struct ConnReqResult {
    pub ok: bool,
    pub status: Option<u16>,
    pub message: String,
}

pub async fn send(client: &reqwest::Client, url: &str, user: &str, pass: &str) -> ConnReqResult {
    if url.is_empty() {
        return ConnReqResult { ok: false, status: None, message: "ConnectionRequestURL belum diketahui".into() };
    }
    let parsed = match url::Url::parse(url) {
        Ok(u) => u,
        Err(e) => return ConnReqResult { ok: false, status: None, message: format!("URL tidak valid: {e}") },
    };
    if parsed.scheme() != "http" {
        return ConnReqResult {
            ok: false,
            status: None,
            message: format!("skema {} tidak didukung (hanya http)", parsed.scheme()),
        };
    }
    let uri = match parsed.query() {
        Some(q) => format!("{}?{}", parsed.path(), q),
        None => parsed.path().to_string(),
    };

    let first = match client.get(url).send().await {
        Ok(r) => r,
        Err(e) => return ConnReqResult { ok: false, status: None, message: format!("gagal menghubungi CPE: {e}") },
    };
    let resp = if first.status() == StatusCode::UNAUTHORIZED {
        // Ambil challenge; utamakan Digest bila ditawarkan.
        let challenges: Vec<String> = first
            .headers()
            .get_all(header::WWW_AUTHENTICATE)
            .iter()
            .filter_map(|v| v.to_str().ok().map(str::to_string))
            .collect();
        let digest = challenges.iter().find(|c| c.trim_start().to_ascii_lowercase().starts_with("digest"));
        let auth_header = match digest {
            Some(c) => {
                let (_, rest) = auth::split_scheme(c);
                match auth::digest_client_header(rest, user, pass, "GET", &uri) {
                    Some(h) => h,
                    None => auth::basic_header(user, pass),
                }
            }
            None => auth::basic_header(user, pass),
        };
        match client.get(url).header(header::AUTHORIZATION, auth_header).send().await {
            Ok(r) => r,
            Err(e) => {
                return ConnReqResult { ok: false, status: None, message: format!("gagal mengirim auth ke CPE: {e}") }
            }
        }
    } else {
        first
    };
    let status = resp.status();
    let ok = status.is_success();
    ConnReqResult {
        ok,
        status: Some(status.as_u16()),
        message: if ok {
            "Connection Request diterima CPE".into()
        } else if status == StatusCode::UNAUTHORIZED {
            "CPE menolak kredensial Connection Request (401)".into()
        } else {
            format!("CPE membalas HTTP {status}")
        },
    }
}
