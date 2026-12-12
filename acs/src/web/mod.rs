//! Web admin dashboard & REST API (port 8080).
//!
//! Halaman di-render server-side dengan minijinja (template di-embed via `include_str!`),
//! interaktivitas memakai Alpine.js yang memanggil REST API `/api/*`.

mod api;

use std::{net::SocketAddr, time::Instant};

use axum::{
    extract::{ConnectInfo, DefaultBodyLimit, Form, Path, Request, State},
    http::{header, HeaderMap, HeaderValue, Method, StatusCode},
    middleware::{self, Next},
    response::{Html, IntoResponse, Redirect, Response},
    routing::{get, post},
    Json, Router,
};
use axum_extra::extract::cookie::CookieJar;
use minijinja::{context, Environment};
use serde::Deserialize;

use crate::{
    auth,
    state::{AppState, ADMIN_SESSION_TTL},
};

pub const ADMIN_COOKIE: &str = "acs_admin";
pub const CSRF_HEADER: &str = "x-acs-csrf";

pub fn templates() -> Environment<'static> {
    let mut env = Environment::new();
    let t: &[(&str, &str)] = &[
        ("base.html", include_str!("../../templates/base.html")),
        ("login.html", include_str!("../../templates/login.html")),
        ("dashboard.html", include_str!("../../templates/dashboard.html")),
        ("devices.html", include_str!("../../templates/devices.html")),
        ("device.html", include_str!("../../templates/device.html")),
        ("presets.html", include_str!("../../templates/presets.html")),
        ("files.html", include_str!("../../templates/files.html")),
        ("account.html", include_str!("../../templates/account.html")),
    ];
    for (name, src) in t {
        env.add_template(name, src).expect("template valid");
    }
    env
}

pub fn router(st: AppState) -> Router {
    let max_upload = st.cfg.max_upload_mb * 1024 * 1024;
    let protected = Router::new()
        .route("/", get(page_dashboard))
        .route("/devices", get(page_devices))
        .route("/devices/{id}", get(page_device))
        .route("/presets", get(page_presets))
        .route("/files", get(page_files))
        .route("/account", get(page_account))
        .route("/api/account", get(account_info))
        .route("/api/account/password", post(change_password))
        .route("/logout", post(logout))
        .merge(api::routes(max_upload))
        .route_layer(middleware::from_fn_with_state(st.clone(), require_admin));

    Router::new()
        .route("/login", get(page_login).post(login))
        .route("/healthz", get(|| async { "ok" }))
        .merge(protected)
        .layer(DefaultBodyLimit::max(2 * 1024 * 1024))
        .layer(middleware::from_fn(security_headers))
        .with_state(st)
}

// ---------------------------------------------------------------- middleware

fn is_authenticated(st: &AppState, jar: &CookieJar) -> bool {
    let Some(token) = jar.get(ADMIN_COOKIE).map(|c| c.value().to_string()) else {
        return false;
    };
    let sessions = st.admin_sessions.lock().unwrap();
    sessions.get(&token).map(|exp| *exp > Instant::now()).unwrap_or(false)
}

async fn require_admin(State(st): State<AppState>, jar: CookieJar, req: Request, next: Next) -> Response {
    let is_api = req.uri().path().starts_with("/api/");
    if !is_authenticated(&st, &jar) {
        return if is_api {
            (StatusCode::UNAUTHORIZED, Json(serde_json::json!({ "error": "belum login" }))).into_response()
        } else {
            Redirect::to("/login").into_response()
        };
    }
    // Proteksi CSRF: request API yang mengubah data wajib membawa header kustom
    // (tidak bisa dikirim lintas-origin tanpa preflight CORS) + cookie SameSite=Strict.
    if is_api && req.method() != Method::GET && !req.headers().contains_key(CSRF_HEADER) {
        return (StatusCode::FORBIDDEN, Json(serde_json::json!({ "error": "header CSRF tidak ada" }))).into_response();
    }
    next.run(req).await
}

async fn security_headers(req: Request, next: Next) -> Response {
    let mut resp = next.run(req).await;
    let h = resp.headers_mut();
    h.insert("x-frame-options", HeaderValue::from_static("DENY"));
    h.insert("x-content-type-options", HeaderValue::from_static("nosniff"));
    h.insert("referrer-policy", HeaderValue::from_static("same-origin"));
    resp
}

// ---------------------------------------------------------------- halaman

fn render(st: &AppState, name: &str, ctx: minijinja::Value) -> Response {
    match st.templates.get_template(name).and_then(|t| t.render(ctx)) {
        Ok(html) => Html(html).into_response(),
        Err(e) => {
            tracing::error!("render {name}: {e:#}");
            (StatusCode::INTERNAL_SERVER_ERROR, "template error").into_response()
        }
    }
}

async fn page_dashboard(State(st): State<AppState>) -> Response {
    render(&st, "dashboard.html", context! { active => "dashboard", user => st.cfg.admin_user })
}

async fn page_devices(State(st): State<AppState>) -> Response {
    render(&st, "devices.html", context! { active => "devices", user => st.cfg.admin_user })
}

