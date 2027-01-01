mod startup;
use masterdeploy_rust::*;
use std::net::SocketAddr;

#[tokio::main]
async fn main() {
    let port: u16 = std::env::var("PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(3000);
    #[cfg(debug_assertions)]
    let host = if dev::enabled() { [127, 0, 0, 1] } else { [0, 0, 0, 0] };
    #[cfg(not(debug_assertions))]
    let host = [0, 0, 0, 0];
    let addr = SocketAddr::from((host, port));
    let pool = if std::env::var_os("MD_REQUIRE_CONFIGURED").is_some() {
        startup::configured_pool(addr).await
    } else {
        db::init_db().await.expect("Failed to initialize database")
    };
    auth::init_auth_tables(&pool).await.expect("Failed to initialize auth tables");

    let state = AppState::new(pool.clone());
    let _ = auth::ensure_bootstrap_token(&pool, &state.auth_config).await;

    // Start-up zamanı verilənlər bazasının təhlükəsiz SQLite WAL ehtiyat nüsxəsi (backup) çıxarılır
    let backup_dest = if std::path::Path::new("/.dockerenv").exists() || (cfg!(target_family = "unix") && std::path::Path::new("/app/data").exists()) {
        "/app/data/masterdeploy.db.backup".to_string()
    } else {
        std::env::var("DATABASE_URL")
            .unwrap_or_else(|_| "masterdeploy.db".to_string())
            + ".backup"
    };
    if let Err(e) = db::backup_database(&pool, &backup_dest).await {
        eprintln!("[STARTUP WARNING] Başlanğıcda verilənlər bazası backup edilə bilmədi: {}", e);
    }

    // Start-up zamanı köhnə MasterDeploy yenilənmə köməkçi konteynerlərini səssizcə təmizləyirik
    let _ = std::process::Command::new("docker")
        .args(["rm", "-f", "masterdeploy-updater"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();

    // Start-up zamanı yarımçıq qalmış (ilişmiş) queued/building/deploying statuslarını bərpa edirik
    let _ = deploy::recover_deployments_on_startup(&pool).await;
    tokio::spawn(deploy::gateway_cleanup_loop(pool.clone(), state.executor.clone()));

    // Start-up zamanı GitHub tokeni mövcuddursa, konteyner daxilində GHCR login edirik
    if let Ok(Some((github_token,))) = sqlx::query_as::<_, (String,)>("SELECT value FROM settings WHERE key = 'github_token'")
        .fetch_optional(&pool)
        .await 
    {
        perform_docker_login(&github_token).await;
    }

    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);

    // Dövri auth rate-limit və vaxtı bitmiş sessiya təmizliyini başladırıq (5 dəqiqə intervalla)
    tokio::spawn(auth::start_auth_cleanup_loop(
        pool.clone(),
        state.auth_config.clone(),
        std::time::Duration::from_secs(300),
        shutdown_rx.clone(),
    ));
    // Git repositoriyalarını yeniliklər üçün yoxlayan arxa plan loopunu başladırıq
    tokio::spawn(git_watcher::git_polling_loop(pool.clone(), state.executor.clone(), state.deploy_queue.clone()));

    gateway::restore(&pool).await;
    tokio::spawn(plugins::wireguard::restore_network());
    let app = create_app(state);

    println!("🛸 DeployMaster server running at http://{}", addr);
    
    let listener = tokio::net::TcpListener::bind(addr).await.unwrap();
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        let _ = tokio::signal::ctrl_c().await;
        let _ = shutdown_tx.send(true);
    })
    .await
    .unwrap();
}
