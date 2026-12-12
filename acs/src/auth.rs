//! Utilitas HTTP Basic & Digest (RFC 2617/7616, MD5) — dipakai untuk autentikasi CPE -> ACS
//! dan untuk Connection Request ACS -> CPE.

use std::collections::HashMap;

use base64::{engine::general_purpose::STANDARD as B64, Engine};
use md5::{Digest, Md5};
use rand::RngCore;
use subtle::ConstantTimeEq;

pub fn md5_hex(s: &str) -> String {
    hex::encode(Md5::digest(s.as_bytes()))
}

pub fn random_hex(bytes: usize) -> String {
    let mut b = vec![0u8; bytes];
    rand::thread_rng().fill_bytes(&mut b);
    hex::encode(b)
}

pub fn ct_eq(a: &str, b: &str) -> bool {
    a.len() == b.len() && bool::from(a.as_bytes().ct_eq(b.as_bytes()))
}

/// Parse parameter header `Digest a="b", c=d, ...` (nilai berkutip boleh berisi koma).
/// Kunci dikembalikan dalam huruf kecil.
pub fn parse_auth_params(s: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        while i < b.len() && (b[i] == b',' || b[i].is_ascii_whitespace()) {
            i += 1;
        }
        let ks = i;
        while i < b.len() && b[i] != b'=' && b[i] != b',' {
            i += 1;
        }
        let key = s[ks..i].trim().to_ascii_lowercase();
        if i >= b.len() || b[i] == b',' {
            continue;
        }
        i += 1; // '='
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        let val;
        if i < b.len() && b[i] == b'"' {
            i += 1;
            let mut buf: Vec<u8> = Vec::new();
            while i < b.len() && b[i] != b'"' {
                if b[i] == b'\\' && i + 1 < b.len() {
                    i += 1;
                }
                buf.push(b[i]);
                i += 1;
            }
            i += 1; // '"' penutup
            val = String::from_utf8_lossy(&buf).into_owned();
        } else {
            let vs = i;
            while i < b.len() && b[i] != b',' {
                i += 1;
            }
            val = s[vs..i].trim().to_string();
        }
        if !key.is_empty() {
            map.insert(key, val);
        }
    }
    map
}

/// Pisahkan skema auth (`Basic`/`Digest`) dan sisanya.
pub fn split_scheme(header: &str) -> (String, &str) {
    let header = header.trim();
    match header.find(char::is_whitespace) {
        Some(p) => (header[..p].to_ascii_lowercase(), header[p..].trim()),
        None => (header.to_ascii_lowercase(), ""),
    }
}

/// Hash password dengan Argon2id (salt acak), format PHC string.
pub fn hash_password(password: &str) -> Result<String, String> {
    use argon2::password_hash::{rand_core::OsRng, PasswordHasher, SaltString};
    let salt = SaltString::generate(&mut OsRng);
    argon2::Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|h| h.to_string())
        .map_err(|e| e.to_string())
}

pub fn verify_password(password: &str, phc: &str) -> bool {
    use argon2::password_hash::{PasswordHash, PasswordVerifier};
    match PasswordHash::new(phc) {
        Ok(h) => argon2::Argon2::default().verify_password(password.as_bytes(), &h).is_ok(),
        Err(_) => false,
    }
}

pub fn basic_header(user: &str, pass: &str) -> String {
    format!("Basic {}", B64.encode(format!("{user}:{pass}")))
}

/// Decode `Basic xxx` => (user, pass).
pub fn decode_basic(rest: &str) -> Option<(String, String)> {
    let raw = B64.decode(rest.trim()).ok()?;
    let s = String::from_utf8(raw).ok()?;
    let (u, p) = s.split_once(':')?;
    Some((u.to_string(), p.to_string()))
}

/// Hitung nilai `response` Digest.
#[allow(clippy::too_many_arguments)]
pub fn digest_response(
    user: &str,
    realm: &str,
    pass: &str,
    method: &str,
    uri: &str,
    nonce: &str,
    qop: Option<&str>,
    nc: &str,
    cnonce: &str,
) -> String {
    let ha1 = md5_hex(&format!("{user}:{realm}:{pass}"));
    let ha2 = md5_hex(&format!("{method}:{uri}"));
    match qop {
        Some(q) if !q.is_empty() => md5_hex(&format!("{ha1}:{nonce}:{nc}:{cnonce}:{q}:{ha2}")),
        _ => md5_hex(&format!("{ha1}:{nonce}:{ha2}")),
    }
}

/// Bangun header `Authorization: Digest ...` sebagai klien, dari challenge `WWW-Authenticate`.
pub fn digest_client_header(challenge: &str, user: &str, pass: &str, method: &str, uri: &str) -> Option<String> {
    let p = parse_auth_params(challenge);
    let realm = p.get("realm").cloned().unwrap_or_default();
    let nonce = p.get("nonce")?.clone();
    let qop = p.get("qop").and_then(|q| {
        q.split(',').map(str::trim).find(|x| x.eq_ignore_ascii_case("auth")).map(|_| "auth")
    });
    let cnonce = random_hex(8);
    let nc = "00000001";
    let resp = digest_response(user, &realm, pass, method, uri, &nonce, qop, nc, &cnonce);
    let mut h = format!(
        r#"Digest username="{user}", realm="{realm}", nonce="{nonce}", uri="{uri}", response="{resp}", algorithm=MD5"#
    );
    if let Some(q) = qop {
        h.push_str(&format!(r#", qop={q}, nc={nc}, cnonce="{cnonce}""#));
    }
    if let Some(o) = p.get("opaque") {
        h.push_str(&format!(r#", opaque="{o}""#));
    }
    Some(h)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc2617_example() {
        // Contoh dari RFC 2617 bagian 3.5
        let r = digest_response(
            "Mufasa",
            "testrealm@host.com",
            "Circle Of Life",
            "GET",
            "/dir/index.html",
            "dcd98b7102dd2f0e8b11d0f600bfb0c093",
            Some("auth"),
            "00000001",
            "0a4f113b",
        );
        assert_eq!(r, "6629fae49393a05397450978507c4ef1");
    }

    #[test]
    fn argon2_roundtrip() {
        let h = hash_password("rahasia-baru").unwrap();
        assert!(h.starts_with("$argon2id$"));
        assert!(verify_password("rahasia-baru", &h));
        assert!(!verify_password("salah", &h));
        assert!(!verify_password("x", "bukan-hash"));
    }

    #[test]
    fn parse_params() {
        let p = parse_auth_params(r#"realm="a, b", nonce="xyz", qop="auth,auth-int", stale=FALSE"#);
        assert_eq!(p["realm"], "a, b");
        assert_eq!(p["qop"], "auth,auth-int");
        assert_eq!(p["stale"], "FALSE");
        let (scheme, rest) = split_scheme("Digest username=\"u\"");
        assert_eq!(scheme, "digest");
        assert_eq!(parse_auth_params(rest)["username"], "u");
    }
}
