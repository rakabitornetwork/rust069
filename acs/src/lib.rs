//! ACS (Auto Configuration Server) TR-069 / CWMP.

pub mod auth;
pub mod config;
pub mod conn_req;
pub mod cwmp;
pub mod db;
pub mod models;
pub mod provision;
pub mod soap;
pub mod state;
pub mod nbi;
pub mod optical;
pub mod web;

use std::{net::SocketAddr, time::Duration};

use crate::{config::Config, state::AppState};

/// Inisialisasi database + state aplikasi.
pub async fn build_state(cfg: Config) -> anyhow::Result<AppState> {
    let pool = db::connect(&cfg.database_url).await?;
    tokio::fs::create_dir_all(&cfg.files_dir).await?;
    Ok(AppState::new(cfg, pool))
}

/// Router CWMP (port 7547).
pub fn cwmp_app(st: AppState) -> axum::Router {
    cwmp::router(st)
}

/// Router admin dashboard + REST API (port 8080).
pub fn admin_app(st: AppState) -> axum::Router {
    web::router(st)
}

/// Tugas latar: pembersihan sesi kedaluwarsa dan log lama.
pub fn spawn_maintenance(st: AppState) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(60));
        let mut n: u64 = 0;
        loop {
            tick.tick().await;
            st.sweep();
            if n % 30 == 0 {
                match db::cleanup_logs(&st.db, st.cfg.log_retention_days, st.cfg.log_max_rows).await {
                    Ok(c) if c > 0 => tracing::info!("cleanup: {c} baris cwmp_logs dihapus"),
                    Ok(_) => {}
                    Err(e) => tracing::warn!("cleanup log gagal: {e}"),
                }
                let _ = sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)").execute(&st.db).await;
            }
            n += 1;
        }
    });
}

/// Jalankan kedua server sampai menerima sinyal berhenti.
pub async fn run(cfg: Config) -> anyhow::Result<()> {
    let st = build_state(cfg).await?;
    let cfg = &st.cfg;
    if cfg.cwmp_auth == config::CwmpAuthMode::None {
        tracing::warn!("Autentikasi CPE nonaktif (CWMP_AUTH=none / CWMP_USERNAME kosong)");
    }
    let cwmp_addr: SocketAddr = format!("{}:{}", cfg.bind_addr, cfg.cwmp_port).parse()?;
    let admin_addr: SocketAddr = format!("{}:{}", cfg.bind_addr, cfg.admin_port).parse()?;
    let cwmp_listener = tokio::net::TcpListener::bind(cwmp_addr).await?;
    let admin_listener = tokio::net::TcpListener::bind(admin_addr).await?;
    tracing::info!("CWMP (CPE) mendengarkan di http://{cwmp_addr}  (POST /, /acs; GET /files/{{nama}})");
    tracing::info!("Dashboard admin di http://{admin_addr}");

    spawn_maintenance(st.clone());

    // API NBI (kompatibel GenieACS) untuk aplikasi lain; hanya bila port & password diisi.
    if cfg.nbi_port != 0 && !cfg.nbi_password.is_empty() {
        let nbi_addr: SocketAddr = format!("{}:{}", cfg.nbi_bind, cfg.nbi_port).parse()?;
        let nbi_listener = tokio::net::TcpListener::bind(nbi_addr).await?;
        tracing::info!("NBI (kompatibel GenieACS) di http://{nbi_addr} (Basic auth, user {})", cfg.nbi_username);
        let app = nbi::router(st.clone());
        tokio::spawn(async move {
            if let Err(e) = axum::serve(nbi_listener, app).with_graceful_shutdown(shutdown_signal()).await {
                tracing::error!("NBI berhenti: {e}");
            }
        });
    } else if cfg.nbi_port != 0 {
        tracing::warn!("NBI_PORT diisi tetapi NBI_PASSWORD kosong; NBI tidak dijalankan");
    }

    let cwmp = axum::serve(
        cwmp_listener,
        cwmp_app(st.clone()).into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal());
    let admin = axum::serve(
        admin_listener,
        admin_app(st.clone()).into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal());
    tokio::try_join!(async { cwmp.await }, async { admin.await })?;
    st.db.close().await;
    tracing::info!("ACS berhenti");
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        if let Ok(mut s) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            s.recv().await;
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! { _ = ctrl_c => {}, _ = term => {} }
}
