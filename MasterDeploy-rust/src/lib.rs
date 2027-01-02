use axum::{
    routing::get,
    Router,
};
use sqlx::SqlitePool;
use tower_http::cors::CorsLayer;
use tower_http::services::ServeDir;

pub mod applications;
pub mod auth;
pub mod build_plan;
pub mod gateway;
mod backups;
#[cfg(debug_assertions)]
pub mod dev;
pub mod db;
pub mod deploy;
pub mod deploy_queue;
pub mod git_watcher;
pub mod models;
pub mod executor;
pub mod plugins;
pub mod servers;
mod server_terminal;
pub mod ssh;
pub mod status_probe;
pub mod system;
mod github;
pub mod utils;

#[derive(Clone)]
pub struct AppState {
    pub db: SqlitePool,
    pub executor: std::sync::Arc<dyn executor::CommandExecutor>,
    pub auth_config: std::sync::Arc<auth::AuthConfig>,
    pub status_probe: std::sync::Arc<status_probe::StatusProbeManager>,
    pub deploy_queue: std::sync::Arc<deploy_queue::DeployQueueManager>,
}

impl AppState {
    pub fn new(db: SqlitePool) -> Self {
        Self {
            db,
            executor: std::sync::Arc::new(executor::RealCommandExecutor::new()),
            auth_config: std::sync::Arc::new(auth::AuthConfig::new()),
            status_probe: std::sync::Arc::new(status_probe::StatusProbeManager::new()),
            deploy_queue: std::sync::Arc::new(deploy_queue::DeployQueueManager::new()),
        }
    }

    pub fn new_with_executor(
        db: SqlitePool,
        executor: std::sync::Arc<dyn executor::CommandExecutor>,
        auth_config: std::sync::Arc<auth::AuthConfig>,
    ) -> Self {
        Self {
            db,
            executor,
            auth_config,
            status_probe: std::sync::Arc::new(status_probe::StatusProbeManager::new()),
            deploy_queue: std::sync::Arc::new(deploy_queue::DeployQueueManager::new()),
        }
    }

    pub fn new_with_probe_manager(
        db: SqlitePool,
        executor: std::sync::Arc<dyn executor::CommandExecutor>,
        auth_config: std::sync::Arc<auth::AuthConfig>,
        status_probe: std::sync::Arc<status_probe::StatusProbeManager>,
    ) -> Self {
        Self {
            db,
            executor,
            auth_config,
            status_probe,
            deploy_queue: std::sync::Arc::new(deploy_queue::DeployQueueManager::new()),
        }
    }

    pub fn new_with_deploy_queue(
        db: SqlitePool,
        executor: std::sync::Arc<dyn executor::CommandExecutor>,
        auth_config: std::sync::Arc<auth::AuthConfig>,
        deploy_queue: std::sync::Arc<deploy_queue::DeployQueueManager>,
    ) -> Self {
        Self {
            db,
            executor,
            auth_config,
            status_probe: std::sync::Arc::new(status_probe::StatusProbeManager::new()),
            deploy_queue,
        }
    }

    pub fn new_with_managers(
        db: SqlitePool,
        executor: std::sync::Arc<dyn executor::CommandExecutor>,
        auth_config: std::sync::Arc<auth::AuthConfig>,
        status_probe: std::sync::Arc<status_probe::StatusProbeManager>,
        deploy_queue: std::sync::Arc<deploy_queue::DeployQueueManager>,
    ) -> Self {
        Self {
            db,
            executor,
            auth_config,
            status_probe,
            deploy_queue,
        }
    }
}

pub async fn perform_docker_login(token: &str) {
    let user = std::env::var("MD_REGISTRY_USER")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "x-access-token".to_string());
    let _ = perform_docker_login_with_program("docker", &user, token).await;
}

pub async fn perform_docker_login_with_program(
    program: &str,
    username: &str,
    token: &str,
) -> Result<(), String> {
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    use tokio::io::AsyncWriteExt;

    let mut cmd = tokio::process::Command::new(program);
    cmd.args(["login", "ghcr.io", "-u", username, "--password-stdin"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());

    let mut child = cmd.spawn().map_err(|e| {
        let msg = format!("Failed to run docker login inside container: {}", e);
        eprintln!("[ERROR] {}", utils::mask_secrets(&msg, &[trimmed]));
        msg
    })?;

    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(trimmed.as_bytes()).await;
        let _ = stdin.write_all(b"\n").await;
        let _ = stdin.flush().await;
        drop(stdin);
    }

    let out = child.wait_with_output().await.map_err(|e| {
        let msg = format!("Docker login wait error: {}", e);
        eprintln!("[ERROR] {}", utils::mask_secrets(&msg, &[trimmed]));
        msg
    })?;

    if out.status.success() {
        println!("[INFO] Docker GHCR login succeeded automatically via stdin.");
        Ok(())
    } else {
        let err = String::from_utf8_lossy(&out.stderr);
        let masked = utils::mask_secrets(err.trim(), &[trimmed]);
        eprintln!("[ERROR] Docker GHCR login failed inside container: {}", masked);
        Err(masked)
    }
}

pub fn create_app(state: AppState) -> Router {
    let cors = CorsLayer::new()
        .allow_methods([
            axum::http::Method::GET,
            axum::http::Method::POST,
            axum::http::Method::PUT,
            axum::http::Method::DELETE,
            axum::http::Method::OPTIONS,
        ])
        .allow_headers([
            axum::http::header::CONTENT_TYPE,
            axum::http::header::AUTHORIZATION,
            axum::http::header::COOKIE,
            axum::http::HeaderName::from_static("x-md-csrf"),
            axum::http::HeaderName::from_static("x-requested-with"),
        ]);

    let router = Router::new();
    #[cfg(debug_assertions)]
    let router = dev::routes(router);

    router
        .route("/_public_gate/:revision", get(gateway::public::gate))
        .route("/_gateway_check", get(gateway::demo::gate))
        .route("/_mfa_ready", get(auth::mfa::ready))
        .route("/", get(auth::serve_frontend))
        .route("/index.html", get(auth::serve_frontend))
        .fallback_service(ServeDir::new("static").append_index_html_on_directories(false))
        // Auth API
        .nest("/api/auth", auth::auth_router())
        // Modulyar API marşrutları
        .nest("/api/servers", servers::servers_router())
        .nest("/api/ssh-keys", servers::ssh_keys_router())
        .nest("/api/applications", applications::applications_router())
        .nest("/api/deploy", deploy::deploy_router())
        .nest("/api/deployments", deploy::deployments_router())
        .route("/api/runtime-logs/:app_id", get(applications::get_runtime_logs))
        .merge(plugins::router())
        .nest("/api/gateway", gateway::router())
        .route("/api/version", get(system::get_version))
        .nest("/api/system", system::router())
        .nest("/api/settings", system::settings_router())
        .nest("/api/activity-logs", system::activity_logs_router())
        .layer(tower_http::set_header::SetResponseHeaderLayer::overriding(
            axum::http::header::CACHE_CONTROL,
            axum::http::HeaderValue::from_static("no-store, no-cache, must-revalidate, max-age=0"),
        ))
        .layer(cors)
        .layer(axum::middleware::from_fn_with_state(state.clone(), auth::require_auth_middleware))
        .with_state(state)
}
