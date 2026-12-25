use axum::{
    body::Body,
    extract::ConnectInfo,
    http::{header, Method, Request, StatusCode},
};
use masterdeploy_rust::{
    auth::{self, AuthConfig},
    create_app,
    deploy::trigger_deployment_impl,
    executor::{CommandExecutor, RealCommandExecutor},
    models::Server,
    AppState,
};
use sqlx::{
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous},
    SqlitePool,
};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use tokio::sync::broadcast;
use tower::ServiceExt;
use uuid::Uuid;

async fn setup_full_file_db() -> (SqlitePool, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("md_b1_test_{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("test.db");

    let opts = SqliteConnectOptions::new()
        .filename(&db_path)
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal)
        .synchronous(SqliteSynchronous::Normal)
        .busy_timeout(std::time::Duration::from_secs(10));

    let pool = SqlitePoolOptions::new()
        .max_connections(5)
        .connect_with(opts)
        .await
        .unwrap();

    sqlx::migrate!("./migrations").run(&pool).await.unwrap();
    auth::init_auth_tables(&pool).await.unwrap();
    let _ = sqlx::query("ALTER TABLE applications ADD COLUMN tunnel_id TEXT").execute(&pool).await;
    let _ = sqlx::query("ALTER TABLE applications ADD COLUMN backup_cloudflare_url TEXT").execute(&pool).await;
    let _ = sqlx::query("ALTER TABLE applications ADD COLUMN backup_tunnel_id TEXT").execute(&pool).await;
    let _ = sqlx::query("ALTER TABLE applications ADD COLUMN current_deployment_id TEXT").execute(&pool).await;
    let _ = sqlx::query("ALTER TABLE applications ADD COLUMN deploy_generation INTEGER DEFAULT 0").execute(&pool).await;
    let _ = sqlx::query("ALTER TABLE applications ADD COLUMN auto_deploy_enabled INTEGER DEFAULT 0").execute(&pool).await;
    let _ = sqlx::query("ALTER TABLE applications ADD COLUMN auto_deploy_interval INTEGER DEFAULT 15").execute(&pool).await;
    let _ = sqlx::query("ALTER TABLE applications ADD COLUMN auto_deploy_timeout INTEGER DEFAULT 10").execute(&pool).await;
    let _ = sqlx::query("ALTER TABLE applications ADD COLUMN last_auto_deploy_check DATETIME").execute(&pool).await;
    let _ = sqlx::query("ALTER TABLE deployments ADD COLUMN finished_at DATETIME").execute(&pool).await;

    (pool, dir)
}

async fn setup_authenticated_app() -> (SqlitePool, axum::Router, String, std::path::PathBuf) {
    let (pool, dir) = setup_full_file_db().await;
    let mut cfg = AuthConfig::new_with_token(Some("b1_boot_token_xyz".to_string()));
    cfg.trusted_proxies = vec!["10.10.0.1".parse().unwrap()];
    cfg.trust_proxy = true;

    let state = AppState::new_with_executor(
        pool.clone(),
        Arc::new(masterdeploy_rust::executor::MockCommandExecutor::new()),
        Arc::new(cfg),
    );
    let app = create_app(state);

    // Setup admin and get cookie
    let setup_req = Request::builder()
        .method(Method::POST)
        .uri("/api/auth/setup")
        .header("Content-Type", "application/json")
        .header("X-MD-CSRF", "1")
        .body(Body::from(
            serde_json::json!({
                "username": "admin",
                "password": "StrongPassword123!",
                "bootstrap_token": "b1_boot_token_xyz"
            })
            .to_string(),
        ))
        .unwrap();
    let setup_res = app.clone().oneshot(setup_req).await.unwrap();
    assert_eq!(setup_res.status(), StatusCode::OK);
    let set_cookie = setup_res
        .headers()
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();

    (pool, app, set_cookie, dir)
}

// ============================================================================
// 1. BUG-01: Application oxuma yolları (create -> list -> autodeploy -> get + DB error)
// ============================================================================

