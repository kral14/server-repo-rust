use std::sync::Arc;

use axum::extract::{Path as AxumPath, State};
use axum::Json;
use sqlx::SqlitePool;

use masterdeploy_rust::db::init_db_at;
use masterdeploy_rust::deploy::{
    build_http_readiness_cmd, parse_git_host, parse_registry_host,
    trigger_deployment_impl,
};
use masterdeploy_rust::executor::{CommandExecutor, RealCommandExecutor};
use masterdeploy_rust::models::{Application, PatchField, Server, UpdateApplicationInput};
use masterdeploy_rust::AppState;

async fn setup_test_db() -> SqlitePool {
    let dir = std::env::temp_dir().join(format!("md_r3_{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    init_db_at(&dir.join("test.db")).await.expect("init_db_at")
}

#[test]
fn r3_registry_and_git_host_isolation_exact_match() {
    assert_eq!(parse_registry_host("ghcr.io/org/app:v1"), "ghcr.io");
    assert_eq!(parse_registry_host("GHCR.IO/org/app:v1"), "ghcr.io");
    assert_ne!(parse_registry_host("ghcr.io.evil.example/org/app:v1"), "ghcr.io");
    assert_ne!(parse_registry_host("127.0.0.1:5000/app:v1"), "ghcr.io");
    assert_eq!(parse_registry_host("nginx:alpine"), "docker.io");

    assert_eq!(parse_git_host("https://github.com/org/repo.git"), Some("github.com"));
    assert_ne!(parse_git_host("https://github.com.evil.example/org/repo.git"), Some("github.com"));
    assert_ne!(parse_git_host("https://evil.example/github.com/repo.git"), Some("github.com"));
}

#[test]
fn r3_http_readiness_waits_through_docker_starting_state() {
    let cmd = build_http_readiness_cmd(8082, "/api/health", "200", "demo-cand");
    assert!(cmd.contains("starting"), "must wait during Docker HEALTHCHECK starting state");
    assert!(cmd.contains("===DOCKER_STARTING_TIMEOUT==="), "must fail cleanly if stuck in starting");
    assert!(cmd.contains("===DOCKER_UNHEALTHY==="), "must fail on unhealthy");
    assert!(cmd.contains("'http://127.0.0.1:8082/api/health'"), "URL must stay single quoted");
}

#[tokio::test]
async fn r3_put_preserves_omitted_fields_and_clears_explicit_null_and_rejects_required_null() {
    let db = setup_test_db().await;
    sqlx::query(
        "INSERT OR REPLACE INTO servers (id, name, ip, ssh_user, ssh_key, host_key_status) VALUES ('local-server-id', 'Local', 'local', 'root', '', 'local')"
    ).execute(&db).await.unwrap();
    sqlx::query(
        "INSERT INTO applications (id, name, repo_url, branch, port, server_id, status, deploy_type) VALUES ('edge-r3', 'edge-r3', 'https://github.com/example/r3.git', 'main', 8082, 'local-server-id', 'running', 'git')"
    ).execute(&db).await.unwrap();

    let state = AppState {
        db: db.clone(),
        executor: Arc::new(RealCommandExecutor::new()),
        auth_config: Arc::new(masterdeploy_rust::auth::AuthConfig::new()),
        status_probe: Arc::new(masterdeploy_rust::status_probe::StatusProbeManager::new()),
        deploy_queue: Arc::new(masterdeploy_rust::deploy_queue::DeployQueueManager::new()),
    };

    // Step 1: set 5 optional fields
    let set_in: UpdateApplicationInput = serde_json::from_str(
        r#"{"container_port":8080,"health_path":"/api/health","command":"demo","build_command":"npm run build","memory_limit":"256m"}"#
    ).unwrap();
    let _ = masterdeploy_rust::applications::update_application(State(state.clone()), AxumPath("edge-r3".into()), Json(set_in)).await.unwrap();

    // Step 2: partial update omitting those 5 fields
    let part_in: UpdateApplicationInput = serde_json::from_str(r#"{"branch":"release"}"#).unwrap();
    let _ = masterdeploy_rust::applications::update_application(State(state.clone()), AxumPath("edge-r3".into()), Json(part_in)).await.unwrap();
    let g2: Application = masterdeploy_rust::applications::fetch_application_by_id(&db, "edge-r3").await.unwrap().unwrap();
    assert_eq!(g2.branch, "release");
    assert_eq!(g2.container_port, Some(8080));
    assert_eq!(g2.health_path.as_deref(), Some("/api/health"));
    assert_eq!(g2.command.as_deref(), Some("demo"));
    assert_eq!(g2.build_command.as_deref(), Some("npm run build"));
    assert_eq!(g2.memory_limit.as_deref(), Some("256m"));

    // Step 3: explicit null MUST clear all 5 fields!
    let clear_in: UpdateApplicationInput = serde_json::from_str(
        r#"{"container_port":null,"health_path":null,"command":null,"build_command":null,"memory_limit":null}"#
    ).unwrap();
    let _ = masterdeploy_rust::applications::update_application(State(state.clone()), AxumPath("edge-r3".into()), Json(clear_in)).await.unwrap();
    let g3: Application = masterdeploy_rust::applications::fetch_application_by_id(&db, "edge-r3").await.unwrap().unwrap();
    assert_eq!(g3.container_port, None);
    assert_eq!(g3.health_path, None);
    assert_eq!(g3.command, None);
    assert_eq!(g3.build_command, None);
    assert_eq!(g3.memory_limit, None);

    // Step 4: explicit null on required field MUST return 400!
    let bad_req = UpdateApplicationInput { port: PatchField::Null, ..Default::default() };
    let err = masterdeploy_rust::applications::update_application(State(state), AxumPath("edge-r3".into()), Json(bad_req)).await;
    assert_eq!(err.unwrap_err().0, axum::http::StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn r3_non_ghcr_registry_never_receives_global_github_token() {
    struct NoTokenLeakExec {
        saw_login: std::sync::Mutex<bool>,
    }
    #[async_trait::async_trait]
    impl CommandExecutor for NoTokenLeakExec {
        async fn run_local(&self, _: &str, _: &[&str]) -> Result<(i32, String, String), String> { Ok((0, String::new(), String::new())) }
        async fn run_ssh(&self, _: &Server, _: &str, _: &str) -> Result<(i32, String, String), String> { Ok((0, String::new(), String::new())) }
        async fn run_ssh_stream(&self, _: &Server, _: &str, cmd: &str, logs: Arc<tokio::sync::Mutex<String>>, _: &str, _: Option<SqlitePool>) -> Result<bool, String> {
            if cmd.contains("docker login") { *self.saw_login.lock().unwrap() = true; }
            if cmd.contains("===PORT_OK===") { logs.lock().await.push_str("===PORT_OK===\n"); return Ok(true); }
            if cmd.contains("docker pull") { return Ok(false); }
            Ok(true)
        }
        async fn run_ssh_stream_with_stdin(&self, _: &Server, _: &str, cmd: &str, _: Option<&str>, _: Arc<tokio::sync::Mutex<String>>, _: &str, _: Option<SqlitePool>) -> Result<bool, String> {
            if cmd.contains("docker login") { *self.saw_login.lock().unwrap() = true; }
            Ok(false)
        }
        async fn run_git_ls_remote(&self, _: &str, _: &str) -> Result<String, String> { Ok(String::new()) }
        async fn signal_cancellation(&self, _: &str) -> Result<(), String> { Ok(()) }
        async fn register_deployment(&self, _: &str) -> tokio::sync::broadcast::Receiver<()> { tokio::sync::broadcast::channel(1).1 }
        async fn unregister_deployment(&self, _: &str) {}
    }

    let db = setup_test_db().await;
    sqlx::query("INSERT INTO settings (key, value) VALUES ('github_token', 'ghp_SYNTHETIC_SHOULD_NOT_LEAK_123456')").execute(&db).await.unwrap();
    sqlx::query("INSERT OR REPLACE INTO servers (id, name, ip, ssh_user, ssh_key, host_key_status) VALUES ('local-server-id', 'Local', 'local', 'root', '', 'local')").execute(&db).await.unwrap();
    sqlx::query(
        "INSERT INTO applications (id, name, repo_url, branch, port, server_id, status, deploy_type, registry_image, registry_username, service_kind) \
         VALUES ('app-evil-reg', 'evil-reg', '', 'latest', 8085, 'local-server-id', 'stopped', 'image', 'registry.evil.example/private/app:v1', 'user', 'web')"
    ).execute(&db).await.unwrap();

    let exec = Arc::new(NoTokenLeakExec { saw_login: std::sync::Mutex::new(false) });
    let dep = trigger_deployment_impl(db.clone(), exec.clone(), "app-evil-reg".into(), false).await.unwrap();
    for _ in 0..80 {
        let done: Option<String> = sqlx::query_scalar("SELECT CAST(finished_at AS TEXT) FROM deployments WHERE id = ?").bind(&dep.id).fetch_one(&db).await.unwrap();
        if done.is_some() { break; }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(!*exec.saw_login.lock().unwrap(), "global github_token must NEVER be sent to non-ghcr.io host!");
    let dep_st: String = sqlx::query_scalar("SELECT status FROM deployments WHERE id = ?").bind(&dep.id).fetch_one(&db).await.unwrap();
    assert_eq!(dep_st, "failed");
}
