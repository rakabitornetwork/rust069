//! State aplikasi bersama (pool DB, konfigurasi, sesi CWMP & admin di memori).

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use sqlx::SqlitePool;

use crate::config::Config;

#[derive(Debug, Clone)]
pub struct CwmpSession {
    pub device_id: i64,
    pub serial: String,
    pub cwmp_ns: String,
    pub ip: String,
    /// Task yang sedang menunggu balasan CPE.
    pub current_task: Option<i64>,
    pub last_seen: Instant,
    pub rpc_count: u32,
}

#[derive(Default)]
pub struct CwmpSessions {
    pub by_id: HashMap<String, CwmpSession>,
    /// Fallback untuk CPE yang tidak mengirim balik cookie: IP -> session id.
    pub by_ip: HashMap<String, String>,
}

#[derive(Default)]
pub struct LoginLimiter {
    pub failures: HashMap<String, (u32, Instant)>,
}

pub struct Inner {
    pub cfg: Config,
    pub db: SqlitePool,
    pub http: reqwest::Client,
    pub cwmp: Mutex<CwmpSessions>,
    /// Nonce Digest yang diterbitkan ACS -> waktu terbit.
    pub nonces: Mutex<HashMap<String, Instant>>,
    /// Token sesi admin -> waktu kedaluwarsa.
    pub admin_sessions: Mutex<HashMap<String, Instant>>,
    pub login_limiter: Mutex<LoginLimiter>,
    pub templates: minijinja::Environment<'static>,
}

#[derive(Clone)]
pub struct AppState(pub Arc<Inner>);

impl std::ops::Deref for AppState {
    type Target = Inner;
    fn deref(&self) -> &Inner {
        &self.0
    }
}

pub const ADMIN_SESSION_TTL: Duration = Duration::from_secs(12 * 3600);
pub const NONCE_TTL: Duration = Duration::from_secs(600);

impl AppState {
    pub fn new(cfg: Config, db: SqlitePool) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(cfg.cr_timeout_secs))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("membangun HTTP client");
        AppState(Arc::new(Inner {
            cfg,
            db,
            http,
            cwmp: Mutex::new(CwmpSessions::default()),
            nonces: Mutex::new(HashMap::new()),
            admin_sessions: Mutex::new(HashMap::new()),
            login_limiter: Mutex::new(LoginLimiter::default()),
            templates: crate::web::templates(),
        }))
    }

    /// Bersihkan sesi/nonce yang kedaluwarsa (dipanggil berkala).
    pub fn sweep(&self) {
        let timeout = Duration::from_secs(self.cfg.cwmp_session_timeout_secs);
        {
            let mut s = self.cwmp.lock().unwrap();
            s.by_id.retain(|_, v| v.last_seen.elapsed() < timeout);
            let CwmpSessions { by_id, by_ip } = &mut *s;
            by_ip.retain(|_, sid| by_id.contains_key(sid));
        }
        self.nonces.lock().unwrap().retain(|_, t| t.elapsed() < NONCE_TTL);
        let now = Instant::now();
        self.admin_sessions.lock().unwrap().retain(|_, exp| *exp > now);
        self.login_limiter
            .lock()
            .unwrap()
            .failures
            .retain(|_, (_, t)| t.elapsed() < Duration::from_secs(900));
    }
}
