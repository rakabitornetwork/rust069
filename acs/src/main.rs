use acs::config::Config;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if matches!(args.first().map(String::as_str), Some("-h" | "--help" | "-V" | "--version")) {
        println!("acs-tr069 {} — TR-069/CWMP ACS", env!("CARGO_PKG_VERSION"));
        println!("Pemakaian: acs-tr069 [--reset-admin-password]");
        println!("Konfigurasi dibaca dari .env di working directory dan environment variables.");
        return Ok(());
    }
    let cfg = Config::from_env()?;
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    match args.first().map(String::as_str) {
        None => acs::run(cfg).await,
        Some("--reset-admin-password") => {
            // Hapus password yang diset dari panel -> login kembali memakai ADMIN_PASS di .env.
            let pool = acs::db::connect(&cfg.database_url).await?;
            let removed = acs::db::delete_setting(&pool, acs::db::ADMIN_PASSWORD_HASH_KEY).await?;
            pool.close().await;
            if removed {
                println!("Password admin dari panel dihapus. Login kini memakai ADMIN_PASS di .env (restart ACS bila sedang berjalan agar sesi lama ikut berakhir).");
            } else {
                println!("Tidak ada password admin tersimpan di database; login sudah memakai ADMIN_PASS di .env.");
            }
            Ok(())
        }
        Some(other) => anyhow::bail!("argumen tidak dikenal: {other} (lihat --help)"),
    }
}