async fn page_device(State(st): State<AppState>, Path(id): Path<i64>) -> Response {
    match crate::db::device_by_id(&st.db, id).await {
        Ok(Some(d)) => render(
            &st,
            "device.html",
            context! { active => "devices", user => st.cfg.admin_user, device_id => id, serial => d.serial_number },
        ),
        _ => (StatusCode::NOT_FOUND, Html("<h1>Perangkat tidak ditemukan</h1><a href=\"/devices\">Kembali</a>")).into_response(),
    }
}

async fn page_presets(State(st): State<AppState>) -> Response {
    render(&st, "presets.html", context! { active => "presets", user => st.cfg.admin_user })
}

async fn page_files(State(st): State<AppState>) -> Response {
    render(
        &st,
        "files.html",
        context! { active => "files", user => st.cfg.admin_user, public_url => st.cfg.acs_public_url },
    )
}

// ---------------------------------------------------------------- password admin

/// Password admin: hash Argon2 di tabel `settings` (jika pernah diganti dari panel),
/// jika belum ada memakai `ADMIN_PASS` dari .env.
pub async fn check_admin_password(st: &AppState, password: &str) -> bool {
    match crate::db::get_setting(&st.db, crate::db::ADMIN_PASSWORD_HASH_KEY).await {
        Ok(Some((hash, _))) => {
            let pw = password.to_string();
            tokio::task::spawn_blocking(move || auth::verify_password(&pw, &hash))
                .await
                .unwrap_or(false)
        }
        Ok(None) => auth::ct_eq(password, &st.cfg.admin_pass),
        Err(e) => {
            tracing::error!("gagal membaca hash password admin: {e}");
            false
        }
    }
}

async fn page_account(State(st): State<AppState>) -> Response {
    render(&st, "account.html", context! { active => "account", user => st.cfg.admin_user })
}

async fn account_info(State(st): State<AppState>) -> Response {
    let stored = crate::db::get_setting(&st.db, crate::db::ADMIN_PASSWORD_HASH_KEY).await.ok().flatten();
    Json(serde_json::json!({
        "username": st.cfg.admin_user,
        "password_source": if stored.is_some() { "database" } else { "env" },
        "password_updated_at": stored.map(|s| s.1),
    }))
    .into_response()
}

#[derive(Deserialize)]
struct ChangePassword {
    current_password: String,
    new_password: String,
    confirm_password: String,
}

fn json_err(code: StatusCode, msg: &str) -> Response {
    (code, Json(serde_json::json!({ "error": msg }))).into_response()
}

async fn change_password(State(st): State<AppState>, jar: CookieJar, Json(r): Json<ChangePassword>) -> Response {
    if !check_admin_password(&st, &r.current_password).await {
        tracing::warn!("ganti password admin ditolak: password lama salah");
        return json_err(StatusCode::BAD_REQUEST, "Password saat ini salah");
    }
    if r.new_password != r.confirm_password {
        return json_err(StatusCode::BAD_REQUEST, "Konfirmasi password baru tidak sama");
    }
    let n = r.new_password.chars().count();
    if !(10..=128).contains(&n) {
        return json_err(StatusCode::BAD_REQUEST, "Password baru harus 10-128 karakter");
    }
    if r.new_password == r.current_password {
        return json_err(StatusCode::BAD_REQUEST, "Password baru harus berbeda dari password saat ini");
    }
    let pw = r.new_password.clone();
    let hash = match tokio::task::spawn_blocking(move || auth::hash_password(&pw)).await {
        Ok(Ok(h)) => h,
        _ => return json_err(StatusCode::INTERNAL_SERVER_ERROR, "Gagal membuat hash password"),
    };
    if let Err(e) = crate::db::set_setting(&st.db, crate::db::ADMIN_PASSWORD_HASH_KEY, &hash).await {
        tracing::error!("gagal menyimpan password admin: {e}");
        return json_err(StatusCode::INTERNAL_SERVER_ERROR, "Gagal menyimpan password");
    }
    // Logout semua sesi lain, sesi yang sedang dipakai tetap aktif.
    let current = jar.get(ADMIN_COOKIE).map(|c| c.value().to_string()).unwrap_or_default();
    let ended = {
        let mut s = st.admin_sessions.lock().unwrap();
        let before = s.len();
        s.retain(|token, _| *token == current);
        before - s.len()
    };
    tracing::info!("password admin diganti dari panel ({ended} sesi lain dikeluarkan)");
    Json(serde_json::json!({ "ok": true, "other_sessions_ended": ended })).into_response()
}

// ---------------------------------------------------------------- login

#[derive(Deserialize)]
struct LoginForm {
    username: String,
    password: String,
}

async fn page_login(State(st): State<AppState>, jar: CookieJar) -> Response {
    if is_authenticated(&st, &jar) {
        return Redirect::to("/").into_response();
    }
    render(&st, "login.html", context! { error => "" })
}

const MAX_LOGIN_FAILURES: u32 = 5;