#[tokio::test]
async fn test_bug01_application_create_list_autodeploy_and_get_via_real_router() {
    let (pool, app, cookie, dir) = setup_authenticated_app().await;

    // Seed server
    let srv_id = Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO servers (id, name, ip, ssh_user, ssh_key) VALUES (?, 'srv', '10.0.0.5', 'ubuntu', 'key')")
        .bind(&srv_id)
        .execute(&pool)
        .await
        .unwrap();

    // Create application via HTTP POST
    let create_req = Request::builder()
        .method(Method::POST)
        .uri("/api/applications")
        .header("Content-Type", "application/json")
        .header("X-MD-CSRF", "1")
        .header(header::COOKIE, &cookie)
        .body(Body::from(
            serde_json::json!({
                "name": "b1-probe-app",
                "server_id": srv_id,
                "repo_url": "https://github.com/example/b1",
                "branch": "main",
                "port": 18081,
                "auto_deploy_enabled": 1
            })
            .to_string(),
        ))
        .unwrap();
    let create_res = app.clone().oneshot(create_req).await.unwrap();
    assert_eq!(create_res.status(), StatusCode::CREATED);
    let created_bytes = axum::body::to_bytes(create_res.into_body(), usize::MAX).await.unwrap();
    let created_json: serde_json::Value = serde_json::from_slice(&created_bytes).unwrap();
    let app_id = created_json["id"].as_str().unwrap().to_string();

    // List applications via HTTP GET
    let list_req = Request::builder()
        .method(Method::GET)
        .uri("/api/applications")
        .header(header::COOKIE, &cookie)
        .body(Body::empty())
        .unwrap();
    let list_res = app.clone().oneshot(list_req).await.unwrap();
    assert_eq!(list_res.status(), StatusCode::OK);
    let list_bytes = axum::body::to_bytes(list_res.into_body(), usize::MAX).await.unwrap();
    let list_json: serde_json::Value = serde_json::from_slice(&list_bytes).unwrap();
    let apps = list_json.as_array().expect("list_applications array");
    assert_eq!(apps.len(), 1, "Created application MUST appear in GET /api/applications, got: {}", list_json);
    assert_eq!(apps[0]["id"], app_id);

    // List autodeploy applications via HTTP GET
    let ad_req = Request::builder()
        .method(Method::GET)
        .uri("/api/applications/autodeploy-list")
        .header(header::COOKIE, &cookie)
        .body(Body::empty())
        .unwrap();
    let ad_res = app.clone().oneshot(ad_req).await.unwrap();
    assert_eq!(ad_res.status(), StatusCode::OK);
    let ad_bytes = axum::body::to_bytes(ad_res.into_body(), usize::MAX).await.unwrap();
    let ad_json: serde_json::Value = serde_json::from_slice(&ad_bytes).unwrap();
    assert_eq!(ad_json.as_array().unwrap().len(), 1, "Created app MUST appear in autodeploy-list");

    // Get single application via HTTP GET
    let get_req = Request::builder()
        .method(Method::GET)
        .uri(&format!("/api/applications/{}", app_id))
        .header(header::COOKIE, &cookie)
        .body(Body::empty())
        .unwrap();
    let get_res = app.clone().oneshot(get_req).await.unwrap();
    let get_status = get_res.status();
    let get_bytes = axum::body::to_bytes(get_res.into_body(), usize::MAX).await.unwrap();
    assert_eq!(
        get_status,
        StatusCode::OK,
        "GET /api/applications/:id failed with {}: {}",
        get_status,
        String::from_utf8_lossy(&get_bytes)
    );

    drop(pool);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_bug01_application_db_error_returns_500_instead_of_empty_list() {
    let (pool, app, cookie, dir) = setup_authenticated_app().await;

    // Simulate missing/broken applications table
    sqlx::query("DROP TABLE applications").execute(&pool).await.unwrap();

    let list_req = Request::builder()
        .method(Method::GET)
        .uri("/api/applications")
        .header(header::COOKIE, &cookie)
        .body(Body::empty())
        .unwrap();
    let list_res = app.clone().oneshot(list_req).await.unwrap();
    assert_eq!(
        list_res.status(),
        StatusCode::INTERNAL_SERVER_ERROR,
        "DB failure on /api/applications must NOT return 200 []"
    );

    let ad_req = Request::builder()
        .method(Method::GET)
        .uri("/api/applications/autodeploy-list")
        .header(header::COOKIE, &cookie)
        .body(Body::empty())
        .unwrap();
    let ad_res = app.clone().oneshot(ad_req).await.unwrap();
    assert_eq!(
        ad_res.status(),
        StatusCode::INTERNAL_SERVER_ERROR,
        "DB failure on /api/applications/autodeploy-list must NOT return 200 []"
    );

    drop(pool);
    let _ = std::fs::remove_dir_all(&dir);
}

// ============================================================================
// 2. BUG-03 & BUG-08: ConnectInfo peer isolation, proxy trust, Secure cookie, /api/auth/status
// ============================================================================

#[tokio::test]
async fn test_bug03_peer_ip_rate_limit_isolation_and_spoofed_forwarded_rejection() {
    let (_pool, app, _cookie, dir) = setup_authenticated_app().await;
    let peer_a: SocketAddr = "198.51.100.10:50001".parse().unwrap();
    let peer_b: SocketAddr = "198.51.100.20:50002".parse().unwrap();
    let trusted_proxy: SocketAddr = "10.10.0.1:443".parse().unwrap();

    // Peer A fails 5 times -> 6th attempt must be 429 even if spoofing X-Forwarded-For
    for i in 0..5 {
        let mut req = Request::builder()
            .method(Method::POST)
            .uri("/api/auth/login")
            .header("Content-Type", "application/json")
            .header("X-MD-CSRF", "1")
            .header("X-Forwarded-For", format!("203.0.113.{}", i + 1))
            .body(Body::from(r#"{"username":"admin","password":"wrong"}"#))
            .unwrap();
        req.extensions_mut().insert(ConnectInfo(peer_a));
        let res = app.clone().oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
    }

    // 6th request from Peer A with spoofed X-Forwarded-For must be rate-limited (429)
    let mut blocked_req = Request::builder()
        .method(Method::POST)
        .uri("/api/auth/login")
        .header("Content-Type", "application/json")
        .header("X-MD-CSRF", "1")
        .header("X-Forwarded-For", "203.0.113.99")
        .body(Body::from(r#"{"username":"admin","password":"StrongPassword123!"}"#))
        .unwrap();
    blocked_req.extensions_mut().insert(ConnectInfo(peer_a));
    let blocked_res = app.clone().oneshot(blocked_req).await.unwrap();
    assert_eq!(blocked_res.status(), StatusCode::TOO_MANY_REQUESTS, "Spoofed X-Forwarded-For must not bypass rate limit");

    // Untrusted peer sending X-Forwarded-Proto: https must NOT get Secure cookie
    // Peer B (separate IP) must NOT be blocked by Peer A's rate limit
    let mut peer_b_req = Request::builder()
        .method(Method::POST)
        .uri("/api/auth/login")
        .header("Content-Type", "application/json")
        .header("X-MD-CSRF", "1")
        .header("X-Forwarded-Proto", "https")
        .body(Body::from(r#"{"username":"admin","password":"StrongPassword123!"}"#))
        .unwrap();
    peer_b_req.extensions_mut().insert(ConnectInfo(peer_b));
    let peer_b_res = app.clone().oneshot(peer_b_req).await.unwrap();
    assert_eq!(peer_b_res.status(), StatusCode::OK, "Peer B must not be affected by Peer A rate limit");
    let cookie_b = peer_b_res.headers().get(header::SET_COOKIE).unwrap().to_str().unwrap().to_string();
    assert!(!cookie_b.contains("; Secure"), "Untrusted peer must NOT get Secure cookie from spoofed X-Forwarded-Proto: {}", cookie_b);

    // Trusted proxy sending X-Forwarded-Proto: https MUST get Secure cookie
    let mut proxy_req = Request::builder()
        .method(Method::POST)
        .uri("/api/auth/login")
        .header("Content-Type", "application/json")
        .header("X-MD-CSRF", "1")
        .header("X-Forwarded-For", "203.0.113.55")
        .header("X-Forwarded-Proto", "https")
        .body(Body::from(r#"{"username":"admin","password":"StrongPassword123!"}"#))
        .unwrap();
    proxy_req.extensions_mut().insert(ConnectInfo(trusted_proxy));
    let proxy_res = app.clone().oneshot(proxy_req).await.unwrap();
    assert_eq!(proxy_res.status(), StatusCode::OK);
    let cookie_proxy = proxy_res.headers().get(header::SET_COOKIE).unwrap().to_str().unwrap().to_string();
    assert!(cookie_proxy.contains("; Secure"), "Trusted proxy with X-Forwarded-Proto: https MUST set Secure cookie: {}", cookie_proxy);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_bug03_bug08_real_tcp_server_connect_info_and_auth_status() {
    let (pool, dir) = setup_full_file_db().await;
    let cfg = AuthConfig::new_with_token(Some("tcp_boot_secret".to_string()));
    let state = AppState::new_with_executor(
        pool.clone(),
        Arc::new(masterdeploy_rust::executor::MockCommandExecutor::new()),
        Arc::new(cfg),
    );
    let app = create_app(state);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server_handle = tokio::spawn(async move {
        axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>())
            .await
            .unwrap();
    });

    let client = reqwest::Client::new();
    let base = format!("http://{}", addr);

    // Before setup
    let st1: serde_json::Value = client.get(format!("{}/api/auth/status", base)).send().await.unwrap().json().await.unwrap();
    assert_eq!(st1["setup_required"], true);
    assert_eq!(st1["authenticated"], false);

    // Setup
    let setup_res = client
        .post(format!("{}/api/auth/setup", base))
        .header("X-MD-CSRF", "1")
        .json(&serde_json::json!({
            "username": "admin",
            "password": "TcpStrongPassword123!",
            "bootstrap_token": "tcp_boot_secret"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(setup_res.status().as_u16(), 200);
    let session_cookie = setup_res
        .headers()
        .get("set-cookie")
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();

    // After setup, /api/auth/status MUST report authenticated: true
    let st2: serde_json::Value = client
        .get(format!("{}/api/auth/status", base))
        .header("Cookie", &session_cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(st2["setup_required"], false);
    assert_eq!(st2["authenticated"], true, "Valid session cookie must report authenticated: true, got: {}", st2);
    assert_eq!(st2["username"], "admin");

    // Trigger real TCP ConnectInfo rate limiting from a fresh unauthenticated client
    let anon = reqwest::Client::new();
    for _ in 0..5 {
        let r = anon
            .post(format!("{}/api/auth/login", base))
            .header("X-MD-CSRF", "1")
            .json(&serde_json::json!({"username": "admin", "password": "bad"}))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status().as_u16(), 401);
    }
    let blocked = anon
        .post(format!("{}/api/auth/login", base))
        .header("X-MD-CSRF", "1")
        .header("X-Forwarded-For", "1.2.3.4")
        .json(&serde_json::json!({"username": "admin", "password": "TcpStrongPassword123!"}))
        .send()
        .await
        .unwrap();
    assert_eq!(blocked.status().as_u16(), 429);

    server_handle.abort();
    drop(pool);
    let _ = std::fs::remove_dir_all(&dir);
}

// ============================================================================
// 3. BUG-02: Port yoxlaması (icraçı xətası, qeyri-sıfır exit, boş/natamam çıxış, ləğv)
// ============================================================================

enum PortBehavior {
    ExecutorError,
    NonZeroExit,
    EmptySuccessOutput,
    PartialOutputWithoutMarker,
    WaitForCancel,
}

struct PortCheckTestExecutor {
    behavior: PortBehavior,
    calls: Arc<Mutex<Vec<String>>>,
    cancel_tx: Arc<Mutex<Option<broadcast::Sender<()>>>>,
}

impl PortCheckTestExecutor {
    fn new(behavior: PortBehavior) -> Self {
        Self {
            behavior,
            calls: Arc::new(Mutex::new(Vec::new())),
            cancel_tx: Arc::new(Mutex::new(None)),
        }
    }
}

#[async_trait::async_trait]
impl CommandExecutor for PortCheckTestExecutor {
    async fn run_local(&self, _program: &str, _args: &[&str]) -> Result<(i32, String, String), String> {
        Ok((0, String::new(), String::new()))
    }
    async fn run_ssh(&self, _server: &Server, _key_path: &str, _command: &str) -> Result<(i32, String, String), String> {
        Ok((0, String::new(), String::new()))
    }
    async fn run_ssh_stream(
        &self,
        _server: &Server,
        _key_path: &str,
        command: &str,
        logs: Arc<tokio::sync::Mutex<String>>,
        _deploy_id: &str,
        _db: Option<SqlitePool>,
    ) -> Result<bool, String> {
        self.calls.lock().unwrap().push(command.to_string());
        match self.behavior {
            PortBehavior::ExecutorError => Err("ssh: connect to host 192.0.2.1 port 22: Connection timed out".to_string()),
            PortBehavior::NonZeroExit => Ok(false),
            PortBehavior::EmptySuccessOutput => Ok(true),
            PortBehavior::PartialOutputWithoutMarker => {
                logs.lock().await.push_str("partial ssh banner without marker\n");
                Ok(true)
            }
            PortBehavior::WaitForCancel => {
                let mut rx = self.cancel_tx.lock().unwrap().as_ref().unwrap().subscribe();
                let _ = rx.recv().await;
                Ok(false)
            }
        }
    }
    async fn run_git_ls_remote(&self, _repo_url: &str, _branch: &str) -> Result<String, String> {
        Ok("abc".to_string())
    }
    async fn signal_cancellation(&self, _deploy_id: &str) -> Result<(), String> {
        if let Some(tx) = self.cancel_tx.lock().unwrap().as_ref() {
            let _ = tx.send(());
        }
        Ok(())
    }
    async fn register_deployment(&self, _deploy_id: &str) -> broadcast::Receiver<()> {
        let (tx, rx) = broadcast::channel(4);
        *self.cancel_tx.lock().unwrap() = Some(tx);
        rx
    }
    async fn unregister_deployment(&self, _deploy_id: &str) {}
}

async fn seed_server_and_app(pool: &SqlitePool) -> String {
    let srv_id = Uuid::new_v4().to_string();
    let app_id = Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO servers (id, name, ip, ssh_user, ssh_key) VALUES (?, 'srv', '192.0.2.1', 'ubuntu', '-----BEGIN OPENSSH PRIVATE KEY-----\ntest\n-----END OPENSSH PRIVATE KEY-----')")
        .bind(&srv_id)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO applications (id, name, repo_url, branch, port, server_id, status) VALUES (?, 'port-test-app', 'https://github.com/ex/repo', 'main', 18082, ?, 'stopped')")
        .bind(&app_id)
        .bind(&srv_id)
        .execute(pool)
        .await
        .unwrap();
    app_id
}

async fn wait_deploy_terminal_status(pool: &SqlitePool, dep_id: &str) -> (String, String) {
    for _ in 0..60 {
        let row: (String, String) = sqlx::query_as("SELECT status, logs FROM deployments WHERE id = ?")
            .bind(dep_id)
            .fetch_one(pool)
            .await
            .unwrap();
        if row.0 == "failed" || row.0 == "success" || row.0 == "cancelled" {
            return row;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    sqlx::query_as("SELECT status, logs FROM deployments WHERE id = ?")
        .bind(dep_id)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn test_bug02_port_check_executor_error_and_nonzero_exit_fail_immediately() {
    for behavior in [PortBehavior::ExecutorError, PortBehavior::NonZeroExit] {
        let (pool, dir) = setup_full_file_db().await;
        let app_id = seed_server_and_app(&pool).await;
        let exec = Arc::new(PortCheckTestExecutor::new(behavior));

        let dep = trigger_deployment_impl(pool.clone(), exec.clone(), app_id, false)
            .await
            .unwrap();
        let (status, logs) = wait_deploy_terminal_status(&pool, &dep.id).await;

        assert_eq!(status, "failed", "Deploy must fail when port check SSH fails, logs: {}", logs);
        assert!(!logs.contains("Port yoxlanışı uğurla keçdi"), "Must NOT log fake port check success: {}", logs);
        assert_eq!(exec.calls.lock().unwrap().len(), 1, "Must NOT proceed to directory prep/build/run");

        drop(pool);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[tokio::test]
async fn test_bug02_port_check_empty_and_partial_output_fail_immediately() {
    for behavior in [PortBehavior::EmptySuccessOutput, PortBehavior::PartialOutputWithoutMarker] {
        let (pool, dir) = setup_full_file_db().await;
        let app_id = seed_server_and_app(&pool).await;
        let exec = Arc::new(PortCheckTestExecutor::new(behavior));

        let dep = trigger_deployment_impl(pool.clone(), exec.clone(), app_id, false)
            .await
            .unwrap();
        let (status, logs) = wait_deploy_terminal_status(&pool, &dep.id).await;

        assert_eq!(status, "failed", "Deploy must fail when ===PORT_OK=== marker is absent, logs: {}", logs);
        assert!(!logs.contains("Port yoxlanışı uğurla keçdi"), "Must NOT log fake port check success: {}", logs);
        assert_eq!(exec.calls.lock().unwrap().len(), 1, "Must NOT proceed to directory prep/build/run");

        drop(pool);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[tokio::test]
async fn test_bug02_cancelled_deploy_during_port_check_remains_cancelled() {
    let (pool, app, cookie, dir) = setup_authenticated_app().await;
    let srv_id = Uuid::new_v4().to_string();
    let app_id = Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO servers (id, name, ip, ssh_user, ssh_key) VALUES (?, 'srv', '192.0.2.1', 'ubuntu', '-----BEGIN OPENSSH PRIVATE KEY-----\ntest\n-----END OPENSSH PRIVATE KEY-----')")
        .bind(&srv_id).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO applications (id, name, repo_url, branch, port, server_id, status) VALUES (?, 'cancel-port-app', 'https://github.com/ex/repo', 'main', 18083, ?, 'stopped')")
        .bind(&app_id).bind(&srv_id).execute(&pool).await.unwrap();
    drop(app);

    let exec = Arc::new(PortCheckTestExecutor::new(PortBehavior::WaitForCancel));
    let mut cfg = AuthConfig::new_with_token(Some("b1".to_string()));
    cfg.trust_proxy = false;
    let state = AppState::new_with_executor(pool.clone(), exec.clone(), Arc::new(cfg));
    let router = create_app(state);

    let dep = trigger_deployment_impl(pool.clone(), exec.clone(), app_id, false)
        .await
        .unwrap();

    // Wait until port check starts
    for _ in 0..40 {
        if !exec.calls.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(15)).await;
    }

    let cancel_req = Request::builder()
        .method(Method::POST)
        .uri(&format!("/api/deploy/cancel/{}", dep.id))
        .header("X-MD-CSRF", "1")
        .header(header::COOKIE, &cookie)
        .body(Body::empty())
        .unwrap();
    let cancel_res = router.oneshot(cancel_req).await.unwrap();
    assert_eq!(cancel_res.status(), StatusCode::OK);

    let (status, _) = wait_deploy_terminal_status(&pool, &dep.id).await;
    assert_eq!(status, "cancelled", "Cancelled deploy must remain cancelled");

    drop(pool);
    let _ = std::fs::remove_dir_all(&dir);
}

// ============================================================================
// 4. BUG-04/06: GitHub token masking, non-destructive empty edit, explicit delete, split-chunk stream redaction
// ============================================================================

#[tokio::test]
async fn test_bug04_bug06_github_token_masked_and_empty_edit_preserves_secret() {
    let (_pool, app, cookie, dir) = setup_authenticated_app().await;
    let secret_pat = "ghp_SuperSecretTestToken987654321XYZ";

    // Save token
    let save_req = Request::builder()
        .method(Method::POST)
        .uri("/api/settings/github-token")
        .header("Content-Type", "application/json")
        .header("X-MD-CSRF", "1")
        .header(header::COOKIE, &cookie)
        .body(Body::from(serde_json::json!({ "token": secret_pat }).to_string()))
        .unwrap();
    let save_res = app.clone().oneshot(save_req).await.unwrap();
    assert_eq!(save_res.status(), StatusCode::OK);

    // GET must NOT leak plaintext token
    let get_req = Request::builder()
        .method(Method::GET)
        .uri("/api/settings/github-token")
        .header(header::COOKIE, &cookie)
        .body(Body::empty())
        .unwrap();
    let get_res = app.clone().oneshot(get_req).await.unwrap();
    assert_eq!(get_res.status(), StatusCode::OK);
    let body_str = String::from_utf8(axum::body::to_bytes(get_res.into_body(), usize::MAX).await.unwrap().to_vec()).unwrap();
    assert!(!body_str.contains(secret_pat), "GET /api/settings/github-token MUST NOT leak raw secret: {}", body_str);
    let parsed: serde_json::Value = serde_json::from_str(&body_str).unwrap();
    assert_eq!(parsed["configured"], true, "Response must include configured: true, got: {}", body_str);
    assert!(parsed["masked_token"].as_str().is_some(), "Response must include masked_token: {}", body_str);

    // Empty POST edit MUST NOT delete existing token
    let empty_req = Request::builder()
        .method(Method::POST)
        .uri("/api/settings/github-token")
        .header("Content-Type", "application/json")
        .header("X-MD-CSRF", "1")
        .header(header::COOKIE, &cookie)
        .body(Body::from(serde_json::json!({ "token": "   " }).to_string()))
        .unwrap();
    let empty_res = app.clone().oneshot(empty_req).await.unwrap();
    assert_eq!(empty_res.status(), StatusCode::OK);

    let get_after_empty: serde_json::Value = serde_json::from_slice(
        &axum::body::to_bytes(
            app.clone()
                .oneshot(Request::builder().method(Method::GET).uri("/api/settings/github-token").header(header::COOKIE, &cookie).body(Body::empty()).unwrap())
                .await
                .unwrap()
                .into_body(),
            usize::MAX,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(get_after_empty["configured"], true, "Empty edit must preserve existing token!");

    // Explicit DELETE removes token
    let del_req = Request::builder()
        .method(Method::DELETE)
        .uri("/api/settings/github-token")
        .header("X-MD-CSRF", "1")
        .header(header::COOKIE, &cookie)
        .body(Body::empty())
        .unwrap();
    let del_res = app.clone().oneshot(del_req).await.unwrap();
    assert_eq!(del_res.status(), StatusCode::OK);

    let get_after_del: serde_json::Value = serde_json::from_slice(
        &axum::body::to_bytes(
            app.clone()
                .oneshot(Request::builder().method(Method::GET).uri("/api/settings/github-token").header(header::COOKIE, &cookie).body(Body::empty()).unwrap())
                .await
                .unwrap()
                .into_body(),
            usize::MAX,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(get_after_del["configured"], false, "Explicit DELETE must clear token");

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_bug04_split_chunk_token_redacted_in_deploy_stream_logs() {
    let (pool, dir) = setup_full_file_db().await;
    let app_id = seed_server_and_app(&pool).await;
    let dep_id = Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO deployments (id, application_id, status, logs) VALUES (?, ?, 'building', '')")
        .bind(&dep_id)
        .bind(&app_id)
        .execute(&pool)
        .await
        .unwrap();

    // Fake SSH script that emits a secret token split across multiple stdout/stderr chunks
    let temp_dir = std::env::temp_dir();
    #[cfg(windows)]
    let fake_ssh = {
        let p = temp_dir.join(format!("fake_ssh_split_{}.bat", Uuid::new_v4()));
        std::fs::write(
            &p,
            "@echo off\r\n<nul set /p =https://x-access-token:ghp_SplitPartOne\r\npowershell -NoProfile -Command \"Start-Sleep -Milliseconds 120\"\r\necho PartTwoSecret999@github.com/org/private.git\r\necho fatal: auth failed for ghp_AnotherSplitToken12345 >&2\r\nexit /b 1\r\n",
        )
        .unwrap();
        p
    };
    #[cfg(not(windows))]
    let fake_ssh = {
        use std::os::unix::fs::PermissionsExt;
        let p = temp_dir.join(format!("fake_ssh_split_{}.sh", Uuid::new_v4()));
        std::fs::write(
            &p,
            "#!/bin/sh\nprintf 'https://x-access-token:ghp_SplitPartOne'\nsleep 0.12\nprintf 'PartTwoSecret999@github.com/org/private.git\\n'\necho 'fatal: auth failed for ghp_AnotherSplitToken12345' >&2\nexit 1\n",
        )
        .unwrap();
        let mut perms = std::fs::metadata(&p).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&p, perms).unwrap();
        p
    };

    let key_file = dir.join("dummy.key");
    std::fs::write(&key_file, "KEY").unwrap();

    let server = Server {
        id: "s1".to_string(),
        name: "s1".to_string(),
        ip: "127.0.0.1".to_string(),
        ssh_user: "root".to_string(),
        ssh_key: String::new(),
        ssh_key_id: None,
        created_at: String::new(),
        updated_at: String::new(),
    };

    let exec = RealCommandExecutor::with_ssh_binary(fake_ssh.to_string_lossy().into_owned());
    let logs = Arc::new(tokio::sync::Mutex::new(String::new()));
    let res = exec
        .run_ssh_stream(&server, key_file.to_str().unwrap(), "git_clone", logs.clone(), &dep_id, Some(pool.clone()))
        .await;
    assert_eq!(res.unwrap(), false);

    let db_logs: String = sqlx::query_scalar("SELECT logs FROM deployments WHERE id = ?")
        .bind(&dep_id)
        .fetch_one(&pool)
        .await
        .unwrap();

    assert!(!db_logs.contains("ghp_SplitPartOne"), "Split token prefix leaked into DB logs: {}", db_logs);
    assert!(!db_logs.contains("PartTwoSecret999"), "Split token suffix leaked into DB logs: {}", db_logs);
    assert!(!db_logs.contains("ghp_AnotherSplitToken12345"), "Stderr token leaked into DB logs: {}", db_logs);
    assert!(db_logs.contains("******"), "Masked placeholder must be present in DB logs: {}", db_logs);

    let _ = std::fs::remove_file(&fake_ssh);
    drop(pool);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_bug04_docker_login_uses_stdin_never_shell_or_argv() {
    let secret_token = "ghp_StdinOnlyDockerSecret987654321";
    let dir = std::env::temp_dir().join(format!("md_b1_docker_stdin_{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let capture_file = dir.join("captured_stdin_and_args.txt");

    #[cfg(windows)]
    let fake_docker = {
        let p = dir.join("fake_docker.bat");
        let script = format!(
            "@echo off\r\nsetlocal EnableDelayedExpansion\r\nset /p STDIN_VAL=\r\necho ARGS:%* > \"{}\"\r\necho STDIN:%STDIN_VAL% >> \"{}\"\r\necho failed login with %STDIN_VAL% >&2\r\nexit /b 0\r\n",
            capture_file.display(),
            capture_file.display()
        );
        std::fs::write(&p, script).unwrap();
        p
    };
    #[cfg(not(windows))]
    let fake_docker = {
        use std::os::unix::fs::PermissionsExt;
        let p = dir.join("fake_docker.sh");
        let script = format!(
            "#!/bin/sh\nread -r STDIN_VAL\nprintf 'ARGS:%s\\nSTDIN:%s\\n' \"$*\" \"$STDIN_VAL\" > \"{}\"\nprintf 'failed login with %s\\n' \"$STDIN_VAL\" >&2\nexit 0\n",
            capture_file.display()
        );
        std::fs::write(&p, script).unwrap();
        let mut perms = std::fs::metadata(&p).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&p, perms).unwrap();
        p
    };

    let res = masterdeploy_rust::perform_docker_login_with_program(
        fake_docker.to_str().unwrap(),
        "kral14",
        secret_token,
    )
    .await;
    assert!(res.is_ok(), "Docker login via stdin failed: {:?}", res);

    let captured = std::fs::read_to_string(&capture_file).unwrap();
    let args_line = captured.lines().find(|l| l.starts_with("ARGS:")).unwrap_or("");
    let stdin_line = captured.lines().find(|l| l.starts_with("STDIN:")).unwrap_or("");

    assert!(!args_line.contains(secret_token), "Secret MUST NOT appear in process argv: {}", args_line);
    assert!(args_line.contains("--password-stdin"), "Expected --password-stdin flag: {}", args_line);
    assert!(stdin_line.contains(secret_token), "Expected secret to be delivered via stdin: {}", stdin_line);

    // Verify failure error message masks secret if stderr leaks it
    #[cfg(windows)]
    let fake_docker_fail = {
        let p = dir.join("fake_docker_fail.bat");
        std::fs::write(&p, "@echo off\r\nset /p STDIN_VAL=\r\necho Error response from daemon for %STDIN_VAL% >&2\r\nexit /b 1\r\n").unwrap();
        p
    };
    #[cfg(not(windows))]
    let fake_docker_fail = {
        use std::os::unix::fs::PermissionsExt;
        let p = dir.join("fake_docker_fail.sh");
        std::fs::write(&p, "#!/bin/sh\nread -r STDIN_VAL\necho \"Error response from daemon for $STDIN_VAL\" >&2\nexit 1\n").unwrap();
        let mut perms = std::fs::metadata(&p).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&p, perms).unwrap();
        p
    };

    let fail_res = masterdeploy_rust::perform_docker_login_with_program(
        fake_docker_fail.to_str().unwrap(),
        "kral14",
        secret_token,
    )
    .await;
    assert!(fail_res.is_err());
    let err_msg = fail_res.unwrap_err();
    assert!(!err_msg.contains(secret_token), "Secret leaked in docker login error message: {}", err_msg);

    let _ = std::fs::remove_dir_all(&dir);
}
