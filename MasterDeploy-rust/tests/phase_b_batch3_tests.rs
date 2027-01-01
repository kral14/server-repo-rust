use axum::{
    body::Body,
    http::{header, Method, Request, StatusCode},
};
use masterdeploy_rust::{
    auth::{self, AuthConfig},
    create_app,
    deploy,
    executor::{CommandExecutor, MockCommandExecutor, RealCommandExecutor},
    models::Server,
    AppState,
};
use sqlx::SqlitePool;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use tokio::sync::{broadcast, Mutex as AsyncMutex, Notify};
use tower::ServiceExt;
use uuid::Uuid;

static ENV_MUTEX: OnceLock<AsyncMutex<()>> = OnceLock::new();

fn env_lock() -> &'static AsyncMutex<()> {
    ENV_MUTEX.get_or_init(|| AsyncMutex::new(()))
}

async fn setup_isolated_db() -> (SqlitePool, PathBuf) {
    let dir = std::env::temp_dir().join(format!("md_pbb3_{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("test.db");

    let _guard = env_lock().lock().await;
    let pool = masterdeploy_rust::db::init_db_at(&db_path)
        .await
        .expect("init_db test mühitində uğurlu olmalıdır");
    auth::init_auth_tables(&pool).await.unwrap();

    (pool, dir)
}

async fn create_admin_cookie(pool: &SqlitePool) -> String {
    let raw_token = Uuid::new_v4().to_string();
    let token_hash = auth::hash_token(&raw_token);
    sqlx::query("INSERT OR IGNORE INTO users (id, username, password_hash) VALUES (?, 'admin', 'hash')")
        .bind(Uuid::new_v4().to_string())
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO sessions (token_hash, username) VALUES (?, 'admin')")
        .bind(&token_hash)
        .execute(pool)
        .await
        .unwrap();
    format!("md_session={}", raw_token)
}

async fn insert_local_server(pool: &SqlitePool, id: &str) {
    sqlx::query(
        "INSERT INTO servers (id, name, ip, ssh_user, ssh_key, host_key_status) VALUES (?, 'Local', 'local', 'root', '', 'local')"
    )
    .bind(id)
    .execute(pool)
    .await
    .unwrap();
}

async fn insert_trusted_remote_server(pool: &SqlitePool, id: &str) {
    sqlx::query(
        "INSERT INTO servers (id, name, ip, ssh_user, ssh_key, host_key_status, host_key_algorithm, host_key_fingerprint, host_key_public)
         VALUES (?, 'Remote', '192.0.2.55', 'root', '-----BEGIN OPENSSH PRIVATE KEY-----\ntest\n-----END OPENSSH PRIVATE KEY-----\n', 'trusted', 'ssh-ed25519', 'SHA256:fakefp', 'ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAFakeKey')"
    )
    .bind(id)
    .execute(pool)
    .await
    .unwrap();
}

fn write_fake_ssh_script(dir: &Path, name: &str, args_log: &Path, stdin_log: &Path, exit_code: i32) -> PathBuf {
    let stdin_str = stdin_log.to_string_lossy().replace('\\', "/");
    #[cfg(windows)]
    {
        let p = dir.join(format!("{}.bat", name));
        let bat = format!(
            "@echo off\r\necho %* >> \"{}\"\r\necho --- >> \"{}\"\r\npowershell.exe -NoProfile -NonInteractive -Command \"$t = [Console]::In.ReadToEnd(); [System.IO.File]::AppendAllText('{}', $t + \\\"`n---`n\\\")\"\r\necho ok\r\nexit /b {}\r\n",
            args_log.to_string_lossy(),
            args_log.to_string_lossy(),
            stdin_str,
            exit_code
        );
        std::fs::write(&p, bat).unwrap();
        p
    }
    #[cfg(not(windows))]
    {
        let _ = stdin_str;
        let p = dir.join(format!("{}.sh", name));
        let sh = format!(
            "#!/bin/sh\nprintf '%s\\n---\\n' \"$*\" >> \"{}\"\ncat >> \"{}\"\nprintf '\\n---\\n' >> \"{}\"\necho \"ok\"\nexit {}\n",
            args_log.display(),
            stdin_log.display(),
            stdin_log.display(),
            exit_code
        );
        std::fs::write(&p, sh).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    }
}

struct RollbackScenarioExecutor {
    commands: AsyncMutex<Vec<String>>,
    inspect_old_output: String,
    crash_guard_state_output: AsyncMutex<String>,
    run_new_ok: bool,
    candidate_starts_ok: bool,
    rollback_ok: bool,
    rollback_started: Option<Arc<Notify>>,
    rollback_proceed: Option<Arc<Notify>>,
    post_owner_started: Option<Arc<Notify>>,
    post_owner_proceed: Option<Arc<Notify>>,
    succeed_deploy_ids: AsyncMutex<HashSet<String>>,
    cancelled: AsyncMutex<HashSet<String>>,
    senders: AsyncMutex<std::collections::HashMap<String, broadcast::Sender<()>>>,
}

impl RollbackScenarioExecutor {
    fn new(
        inspect_old_output: &str,
        crash_guard_state_output: &str,
        run_new_ok: bool,
        rollback_ok: bool,
    ) -> Self {
        Self {
            commands: AsyncMutex::new(Vec::new()),
            inspect_old_output: inspect_old_output.to_string(),
            crash_guard_state_output: AsyncMutex::new(crash_guard_state_output.to_string()),
            run_new_ok,
            candidate_starts_ok: false,
            rollback_ok,
            rollback_started: None,
            rollback_proceed: None,
            post_owner_started: None,
            post_owner_proceed: None,
            succeed_deploy_ids: AsyncMutex::new(HashSet::new()),
            cancelled: AsyncMutex::new(HashSet::new()),
            senders: AsyncMutex::new(std::collections::HashMap::new()),
        }
    }
}

#[async_trait::async_trait]
impl CommandExecutor for RollbackScenarioExecutor {
    async fn run_local(&self, _program: &str, _args: &[&str]) -> Result<(i32, String, String), String> {
        Ok((0, String::new(), String::new()))
    }

    async fn run_ssh(&self, _server: &Server, _key_path: &str, command: &str) -> Result<(i32, String, String), String> {
        self.commands.lock().await.push(command.to_string());
        Ok((0, String::new(), String::new()))
    }

    async fn run_ssh_stream(
        &self,
        _server: &Server,
        _key_path: &str,
        command: &str,
        logs: Arc<AsyncMutex<String>>,
        deploy_id: &str,
        _db: Option<SqlitePool>,
    ) -> Result<bool, String> {
        if !deploy_id.is_empty() && self.cancelled.lock().await.contains(deploy_id) {
            return Ok(false);
        }
        self.commands.lock().await.push(command.to_string());

        if command.contains("===PORT_OK===") {
            logs.lock().await.push_str("===PORT_OK===\n");
            return Ok(true);
        }
        if command.contains("docker port ") && command.contains("-cand-") {
            logs.lock().await.push_str("41009\n");
            return Ok(true);
        }
        if command.contains("docker inspect --format '{{.State.Status}}|{{.State.Running}}|{{.State.ExitCode}}'") && command.contains("-cand-") {
            logs.lock().await.push_str("running|true|0\n");
            return Ok(true);
        }
        if command.contains("docker inspect --type container --format 'SHA:") {
            assert!(!command.contains(".RepoDigests"), "RepoDigests is not a container field");
            logs.lock().await.push_str(&format!("{}\n", self.inspect_old_output));
            return Ok(true);
        }
        if command.contains("{{.State.Status}}|{{.State.Running}}") {
            let out = self.crash_guard_state_output.lock().await.clone();
            logs.lock().await.push_str(&format!("{}\n", out));
            return Ok(true);
        }
        if command.contains("curl -s -o /dev/null -w '%{http_code}'") {
            logs.lock().await.push_str("200\n");
            return Ok(true);
        }
        if command.contains("docker run -d") && command.contains("sha256:old_working") {
            if let Some(ref notify) = self.rollback_started {
                notify.notify_one();
            }
            if let Some(ref proceed) = self.rollback_proceed {
                proceed.notified().await;
            }
            return Ok(self.rollback_ok);
        }
        if command.contains("docker run -d") {
            if self.candidate_starts_ok && command.contains("-cand-") {
                return Ok(true);
            }
            let is_succeed_override = {
                let set = self.succeed_deploy_ids.lock().await;
                !set.is_empty() && !deploy_id.is_empty() && !set.contains(deploy_id)
            };
            return Ok(if is_succeed_override { true } else { self.run_new_ok });
        }
        Ok(true)
    }

    async fn before_rollback_after_ownership_check(&self, deploy_id: &str) {
        let should_hook = {
            let set = self.succeed_deploy_ids.lock().await;
            set.is_empty() || set.contains(deploy_id)
        };
        if should_hook {
            if let Some(ref notify) = self.post_owner_started {
                notify.notify_one();
            }
            if let Some(ref proceed) = self.post_owner_proceed {
                proceed.notified().await;
            }
        }
    }

    async fn run_git_ls_remote(&self, _repo_url: &str, _branch: &str) -> Result<String, String> {
        Ok("deadbeef1234567890".to_string())
    }

    async fn signal_cancellation(&self, deploy_id: &str) -> Result<(), String> {
        self.cancelled.lock().await.insert(deploy_id.to_string());
        if let Some(tx) = self.senders.lock().await.get(deploy_id) {
            let _ = tx.send(());
        }
        Ok(())
    }

    async fn register_deployment(&self, deploy_id: &str) -> broadcast::Receiver<()> {
        let (tx, rx) = broadcast::channel(8);
        self.senders.lock().await.insert(deploy_id.to_string(), tx);
        rx
    }

    async fn unregister_deployment(&self, deploy_id: &str) {
        self.senders.lock().await.remove(deploy_id);
    }
}

#[tokio::test]
async fn test_b3_1_command_injection_rejected_at_api_and_legacy_db_zero_spawn() {
    let (pool, dir) = setup_isolated_db().await;
    insert_local_server(&pool, "srv-local").await;
    let cookie = create_admin_cookie(&pool).await;
    let mock_exec = Arc::new(MockCommandExecutor::new());
    let state = AppState::new_with_executor(pool.clone(), mock_exec.clone(), Arc::new(AuthConfig::default()));
    let app = create_app(state);

    // 1. API creation must reject injection payloads across data fields
    let malicious_fields = vec![
        ("branch", serde_json::json!("main; touch /tmp/pwn")),
        ("branch", serde_json::json!("--upload-pack=evil")),
        ("repo_url", serde_json::json!("https://github.com/org/repo$(whoami).git")),
        ("repo_url", serde_json::json!("https://github.com/org/repo;id")),
        ("dockerfile_path", serde_json::json!("../../etc/passwd")),
        ("dockerfile_path", serde_json::json!("Dockerfile; rm -rf /")),
        ("target", serde_json::json!("prod && id")),
        ("work_dir", serde_json::json!("/app; touch /tmp/x")),
        ("registry_image", serde_json::json!("ghcr.io/a/b:latest; whoami")),
        ("memory_limit", serde_json::json!("512m --privileged")),
        ("cpu_limit", serde_json::json!(-1.0)),
        ("cpu_limit", serde_json::json!("1.0; id")),
        ("env_vars", serde_json::json!("BAD KEY=1")),
        ("env_vars", serde_json::json!("GOOD=1\nBAD\rINJECT=2")),
        ("entrypoint", serde_json::json!("/bin/sh\nRUN evil")),
        ("command", serde_json::json!("node app.js\nid")),
    ];

    for (idx, (field, payload)) in malicious_fields.iter().enumerate() {
        let mut body = serde_json::json!({
            "name": format!("safe-app-{}", idx),
            "repo_url": "https://github.com/org/repo.git",
            "branch": "main",
            "port": 3100 + idx as i64,
            "server_id": "srv-local",
            "deploy_type": "git"
        });
        body[field] = payload.clone();

        let req = Request::builder()
            .method(Method::POST)
            .uri("/api/applications")
            .header(header::COOKIE, &cookie)
            .header("X-MD-CSRF", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert!(
            resp.status() == StatusCode::BAD_REQUEST || resp.status() == StatusCode::UNPROCESSABLE_ENTITY,
            "API create_application must reject {}={:?}, got {}",
            field,
            payload,
            resp.status()
        );
    }

    // 2. Legacy DB row with pre-existing injection payload must fail at execution boundary with 0 commands spawned
    let legacy_cases = vec![
        ("leg-branch", "https://github.com/org/repo.git", "main; touch /tmp/pwn", "Dockerfile", None, None, "git", None),
        ("leg-repo", "https://github.com/org/repo`id`.git", "main", "Dockerfile", None, None, "git", None),
        ("leg-df", "https://github.com/org/repo.git", "main", "../../Dockerfile;id", None, None, "git", None),
        ("leg-target", "https://github.com/org/repo.git", "main", "Dockerfile", Some("prod;id"), None, "git", None),
        ("leg-reg", "https://github.com/org/repo.git", "main", "Dockerfile", None, None, "image", Some("nginx:latest;id")),
        ("leg-env", "https://github.com/org/repo.git", "main", "Dockerfile", None, Some("EVIL KEY=1"), "git", None),
    ];

    for (app_id, repo_url, branch, df_path, target, env_vars, dep_type, reg_img) in legacy_cases {
        sqlx::query(
            "INSERT INTO applications (id, name, repo_url, branch, port, server_id, status, build_pack_type, dockerfile_path, target, env_vars, deploy_type, registry_image)
             VALUES (?, ?, ?, ?, 4100, 'srv-local', 'stopped', 'dockerfile', ?, ?, ?, ?, ?)"
        )
        .bind(app_id)
        .bind(app_id)
        .bind(repo_url)
        .bind(branch)
        .bind(df_path)
        .bind(target)
        .bind(env_vars)
        .bind(dep_type)
        .bind(reg_img)
        .execute(&pool)
        .await
        .unwrap();

        let res = deploy::trigger_deployment_impl(pool.clone(), mock_exec.clone(), app_id.to_string(), false).await;
        // Wait briefly in case background spawn started
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;

        assert!(
            res.is_err() || mock_exec.ssh_calls.lock().await.is_empty(),
            "Legacy malicious DB row '{}' must fail before executing any command",
            app_id
        );
        assert!(
            mock_exec.ssh_calls.lock().await.is_empty() && mock_exec.local_calls.lock().await.is_empty(),
            "Rejected legacy DB row '{}' must spawn 0 processes (ssh={:?}, local={:?})",
            app_id,
            *mock_exec.ssh_calls.lock().await,
            *mock_exec.local_calls.lock().await
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_b3_2_dockerfile_directive_injection_and_build_run_commands() {
    let (pool, dir) = setup_isolated_db().await;
    insert_local_server(&pool, "srv-local").await;
    let mock_exec = Arc::new(MockCommandExecutor::new());

    // A) Dockerfile newline / directive injection in build_command or env_vars must fail with 0 commands spawned
    sqlx::query(
        "INSERT INTO applications (id, name, repo_url, branch, port, server_id, status, build_pack_type, build_command, run_command, env_vars, deploy_type)
         VALUES ('app-nl-bc', 'app-nl-bc', 'https://github.com/org/repo.git', 'main', 3201, 'srv-local', 'stopped', 'nodejs', ?, 'node server.js', 'PORT=3201', 'git')"
    )
    .bind("npm run build\nRUN touch /tmp/pwned")
    .execute(&pool)
    .await
    .unwrap();

    let res_bad = deploy::trigger_deployment_impl(pool.clone(), mock_exec.clone(), "app-nl-bc".to_string(), false).await;
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;
    assert!(
        res_bad.is_err() || mock_exec.ssh_calls.lock().await.is_empty(),
        "Newline in build_command must be rejected before spawning any process"
    );
    assert!(mock_exec.ssh_calls.lock().await.is_empty());

    // B) Legitimate single-line intentional build_command & run_command with &&, quotes, flags MUST succeed
    //    and MUST NOT use `echo -e` double-quoted Dockerfile injection vector.
    let rollback_exec = Arc::new(RollbackScenarioExecutor::new("Tapılmadı", "running|true|0|", true, true));
    sqlx::query(
        "INSERT INTO applications (id, name, repo_url, branch, port, server_id, status, build_pack_type, build_command, run_command, env_vars, deploy_type)
         VALUES ('app-legit-bc', 'app-legit-bc', 'https://github.com/org/repo.git', 'main', 3202, 'srv-local', 'stopped', 'buildpack', 'npm ci && npm run build -- \"prod\"', 'node dist/index.js --port $PORT', 'APP_ENV=prod\\nNEXT_LINE=fake', 'git')"
    )
    .execute(&pool)
    .await
    .unwrap();

    let res_ok = deploy::trigger_deployment_impl(pool.clone(), rollback_exec.clone(), "app-legit-bc".to_string(), false).await;
    assert!(res_ok.is_ok(), "Legitimate build_command/run_command deploy must start: {:?}", res_ok);

    // Wait for background task to build and run
    for _ in 0..40 {
        let status: String = sqlx::query_scalar("SELECT status FROM applications WHERE id = 'app-legit-bc'")
            .fetch_one(&pool)
            .await
            .unwrap();
        if status == "running" || status == "failed" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    }

    let cmds = rollback_exec.commands.lock().await.clone();
    let build_cmds: Vec<&String> = cmds.iter().filter(|c| c.contains("docker build")).collect();
    assert!(!build_cmds.is_empty(), "Expected docker build command for legit app");
    let build_cmd = build_cmds[0];
    assert!(
        !build_cmd.contains("echo -e \""),
        "Dockerfile creation must NOT use unsafe `echo -e \"...\"` shell interpretation: {}",
        build_cmd
    );
    assert!(
        build_cmd.contains("__MD_DOCKERFILE__"),
        "Dockerfile creation must use quoted heredoc <<'__MD_DOCKERFILE__': {}",
        build_cmd
    );
    assert!(
        !build_cmd.contains("sleep 3600"),
        "Generated Dockerfile must NEVER fall back to sleep 3600: {}",
        build_cmd
    );
    assert!(
        !build_cmd.contains("NEXT_LINE=fake"),
        "Runtime ENV must NOT be baked into generated Dockerfile layers: {}",
        build_cmd
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_b3_3_crash_guard_rollback_success_sets_running_and_keeps_deploy_failed() {
    let (pool, dir) = setup_isolated_db().await;
    insert_local_server(&pool, "srv-local").await;
    sqlx::query(
        "INSERT INTO applications (id, name, repo_url, branch, port, server_id, status, deploy_type, registry_image)
         VALUES ('app-cg-ok', 'app-cg-ok', '', 'main', 3301, 'srv-local', 'running', 'image', 'ghcr.io/org/new:v2')"
    )
    .execute(&pool)
    .await
    .unwrap();

    let exec = Arc::new(RollbackScenarioExecutor::new(
        "SHA: sha256:old_working | İmic: ghcr.io/org/old:v1",
        "exited|false|137|",
        true,
        true,
    ));

    let dep = deploy::trigger_deployment_impl(pool.clone(), exec.clone(), "app-cg-ok".to_string(), false)
        .await
        .unwrap();

    for _ in 0..60 {
        let finished: Option<String> = sqlx::query_scalar("SELECT finished_at FROM deployments WHERE id = ?")
            .bind(&dep.id)
            .fetch_one(&pool)
            .await
            .unwrap();
        if finished.is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    }

    let (dep_status, dep_logs): (String, String) =
        sqlx::query_as("SELECT status, logs FROM deployments WHERE id = ?")
            .bind(&dep.id)
            .fetch_one(&pool)
            .await
            .unwrap();
    let app_status: String = sqlx::query_scalar("SELECT status FROM applications WHERE id = 'app-cg-ok'")
        .fetch_one(&pool)
        .await
        .unwrap();

    assert_eq!(dep_status, "failed", "Failed deployment record must remain 'failed'");
    assert_eq!(app_status, "running", "App status must be 'running' after crash-guard rollback succeeds!");
    assert!(dep_logs.contains("[ROLLBACK SUCCESS]"), "Deployment logs must record rollback success");

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_b3_4_crash_guard_rollback_failure_sets_app_failed() {
    let (pool, dir) = setup_isolated_db().await;
    insert_local_server(&pool, "srv-local").await;
    sqlx::query(
        "INSERT INTO applications (id, name, repo_url, branch, port, server_id, status, deploy_type, registry_image)
         VALUES ('app-cg-fail', 'app-cg-fail', '', 'main', 3302, 'srv-local', 'running', 'image', 'ghcr.io/org/new:v2')"
    )
    .execute(&pool)
    .await
    .unwrap();

    let exec = Arc::new(RollbackScenarioExecutor::new(
        "SHA: sha256:old_working | İmic: ghcr.io/org/old:v1",
        "exited|false|1|",
        true,
        false,
    ));

    let dep = deploy::trigger_deployment_impl(pool.clone(), exec.clone(), "app-cg-fail".to_string(), false)
        .await
        .unwrap();

    for _ in 0..60 {
        let finished: Option<String> = sqlx::query_scalar("SELECT finished_at FROM deployments WHERE id = ?")
            .bind(&dep.id)
            .fetch_one(&pool)
            .await
            .unwrap();
        if finished.is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    }

    let (dep_status, dep_logs): (String, String) =
        sqlx::query_as("SELECT status, logs FROM deployments WHERE id = ?")
            .bind(&dep.id)
            .fetch_one(&pool)
            .await
            .unwrap();
    let app_status: String = sqlx::query_scalar("SELECT status FROM applications WHERE id = 'app-cg-fail'")
        .fetch_one(&pool)
        .await
        .unwrap();

    assert_eq!(dep_status, "failed");
    assert_eq!(app_status, "failed");
    assert!(dep_logs.contains("[ROLLBACK FAILED]"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_b3_5_stale_worker_rollback_cannot_overwrite_newer_deploy() {
    let (pool, dir) = setup_isolated_db().await;
    insert_local_server(&pool, "srv-local").await;
    sqlx::query(
        "INSERT INTO applications (id, name, repo_url, branch, port, server_id, status, deploy_type, registry_image)
         VALUES ('app-race', 'app-race', '', 'main', 3303, 'srv-local', 'running', 'image', 'ghcr.io/org/new:v2')"
    )
    .execute(&pool)
    .await
    .unwrap();

    let started = Arc::new(Notify::new());
    let proceed = Arc::new(Notify::new());

    let mut exec = RollbackScenarioExecutor::new(
        "SHA: sha256:old_working | İmic: ghcr.io/org/old:v1",
        "running|true|0|",
        false, // run_new fails -> enters run-failure rollback branch
        true,
    );
    exec.candidate_starts_ok = true;
    exec.rollback_started = Some(started.clone());
    exec.rollback_proceed = Some(proceed.clone());
    let exec = Arc::new(exec);

    let d1 = deploy::trigger_deployment_impl(pool.clone(), exec.clone(), "app-race".to_string(), false)
        .await
        .unwrap();

    // Wait until D1 enters rollback execution
    tokio::time::timeout(std::time::Duration::from_secs(5), started.notified())
        .await
        .expect("D1 must reach rollback step");

    // Simulate a newer deployment D2 taking ownership BEFORE D1 finishes rollback
    let d2_id = Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO deployments (id, application_id, status, logs) VALUES (?, 'app-race', 'deploying', 'D2')")
        .bind(&d2_id)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE applications SET status = 'deploying', current_deployment_id = ?, deploy_generation = deploy_generation + 1 WHERE id = 'app-race'")
        .bind(&d2_id)
        .execute(&pool)
        .await
        .unwrap();

    // Let D1 finish rollback and wait for D1 deployment finalization + post-rollback update
    proceed.notify_one();
    for _ in 0..40 {
        let fin: Option<String> = sqlx::query_scalar("SELECT finished_at FROM deployments WHERE id = ?")
            .bind(&d1.id)
            .fetch_one(&pool)
            .await
            .unwrap();
        if fin.is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    tokio::time::sleep(std::time::Duration::from_millis(400)).await;

    let (app_status, current_id): (String, Option<String>) =
        sqlx::query_as("SELECT status, current_deployment_id FROM applications WHERE id = 'app-race'")
            .fetch_one(&pool)
            .await
            .unwrap();
    let d1_logs: String = sqlx::query_scalar("SELECT logs FROM deployments WHERE id = ?")
        .bind(&d1.id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(d1_logs.contains("[ROLLBACK SUCCESS]"), "D1 logs: {}", d1_logs);

    assert_eq!(current_id.as_deref(), Some(d2_id.as_str()));
    assert_eq!(
        app_status, "deploying",
        "Stale D1 rollback MUST NOT overwrite newer D2 application status 'deploying'!"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_b3_6_postgres_password_csprng_stdin_and_no_leak() {
    let (pool, dir) = setup_isolated_db().await;
    insert_trusted_remote_server(&pool, "srv-pg").await;
    let cookie = create_admin_cookie(&pool).await;

    let args_log = dir.join("ssh_args.log");
    let stdin_log = dir.join("ssh_stdin.log");
    let fake_ssh = write_fake_ssh_script(&dir, "fake_pg_ssh", &args_log, &stdin_log, 0);

    let exec = Arc::new(RealCommandExecutor::with_ssh_binary_strict(fake_ssh.to_string_lossy().into_owned()));
    let state = AppState::new_with_executor(pool.clone(), exec, Arc::new(AuthConfig::default()));
    let app = create_app(state);

    // 1. Create database 1 via HTTP endpoint
    let req1 = Request::builder()
        .method(Method::POST)
        .uri("/api/plugins/postgres/create-db/srv-pg")
        .header(header::COOKIE, &cookie)
        .header("X-MD-CSRF", "1")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"app_name":"billing_app"}"#))
        .unwrap();
    let resp1 = app.clone().oneshot(req1).await.unwrap();
    let status1 = resp1.status();
    let bytes1 = axum::body::to_bytes(resp1.into_body(), 64 * 1024).await.unwrap();
    assert_eq!(
        status1,
        StatusCode::OK,
        "create-db failed with status {}: {}",
        status1,
        String::from_utf8_lossy(&bytes1)
    );
    let rec1: serde_json::Value = serde_json::from_slice(&bytes1).unwrap();
    let pass1 = rec1["db_password"].as_str().unwrap().to_string();
    assert!(pass1.len() >= 24);

    // 2. Check captured SSH CLI arguments vs stdin (password must NOT appear in CLI arguments!)
    let captured_args = std::fs::read_to_string(&args_log).unwrap_or_default();
    let captured_stdin = std::fs::read_to_string(&stdin_log).unwrap_or_default();
    assert!(
        !captured_args.contains(&pass1),
        "PostgreSQL password MUST NOT be passed in SSH CLI arguments! args={}",
        captured_args
    );
    assert!(
        captured_stdin.contains(&pass1) && captured_stdin.contains("WITH ENCRYPTED PASSWORD"),
        "PostgreSQL SQL/password MUST be passed via stdin! stdin={}",
        captured_stdin
    );

    // 3. Create database 2 within the same millisecond window - passwords must differ
    let req2 = Request::builder()
        .method(Method::POST)
        .uri("/api/plugins/postgres/create-db/srv-pg")
        .header(header::COOKIE, &cookie)
        .header("X-MD-CSRF", "1")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"app_name":"orders_app"}"#))
        .unwrap();
    let resp2 = app.clone().oneshot(req2).await.unwrap();
    assert_eq!(resp2.status(), StatusCode::OK);
    let bytes2 = axum::body::to_bytes(resp2.into_body(), 64 * 1024).await.unwrap();
    let rec2: serde_json::Value = serde_json::from_slice(&bytes2).unwrap();
    let pass2 = rec2["db_password"].as_str().unwrap().to_string();
    assert_ne!(pass1, pass2);

    // 4. GET /list-dbs MUST mask db_password and connection_string credentials in API responses
    let list_req = Request::builder()
        .method(Method::GET)
        .uri("/api/plugins/postgres/list-dbs/srv-pg")
        .header(header::COOKIE, &cookie)
        .body(Body::empty())
        .unwrap();
    let list_resp = app.clone().oneshot(list_req).await.unwrap();
    assert_eq!(list_resp.status(), StatusCode::OK);
    let list_bytes = axum::body::to_bytes(list_resp.into_body(), 64 * 1024).await.unwrap();
    let list_body = String::from_utf8_lossy(&list_bytes);
    assert!(
        !list_body.contains(&pass1) && !list_body.contains(&pass2),
        "GET /api/plugins/postgres/list-dbs MUST NOT expose plaintext db_password or connection_string password: {}",
        list_body
    );

    // 5. Activity logs must also not contain raw passwords
    let act_logs: Vec<(String,)> = sqlx::query_as("SELECT message FROM activity_logs")
        .fetch_all(&pool)
        .await
        .unwrap();
    for (msg,) in act_logs {
        assert!(!msg.contains(&pass1) && !msg.contains(&pass2));
    }

    // 6. Postgres install with custom root_password also passes via stdin, not CLI arguments
    let install_req = Request::builder()
        .method(Method::POST)
        .uri("/api/plugins/postgres/install/srv-pg")
        .header(header::COOKIE, &cookie)
        .header("X-MD-CSRF", "1")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"port":5432,"root_password":"SuperSecretRootPgPass_987"}"#))
        .unwrap();
    let install_resp = app.clone().oneshot(install_req).await.unwrap();
    assert_eq!(install_resp.status(), StatusCode::OK);
    let captured_args_all = std::fs::read_to_string(&args_log).unwrap_or_default();
    let captured_stdin_all = std::fs::read_to_string(&stdin_log).unwrap_or_default();
    assert!(
        !captured_args_all.contains("SuperSecretRootPgPass_987"),
        "Postgres root password must NOT appear in SSH CLI arguments!"
    );
    assert!(
        captured_stdin_all.contains("SuperSecretRootPgPass_987"),
        "Postgres root password must be delivered over stdin!"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

fn run_posix_sh(script: &str, stdin_data: Option<&str>, syntax_only: bool) -> (i32, String, String) {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let mut cmd = if cfg!(windows) {
        let mut c = Command::new("wsl");
        if syntax_only {
            c.args(["-e", "/bin/sh", "-n", "-s"]);
        } else {
            c.args(["-e", "/bin/sh", "-s"]);
        }
        c
    } else {
        let mut c = Command::new("/bin/sh");
        if syntax_only {
            c.args(["-n", "-s"]);
        } else {
            c.arg("-s");
        }
        c
    };

    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd.spawn().expect("POSIX /bin/sh (və ya wsl) işə salına bilmədi");
    {
        let mut stdin_pipe = child.stdin.take().unwrap();
        if syntax_only {
            stdin_pipe.write_all(script.as_bytes()).unwrap();
        } else {
            stdin_pipe.write_all(script.as_bytes()).unwrap();
            if let Some(extra) = stdin_data {
                stdin_pipe.write_all(b"\n").unwrap();
                stdin_pipe.write_all(extra.as_bytes()).unwrap();
            }
        }
    }
    let out = child.wait_with_output().unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn test_b3_7_linux_sh_syntax_check_all_buildpack_and_deploy_scripts() {
    let env_inst = "ENV APP_ENV=\"prod\"\nENV NOTE=\"line1\\\\nline2\"\n";
    let variants = vec![
        ("", ""),
        ("npm ci && npm run build -- \"prod\"", ""),
        ("", "node dist/index.js --port $PORT"),
        ("cargo build --release", "target/release/app"),
    ];

    for (bc, rc) in &variants {
        for no_cache in [false, true] {
            let script = deploy::build_buildpack_dockerfile_cmd(
                "linux-test-app",
                8080,
                no_cache,
                env_inst,
                bc,
                rc,
            );
            let (code, _out, err) = run_posix_sh(&script, None, true);
            assert_eq!(
                code, 0,
                "Buildpack sh -n syntax failed (bc={:?}, rc={:?}, no_cache={}): err={}\nscript:\n{}",
                bc, rc, no_cache, err, script
            );
        }
    }

    for target in [None, Some("runner")] {
        for no_cache in [false, true] {
            let script = deploy::build_dockerfile_mode_cmd("linux-df-app", "docker/Dockerfile.prod", target, no_cache);
            let (code, _out, err) = run_posix_sh(&script, None, true);
            assert_eq!(code, 0, "Dockerfile mode sh -n failed: err={}\nscript={}", err, script);
        }
    }

    let git_script = deploy::build_git_clone_or_update_cmd("linux-git-app", "https://github.com/org/repo.git", "release/v1.2");
    let (gcode, _gout, gerr) = run_posix_sh(&git_script, None, true);
    assert_eq!(gcode, 0, "Git script sh -n failed: err={}\nscript={}", gerr, git_script);

    let pg_script = masterdeploy_rust::plugins::postgres::build_postgres_install_cmd(5432);
    let (pcode, _pout, perr) = run_posix_sh(&pg_script, None, true);
    assert_eq!(pcode, 0, "Postgres install script sh -n failed: err={}\nscript={}", perr, pg_script);
}

#[test]
fn test_b3_8_linux_isolated_execution_fake_git_docker_and_postgres_env_file() {
    let run_id = Uuid::new_v4().to_string().replace('-', "");
    let env_inst = "ENV APP_ENV=\"prod\"\nENV MULTILINE_ESC=\"a\\\\nb\"\n";

    // Buildpack Node (with & without build), Python (main.py & app.py), Go, Rust, Fallback
    // + Git clone/update + Postgres install (success + failure cleanup) ALL executed in isolated Linux /tmp sandbox via /bin/sh
    let mut cases = Vec::new();
    let stacks = vec![
        ("node_build", r#"printf '{"scripts":{"build":"vite build"}}' > package.json"#, "", "", "RUN npm install && npm run build"),
        ("node_custom", r#"printf '{"name":"x"}' > package.json"#, "npm ci && npm run build -- \"prod\"", "node dist/app.js --port $PORT", "CMD [\"sh\", \"-c\", \"node dist/app.js --port $PORT\"]"),
        ("py_main", "touch requirements.txt main.py", "", "", "CMD [\"python\", \"main.py\"]"),
        ("py_custom", "touch requirements.txt app.py", "pip install -r requirements.txt --no-deps", "gunicorn app:app", "CMD [\"sh\", \"-c\", \"gunicorn app:app\"]"),
        ("go_default", "touch go.mod", "", "", "CMD [\"./main\"]"),
        ("rust_custom", "printf '[package]\nname=\"demo\"\n' > Cargo.toml", "cargo build --release -j 2", "target/release/demo", "cp 'target/release/demo' ./app_bin"),
        // Pure root static site uses nginx:stable-alpine (never sleep 3600 fallback!)
        ("static_root", "printf '<h1>ok</h1>' > index.html", "", "", "FROM nginx:stable-alpine"),
    ];

    let sandbox_path = format!("/tmp/md_linux_e2e_{}", run_id);
    for (label, setup_cmd, bc, rc, expected_df_substr) in stacks {
        let app_name = format!("app_{}", label);
        let raw_build = deploy::build_buildpack_dockerfile_cmd(&app_name, 4040, false, env_inst, bc, rc);
        let patched_build = raw_build.replace("/data/masterdeploy/apps", &format!("{}/apps", sandbox_path));
        cases.push((label, app_name, setup_cmd, patched_build, expected_df_substr));
    }

    let git_cmd_raw = deploy::build_git_clone_or_update_cmd("app_git_test", "https://github.com/org/myrepo.git", "feat/linux-check");
    let git_cmd_patched = git_cmd_raw.replace("/data/masterdeploy/apps", &format!("{}/apps", sandbox_path));

    let pg_install_raw = masterdeploy_rust::plugins::postgres::build_postgres_install_cmd(5432);
    let pg_install_patched = pg_install_raw.replace("/data/postgres-data", &format!("{}/pgdata", sandbox_path));

    let mut script = format!(
        r#"set -eu
SANDBOX="{sandbox_path}"
mkdir -p "$SANDBOX/bin" "$SANDBOX/apps" "$SANDBOX/logs" "$SANDBOX/pgdata"
trap 'rm -rf "$SANDBOX"' EXIT

cat > "$SANDBOX/bin/sudo" <<'EOF'
#!/bin/sh
if [ "${{1:-}}" = "-E" ]; then shift; fi
exec "$@"
EOF
chmod +x "$SANDBOX/bin/sudo"

cat > "$SANDBOX/bin/iptables" <<'EOF'
#!/bin/sh
if [ "${{1:-}}" = "-D" ]; then exit 1; fi
exit 0
EOF
chmod +x "$SANDBOX/bin/iptables"

cat > "$SANDBOX/bin/ufw" <<'EOF'
#!/bin/sh
exit 0
EOF
chmod +x "$SANDBOX/bin/ufw"

cat > "$SANDBOX/bin/git" <<EOF
#!/bin/sh
echo "GIT_ARGS: \$*" >> "$SANDBOX/logs/git.log"
if [ "\${{1:-}}" = "clone" ]; then
    dest=""
    for a in "\$@"; do dest="\$a"; done
    mkdir -p "\$dest/.git"
fi
exit 0
EOF
chmod +x "$SANDBOX/bin/git"

cat > "$SANDBOX/bin/docker" <<EOF
#!/bin/sh
echo "DOCKER_ARGS: \$*" >> "$SANDBOX/logs/docker.log"
if [ "\${{1:-}}" = "build" ]; then
    DF_FILE="Dockerfile"
    prev=""
    for a in "\$@"; do
        if [ "\$prev" = "-f" ]; then DF_FILE="\$a"; fi
        prev="\$a"
    done
    if [ -f "\$DF_FILE" ]; then
        cp "\$DF_FILE" "$SANDBOX/logs/last_dockerfile_\${{MD_CASE:-unknown}}"
    fi
fi
if [ "\${{1:-}}" = "run" ]; then
    prev=""
    for a in "\$@"; do
        if [ "\$prev" = "--env-file" ]; then
            echo "ENVFILE_PERMS=\$(stat -c '%a' "\$a")" >> "$SANDBOX/logs/pg_env.log"
            cat "\$a" >> "$SANDBOX/logs/pg_env.log"
        fi
        prev="\$a"
    done
    if [ "\${{FAKE_DOCKER_FAIL:-0}}" = "1" ]; then
        exit 1
    fi
fi
exit 0
EOF
chmod +x "$SANDBOX/bin/docker"

export PATH="$SANDBOX/bin:$PATH"
"#,
        sandbox_path = sandbox_path
    );

    // Git clone then update
    script.push_str(&format!(
        "({git_cmd})\n({git_cmd})\ngrep -q 'clone -b feat/linux-check https://github.com/org/myrepo.git' \"$SANDBOX/logs/git.log\"\ngrep -q 'remote set-url origin https://github.com/org/myrepo.git' \"$SANDBOX/logs/git.log\"\n",
        git_cmd = git_cmd_patched
    ));

    // All 7 buildpack / fallback variants executed with /bin/sh + fake docker
    for (label, app_name, setup_cmd, build_cmd, expected_df_substr) in cases {
        script.push_str(&format!(
            "mkdir -p \"$SANDBOX/apps/{app}\"\n(cd \"$SANDBOX/apps/{app}\" && {setup})\nexport MD_CASE=\"{label}\"\nsh -c {quoted_build}\ngrep -F -q {expected_pat} \"$SANDBOX/logs/last_dockerfile_{label}\"\n",
            app = app_name,
            setup = setup_cmd,
            label = label,
            quoted_build = masterdeploy_rust::utils::shell_escape(&build_cmd),
            expected_pat = masterdeploy_rust::utils::shell_escape(expected_df_substr),
        ));
    }

    // Unknown repo MUST fail (no sleep 3600 fallback, no fake Dockerfile created!)
    let unknown_raw = deploy::build_buildpack_dockerfile_cmd("app_unknown_fail", 4040, false, env_inst, "", "");
    let unknown_patched = unknown_raw.replace("/data/masterdeploy/apps", &format!("{}/apps", sandbox_path));
    script.push_str(&format!(
        "mkdir -p \"$SANDBOX/apps/app_unknown_fail\"\n\
         set +e\n\
         UNK_OUT=$(sh -c {quoted_unk} 2>&1)\n\
         UNK_RC=$?\n\
         set -e\n\
         test \"$UNK_RC\" -ne 0\n\
         echo \"$UNK_OUT\" | grep -q 'Qurucu seçilməlidir'\n\
         ! test -f \"$SANDBOX/apps/app_unknown_fail/Dockerfile\"\n",
        quoted_unk = masterdeploy_rust::utils::shell_escape(&unknown_patched),
    ));

    // Postgres install (success path): password read from heredoc stdin, passed via env-file (0600), not in docker CLI args, cleaned up
    script.push_str(&format!(
        "rm -f /tmp/md_pg_env.*\n\
         sh -c {quoted_pg} <<'__PG_STDIN__'\nRealPgSecret_999\n__PG_STDIN__\n\
         grep -q 'ENVFILE_PERMS=600' \"$SANDBOX/logs/pg_env.log\"\n\
         grep -q 'POSTGRES_PASSWORD=RealPgSecret_999' \"$SANDBOX/logs/pg_env.log\"\n\
         ! grep -q 'RealPgSecret_999' \"$SANDBOX/logs/docker.log\"\n\
         ! ls /tmp/md_pg_env.* >/dev/null 2>&1\n",
        quoted_pg = masterdeploy_rust::utils::shell_escape(&pg_install_patched),
    ));

    // Postgres install (failure path): FAKE_DOCKER_FAIL=1 must propagate non-zero exit AND clean up temp env-file via trap!
    script.push_str(&format!(
        "set +e\n\
         FAKE_DOCKER_FAIL=1 sh -c {quoted_pg} <<'__PG_STDIN__'\nFailPathSecret_111\n__PG_STDIN__\n\
         FAIL_RC=$?\n\
         set -e\n\
         test \"$FAIL_RC\" -ne 0\n\
         ! ls /tmp/md_pg_env.* >/dev/null 2>&1\n\
         echo \"ALL_LINUX_EXEC_OK\"\n",
        quoted_pg = masterdeploy_rust::utils::shell_escape(&pg_install_patched),
    ));

    let (code, stdout, stderr) = run_posix_sh(&script, None, false);
    assert_eq!(
        code, 0,
        "Linux isolated fake git/docker/postgres execution failed (code={}):\nSTDOUT:\n{}\nSTDERR:\n{}",
        code, stdout, stderr
    );
    assert!(stdout.contains("ALL_LINUX_EXEC_OK"), "Unexpected stdout: {}", stdout);
}

#[tokio::test]
async fn test_b3_9_rollback_race_post_ownership_check_does_not_touch_new_deploy() {
    let (pool, dir) = setup_isolated_db().await;
    insert_local_server(&pool, "srv-local").await;
    sqlx::query(
        "INSERT INTO applications (id, name, repo_url, branch, port, server_id, status, deploy_type, registry_image)
         VALUES ('app-rb-race', 'app-rb-race', '', 'main', 3309, 'srv-local', 'running', 'image', 'ghcr.io/org/new:v2')"
    )
    .execute(&pool)
    .await
    .unwrap();

    let post_owner_started = Arc::new(Notify::new());
    let post_owner_proceed = Arc::new(Notify::new());

    let mut exec = RollbackScenarioExecutor::new(
        "SHA: sha256:old_working | İmic: ghcr.io/org/old:v1",
        "exited|false|1|", // D1 fails in crash guard -> enters rollback
        true,
        true,
    );
    exec.post_owner_started = Some(post_owner_started.clone());
    exec.post_owner_proceed = Some(post_owner_proceed.clone());
    let exec = Arc::new(exec);

    let d1 = deploy::trigger_deployment_impl(pool.clone(), exec.clone(), "app-rb-race".to_string(), false)
        .await
        .unwrap();
    // Mark d1 as the failing deploy; any subsequent deploy (d2) will succeed
    exec.succeed_deploy_ids.lock().await.insert(d1.id.clone());

    // Wait until D1 passes first ownership check and pauses inside before_rollback_after_ownership_check
    tokio::time::timeout(std::time::Duration::from_secs(10), post_owner_started.notified())
        .await
        .expect("D1 must reach post-ownership hook before rollback command");

    // Configure healthy state for the upcoming new deploy D2 before launching D2
    *exec.crash_guard_state_output.lock().await = "running|true|0|".to_string();

    // Start REAL D2 while D1 is past ownership check!
    let d2 = deploy::trigger_deployment_impl(pool.clone(), exec.clone(), "app-rb-race".to_string(), false)
        .await
        .unwrap();

    // Now release D1 from post-ownership pause!
    post_owner_proceed.notify_one();

    // Wait for D2 to complete fully (success -> running)
    for _ in 0..80 {
        let fin: Option<String> = sqlx::query_scalar("SELECT finished_at FROM deployments WHERE id = ?")
            .bind(&d2.id)
            .fetch_one(&pool)
            .await
            .unwrap();
        if fin.is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    }

    let (app_status, current_id): (String, Option<String>) =
        sqlx::query_as("SELECT status, current_deployment_id FROM applications WHERE id = 'app-rb-race'")
            .fetch_one(&pool)
            .await
            .unwrap();
    let d1_logs: String = sqlx::query_scalar("SELECT logs FROM deployments WHERE id = ?")
        .bind(&d1.id)
        .fetch_one(&pool)
        .await
        .unwrap();
    let d2_status: String = sqlx::query_scalar("SELECT status FROM deployments WHERE id = ?")
        .bind(&d2.id)
        .fetch_one(&pool)
        .await
        .unwrap();

    let all_cmds = exec.commands.lock().await.clone();
    let rollback_cmds_run: Vec<&String> = all_cmds
        .iter()
        .filter(|c| c.contains("sha256:old_working"))
        .collect();

    assert!(
        rollback_cmds_run.is_empty(),
        "Old worker D1 MUST NOT execute rollback container commands after D2 starts! Executed: {:?}",
        rollback_cmds_run
    );
    assert!(
        d1_logs.contains("[ROLLBACK SKIPPED]"),
        "D1 logs must show skipped rollback: {}",
        d1_logs
    );
    assert_eq!(d2_status, "success");
    assert_eq!(current_id.as_deref(), Some(d2.id.as_str()));
    assert_eq!(app_status, "running");

    let _ = std::fs::remove_dir_all(&dir);
}