/// IP klien untuk pembatas login & log. Header proxy hanya dipercaya bila koneksi datang
/// dari localhost (reverse proxy di server yang sama, mis. Apache/Nginx): urutan
/// `CF-Connecting-IP` (Cloudflare) → `X-Real-IP` → entri TERAKHIR `X-Forwarded-For`
/// (ditambahkan oleh proxy kita sendiri, jadi tidak bisa dipalsukan klien).
/// Koneksi langsung dari luar selalu memakai IP socket.
pub fn client_ip(peer: SocketAddr, headers: &HeaderMap) -> std::net::IpAddr {
    let peer_ip = peer.ip();
    if !peer_ip.is_loopback() {
        return peer_ip;
    }
    let parse = |v: &str| v.trim().parse::<std::net::IpAddr>().ok();
    let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
    header("cf-connecting-ip")
        .and_then(parse)
        .or_else(|| header("x-real-ip").and_then(parse))
        .or_else(|| header("x-forwarded-for").and_then(|v| v.rsplit(',').next()).and_then(parse))
        .unwrap_or(peer_ip)
}

async fn login(
    State(st): State<AppState>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    jar: CookieJar,
    Form(f): Form<LoginForm>,
) -> Response {
    let ip = client_ip(addr, &headers).to_string();
    let blocked = st
        .login_limiter
        .lock()
        .unwrap()
        .failures
        .get(&ip)
        .map(|(n, t)| *n >= MAX_LOGIN_FAILURES && t.elapsed().as_secs() < 900)
        .unwrap_or(false);
    if blocked {
        let mut r = render(&st, "login.html", context! { error => "Terlalu banyak percobaan gagal. Coba lagi 15 menit lagi." });
        *r.status_mut() = StatusCode::TOO_MANY_REQUESTS;
        return r;
    }
    let ok = auth::ct_eq(&f.username, &st.cfg.admin_user) & check_admin_password(&st, &f.password).await;
    if !ok {
        {
            let mut l = st.login_limiter.lock().unwrap();
            let e = l.failures.entry(ip.clone()).or_insert((0, Instant::now()));
            e.0 += 1;
            e.1 = Instant::now();
        }
        tracing::warn!("login admin gagal dari {ip}");
        let mut r = render(&st, "login.html", context! { error => "Username atau password salah" });
        *r.status_mut() = StatusCode::UNAUTHORIZED;
        return r;
    }
    st.login_limiter.lock().unwrap().failures.remove(&ip);
    let token = auth::random_hex(32);
    st.admin_sessions
        .lock()
        .unwrap()
        .insert(token.clone(), Instant::now() + ADMIN_SESSION_TTL);
    let cookie = format!(
        "{ADMIN_COOKIE}={token}; Path=/; HttpOnly; SameSite=Strict; Max-Age={}{}",
        ADMIN_SESSION_TTL.as_secs(),
        if st.cfg.admin_cookie_secure { "; Secure" } else { "" }
    );
    tracing::info!("admin login dari {ip}");
    let _ = jar;
    let mut resp = Redirect::to("/").into_response();
    if let Ok(v) = HeaderValue::from_str(&cookie) {
        resp.headers_mut().insert(header::SET_COOKIE, v);
    }
    resp
}

async fn logout(State(st): State<AppState>, jar: CookieJar) -> Response {
    if let Some(c) = jar.get(ADMIN_COOKIE) {
        st.admin_sessions.lock().unwrap().remove(c.value());
    }
    let mut resp = Redirect::to("/login").into_response();
    let h = resp.headers_mut();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(
        header::SET_COOKIE,
        HeaderValue::from_static("acs_admin=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0"),
    );
    resp
}

#[cfg(test)]
mod tests {
    use super::client_ip;
    use axum::http::HeaderMap;

    fn h(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut m = HeaderMap::new();
        for (k, v) in pairs {
            m.insert(*k, v.parse().unwrap());
        }
        m
    }

    #[test]
    fn client_ip_behind_local_proxy() {
        let local = "127.0.0.1:5000".parse().unwrap();
        let ext = "203.0.113.9:5000".parse().unwrap();
        // Koneksi langsung dari luar: header diabaikan (tidak bisa dipalsukan).
        assert_eq!(client_ip(ext, &h(&[("x-forwarded-for", "1.1.1.1")])).to_string(), "203.0.113.9");
        // Lewat Cloudflare → Apache → ACS.
        let cf = h(&[("cf-connecting-ip", "198.51.100.7"), ("x-forwarded-for", "6.6.6.6, 172.68.1.1")]);
        assert_eq!(client_ip(local, &cf).to_string(), "198.51.100.7");
        // Tanpa Cloudflare: hanya entri terakhir X-Forwarded-For (yang ditambahkan proxy kita).
        assert_eq!(client_ip(local, &h(&[("x-forwarded-for", "6.6.6.6, 198.51.100.8")])).to_string(), "198.51.100.8");
        assert_eq!(client_ip(local, &h(&[("x-forwarded-for", "6.6.6.6, sampah")])).to_string(), "127.0.0.1");
        assert_eq!(client_ip(local, &h(&[("x-real-ip", "2001:db8::1")])).to_string(), "2001:db8::1");
        assert_eq!(client_ip(local, &HeaderMap::new()).to_string(), "127.0.0.1");
    }
}
