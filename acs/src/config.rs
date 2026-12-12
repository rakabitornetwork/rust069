//! Konfigurasi aplikasi dari `.env` / environment variables.

use std::{env, path::PathBuf, str::FromStr};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CwmpAuthMode {
    None,
    Basic,
    Digest,
}

impl FromStr for CwmpAuthMode {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "" | "none" | "off" => Ok(Self::None),
            "basic" => Ok(Self::Basic),
            "digest" => Ok(Self::Digest),
            other => Err(format!("CWMP_AUTH tidak valid: {other} (none|basic|digest)")),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Config {
    pub bind_addr: String,
    pub cwmp_port: u16,
    pub admin_port: u16,
    pub database_url: String,
    pub cwmp_auth: CwmpAuthMode,
    pub cwmp_username: String,
    pub cwmp_password: String,
    pub admin_user: String,
    pub admin_pass: String,
    pub admin_cookie_secure: bool,
    pub cr_username: String,
    pub cr_password: String,
    pub cr_timeout_secs: u64,
    pub files_dir: PathBuf,
    pub acs_public_url: String,
    pub max_upload_mb: usize,
    pub online_threshold_secs: i64,
    pub cwmp_session_timeout_secs: u64,
    pub log_retention_days: i64,
    pub log_max_rows: i64,
    pub auto_refresh_on_bootstrap: bool,
    /// API kompatibel NBI GenieACS (0 = nonaktif). Hanya aktif bila NBI_PASSWORD diisi.
    pub nbi_port: u16,
    pub nbi_bind: String,
    pub nbi_username: String,
    pub nbi_password: String,
}

fn var(key: &str, default: &str) -> String {
    env::var(key).unwrap_or_else(|_| default.to_string())
}

fn parse<T: FromStr>(key: &str, default: T) -> anyhow::Result<T> {
    match env::var(key) {
        Ok(v) if !v.trim().is_empty() => v
            .trim()
            .parse::<T>()
            .map_err(|_| anyhow::anyhow!("nilai {key} tidak valid: {v}")),
        _ => Ok(default),
    }
}

fn parse_bool(key: &str, default: bool) -> bool {
    match env::var(key) {
        Ok(v) => matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"),
        Err(_) => default,
    }
}

impl Config {
    /// Baca `.env` (jika ada) lalu environment variables.
    pub fn from_env() -> anyhow::Result<Self> {
        let _ = dotenvy::dotenv();
        let cwmp_username = var("CWMP_USERNAME", "");
        let mut cwmp_auth: CwmpAuthMode = var("CWMP_AUTH", "basic")
            .parse()
            .map_err(|e: String| anyhow::anyhow!(e))?;
        if cwmp_username.is_empty() {
            cwmp_auth = CwmpAuthMode::None;
        }
        let cwmp_port = parse("CWMP_PORT", 7547u16)?;
        let cfg = Config {
            bind_addr: var("BIND_ADDR", "0.0.0.0"),
            cwmp_port,
            admin_port: parse("ADMIN_PORT", 8080u16)?,
            database_url: var("DATABASE_URL", "sqlite:acs.db?mode=rwc"),
            cwmp_auth,
            cwmp_username,
            cwmp_password: var("CWMP_PASSWORD", ""),
            admin_user: var("ADMIN_USER", "admin"),
            admin_pass: var("ADMIN_PASS", ""),
            admin_cookie_secure: parse_bool("ADMIN_COOKIE_SECURE", false),
            cr_username: var("CR_USERNAME", ""),
            cr_password: var("CR_PASSWORD", ""),
            cr_timeout_secs: parse("CR_TIMEOUT_SECS", 10u64)?,
            files_dir: PathBuf::from(var("FILES_DIR", "./files")),
            acs_public_url: var("ACS_PUBLIC_URL", &format!("http://127.0.0.1:{cwmp_port}"))
                .trim_end_matches('/')
                .to_string(),
            max_upload_mb: parse("MAX_UPLOAD_MB", 512usize)?,
            online_threshold_secs: parse("ONLINE_THRESHOLD_SECS", 600i64)?,
            cwmp_session_timeout_secs: parse("CWMP_SESSION_TIMEOUT_SECS", 120u64)?,
            log_retention_days: parse("LOG_RETENTION_DAYS", 7i64)?,
            log_max_rows: parse("LOG_MAX_ROWS", 50_000i64)?,
            auto_refresh_on_bootstrap: parse_bool("AUTO_REFRESH_ON_BOOTSTRAP", true),
            nbi_port: parse("NBI_PORT", 0u16)?,
            nbi_bind: var("NBI_BIND", "127.0.0.1"),
            nbi_username: var("NBI_USERNAME", "nbi"),
            nbi_password: var("NBI_PASSWORD", ""),
        };
        if cfg.admin_pass.is_empty() {
            anyhow::bail!("ADMIN_PASS wajib diisi (lihat .env.example)");
        }
        Ok(cfg)
    }

    /// Konfigurasi untuk pengujian (database in-memory, tanpa .env).
    pub fn for_test() -> Self {
        Config {
            bind_addr: "127.0.0.1".into(),
            cwmp_port: 7547,
            admin_port: 8080,
            database_url: "sqlite::memory:".into(),
            cwmp_auth: CwmpAuthMode::None,
            cwmp_username: String::new(),
            cwmp_password: String::new(),
            admin_user: "admin".into(),
            admin_pass: "admin".into(),
            admin_cookie_secure: false,
            cr_username: String::new(),
            cr_password: String::new(),
            cr_timeout_secs: 2,
            files_dir: std::env::temp_dir().join("acs-test-files"),
            acs_public_url: "http://127.0.0.1:7547".into(),
            max_upload_mb: 16,
            online_threshold_secs: 600,
            cwmp_session_timeout_secs: 120,
            log_retention_days: 7,
            log_max_rows: 50_000,
            auto_refresh_on_bootstrap: false,
            nbi_port: 0,
            nbi_bind: "127.0.0.1".into(),
            nbi_username: "nbi".into(),
            nbi_password: "nbipass".into(),
        }
    }
}
