use std::path::Path;
use std::sync::{Arc, Mutex as StdMutex};

use async_trait::async_trait;
use axum::extract::{Path as AxumPath, State};
use axum::Json;
use sqlx::sqlite::SqlitePoolOptions;
use sqlx::SqlitePool;
use tokio::sync::Mutex as AsyncMutex;

use masterdeploy_rust::build_plan::{
    analyze_local_repo, status_matches_expectation, validate_expected_status, PlanRequest,
};
use masterdeploy_rust::db::init_db_at;
use masterdeploy_rust::deploy::{
    build_buildpack_dockerfile_cmd_in_dir, build_git_clone_isolated_cmd, build_http_readiness_cmd,
    finalize_deploy_with_details, trigger_deployment_impl, DeployFinalizeDetails,
};
use masterdeploy_rust::executor::CommandExecutor;
use masterdeploy_rust::models::{Application, Server, UpdateApplicationInput};
use masterdeploy_rust::AppState;

async fn setup_test_db() -> SqlitePool {
    let dir = std::env::temp_dir().join(format!("md_r2_{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let pool = init_db_at(&dir.join("test.db")).await.expect("init_db_at");
    pool
}

fn make_app_state(db: SqlitePool, executor: Arc<dyn CommandExecutor>) -> AppState {
    AppState {
        db,
        executor,
        auth_config: Arc::new(masterdeploy_rust::auth::AuthConfig::new()),
        status_probe: Arc::new(masterdeploy_rust::status_probe::StatusProbeManager::new()),
        deploy_queue: Arc::new(masterdeploy_rust::deploy_queue::DeployQueueManager::new()),
    }
}

/// P0-1 & P0-2 test executor that verifies the temp SSH key FILE ACTUALLY EXISTS
/// on every single command (including remote rollback!), simulates rename-rollback,
/// and lets tests control V2 crash vs HTTP 500 vs rollback HTTP 200/503.
struct KeyCheckingRollbackExecutor {
    commands: StdMutex<Vec<String>>,
    rollback_key_existed: StdMutex<Option<bool>>,
    rollback_key_path: StdMutex<Option<String>>,
    crash_new: bool,
    new_http_code: String,
    rollback_http_code: String,
    old_exists: bool,
}

impl KeyCheckingRollbackExecutor {
    fn new(crash_new: bool, new_http_code: &str, rollback_http_code: &str, old_exists: bool) -> Self {
        Self {
            commands: StdMutex::new(Vec::new()),
            rollback_key_existed: StdMutex::new(None),
            rollback_key_path: StdMutex::new(None),
            crash_new,
            new_http_code: new_http_code.to_string(),
            rollback_http_code: rollback_http_code.to_string(),
            old_exists,
        }
    }
}

#[async_trait]
impl CommandExecutor for KeyCheckingRollbackExecutor {
    async fn run_local(&self, _program: &str, _args: &[&str]) -> Result<(i32, String, String), String> {
        Ok((0, String::new(), String::new()))
    }

    async fn run_ssh(&self, _server: &Server, key_path: &str, command: &str) -> Result<(i32, String, String), String> {
        assert!(Path::new(key_path).exists(), "SSH key must exist during run_ssh: {key_path}");
        self.commands.lock().unwrap().push(command.to_string());
        Ok((0, String::new(), String::new()))
    }

    async fn run_ssh_stream(
        &self,
        _server: &Server,
        key_path: &str,
        command: &str,
        logs: Arc<AsyncMutex<String>>,
        _deploy_id: &str,
        _db: Option<SqlitePool>,
    ) -> Result<bool, String> {
        if !Path::new(key_path).exists() {
            return Err(format!("SSH key missing before command: {key_path}"));
        }
        let is_rollback_http = {
            let mut cmds = self.commands.lock().unwrap();
            cmds.push(command.to_string());
            cmds.iter().any(|c| c.contains("docker rename") && c.contains("docker start"))
        };

        if command.contains("===PORT_OK===") {
            logs.lock().await.push_str("===PORT_OK===\n");
            return Ok(true);
        }
        if command.contains("rev-parse HEAD") {
            logs.lock().await.push_str("deadbeef1234567890abcdef1234567890abcdef\n");
            return Ok(true);
        }
        if command.contains("docker inspect --type container --format 'SHA:") {
            if self.old_exists {
                logs.lock().await.push_str("SHA: sha256:v1image111111 | İmic: v1:latest | Yaradılma: t | Başlama: t\n");
            } else {
                logs.lock().await.push_str("Tapılmadı\n");
            }
            return Ok(true);
        }
        let is_candidate = command.contains("-cand-");
        if is_candidate && command.contains("docker port ") {
            logs.lock().await.push_str("41008\n");
            return Ok(true);
        }
        if is_candidate && command.contains("{{.State.Status}}|{{.State.Running}}") {
            logs.lock().await.push_str("running|true|0\n");
            return Ok(true);
        }
        if is_candidate && command.contains("curl -s -o /dev/null -w '%{http_code}'") {
            logs.lock().await.push_str("200\n");
            return Ok(true);
        }
        if command.contains("docker port ") {
            logs.lock().await.push_str("0.0.0.0:8082\n");
            return Ok(true);
        }
        if command.contains("===RB_SAVED===") {
            if self.old_exists {
                logs.lock().await.push_str("===RB_SAVED===\n");
            }
            return Ok(true);
        }
        if command.contains("docker rename") && command.contains("docker start") {
            *self.rollback_key_existed.lock().unwrap() = Some(Path::new(key_path).exists());
            *self.rollback_key_path.lock().unwrap() = Some(key_path.to_string());
            return Ok(true);
        }
        if command.contains("{{.State.Status}}|{{.State.Running}}") {
            if self.crash_new {
                logs.lock().await.push_str("exited|false|1|\n");
            } else {
                logs.lock().await.push_str("running|true|0|\n");
            }
            return Ok(true);
        }
        if command.contains("curl -s -o /dev/null -w '%{http_code}'") {
            if is_rollback_http {
                logs.lock().await.push_str(&format!("{}\n", self.rollback_http_code));
            } else {
                logs.lock().await.push_str(&format!("{}\n", self.new_http_code));
            }
            return Ok(true);
        }
        if command.contains("docker image inspect --format") {
            logs.lock().await.push_str("sha256:v2image222222\n");
            return Ok(true);
        }
        Ok(true)
    }

    async fn run_git_ls_remote(&self, _repo_url: &str, _branch: &str) -> Result<String, String> {
        Ok("deadbeef00000000000000000000000000000000".to_string())
    }

    async fn signal_cancellation(&self, _deploy_id: &str) -> Result<(), String> {
        Ok(())
    }

    async fn register_deployment(&self, _deploy_id: &str) -> tokio::sync::broadcast::Receiver<()> {
        let (_tx, rx) = tokio::sync::broadcast::channel(1);
        rx
    }

    async fn unregister_deployment(&self, _deploy_id: &str) {}
}

async fn insert_remote_app(db: &SqlitePool, id: &str, name: &str, port: i64, service_kind: &str) {
    sqlx::query(
        "INSERT OR REPLACE INTO servers (id, name, ip, ssh_user, ssh_key, host_key_status) VALUES ('srv-remote', 'remote-test', '10.99.0.10', 'ubuntu', '-----BEGIN OPENSSH PRIVATE KEY-----\nSYNTHETIC_TEST_KEY\n-----END OPENSSH PRIVATE KEY-----\n', 'trusted')"
    )
    .execute(db)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO applications (id, name, repo_url, branch, port, container_port, server_id, status, deploy_type, build_mode, build_pack_type, service_kind, health_path, health_expected_status) \
         VALUES (?, ?, 'https://github.com/example/synthetic.git', 'main', ?, 8080, 'srv-remote', 'running', 'git', 'dockerfile', 'dockerfile', ?, '/api/health', '200')"
    )
    .bind(id)
    .bind(name)
    .bind(port)
    .bind(service_kind)
    .execute(db)
    .await
    .unwrap();
}

async fn wait_for_deploy_finish(db: &SqlitePool, deploy_id: &str) -> (String, Option<String>) {
    for _ in 0..120 {
        let row: (String, Option<String>) = sqlx::query_as(
            "SELECT status, CAST(finished_at AS TEXT) FROM deployments WHERE id = ?"
        )
        .bind(deploy_id)
        .fetch_one(db)
        .await
        .unwrap();
        if row.1.is_some() {
            return row;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    panic!("deployment {deploy_id} did not finish in time");
}

#[tokio::test]
async fn p0_1_and_p0_2_remote_ssh_key_survives_crash_and_http500_rollback_and_cleans_up() {
    for (label, crash, rb_code, expect_app_status, expect_deploy_status, expect_ready) in [
        ("crash-rb-ok", true, "200", "running", "rolled_back", Some(1i64)),
        ("http500-rb-ok", false, "200", "running", "rolled_back", Some(1i64)),
        ("http500-rb-fail", false, "503", "failed", "rollback_failed", Some(0i64)),
    ] {
        let db = setup_test_db().await;
        let app_id = format!("app-{label}");
        insert_remote_app(&db, &app_id, label, 8082, "web").await;

        let exec = Arc::new(KeyCheckingRollbackExecutor::new(crash, "500", rb_code, true));
        let dep = trigger_deployment_impl(db.clone(), exec.clone(), app_id.clone(), false)
            .await
            .expect("trigger deploy");
        let (dep_status, _) = wait_for_deploy_finish(&db, &dep.id).await;
        assert_eq!(dep_status, "failed", "{label}: V2 deployment must stay failed");

        assert_eq!(*exec.rollback_key_existed.lock().unwrap(), Some(true), "{label}: temp SSH key must exist during rollback");
        let key_path = exec.rollback_key_path.lock().unwrap().clone().expect("key path recorded");
        // Allow Drop of spawned task frame to finish
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(!Path::new(&key_path).exists(), "{label}: temp SSH key must be deleted after deploy finishes");

        let app_row: (String, Option<String>, Option<i64>) = sqlx::query_as(
            "SELECT status, last_deploy_status, app_ready FROM applications WHERE id = ?"
        )
        .bind(&app_id)
        .fetch_one(&db)
        .await
        .unwrap();
        assert_eq!(app_row.0, expect_app_status, "{label}: app status");
        assert_eq!(app_row.1.as_deref(), Some(expect_deploy_status), "{label}: last_deploy_status");
        assert_eq!(app_row.2, expect_ready, "{label}: app_ready");
    }
}

#[tokio::test]
async fn p0_3_ownership_guarded_finalize_prevents_stale_worker_clobber() {
    let db = setup_test_db().await;
    insert_remote_app(&db, "app-own", "own-app", 8080, "web").await;
    sqlx::query("INSERT INTO deployments (id, application_id, status, logs) VALUES ('dep-old', 'app-own', 'deploying', ''), ('dep-new', 'app-own', 'success', '')")
        .execute(&db)
        .await
        .unwrap();
    sqlx::query("UPDATE applications SET current_deployment_id = 'dep-new', app_ready = 1, last_health_code = 200, last_deploy_status = 'success', last_built_sha = 'newsha999' WHERE id = 'app-own'")
        .execute(&db)
        .await
        .unwrap();

    let exec: Arc<dyn CommandExecutor> = Arc::new(KeyCheckingRollbackExecutor::new(false, "500", "500", false));
    finalize_deploy_with_details(
        &db,
        &exec,
        "dep-old",
        "app-own",
        "failed",
        Some("failed"),
        DeployFinalizeDetails {
            app_ready: Some(0),
            last_health_code: Some(500),
            last_deploy_status: Some("failed"),
            last_deploy_error: Some("stale failure"),
            built_sha: Some("oldsha111"),
            built_image_id: None,
            running_version: Some("oldsha111"),
            ..Default::default()
        },
    )
    .await;

    let app_row: (String, Option<i64>, Option<i64>, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT status, app_ready, last_health_code, last_deploy_status, last_built_sha FROM applications WHERE id = 'app-own'"
    )
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(app_row.0, "running");
    assert_eq!(app_row.1, Some(1));
    assert_eq!(app_row.2, Some(200));
    assert_eq!(app_row.3.as_deref(), Some("success"));
    assert_eq!(app_row.4.as_deref(), Some("newsha999"));
}

#[test]
fn p0_3_expected_status_forbids_5xx_and_000_and_readiness_quotes_url() {
    for bad in ["000", "500", "502", "503", "5xx", "500-599", "200,500"] {
        assert!(validate_expected_status(bad).is_err(), "{bad} must be rejected");
    }
    assert!(!status_matches_expectation(500, "200"));
    assert!(!status_matches_expectation(0, "2xx"));
    assert!(status_matches_expectation(204, "204"));
    let cmd = build_http_readiness_cmd(8082, "/api/health?a=1&b=2", "200", "demo-app");
    assert!(cmd.contains("'http://127.0.0.1:8082/api/health?a=1&b=2'"), "URL must be single quoted arg: {cmd}");
    assert!(cmd.contains("===DOCKER_UNHEALTHY==="), "Docker HEALTHCHECK must be checked");
    assert!(!cmd.contains("[2]??)"), "Must not hardcode [2]?? early exit");
}

#[tokio::test]
async fn p1_5_update_preserves_omitted_fields_and_invalidates_ready_on_port_change() {
    let db = setup_test_db().await;
    insert_remote_app(&db, "app-upd", "upd-app", 8082, "web").await;
    sqlx::query("UPDATE applications SET app_ready = 1, build_context = 'server' WHERE id = 'app-upd'")
        .execute(&db)
        .await
        .unwrap();

    let exec: Arc<dyn CommandExecutor> = Arc::new(KeyCheckingRollbackExecutor::new(false, "200", "200", false));
    let state = make_app_state(db.clone(), exec);

    // Partial update omitting container_port, build_context, health_path, service_kind, build_mode
    let partial = UpdateApplicationInput {
        branch: masterdeploy_rust::models::PatchField::Value("release".into()),
        ..Default::default()
    };
    let _ = masterdeploy_rust::applications::update_application(State(state.clone()), AxumPath("app-upd".into()), Json(partial))
        .await
        .expect("partial update ok");

    let after_partial: Application = masterdeploy_rust::applications::fetch_application_by_id(&db, "app-upd")
        .await.unwrap().unwrap();
    assert_eq!(after_partial.branch, "release");
    assert_eq!(after_partial.container_port, Some(8080));
    assert_eq!(after_partial.build_context.as_deref(), Some("server"));
    assert_eq!(after_partial.health_path.as_deref(), Some("/api/health"));
    assert_eq!(after_partial.health_expected_status.as_deref(), Some("200"));
    assert_eq!(after_partial.service_kind.as_deref(), Some("web"));
    assert_eq!(after_partial.app_ready, Some(1), "unchanged port/health keeps app_ready=1");

    // Changing port resets app_ready=0 atomically
    let port_change = UpdateApplicationInput {
        port: masterdeploy_rust::models::PatchField::Value(8090),
        ..Default::default()
    };
    let _ = masterdeploy_rust::applications::update_application(State(state), AxumPath("app-upd".into()), Json(port_change))
        .await
        .expect("port change ok");
    let after_port: Application = masterdeploy_rust::applications::fetch_application_by_id(&db, "app-upd")
        .await.unwrap().unwrap();
    assert_eq!(after_port.port, 8090);
    assert_eq!(after_port.app_ready, Some(0), "changing port must invalidate app_ready");
}

#[tokio::test]
async fn p1_5_atomic_create_rejects_missing_column_without_partial_row() {
    let db = SqlitePoolOptions::new()
        .max_connections(2)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    // Legacy schema intentionally missing container_port/build_context/health_path columns
    sqlx::query("CREATE TABLE applications (id TEXT PRIMARY KEY, name TEXT, repo_url TEXT, branch TEXT, port INTEGER, server_id TEXT, status TEXT)")
        .execute(&db)
        .await
        .unwrap();
    let exec: Arc<dyn CommandExecutor> = Arc::new(KeyCheckingRollbackExecutor::new(false, "200", "200", false));
    let state = make_app_state(db.clone(), exec);
    let input = masterdeploy_rust::models::CreateApplicationInput {
        name: "atomic-fail".into(), server_id: "local-server-id".into(),
        repo_url: "https://github.com/example/repo.git".into(), branch: "main".into(), port: 8080,
        env_vars: None, build_pack_type: Some("auto".into()), build_command: None, run_command: None,
        dockerfile_path: None, entrypoint: None, command: None, target: None, work_dir: None,
        privileged: None, memory_limit: None, cpu_limit: None, deploy_type: Some("git".into()),
        registry_image: None, auto_deploy_enabled: None, auto_deploy_interval: None,
        auto_deploy_timeout: None, container_port: Some(8080), build_context: Some(".".into()),
        health_path: Some("/".into()), health_expected_status: Some("2xx".into()),
        service_kind: Some("web".into()), build_mode: Some("auto".into()), registry_username: None,
    };
    let err = masterdeploy_rust::applications::create_application(State(state), Json(input)).await;
    assert!(err.is_err(), "partial schema must fail atomically instead of ignoring second UPDATE");
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM applications").fetch_one(&db).await.unwrap();
    assert_eq!(count, 0, "no partial row may exist after failed atomic INSERT");
}

#[test]
fn p1_5_build_plan_handles_root_dockerfile_compose_and_generic_subdir_repos() {
    let base = std::env::temp_dir().join(format!("md-plan-r2-{}", uuid::Uuid::new_v4()));
    let lechek = base.join("lechek-like");
    std::fs::create_dir_all(lechek.join("server")).unwrap();
    std::fs::write(lechek.join("Dockerfile"), "FROM node:20-alpine\nEXPOSE 8082\n").unwrap();
    std::fs::write(lechek.join("compose.yaml"), "services:\n  web:\n    build: .\n").unwrap();
    std::fs::write(lechek.join("server/package.json"), r#"{"name":"srv","scripts":{"start":"node index.js"}}"#).unwrap();

    let plan = analyze_local_repo(
        &lechek,
        &PlanRequest {
            deploy_type: Some("git".into()),
            build_mode: Some("buildpack".into()),
            explicit_legacy_buildpack: Some(true),
            health_path: Some("/api/health".into()),
            ..Default::default()
        },
    )
    .expect("lechek plan");
    assert!(plan.legacy_conflict, "legacy buildpack with root Dockerfile must flag conflict");
    assert_eq!(plan.recommended_mode.as_deref(), Some("dockerfile"));
    assert_eq!(plan.health_path, "/api/health");

    let mono = base.join("generic-monorepo");
    std::fs::create_dir_all(mono.join("apps/api")).unwrap();
    std::fs::write(mono.join("apps/api/Dockerfile"), "FROM golang:1.22-alpine\nEXPOSE 9090\n").unwrap();
    std::fs::write(mono.join("compose.yaml"), "services:\n  api:\n    build: ./apps/api\n  worker:\n    build: ./apps/worker\n").unwrap();
    let mono_plan = analyze_local_repo(
        &mono,
        &PlanRequest {
            deploy_type: Some("git".into()),
            build_mode: Some("dockerfile".into()),
            build_context: Some("apps/api".into()),
            dockerfile_path: Some("Dockerfile".into()),
            ..Default::default()
        },
    )
    .expect("monorepo plan");
    assert_eq!(mono_plan.build_context, "apps/api");
    assert_eq!(mono_plan.compose_services.len(), 2);

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn p1_6_git_clone_no_url_creds_and_static_excludes_dotfiles() {
    let git_cmd = build_git_clone_isolated_cmd("/data/masterdeploy/builds/demo/abc123", "https://github.com/example/private.git", "main", true);
    assert!(git_cmd.contains("http.extraHeader="), "must pass auth via transient header");
    assert!(git_cmd.contains("GIT_TERMINAL_PROMPT=0"));
    assert!(!git_cmd.contains("x-access-token:") || git_cmd.contains("printf 'x-access-token:%s'"), "token must come from stdin var");
    assert!(!git_cmd.contains("@github.com"), "creds must never be embedded in origin URL");

    let static_cmd = build_buildpack_dockerfile_cmd_in_dir("/data/masterdeploy/builds/site/abc", ".", "site:dep-abc", 8080, false, "", "", "");
    assert!(static_cmd.contains("md_static_clean"), "static build must sanitize via staging stage");
    assert!(static_cmd.contains(".env.*"), "static build must strip .env files");
    assert!(static_cmd.contains(".git*"), "static build must strip .git metadata");
    assert!(!static_cmd.contains("sleep 3600"));
}
